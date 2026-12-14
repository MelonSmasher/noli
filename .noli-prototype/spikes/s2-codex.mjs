#!/usr/bin/env node
// Spike S2 (port plan, section 15): Codex with a shared home and a shadow home per
// account holding only auth.json, with the refresh token removed.
//
// Layout follows T3's authOverlay (apps/server/src/provider/Drivers/CodexHomeLayout.ts):
// CODEX_HOME is the shadow home; its sessions, sqlite and other shared entries are
// symlinks into the shared home; auth.json is a private regular file.
//
// Criteria, from the plan's table:
//   (1) a session runs: `codex exec`, then `codex exec resume` on the same thread, and a
//       turn through `codex app-server`
//   (2) expiry is a classifiable failure: uses the replaced (now expired) access token the
//       vault keeps after a refresh; without one, records when to rerun
//   (3) the app-server does not rewrite auth.json: hash and mtime before and after a session,
//       and after the session asks for a refresh it cannot do
// Also recorded: whether Codex accepts auth.json with refresh_token deleted or only emptied;
// Noli's own access-only method (app-server `account/login/start` with `chatgptAuthTokens`,
// no auth.json at all) and whether an expired token there produces the
// `account/chatgptAuthTokens/refresh` request a server can answer; and, with a second Codex
// account in the vault, whether account B resumes account A's thread.
//
// Needs: vault account codex-a (signin.mjs); optional codex-b.
// Run:
//   source .noli-prototype/env.sh
//   node .noli-prototype/spikes/s2-codex.mjs [--model <id>] [--force-refresh]
import { lstat, readdir, rm, stat, symlink } from "node:fs/promises";
import path from "node:path";
import {
  CODEX_QUIET,
  PROFILES,
  appServer,
  classifyError,
  codexAccessAuth,
  codexConfigArgs,
  criterion,
  describeRecord,
  ensureFresh,
  fileHash,
  install,
  jsonLines,
  jwtClaims,
  listVault,
  nonce,
  parseArgs,
  prepareHome,
  printCriteria,
  privateDir,
  run,
  scratchEnv,
  writeEvidence,
  writePrivateJson,
} from "./lib.mjs";

const args = parseArgs();
const MODEL = typeof args.model === "string" ? args.model : undefined;
const client = await install("codex");
const root = path.join(PROFILES, "s2");
await rm(root, { recursive: true, force: true });
const home = await prepareHome(path.join(root, "home"));
const shared = await privateDir(path.join(root, "codex-shared"));
const work = await privateDir(path.join(root, "work"));
const config = { ...CODEX_QUIET, sandbox_mode: "read-only", approval_policy: "never" };

const evidence = {
  client: { tool: "codex", version: client.version },
  model: MODEL ?? "client default",
  accounts: {},
  runs: [],
  criteria: [],
};
const criteria = evidence.criteria;

const vaultRecords = await listVault("codex");
const labels = vaultRecords.map((record) => record.label);
// A renewal below replaces each record's `previous`, and an account's two tokens can expire minutes
// apart; keep the replaced tokens from before it, so (2) still finds the expired one.
const replacedBefore = vaultRecords.map((record) => record.previous);
const fresh = {};
for (const label of labels) {
  const result = await ensureFresh("codex", label, { force: args["force-refresh"] === true });
  fresh[label] = result.record;
  evidence.accounts[label] = {
    ...describeRecord(result.record),
    refreshed: result.refreshed,
    refreshFailure: result.failure?.errorClass,
  };
}
if (!fresh.a) {
  criteria.push(
    criterion("all", null, { note: "needs vault account codex-a (run signin.mjs --only codex)" }),
  );
  printCriteria(criteria);
  console.log(`evidence: ${await writeEvidence("s2-codex", evidence)}`);
  process.exit(0);
}

// --- T3's shadow layout. ---
const SHARED_DIRS = [
  "sessions",
  "archived_sessions",
  "sqlite",
  "shell_snapshots",
  "worktrees",
  "skills",
  "plugins",
  "cache",
  "logs",
  "mcp-oauth-locks",
  "thread-writer-locks",
];
const PRIVATE = (name) =>
  ["auth.json", "auth.lock", "models_cache.json"].includes(name) ||
  /^models_cache\.[^.]+\.json$/.test(name);
async function shadowHome(name, auth) {
  const shadow = await privateDir(path.join(root, `shadow-${name}`));
  for (const dir of SHARED_DIRS) await privateDir(path.join(shared, dir));
  for (const entry of new Set([
    ...SHARED_DIRS,
    ...(await readdir(shared)).filter(
      (n) => !PRIVATE(n) && !["log", "memories", "tmp", ".DS_Store"].includes(n),
    ),
  ])) {
    const link = path.join(shadow, entry);
    try {
      await lstat(link);
    } catch {
      await symlink(path.join(shared, entry), link);
    }
  }
  if (auth) await writePrivateJson(path.join(shadow, "auth.json"), auth);
  return shadow;
}
const envFor = (shadow) =>
  scratchEnv({ home, binDir: client.binDir, extra: { CODEX_HOME: shadow } });
const authState = async (shadow) => {
  const file = path.join(shadow, "auth.json");
  try {
    const s = await stat(file);
    return { sha8: await fileHash(file), mtimeMs: s.mtimeMs, mode: (s.mode & 0o777).toString(8) };
  } catch {
    return null;
  }
};

/** One `codex exec` (or `exec resume`) run, machine-read from --json. */
async function exec(name, shadow, text, { resume } = {}) {
  const argv = [
    "exec",
    ...(resume ? ["resume", resume] : []),
    "--json",
    "--skip-git-repo-check",
    ...(resume ? [] : ["-C", work]),
    ...(MODEL ? ["-m", MODEL] : []),
    ...codexConfigArgs(config),
    text,
  ];
  const before = await authState(shadow);
  const result = await run(client.bin, argv, { env: envFor(shadow), cwd: work, timeout: 240000 });
  const events = jsonLines(result.stdout);
  const thread = events.find((e) => e.type === "thread.started")?.thread_id ?? resume ?? null;
  const message = events
    .filter((e) => e.type === "item.completed" && e.item?.type === "agent_message")
    .map((e) => e.item.text)
    .join(" ");
  const failure = events
    .filter((e) => e.type === "turn.failed" || e.type === "error")
    .map((e) => e.error?.message ?? e.message ?? "")
    .join(" ");
  const ok =
    result.code === 0 &&
    events.some((e) => e.type === "turn.completed") &&
    !events.some((e) => e.type === "turn.failed");
  const after = await authState(shadow);
  const record = {
    name,
    args: argv.map((a) => (a === text ? "<prompt>" : a)),
    exitCode: result.code,
    timedOut: result.timedOut,
    ms: result.ms,
    threadId: thread,
    ok,
    errorClass: ok ? "none" : classifyError(`${failure} ${result.stderr}`),
    answer: message.slice(0, 200),
    authRewritten: !!before && before.sha8 !== after?.sha8,
    eventTypes: [...new Set(events.map((e) => e.type))],
  };
  evidence.runs.push(record);
  return record;
}

/** One app-server session: optional external login, a thread, one turn. */
async function appServerTurn(
  name,
  shadow,
  { login, text = "Reply with OK only.", askRefresh = false } = {},
) {
  const record = { name };
  const before = await authState(shadow);
  const notifications = [];
  const app = await appServer(client, envFor(shadow), work, { config });
  let resolveTurn;
  const turnDone = new Promise((resolve) => {
    resolveTurn = resolve;
  });
  app.listeners.add((message) => {
    if (message.method === "account/chatgptAuthTokens/refresh" && message.id != null) {
      record.refreshRequested = { reason: message.params?.reason ?? null };
      app.send({ id: message.id, error: { code: -32000, message: "Refresh lease required." } });
    }
    if (message.method === "error") notifications.push(message.params?.error?.message ?? "");
    if (message.method === "turn/completed") resolveTurn(message.params?.turn);
  });
  try {
    await app.initialize();
    if (login) await app.rpc("account/login/start", login);
    record.account =
      (await app.rpc("account/read", { refreshToken: false }))?.account?.type ?? null;
    const started = await app.rpc("thread/start", {
      cwd: work,
      approvalPolicy: "never",
      sandbox: "read-only",
      ...(MODEL ? { model: MODEL } : {}),
    });
    await app.rpc("turn/start", { threadId: started.thread.id, input: [{ type: "text", text }] });
    const turn = await Promise.race([
      turnDone,
      new Promise((resolve) => setTimeout(() => resolve({ status: "timeout" }), 240000)),
    ]);
    record.turnStatus = turn?.status ?? null;
    record.ok = turn?.status === "completed";
    record.errorClass = record.ok
      ? "none"
      : classifyError(
          `${turn?.error?.message ?? ""} ${notifications.join(" ")} ${JSON.stringify(turn?.error?.codexErrorInfo ?? "")}`,
        );
    if (askRefresh) {
      try {
        await app.rpc("account/read", { refreshToken: true });
        record.refreshCall = "returned";
      } catch (error) {
        record.refreshCall = classifyError(error.message);
      }
    }
  } catch (error) {
    record.ok = false;
    record.errorClass = classifyError(`${error.message} ${app.stderr}`);
  } finally {
    await app.close();
  }
  const after = await authState(shadow);
  Object.assign(record, {
    authBefore: before?.sha8 ?? null,
    authAfter: after?.sha8 ?? null,
    authRewritten: before?.sha8 !== after?.sha8 || before?.mtimeMs !== after?.mtimeMs,
    authCreated: !before && !!after,
  });
  evidence.runs.push(record);
  return record;
}

// --- (1) a session runs, refresh token removed. ---
let refreshMode = "delete";
let shadowA = await shadowHome("a", codexAccessAuth(fresh.a, "delete"));
const word = nonce();
let first = await exec(
  "exec on A (refresh_token deleted)",
  shadowA,
  `Remember the word ${word}. Reply with OK only.`,
);
if (!first.ok && /auth/.test(first.errorClass)) {
  refreshMode = "empty";
  await rm(shadowA, { recursive: true, force: true });
  shadowA = await shadowHome("a", codexAccessAuth(fresh.a, "empty"));
  first = await exec(
    "exec on A (refresh_token empty)",
    shadowA,
    `Remember the word ${word}. Reply with OK only.`,
  );
}
evidence.refreshTokenForm = first.ok ? refreshMode : "neither works";
const resumed =
  first.ok && first.threadId
    ? await exec("exec resume on A", shadowA, "What was the word? Reply with the word only.", {
        resume: first.threadId,
      })
    : null;
const app = await appServerTurn("app-server turn on A (auth.json)", shadowA, { askRefresh: true });
criteria.push(
  criterion(
    "(1) sessions run with no refresh token",
    first.ok && !!resumed?.ok && !!resumed.answer.includes(word) && app.ok,
    {
      refreshTokenForm: evidence.refreshTokenForm,
      exec: first.ok,
      resumeRecalled: !!resumed?.answer.includes(word),
      appServer: app.ok,
      note: first.ok ? undefined : `exec failed: ${first.errorClass}`,
    },
  ),
);

// --- (3) the app-server does not rewrite auth.json. ---
criteria.push(
  criterion(
    "(3) the app-server does not rewrite auth.json",
    app.authBefore ? !app.authRewritten : null,
    {
      before: app.authBefore,
      after: app.authAfter,
      refreshCallWithoutRefreshToken: app.refreshCall ?? null,
      execRewrote: evidence.runs
        .filter((r) => r.name.startsWith("exec"))
        .some((r) => r.authRewritten),
    },
  ),
);

// --- Noli's method: external tokens, no auth.json. ---
const external = (tokens) => ({
  type: "chatgptAuthTokens",
  accessToken: tokens.access_token,
  chatgptAccountId: tokens.account_id,
});
const shadowExternal = await shadowHome("external-a");
const ext = await appServerTurn(
  "app-server turn on A (chatgptAuthTokens, no auth.json)",
  shadowExternal,
  { login: external(fresh.a.data.tokens) },
);
evidence.externalTokens = {
  ok: ext.ok,
  errorClass: ext.errorClass,
  authFileCreated: ext.authCreated,
};

// --- (2) expiry. ---
const expired = [...replacedBefore, ...Object.values(fresh).map((record) => record.previous)].find(
  (previous) => previous?.expiresAt && previous.expiresAt < Date.now(),
);
if (expired) {
  const shadowOld = await shadowHome(
    "expired",
    codexAccessAuth(
      { data: expired.data },
      refreshMode === "neither works" ? "delete" : refreshMode,
    ),
  );
  const old = await exec("exec with an expired access token", shadowOld, "Reply with OK only.");
  const oldExternal = await appServerTurn(
    "app-server with an expired external token",
    await shadowHome("expired-external"),
    { login: external(expired.data.tokens) },
  );
  const clean = (t) => !t.ok && !t.timedOut && /auth/.test(t.errorClass);
  criteria.push(
    criterion("(2) expiry is a classifiable failure", clean(old), {
      exec: {
        exitCode: old.exitCode,
        errorClass: old.errorClass,
        ms: old.ms,
        authRewritten: old.authRewritten,
      },
      externalTokens: {
        errorClass: oldExternal.errorClass,
        refreshRequested: oldExternal.refreshRequested ?? null,
      },
      expiredAt: new Date(expired.expiresAt).toISOString(),
    }),
  );
} else {
  const at = Object.values(fresh)
    .map((r) => r.previous?.expiresAt)
    .filter(Boolean)
    .sort()[0];
  const current = (jwtClaims(fresh.a.data.tokens.access_token)?.exp ?? 0) * 1000;
  criteria.push(
    criterion("(2) expiry is a classifiable failure", null, {
      note: at
        ? `the replaced token expires at ${new Date(at).toISOString()}; rerun after that`
        : `no replaced token in the vault: run with --force-refresh now, then rerun after the old token's expiry (current token expires ${new Date(current).toISOString()})`,
    }),
  );
}

// --- Cross-account resume (6.1's claim for Codex). ---
const otherLabel = Object.keys(fresh).find((label) => label !== "a");
if (otherLabel && first.ok && first.threadId) {
  const shadowB = await shadowHome(otherLabel, codexAccessAuth(fresh[otherLabel], refreshMode));
  const cross = await exec(
    `exec resume on ${otherLabel.toUpperCase()}`,
    shadowB,
    "What was the word? Reply with the word only.",
    { resume: first.threadId },
  );
  evidence.crossAccountResume = {
    ok: cross.ok,
    recalled: cross.answer.includes(word),
    errorClass: cross.errorClass,
  };
} else evidence.crossAccountResume = { skipped: "needs a second Codex account in the vault" };

printCriteria(criteria);
console.log(`evidence: ${await writeEvidence("s2-codex", evidence)}`);
