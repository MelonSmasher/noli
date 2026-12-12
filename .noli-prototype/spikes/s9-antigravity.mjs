#!/usr/bin/env node
// Spike S9, first half (port plan, sections 5.6 and 15): Antigravity credentials
// handed to a profile the client never signed in from.
//
// Criteria:
//   (a) the exported token file, without its refresh token, written into a fresh profile:
//       `usage --json` and one print-mode turn succeed, the token file is not rewritten,
//       and no keyring is reachable (Linux: no D-Bus address or bus in the scratch runtime dir)
//   (b) while a turn runs over ACP (a shell tool call that sleeps 25 s), the access token in
//       that profile is replaced by a freshly renewed one (renewed as the reference worker's
//       refresh() does, in a separate refresh profile). Then the same is done with a garbled
//       token to learn whether the running client re-reads the file mid-turn, per turn, or
//       only at start. Finally a new ACP process resumes the session with a good token.
//       Pass: the turn survives the swap, or fails in a way a server can resume from.
// Also recorded: whether `antigravity acp` reads the token file from HOME without GEMINI_HOME
// (section 5.6 asks this before dropping GEMINI_HOME from T3's environment).
//
// Second machine: `--export <file>` writes the session token file (no refresh token, 0600)
// for the owner to carry to the Mac and feed to s9-second-machine.mjs.
//
// Needs: vault account antigravity-a (signin.mjs).
// Run:
//   source .noli-prototype/env.sh
//   node .noli-prototype/spikes/s9-antigravity.mjs
//   node .noli-prototype/spikes/s9-antigravity.mjs --export /path/to/antigravity-token.json
import os from "node:os";
import { readdir, rm } from "node:fs/promises";
import path from "node:path";
import {
  ANTIGRAVITY_QUIET,
  PROFILES,
  acpAllow,
  acpClient,
  antigravityAccessToken,
  antigravityTokenFile,
  classifyError,
  criterion,
  describeRecord,
  describeSecret,
  ensureFresh,
  fileHash,
  hash8,
  install,
  jsonLines,
  keyringReach,
  nonce,
  parseArgs,
  prepareHome,
  printCriteria,
  privateDir,
  readJsonFile,
  run,
  scratchEnv,
  sleep,
  writeEvidence,
  writePrivateJson,
} from "./lib.mjs";

const args = parseArgs();
const client = await install("antigravity");
const initial = await ensureFresh("antigravity", "a", { minMs: 40 * 60000 });
if (!initial) {
  console.error("No vault account antigravity-a: run signin.mjs --only antigravity first.");
  process.exit(2);
}

if (typeof args.export === "string") {
  const file = path.resolve(args.export);
  await writePrivateJson(file, antigravityAccessToken(initial.record));
  const shape = describeRecord(initial.record);
  console.log(
    `Wrote ${file} (0600, no refresh token). Access token valid until ${shape.accessExpiresAt} (${shape.accessRemainingMin} min).`,
  );
  console.log(
    "Copy it to the Mac and run s9-second-machine.mjs on it before then; delete both copies afterwards.",
  );
  process.exit(0);
}

const root = path.join(PROFILES, "s9");
await rm(root, { recursive: true, force: true });
const work = await privateDir(path.join(root, "work"));
const evidence = {
  client: { tool: "antigravity", version: client.version },
  account: describeRecord(initial.record),
  criteria: [],
  phases: {},
};
const criteria = evidence.criteria;

async function sessionProfile(name, token) {
  const home = await prepareHome(path.join(root, name));
  await writePrivateJson(antigravityTokenFile(home), token);
  return {
    home,
    env: scratchEnv({ home, binDir: client.binDir, extra: ANTIGRAVITY_QUIET }),
    tokenFile: antigravityTokenFile(home),
  };
}
async function names(dir) {
  try {
    return (await readdir(dir, { recursive: true })).map(String).sort();
  } catch {
    return [];
  }
}

// --- (a) fresh profile, access token only. ---
{
  const profile = await sessionProfile("fresh", antigravityAccessToken(initial.record));
  const before = await fileHash(profile.tokenFile);
  const usage = await run(client.bin, ["usage", "--json"], {
    env: profile.env,
    cwd: work,
    timeout: 60000,
  });
  let groups = null;
  try {
    const value = JSON.parse(usage.stdout);
    groups =
      value?.status === "SUCCESS" ? (value.command?.data?.groups ?? []).map((g) => g.name) : null;
  } catch {
    /* not JSON */
  }
  const turn = await run(
    client.bin,
    [
      "-p",
      "Reply with the single word OK.",
      "--output-format",
      "stream-json",
      "--dangerously-skip-permissions",
    ],
    { env: profile.env, cwd: work, timeout: 180000 },
  );
  const events = jsonLines(turn.stdout);
  const result = events.findLast((e) => e.event === "result")?.result;
  const after = await fileHash(profile.tokenFile);
  const keyring = await keyringReach(profile.env);
  const turnOk = turn.code === 0 && result?.status !== "ERROR";
  evidence.phases.fresh = {
    usage: {
      exitCode: usage.code,
      ok: !!groups,
      groups,
      errorClass: groups ? "none" : classifyError(usage.stderr),
    },
    turn: {
      exitCode: turn.code,
      ms: turn.ms,
      ok: turnOk,
      status: result?.status ?? null,
      errorClass: turnOk ? "none" : classifyError(`${result?.error ?? ""} ${turn.stderr}`),
      eventNames: [...new Set(events.map((e) => e.event))],
      conversationId: result?.conversation_id ? hash8(result.conversation_id) : null,
    },
    tokenFile: { before, after, rewritten: before !== after },
    profileFiles: (await names(path.join(profile.home, ".gemini"))).filter(
      (n) => !n.includes("conversations/"),
    ),
    keyring,
  };
  criteria.push(
    criterion(
      "(a) a fresh profile with the exported token (no refresh token) runs",
      !!groups && turnOk && before === after && !keyring.busReachable,
      {
        note:
          process.platform === "darwin"
            ? "macOS keychain is checked by s9-second-machine.mjs"
            : undefined,
      },
    ),
  );
}

// --- (b) token rewritten while a turn runs. ---
const SLOW = (word) =>
  `Remember the word ${word}. Then use your shell tool to run exactly \`sleep 25 && echo step-one\`, then run \`echo step-two\`, then reply with DONE only.`;

async function openAcp(profile) {
  const acp = acpClient(
    client.bin,
    ["acp", "--disable-telemetry", "--log-file", os.devNull, "--dangerously-skip-permissions"],
    { env: profile.env, cwd: work, onRequest: acpAllow },
  );
  const hello = await acp.rpc(
    "initialize",
    {
      protocolVersion: 1,
      clientInfo: { name: "noli_spike", title: "Noli spike", version: "1" },
      clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false },
    },
    60000,
  );
  return { acp, hello };
}

/** One ACP prompt; `midTurn` runs at the first tool call or after 8 s, whichever comes first. */
async function promptTurn(acp, sessionId, text, midTurn) {
  const started = performance.now();
  const seen = { chunks: 0, toolCalls: 0, chunksAfterSwap: 0, toolCallsAfterSwap: 0, text: "" };
  let swapAtMs = null,
    swapResult = null,
    fired = false;
  const fire = async () => {
    if (fired || !midTurn) return;
    fired = true;
    swapResult = await midTurn();
    swapAtMs = Math.round(performance.now() - started);
  };
  const listener = (message) => {
    const update = message.params?.update;
    if (message.method !== "session/update" || !update) return;
    if (update.sessionUpdate === "agent_message_chunk") {
      seen.chunks++;
      if (swapAtMs != null) seen.chunksAfterSwap++;
      seen.text += update.content?.text ?? "";
    }
    if (update.sessionUpdate === "tool_call") {
      seen.toolCalls++;
      if (swapAtMs != null) seen.toolCallsAfterSwap++;
      void fire();
    }
  };
  acp.listeners.add(listener);
  const timer = setTimeout(() => void fire(), 8000);
  let stopReason = null,
    failure = null;
  try {
    stopReason =
      (await acp.rpc("session/prompt", { sessionId, prompt: [{ type: "text", text }] }, 300000))
        ?.stopReason ?? null;
  } catch (error) {
    failure = error.message;
  }
  clearTimeout(timer);
  acp.listeners.delete(listener);
  const ok = !failure && stopReason === "end_turn";
  return {
    ok,
    stopReason,
    errorClass: ok ? "none" : classifyError(`${failure ?? ""} ${acp.stderr}`),
    ms: Math.round(performance.now() - started),
    swapAtMs,
    swap: swapResult,
    chunks: seen.chunks,
    toolCalls: seen.toolCalls,
    chunksAfterSwap: seen.chunksAfterSwap,
    toolCallsAfterSwap: seen.toolCallsAfterSwap,
    answer: seen.text.slice(-200),
  };
}

const word = nonce();
const profile = await sessionProfile("running", antigravityAccessToken(initial.record));
const phases = evidence.phases;
let sessionId = null;
{
  const { acp, hello } = await openAcp(profile);
  try {
    phases.acpCapabilities = {
      protocolVersion: hello?.protocolVersion,
      resume: !!hello?.agentCapabilities?.sessionCapabilities?.resume,
      load: !!hello?.agentCapabilities?.loadSession,
    };
    const session = await acp.rpc("session/new", { cwd: work, mcpServers: [] }, 120000);
    sessionId = session?.sessionId ?? null;
    phases.acpReadsHomeTokenWithoutGeminiHome = !!sessionId;
    phases.plan = session?._meta?.antigravity?.tier?.name ?? null;

    // b1: replace the token with a freshly renewed one mid-turn.
    phases.freshSwap = await promptTurn(acp, sessionId, SLOW(word), async () => {
      const renewed = await ensureFresh("antigravity", "a", { force: true });
      if (!renewed.refreshed)
        return { renewed: false, failure: renewed.failure?.errorClass ?? null };
      await writePrivateJson(profile.tokenFile, antigravityAccessToken(renewed.record));
      return {
        renewed: true,
        newToken: describeSecret(renewed.record.data.token.access_token),
        expiry: renewed.record.data.token.expiry,
      };
    });
    phases.afterFreshSwap = await promptTurn(acp, sessionId, "Reply with OK only.");

    // b2: garble the token mid-turn: does the running client read the file again?
    const good = await readJsonFile(profile.tokenFile);
    phases.garbledSwap = await promptTurn(acp, sessionId, SLOW(nonce()), async () => {
      await writePrivateJson(profile.tokenFile, {
        ...good,
        token: { ...good.token, access_token: `ya29.garbled-${nonce()}${nonce()}` },
      });
      return { garbled: true };
    });
    phases.nextTurnWithGarbledFile = await promptTurn(acp, sessionId, "Reply with OK only.");
    await writePrivateJson(profile.tokenFile, good);
    phases.restoredTokenSha8 = await fileHash(profile.tokenFile);
    phases.sameProcessAfterRestore = await promptTurn(acp, sessionId, "Reply with OK only.");
  } catch (error) {
    phases.error = classifyError(error.message);
  } finally {
    await acp.close();
  }
}

// b3: a new process resumes the session with a good token.
if (sessionId) {
  const { acp, hello } = await openAcp(profile);
  try {
    const method = hello?.agentCapabilities?.sessionCapabilities?.resume
      ? "session/resume"
      : "session/load";
    await acp.rpc(method, { sessionId, cwd: work, mcpServers: [] }, 120000);
    const recall = await promptTurn(
      acp,
      sessionId,
      "What was the first word I asked you to remember? Reply with the word only.",
    );
    phases.resumeInNewProcess = {
      method,
      ok: recall.ok,
      recalled: recall.answer.includes(word),
      errorClass: recall.errorClass,
    };
  } catch (error) {
    phases.resumeInNewProcess = { ok: false, errorClass: classifyError(error.message) };
  } finally {
    await acp.close();
  }
}
// Did the client itself write the token file after the last restore (for example, trying to renew)?
phases.tokenFileWrittenByClient = phases.restoredTokenSha8
  ? (await fileHash(profile.tokenFile)) !== phases.restoredTokenSha8
  : null;

const swap = phases.freshSwap;
const pickup =
  phases.garbledSwap?.ok === false
    ? "mid-turn"
    : phases.nextTurnWithGarbledFile?.ok === false
      ? "per turn"
      : phases.garbledSwap
        ? "start only (cached in memory)"
        : "unknown";
evidence.tokenPickup = pickup;
const resumable = !!phases.resumeInNewProcess?.ok && !!phases.resumeInNewProcess?.recalled;
criteria.push(
  criterion(
    "(b) a token rewritten during a turn is picked up, or the failure is resumable",
    swap
      ? (swap.ok &&
          swap.ms > 20000 &&
          swap.swap?.renewed === true &&
          !!phases.afterFreshSwap?.ok) ||
          resumable
      : null,
    {
      turnMs: swap?.ms,
      swapAtMs: swap?.swapAtMs,
      renewed: swap?.swap?.renewed ?? null,
      survivedSwap: swap?.ok ?? null,
      tokenPickup: pickup,
      resumeInNewProcess: phases.resumeInNewProcess ?? null,
      note:
        pickup === "start only (cached in memory)"
          ? "the client keeps the token it started with: renew between turns and relaunch, as the plan assumes"
          : undefined,
    },
  ),
);
criteria.push(
  criterion(
    "ACP reads the token file from HOME without GEMINI_HOME",
    phases.acpReadsHomeTokenWithoutGeminiHome ?? null,
  ),
);

printCriteria(criteria);
console.log(`evidence: ${await writeEvidence("s9-antigravity", evidence)}`);
