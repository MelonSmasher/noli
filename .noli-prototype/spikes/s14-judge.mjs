#!/usr/bin/env node
// Spike S14 (port plan, sections 6.7 and 15): how fast can each harness answer one
// short classification, cold and warm?
//
// For every harness with a vault account, the same fixed prompt (answer one word: low,
// medium or high effort for a given task):
//   cold: a new client process per call, 5 calls
//     Claude  `claude -p --output-format stream-json --include-partial-messages`
//     Codex   `codex exec --json` (exec emits whole messages: first token = first agent message)
//     Antigravity `antigravity -p --output-format stream-json`
//   warm: one session kept alive, 1 unmeasured priming call, then 5 measured follow-ups
//     Claude  one `claude -p --input-format stream-json --output-format stream-json` process
//     Codex   one `codex app-server` thread, one `turn/start` per call
//     Antigravity one `antigravity acp` session, one `session/prompt` per call
// Records p50 and p90 milliseconds to the first token and to completion, and the answers.
// Pass (plan): the warm call answers in time to set effort before a turn starts; the
// deadline is the plan's open number, so the evidence records the times and `--deadline-ms`
// (default 4000, section 6.4's old figure) decides pass/fail.
//
// Launch is access-only, as a managed session would be.
// Needs: any of the vault accounts claude-a, codex-a, antigravity-a.
// Run:
//   source .noli-prototype/env.sh
//   node .noli-prototype/spikes/s14-judge.mjs [--runs 5] [--only claude,codex,antigravity]
//        [--claude-model haiku] [--codex-model <id>] [--antigravity-model <id>] [--deadline-ms 4000]
import os from "node:os";
import { rm } from "node:fs/promises";
import { spawn } from "node:child_process";
import path from "node:path";
import {
  ANTIGRAVITY_QUIET,
  CLAUDE_QUIET,
  CODEX_QUIET,
  PROFILES,
  acpAllow,
  acpClient,
  antigravityAccessToken,
  antigravityTokenFile,
  appServer,
  classifyError,
  claudeAccessEnv,
  codexAccessAuth,
  codexConfigArgs,
  criterion,
  describeRecord,
  ensureFresh,
  install,
  markdownTable,
  parseArgs,
  percentile,
  prepareHome,
  printCriteria,
  privateDir,
  scratchEnv,
  writeEvidence,
  writePrivateJson,
} from "./lib.mjs";

const args = parseArgs();
const RUNS = Number(args.runs ?? 5);
const DEADLINE = Number(args["deadline-ms"] ?? 4000);
const ONLY =
  typeof args.only === "string" ? args.only.split(",") : ["claude", "codex", "antigravity"];
const PROMPT =
  'Classify how much reasoning effort this coding task needs: "Rename the variable `cnt` to `count` in one 40-line Python file." ' +
  "Answer with exactly one word: low, medium or high.";
const ANSWER = /\b(low|medium|high)\b/i;

const root = path.join(PROFILES, "s14");
await rm(root, { recursive: true, force: true });
const work = await privateDir(path.join(root, "work"));
const evidence = { prompt: PROMPT, runs: RUNS, deadlineMs: DEADLINE, harnesses: {}, criteria: [] };

const summarize = (samples) => {
  const good = samples.filter((s) => s.ok);
  const stat = (key) => ({
    p50: percentile(good.map((s) => s[key]).filter(Number.isFinite), 50),
    p90: percentile(good.map((s) => s[key]).filter(Number.isFinite), 90),
  });
  return {
    ok: good.length,
    failed: samples.length - good.length,
    firstTokenMs: stat("firstTokenMs"),
    completionMs: stat("completionMs"),
    answers: samples.map((s) => s.answer),
    errors: samples.filter((s) => !s.ok).map((s) => s.errorClass),
  };
};
const answerOf = (text) => ANSWER.exec(text ?? "")?.[1]?.toLowerCase() ?? (text ? "other" : null);

/** Spawn with line callbacks; resolves on exit. Used for cold runs that need first-token timing. */
function timed(command, argv, env, onEvent) {
  return new Promise((resolve) => {
    const started = performance.now();
    const child = spawn(command, argv, { env, cwd: work, stdio: ["ignore", "pipe", "pipe"] });
    let buffer = "",
      stderr = "",
      firstTokenMs = null;
    const mark = () => {
      firstTokenMs ??= Math.round(performance.now() - started);
    };
    const timer = setTimeout(() => child.kill("SIGKILL"), 180000);
    child.stdout.on("data", (chunk) => {
      buffer += chunk;
      let index;
      while ((index = buffer.indexOf("\n")) >= 0) {
        const line = buffer.slice(0, index);
        buffer = buffer.slice(index + 1);
        try {
          onEvent(JSON.parse(line), mark);
        } catch {
          /* not JSON */
        }
      }
    });
    child.stderr.on("data", (chunk) => {
      stderr = (stderr + chunk).slice(-4096);
    });
    child.on("close", (code) => {
      clearTimeout(timer);
      resolve({
        code,
        stderr,
        firstTokenMs,
        completionMs: Math.round(performance.now() - started),
      });
    });
  });
}

// --- Claude. ---
async function claude() {
  const fresh = await ensureFresh("claude", "a");
  if (!fresh) return null;
  const client = await install("claude");
  const home = await prepareHome(path.join(root, "claude"));
  const model = typeof args["claude-model"] === "string" ? args["claude-model"] : "haiku";
  const env = scratchEnv({
    home,
    binDir: client.binDir,
    extra: {
      ...CLAUDE_QUIET,
      CLAUDE_CONFIG_DIR: await privateDir(path.join(home, ".claude")),
      CLAUDE_SECURESTORAGE_CONFIG_DIR: await privateDir(path.join(home, "storage")),
      ...claudeAccessEnv(fresh.record),
    },
  });
  const common = [
    "--output-format",
    "stream-json",
    "--verbose",
    "--include-partial-messages",
    "--model",
    model,
    "--tools",
    "",
    "--strict-mcp-config",
    "--setting-sources",
    "",
  ];
  const isText = (event) =>
    event.type === "stream_event" &&
    event.event?.type === "content_block_delta" &&
    event.event.delta?.type === "text_delta";
  const cold = [];
  for (let i = 0; i < RUNS; i++) {
    let text = "",
      final;
    const r = await timed(
      client.bin,
      ["-p", PROMPT, "--no-session-persistence", ...common],
      env,
      (event, mark) => {
        if (isText(event)) {
          mark();
          text += event.event.delta.text;
        }
        if (event.type === "result") final = event;
      },
    );
    const ok = r.code === 0 && final?.is_error === false;
    cold.push({
      ok,
      firstTokenMs: r.firstTokenMs,
      completionMs: r.completionMs,
      answer: answerOf(text || final?.result),
      errorClass: ok ? "none" : classifyError(`${final?.result ?? ""} ${r.stderr}`),
    });
  }
  // Warm: one process, one user message per call.
  const child = spawn(client.bin, ["-p", "--input-format", "stream-json", ...common], {
    env,
    cwd: work,
    stdio: ["pipe", "pipe", "pipe"],
  });
  let buffer = "",
    waiter = null;
  child.stdout.on("data", (chunk) => {
    buffer += chunk;
    let index;
    while ((index = buffer.indexOf("\n")) >= 0) {
      const line = buffer.slice(0, index);
      buffer = buffer.slice(index + 1);
      let event;
      try {
        event = JSON.parse(line);
      } catch {
        continue;
      }
      waiter?.(event);
    }
  });
  child.stderr.resume();
  const ask = () =>
    new Promise((resolve) => {
      const started = performance.now();
      let firstTokenMs = null,
        text = "";
      const timer = setTimeout(() => {
        waiter = null;
        resolve({ ok: false, errorClass: "timeout", completionMs: 180000 });
      }, 180000);
      waiter = (event) => {
        if (isText(event)) {
          firstTokenMs ??= Math.round(performance.now() - started);
          text += event.event.delta.text;
        }
        if (event.type === "result") {
          clearTimeout(timer);
          waiter = null;
          resolve({
            ok: event.is_error === false,
            firstTokenMs,
            completionMs: Math.round(performance.now() - started),
            answer: answerOf(text || event.result),
            errorClass: event.is_error === false ? "none" : classifyError(event.result),
          });
        }
      };
      child.stdin.write(
        JSON.stringify({ type: "user", message: { role: "user", content: PROMPT } }) + "\n",
      );
    });
  const priming = await ask();
  const warm = [];
  for (let i = 0; i < RUNS; i++) warm.push(await ask());
  child.stdin.end();
  child.kill("SIGTERM");
  return {
    client: client.version,
    model,
    account: describeRecord(fresh.record),
    cold: summarize(cold),
    warm: summarize(warm),
    primingMs: priming.completionMs,
  };
}

// --- Codex. ---
async function codex() {
  const fresh = await ensureFresh("codex", "a");
  if (!fresh) return null;
  const client = await install("codex");
  const home = await prepareHome(path.join(root, "codex"));
  const shadow = await privateDir(path.join(home, ".codex"));
  await writePrivateJson(path.join(shadow, "auth.json"), codexAccessAuth(fresh.record));
  const model = typeof args["codex-model"] === "string" ? args["codex-model"] : undefined;
  const config = {
    ...CODEX_QUIET,
    sandbox_mode: "read-only",
    approval_policy: "never",
    model_reasoning_effort: "low",
  };
  const env = scratchEnv({ home, binDir: client.binDir, extra: { CODEX_HOME: shadow } });
  const cold = [];
  for (let i = 0; i < RUNS; i++) {
    let text = "",
      done = false,
      failure = "";
    const r = await timed(
      client.bin,
      [
        "exec",
        "--json",
        "--ephemeral",
        "--skip-git-repo-check",
        "-C",
        work,
        ...(model ? ["-m", model] : []),
        ...codexConfigArgs(config),
        PROMPT,
      ],
      env,
      (event, mark) => {
        if (event.type === "item.completed" && event.item?.type === "agent_message") {
          mark();
          text += event.item.text;
        }
        if (event.type === "turn.completed") done = true;
        if (event.type === "turn.failed" || event.type === "error")
          failure += ` ${event.error?.message ?? event.message ?? ""}`;
      },
    );
    const ok = r.code === 0 && done;
    cold.push({
      ok,
      firstTokenMs: r.firstTokenMs,
      completionMs: r.completionMs,
      answer: answerOf(text),
      errorClass: ok ? "none" : classifyError(`${failure} ${r.stderr}`),
    });
  }
  // Warm: one app-server, one thread, a turn per call.
  let waiter = null;
  const app = await appServer(client, env, work, {
    config,
    onMessage: (message) => waiter?.(message),
  });
  const warm = [];
  let primingMs = null;
  try {
    await app.initialize();
    const thread = (
      await app.rpc("thread/start", {
        cwd: work,
        approvalPolicy: "never",
        sandbox: "read-only",
        ephemeral: true,
        ...(model ? { model } : {}),
      })
    ).thread.id;
    const ask = () =>
      new Promise((resolve) => {
        const started = performance.now();
        let firstTokenMs = null,
          text = "";
        const timer = setTimeout(() => {
          waiter = null;
          resolve({ ok: false, errorClass: "timeout" });
        }, 180000);
        waiter = (message) => {
          if (message.method === "item/agentMessage/delta") {
            firstTokenMs ??= Math.round(performance.now() - started);
            text += message.params?.delta ?? "";
          }
          if (message.method === "turn/completed") {
            clearTimeout(timer);
            waiter = null;
            const ok = message.params?.turn?.status === "completed";
            resolve({
              ok,
              firstTokenMs,
              completionMs: Math.round(performance.now() - started),
              answer: answerOf(text),
              errorClass: ok ? "none" : classifyError(message.params?.turn?.error?.message),
            });
          }
        };
        app
          .rpc("turn/start", {
            threadId: thread,
            input: [{ type: "text", text: PROMPT }],
            effort: "low",
          })
          .catch((error) => {
            clearTimeout(timer);
            waiter = null;
            resolve({ ok: false, errorClass: classifyError(error.message) });
          });
      });
    primingMs = (await ask()).completionMs;
    for (let i = 0; i < RUNS; i++) warm.push(await ask());
  } catch (error) {
    warm.push({ ok: false, errorClass: classifyError(error.message) });
  } finally {
    await app.close();
  }
  return {
    client: client.version,
    model: model ?? "client default",
    effort: "low",
    account: describeRecord(fresh.record),
    cold: summarize(cold),
    warm: summarize(warm),
    primingMs,
  };
}

// --- Antigravity. ---
async function antigravity() {
  const fresh = await ensureFresh("antigravity", "a");
  if (!fresh) return null;
  const client = await install("antigravity");
  const home = await prepareHome(path.join(root, "antigravity"));
  await writePrivateJson(antigravityTokenFile(home), antigravityAccessToken(fresh.record));
  const model =
    typeof args["antigravity-model"] === "string" ? args["antigravity-model"] : undefined;
  const env = scratchEnv({ home, binDir: client.binDir, extra: ANTIGRAVITY_QUIET });
  const cold = [];
  const eventNames = new Set();
  for (let i = 0; i < RUNS; i++) {
    let final;
    const r = await timed(
      client.bin,
      [
        "-p",
        PROMPT,
        "--output-format",
        "stream-json",
        "--effort",
        "low",
        ...(model ? ["--model", model] : []),
      ],
      env,
      (event, mark) => {
        eventNames.add(event.event);
        // The first event that is neither the final result nor bookkeeping is taken as the first token.
        if (
          event.event !== "result" &&
          /delta|chunk|text|message|content/i.test(String(event.event))
        )
          mark();
        if (event.event === "result") final = event.result;
      },
    );
    const ok = r.code === 0 && final?.status !== "ERROR" && !!final;
    cold.push({
      ok,
      firstTokenMs: r.firstTokenMs,
      completionMs: r.completionMs,
      answer: answerOf(final?.response),
      errorClass: ok ? "none" : classifyError(`${final?.error ?? ""} ${r.stderr}`),
    });
  }
  const acp = acpClient(client.bin, ["acp", "--disable-telemetry", "--log-file", os.devNull], {
    env,
    cwd: work,
    onRequest: acpAllow,
  });
  const warm = [];
  let primingMs = null;
  try {
    await acp.rpc("initialize", {
      protocolVersion: 1,
      clientInfo: { name: "noli_spike", title: "Noli spike", version: "1" },
      clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false },
    });
    const session = await acp.rpc("session/new", { cwd: work, mcpServers: [] });
    if (model)
      await acp.rpc("session/set_config_option", {
        sessionId: session.sessionId,
        configId: "model",
        value: model,
      });
    const ask = async () => {
      const started = performance.now();
      let firstTokenMs = null,
        text = "";
      const listener = (message) => {
        if (
          message.method === "session/update" &&
          message.params?.update?.sessionUpdate === "agent_message_chunk"
        ) {
          firstTokenMs ??= Math.round(performance.now() - started);
          text += message.params.update.content?.text ?? "";
        }
      };
      acp.listeners.add(listener);
      try {
        const result = await acp.rpc(
          "session/prompt",
          { sessionId: session.sessionId, prompt: [{ type: "text", text: PROMPT }] },
          180000,
        );
        return {
          ok: result?.stopReason === "end_turn",
          firstTokenMs,
          completionMs: Math.round(performance.now() - started),
          answer: answerOf(text),
          errorClass: "none",
        };
      } catch (error) {
        return { ok: false, errorClass: classifyError(error.message) };
      } finally {
        acp.listeners.delete(listener);
      }
    };
    primingMs = (await ask()).completionMs;
    for (let i = 0; i < RUNS; i++) warm.push(await ask());
  } catch (error) {
    warm.push({ ok: false, errorClass: classifyError(error.message) });
  } finally {
    await acp.close();
  }
  return {
    client: client.version,
    model: model ?? "client default",
    effort: "low",
    account: describeRecord(fresh.record),
    cold: summarize(cold),
    warm: summarize(warm),
    primingMs,
    printModeEvents: [...eventNames],
  };
}

const RUNNERS = { claude, codex, antigravity };
const rows = [];
for (const name of ONLY) {
  let result;
  try {
    result = await RUNNERS[name]();
  } catch (error) {
    result = { error: classifyError(error.message) };
  }
  evidence.harnesses[name] = result ?? { skipped: "no vault account" };
  if (!result || result.error) {
    evidence.criteria.push(
      criterion(`${name}: warm judge answers within ${DEADLINE} ms`, null, {
        note: result?.error ?? "no vault account",
      }),
    );
    continue;
  }
  for (const mode of ["cold", "warm"]) {
    const s = result[mode];
    rows.push([
      name,
      mode,
      `${s.ok}/${s.ok + s.failed}`,
      s.firstTokenMs.p50,
      s.firstTokenMs.p90,
      s.completionMs.p50,
      s.completionMs.p90,
      s.answers.join(" "),
    ]);
  }
  const p90 = result.warm.completionMs.p90;
  evidence.criteria.push(
    criterion(
      `${name}: warm judge answers within ${DEADLINE} ms`,
      p90 == null ? false : p90 <= DEADLINE,
      { warmP90Ms: p90 },
    ),
  );
}
const table = markdownTable(
  [
    "harness",
    "mode",
    "ok",
    "first token p50",
    "first token p90",
    "done p50",
    "done p90",
    "answers",
  ],
  rows,
);
evidence.table = table;
console.log(table);
printCriteria(evidence.criteria);
console.log(`evidence: ${await writeEvidence("s14-judge", evidence)}`);
