#!/usr/bin/env node
// Spike S1 (port plan, section 15): Claude Code with one shared
// CLAUDE_CONFIG_DIR and a per-account CLAUDE_CODE_OAUTH_TOKEN.
//
// Criteria, from the plan's table:
//   (a) a session started on account A resumes on account B (`-p --resume`), and back on A;
//       tried plain first, then with the client's `--allow-account-switch`, and both are recorded
//   (b) nothing is written to the macOS Keychain (on macOS: presence of the service names
//       Claude Code would use, before and after; on Linux: no D-Bus reachable and no
//       credential file in the config or storage dir)
//   (c) an expired or garbled token fails cleanly: exit code, no hang, a classifiable error
//   (d) with an Anthropic API key in the vault: a session with thinking on, started on a
//       subscription, resumed on the key, and the reverse; are signed thinking blocks rejected?
//
// Launch is access-only, exactly what Noli passes (claude.mjs authEnv): the access token in
// CLAUDE_CODE_OAUTH_TOKEN plus CLAUDE_CODE_OAUTH_SCOPES / _SUBSCRIPTION_TYPE / _RATE_LIMIT_TIER.
// No refresh token reaches the session.
//
// Needs: vault accounts claude-a and claude-b (signin.mjs); optional anthropic-api.
// Run:
//   source .noli-prototype/env.sh
//   node .noli-prototype/spikes/s1-claude.mjs [--model haiku] [--force-refresh]
// --force-refresh renews both accounts first, which keeps the replaced access token in the
// vault so a later run (after it expires) can test a genuinely expired token in (c).
import { randomBytes } from "node:crypto";
import { readdir, rm } from "node:fs/promises";
import path from "node:path";
import {
  CLAUDE_QUIET,
  PROFILES,
  claudeAccessEnv,
  classifyError,
  criterion,
  describeRecord,
  ensureFresh,
  envAudit,
  hash8,
  install,
  jsonLines,
  keyringReach,
  nonce,
  parseArgs,
  prepareHome,
  printCriteria,
  privateDir,
  readVault,
  run,
  scratchEnv,
  writeEvidence,
} from "./lib.mjs";

const args = parseArgs();
const MODEL = typeof args.model === "string" ? args.model : "haiku";
const client = await install("claude");
const root = path.join(PROFILES, "s1");
await rm(root, { recursive: true, force: true });
const home = await prepareHome(path.join(root, "home"));
const configDir = await privateDir(path.join(root, "claude-config"));
const storage = await privateDir(path.join(root, "storage"));
const work = await privateDir(path.join(root, "work"));

const evidence = {
  client: { tool: "claude", version: client.version },
  model: MODEL,
  accounts: {},
  turns: [],
  criteria: [],
};
const criteria = evidence.criteria;

// macOS: presence (exit 0 vs 44) of the item names Claude Code would use for this
// config dir and storage dir (claude.mjs, ClaudeHome.ts) and the default one. Never -w.
async function keychainSnapshot() {
  const services = {
    default: "Claude Code-credentials",
    configDir: `Claude Code-credentials-${hash8(configDir.normalize("NFC"))}`,
    storageDir: `Claude Code-credentials-${hash8(storage.normalize("NFC"))}`,
  };
  const state = {};
  for (const [name, service] of Object.entries(services)) {
    const probe = await run("/usr/bin/security", ["find-generic-password", "-s", service], {
      env: { PATH: "/usr/bin:/bin", HOME: process.env.HOME },
      timeout: 10000,
    });
    state[name] =
      probe.code === 0 ? "present" : probe.code === 44 ? "absent" : `exit ${probe.code}`;
  }
  return state;
}
const keychainBefore = process.platform === "darwin" ? await keychainSnapshot() : null;

// A renewal below replaces each record's `previous`, and the two tokens of one account can expire
// minutes apart; keep the replaced tokens from before it, so (c2) still finds the expired one.
const replacedBefore = [];
for (const label of ["a", "b"]) replacedBefore.push((await readVault("claude", label))?.previous);
const fresh = {};
for (const label of ["a", "b"]) {
  const result = await ensureFresh("claude", label, { force: args["force-refresh"] === true });
  if (result) {
    fresh[label] = result.record;
    evidence.accounts[label] = {
      ...describeRecord(result.record),
      refreshed: result.refreshed,
      refreshFailure: result.failure?.errorClass,
    };
  }
}
const apiKey = (await readVault("anthropic", "api"))?.data?.apiKey;
evidence.accounts.apiKey = apiKey ? { present: true, sha8: hash8(apiKey) } : { present: false };

const baseExtra = {
  ...CLAUDE_QUIET,
  CLAUDE_CONFIG_DIR: configDir,
  CLAUDE_SECURESTORAGE_CONFIG_DIR: storage,
};
const envWith = (auth) =>
  scratchEnv({ home, binDir: client.binDir, extra: { ...baseExtra, ...auth } });
const subscription = (label) => claudeAccessEnv(fresh[label]);

/** One `claude -p` turn, machine-read from stream-json. */
async function turn(name, auth, text, { resume, extraArgs = [], thinking = false } = {}) {
  const argv = [
    "-p",
    text,
    "--output-format",
    "stream-json",
    "--verbose",
    "--model",
    MODEL,
    "--tools",
    "",
    "--strict-mcp-config",
    "--setting-sources",
    "",
    ...(resume ? ["--resume", resume] : []),
    ...extraArgs,
  ];
  const env = envWith({ ...auth, ...(thinking ? { MAX_THINKING_TOKENS: "2048" } : {}) });
  const result = await run(client.bin, argv, { env, cwd: work, timeout: 180000 });
  const events = jsonLines(result.stdout);
  const final = events.findLast((event) => event.type === "result");
  const init = events.find((event) => event.type === "system" && event.subtype === "init");
  const assistantBlocks = events
    .filter((event) => event.type === "assistant")
    .flatMap((event) => event.message?.content ?? []);
  const thinkingBlocks = assistantBlocks.filter(
    (block) => block.type === "thinking" || block.type === "redacted_thinking",
  );
  const errorText = [
    final?.is_error ? final.result : "",
    ...events.filter((e) => e.type === "assistant" && e.error).map((e) => String(e.error)),
    result.stderr,
  ].join(" ");
  const record = {
    name,
    args: argv.map((arg) => (arg === text ? "<prompt>" : arg)),
    exitCode: result.code,
    timedOut: result.timedOut,
    ms: result.ms,
    sessionId: final?.session_id ?? init?.session_id ?? null,
    apiKeySource: init?.apiKeySource ?? null,
    ok: result.code === 0 && final?.is_error === false,
    subtype: final?.subtype ?? null,
    errorClass: result.code === 0 && final?.is_error === false ? "none" : classifyError(errorText),
    thinkingBlocks: thinkingBlocks.length,
    signedThinkingBlocks: thinkingBlocks.filter(
      (b) => typeof b.signature === "string" && b.signature,
    ).length,
    answer: typeof final?.result === "string" ? final.result.slice(0, 200) : null,
  };
  evidence.turns.push(record);
  return record;
}

// --- (a) cross-account resume. ---
async function resumeAcross(from, to, sessionId, word) {
  const question = "What was the word I asked you to remember? Reply with the word only.";
  const plain = await turn(`resume on ${to} (plain)`, subscription(to), question, {
    resume: sessionId,
  });
  if (plain.ok && plain.answer?.includes(word)) return { ok: true, needsFlag: false, plain };
  const flagged = await turn(
    `resume on ${to} (--allow-account-switch)`,
    subscription(to),
    question,
    { resume: sessionId, extraArgs: ["--allow-account-switch"] },
  );
  return {
    ok: flagged.ok && !!flagged.answer?.includes(word),
    needsFlag: flagged.ok,
    plain,
    flagged,
  };
}

if (fresh.a && fresh.b) {
  const word = nonce();
  const start = await turn(
    "start on A",
    subscription("a"),
    `Remember the word ${word}. Reply with OK only.`,
  );
  if (start.ok && start.sessionId) {
    const toB = await resumeAcross("a", "b", start.sessionId, word);
    const backToA = toB.ok ? await resumeAcross("b", "a", start.sessionId, word) : null;
    criteria.push(
      criterion("(a) a session started on A resumes on B, and back on A", toB.ok && !!backToA?.ok, {
        needsAllowAccountSwitch: toB.needsFlag || !!backToA?.needsFlag,
        sameSessionId: [toB.plain, toB.flagged, backToA?.plain, backToA?.flagged]
          .filter(Boolean)
          .every((t) => !t.sessionId || t.sessionId === start.sessionId),
        plainErrorClass: toB.plain.errorClass,
        note: toB.ok
          ? toB.needsFlag
            ? "resumes only with --allow-account-switch"
            : "resumes without a flag"
          : `resume on B failed: ${toB.flagged?.errorClass ?? toB.plain.errorClass}`,
      }),
    );
  } else
    criteria.push(
      criterion("(a) a session started on A resumes on B, and back on A", false, {
        note: `start on A failed: ${start.errorClass}`,
      }),
    );
} else
  criteria.push(
    criterion("(a) a session started on A resumes on B, and back on A", null, {
      note: "needs vault accounts claude-a and claude-b",
    }),
  );

// --- (c) expired and garbled tokens. ---
const cleanFailure = (t) =>
  !t.ok &&
  !t.timedOut &&
  t.exitCode !== null &&
  ["auth_invalid", "auth_expired"].includes(t.errorClass);
const anyAccount = fresh.a ?? fresh.b;
if (anyAccount) {
  const garbled = `sk-ant-oat01-${randomBytes(60).toString("base64url")}`;
  const bad = await turn(
    "garbled token",
    { ...subscription(anyAccount.label), CLAUDE_CODE_OAUTH_TOKEN: garbled },
    "Reply with OK only.",
  );
  criteria.push(
    criterion("(c1) a garbled token fails cleanly", cleanFailure(bad), {
      exitCode: bad.exitCode,
      errorClass: bad.errorClass,
      ms: bad.ms,
      timedOut: bad.timedOut,
    }),
  );
  const expired = [...replacedBefore, fresh.a?.previous, fresh.b?.previous].find(
    (previous) => previous?.expiresAt && previous.expiresAt < Date.now(),
  );
  if (expired) {
    const auth = claudeAccessEnv({ data: expired.data });
    const old = await turn("expired token", auth, "Reply with OK only.");
    criteria.push(
      criterion("(c2) an expired token fails cleanly", cleanFailure(old), {
        exitCode: old.exitCode,
        errorClass: old.errorClass,
        ms: old.ms,
        expiredAt: new Date(expired.expiresAt).toISOString(),
      }),
    );
  } else {
    const pending = [fresh.a, fresh.b]
      .map((record) => record?.previous?.expiresAt)
      .filter(Boolean)
      .sort()[0];
    criteria.push(
      criterion("(c2) an expired token fails cleanly", null, {
        note: pending
          ? `the replaced token expires at ${new Date(pending).toISOString()}; rerun after that`
          : "no replaced token in the vault yet: run once with --force-refresh, then again after the old token expires (about 8 h)",
      }),
    );
  }
} else
  criteria.push(
    criterion("(c) expired or garbled token fails cleanly", null, {
      note: "needs a Claude vault account",
    }),
  );

// --- (d) subscription and API key on one session, thinking on. ---
if (apiKey && anyAccount) {
  const key = { ANTHROPIC_API_KEY: apiKey };
  const sub = subscription(anyAccount.label);
  const results = {};
  for (const [name, first, second] of [
    ["subscription then key", sub, key],
    ["key then subscription", key, sub],
  ]) {
    const word = nonce();
    const start = await turn(
      `${name}: start`,
      first,
      `Think briefly about why 17 x 23 = 391, then remember the word ${word}. Reply with OK only.`,
      { thinking: true },
    );
    if (!start.ok) {
      results[name] = { start: start.errorClass };
      continue;
    }
    let resumed = await turn(
      `${name}: resume`,
      second,
      "What was the word? Reply with the word only.",
      { resume: start.sessionId, thinking: true },
    );
    let flagged = false;
    if (!resumed.ok && resumed.errorClass !== "thinking_signature") {
      resumed = await turn(
        `${name}: resume (--allow-account-switch)`,
        second,
        "What was the word? Reply with the word only.",
        { resume: start.sessionId, thinking: true, extraArgs: ["--allow-account-switch"] },
      );
      flagged = true;
    }
    results[name] = {
      signedThinkingInFirstTurn: start.signedThinkingBlocks,
      resumed: resumed.ok && !!resumed.answer?.includes(word),
      errorClass: resumed.errorClass,
      neededFlag: flagged,
    };
  }
  const rejected = Object.values(results).some((r) => r.errorClass === "thinking_signature");
  criteria.push(
    criterion(
      "(d) subscription and API key share a session with thinking on",
      Object.values(results).every((r) => r.resumed),
      {
        signedThinkingRejected: rejected,
        results,
        note: rejected
          ? "signed thinking blocks are rejected across the line: the fork must drop them as Noli does"
          : undefined,
      },
    ),
  );
} else
  criteria.push(
    criterion("(d) subscription and API key share a session with thinking on", null, {
      note: "needs an anthropic-api key and a Claude account in the vault",
    }),
  );

// --- (b) no credential store written. ---
async function names(dir) {
  try {
    return (await readdir(dir, { recursive: true })).map(String);
  } catch {
    return [];
  }
}
const configFiles = await names(configDir);
const storageFiles = await names(storage);
const credentialFiles = [...configFiles, ...storageFiles].filter((name) =>
  /credentials|oauth|token/i.test(name),
);
evidence.configDirFiles = configFiles.filter((name) => !name.includes("/")).sort();
evidence.environment = envAudit(envWith(anyAccount ? subscription(anyAccount.label) : {}));
let storeClean;
if (process.platform === "darwin") {
  const after = await keychainSnapshot();
  evidence.keychain = { platform: "darwin", before: keychainBefore, after };
  storeClean = Object.keys(after).every((service) => after[service] === keychainBefore[service]);
} else {
  evidence.keychain = await keyringReach(envWith({}));
  storeClean = !evidence.keychain.busReachable;
}
criteria.push(
  criterion(
    "(b) nothing written to the OS credential store",
    evidence.turns.length ? credentialFiles.length === 0 && storeClean : null,
    {
      credentialFiles,
      note:
        process.platform === "darwin"
          ? "macOS keychain: presence of each service name before and after"
          : "Linux: D-Bus address set to a dead socket in a private runtime dir (no bus reachable), no credential file in config or storage",
    },
  ),
);

printCriteria(criteria);
console.log(`evidence: ${await writeEvidence("s1-claude", evidence)}`);
