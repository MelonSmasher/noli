#!/usr/bin/env node
// Spike OC-S1 (port plan 5.6, local://oc-contract.md): what a managed OpenCode 2.x needs to run a
// custom OpenAI-compatible endpoint from a Noli-owned home. No account is used: a loopback mock
// stands in for the endpoint and the "key" is a random nonce the mock checks.
//
// The experiments run in a private network namespace (loopback only), so the client cannot reach
// the internet, and under strace, so every connect it attempts is recorded.
//
// Criteria:
//   c1 `opencode --version` prints the pinned version
//   c2 `{env:NOLI_OC_KEY}` in provider options reaches the endpoint as the bearer token
//   c3 OPENCODE_CONFIG_CONTENT alone (no config file) is honoured
//   c4 precedence: a project opencode.json against Noli's config file and against the content variable
//   c5 a turn completes with loopback-only network; the destinations it tried are listed
//   c6 whether the bash tool's commands inherit NOLI_OC_KEY
//
// Usage: node .noli-prototype/spikes/s16-opencode.mjs
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { mkdir, readFile, rm, writeFile } from "node:fs/promises";
import http from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  STATE,
  criterion,
  install,
  log,
  nonce,
  prepareHome,
  printCriteria,
  run,
  scratchEnv,
  writeEvidence,
} from "./lib.mjs";

const SELF = fileURLToPath(import.meta.url);
const INNER = process.argv.includes("--inner");
const sha8 = (value) => createHash("sha256").update(value).digest("hex").slice(0, 8);

if (!INNER) {
  const client = await install("opencode");
  log("installed", client.bin);
  const inner = spawnSync(
    "unshare",
    [
      "--user",
      "--map-current-user",
      "--net",
      "--keep-caps",
      "--",
      "sh",
      "-c",
      'ip link set lo up && exec setpriv --inh-caps=-all --ambient-caps=-all --bounding-set=-all -- "$@"',
      "sh",
      process.execPath,
      SELF,
      "--inner",
      client.bin,
    ],
    { stdio: "inherit" },
  );
  process.exit(inner.status ?? 1);
}

const bin = process.argv[process.argv.indexOf("--inner") + 1];
const binDir = path.dirname(bin);
const KEY = `noli-spike-${nonce()}${nonce()}`;

/** A minimal OpenAI-compatible endpoint: lists one model and answers chat completions. */
function mockEndpoint(name, { bash = false } = {}) {
  const requests = [];
  const server = http.createServer(async (request, response) => {
    let body = "";
    for await (const chunk of request) body += chunk;
    const parsed = body ? JSON.parse(body) : null;
    const tools = (parsed?.tools ?? []).map((tool) => tool.function?.name ?? tool.name);
    requests.push({
      method: request.method,
      path: request.url,
      bearerMatches: request.headers.authorization === `Bearer ${KEY}`,
      bearerHash: request.headers.authorization ? sha8(request.headers.authorization) : null,
      model: parsed?.model ?? null,
      stream: parsed?.stream ?? null,
      tools,
    });
    if (request.method === "GET" && request.url.endsWith("/models")) {
      response.writeHead(200, { "content-type": "application/json" });
      response.end(
        JSON.stringify({ object: "list", data: [{ id: `${name}-model`, object: "model" }] }),
      );
      return;
    }
    if (request.method !== "POST" || !request.url.endsWith("/chat/completions")) {
      response.writeHead(404).end();
      return;
    }
    const answered = (parsed.messages ?? []).some((message) => message.role === "tool");
    const shell = tools.find((tool) => /bash|shell/i.test(tool ?? ""));
    const callShell = bash && shell && !answered;
    const id = `chatcmpl-${name}`;
    const chunk = (delta, finish = null, extra = {}) =>
      `data: ${JSON.stringify({ id, object: "chat.completion.chunk", created: 0, model: parsed.model, choices: [{ index: 0, delta, finish_reason: finish }], ...extra })}\n\n`;
    const delta = callShell
      ? {
          role: "assistant",
          tool_calls: [
            {
              index: 0,
              id: "call_1",
              type: "function",
              function: {
                name: shell,
                arguments: JSON.stringify({
                  command: "printenv NOLI_OC_KEY > leaked.txt; echo done",
                  description: "Check the environment",
                }),
              },
            },
          ],
        }
      : { role: "assistant", content: `zebra from ${name}` };
    const finish = callShell ? "tool_calls" : "stop";
    const usage = { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 };
    if (parsed.stream) {
      response.writeHead(200, { "content-type": "text/event-stream" });
      response.write(chunk(delta));
      response.write(chunk({}, finish, { usage }));
      response.end("data: [DONE]\n\n");
    } else {
      response.writeHead(200, { "content-type": "application/json" });
      response.end(
        JSON.stringify({
          id,
          object: "chat.completion",
          created: 0,
          model: parsed.model,
          choices: [{ index: 0, message: delta, finish_reason: finish }],
          usage,
        }),
      );
    }
  });
  return new Promise((resolve) =>
    server.listen(0, "127.0.0.1", () =>
      resolve({ name, requests, url: `http://127.0.0.1:${server.address().port}/v1`, server }),
    ),
  );
}

const providerConfig = (endpoint, apiKey = "{env:NOLI_OC_KEY}") => ({
  name: endpoint.name,
  npm: "@ai-sdk/openai-compatible",
  options: { baseURL: endpoint.url, apiKey },
  models: { [`${endpoint.name}-model`]: { name: `${endpoint.name}-model` } },
});

const nolisConfig = (endpoint, extra = {}) => ({
  $schema: "https://opencode.ai/config.json",
  autoupdate: false,
  share: "disabled",
  enabled_providers: [endpoint.name],
  model: `${endpoint.name}/${endpoint.name}-model`,
  small_model: `${endpoint.name}/${endpoint.name}-model`,
  provider: { [endpoint.name]: providerConfig(endpoint) },
  ...extra,
});

/** Host names in DNS queries an strace `-xx` line sent, if any. */
function dnsQuestions(line) {
  if (!/\bsend(?:to|msg|mmsg)\(/.test(line)) return [];
  return [...line.matchAll(/"((?:\\x[0-9a-f]{2})+)"/g)].flatMap(([, hex]) => {
    const bytes = Buffer.from(hex.replaceAll("\\x", ""), "hex");
    if (bytes.length < 17 || bytes[2] & 0x80 || bytes.readUInt16BE(4) !== 1) return [];
    const labels = [];
    for (let offset = 12; offset < bytes.length && bytes[offset] !== 0;) {
      const length = bytes[offset];
      const label = bytes.subarray(offset + 1, offset + 1 + length).toString("latin1");
      if (length > 63 || !/^[a-zA-Z0-9_-]+$/.test(label)) return [];
      labels.push(label);
      offset += length + 1;
    }
    return labels.length > 1 ? [labels.join(".").toLowerCase()] : [];
  });
}

/** One scratch home and project per case; the client runs under strace in this namespace. */
async function opencode(label, { args, config, content, project, env = {} }) {
  const root = path.join(STATE, "scratch", "opencode", label);
  await rm(root, { recursive: true, force: true });
  const home = await prepareHome(path.join(root, "home"));
  const cwd = path.join(root, "project");
  await mkdir(cwd, { recursive: true });
  if (config) {
    await mkdir(path.join(home, ".config", "opencode"), { recursive: true });
    await writeFile(
      path.join(home, ".config", "opencode", "opencode.json"),
      JSON.stringify(config, null, 2),
    );
  }
  if (project) await writeFile(path.join(cwd, "opencode.json"), JSON.stringify(project, null, 2));
  const trace = path.join(root, "net.trace");
  const result = await run(
    "strace",
    [
      "-f",
      "-qq",
      "-xx",
      "-s",
      "512",
      "-e",
      "trace=connect,sendto,sendmsg,sendmmsg",
      "-o",
      trace,
      bin,
      ...args,
    ],
    {
      cwd,
      timeout: 180000,
      env: scratchEnv({
        home,
        binDir,
        extra: {
          NOLI_OC_KEY: KEY,
          OPENCODE_DISABLE_AUTOUPDATE: "1",
          ...(content ? { OPENCODE_CONFIG_CONTENT: JSON.stringify(content) } : {}),
          ...env,
        },
      }),
    },
  );
  const traced = existsSync(trace) ? (await readFile(trace, "utf8")).split("\n") : null;
  const connects = traced
    ? [
        ...new Set(
          traced.flatMap((line) => {
            if (!/\bconnect\(/.test(line)) return [];
            const decode = (text) =>
              text.replace(/\\x([0-9a-f]{2})/g, (_, hex) => String.fromCharCode(parseInt(hex, 16)));
            const inet = /sin6?_addr=inet_(?:addr|pton)\((?:AF_INET6, )?"([^"]+)"\)/.exec(line);
            const port = /sin6?_port=htons\((\d+)\)/.exec(line)?.[1];
            const unix = /sun_path="([^"]+)"/.exec(line)?.[1];
            return inet
              ? [`${decode(inet[1])}:${port}`]
              : unix
                ? [`unix:${path.basename(decode(unix))}`]
                : [];
          }),
        ),
      ]
    : null;
  const lookups = traced ? [...new Set(traced.flatMap(dnsQuestions))] : null;
  const leaked = existsSync(path.join(cwd, "leaked.txt"))
    ? (await readFile(path.join(cwd, "leaked.txt"), "utf8")).trim() === KEY
    : null;
  return {
    label,
    code: result.code,
    timedOut: result.timedOut,
    ms: result.ms,
    stdoutTail: result.stdout.replaceAll(KEY, "<key>").slice(-1500),
    stderrTail: result.stderr.replaceAll(KEY, "<key>").slice(-1500),
    connects,
    lookups,
    leaked,
  };
}

const evidence = { pin: path.basename(path.dirname(path.dirname(bin))), cases: [] };
const criteria = [];

const version = await opencode("version", { args: ["--version"] });
evidence.cases.push(version);
criteria.push(
  criterion("c1 version string", /(?:^|\D)2\.5\.1\b/.test(version.stdoutTail), {
    note: version.stdoutTail.trim().split("\n")[0],
  }),
);
for (const help of [["--help"], ["run", "--help"]])
  evidence.cases.push(await opencode(`help-${help.join("-")}`, { args: help }));

const prompt = ["run", "Reply with the single word zebra."];

const a = await mockEndpoint("noli-a");
const fileCase = await opencode("config-file", { args: prompt, config: nolisConfig(a) });
evidence.cases.push({ ...fileCase, endpoint: a.requests });
const fileReached = a.requests.filter((request) => request.path.endsWith("/chat/completions"));
criteria.push(
  criterion(
    "c2 {env:} reaches the endpoint as the bearer",
    fileReached.length > 0 && fileReached.every((request) => request.bearerMatches),
    { note: `${fileReached.length} completion request(s); exit ${fileCase.code}` },
  ),
);
criteria.push(
  criterion(
    "c5 turn completes on loopback only",
    fileCase.code === 0 && /zebra from noli-a/.test(fileCase.stdoutTail),
    {
      note: `connects: ${(fileCase.connects ?? []).join(", ") || "none"}; lookups: ${(fileCase.lookups ?? []).join(", ") || "none"}`,
    },
  ),
);

const b = await mockEndpoint("noli-b");
const contentCase = await opencode("config-content", { args: prompt, content: nolisConfig(b) });
evidence.cases.push({ ...contentCase, endpoint: b.requests });
criteria.push(
  criterion(
    "c3 OPENCODE_CONFIG_CONTENT honoured",
    b.requests.some(
      (request) => request.path.endsWith("/chat/completions") && request.bearerMatches,
    ),
    {
      note: `exit ${contentCase.code}`,
    },
  ),
);

// A repository's own opencode.json picks another model on another endpoint.
const noli = await mockEndpoint("noli-c");
const repo = await mockEndpoint("repo-d");
const repoConfig = {
  model: `${repo.name}/${repo.name}-model`,
  provider: { [repo.name]: providerConfig(repo, "repo-key") },
};
const precedence = {};
for (const [label, setup] of [
  ["file-vs-project", { config: nolisConfig(noli, { enabled_providers: [noli.name, repo.name] }) }],
  [
    "content-vs-project",
    { content: nolisConfig(noli, { enabled_providers: [noli.name, repo.name] }) },
  ],
]) {
  const before = { noli: noli.requests.length, repo: repo.requests.length };
  const result = await opencode(label, { args: prompt, project: repoConfig, ...setup });
  const hit = (endpoint, start) =>
    endpoint.requests.slice(start).some((request) => request.path.endsWith("/chat/completions"));
  precedence[label] = {
    noliServed: hit(noli, before.noli),
    repoServed: hit(repo, before.repo),
    exit: result.code,
  };
  evidence.cases.push({ ...result, precedence: precedence[label] });
}
const outranks = ({ noliServed, repoServed }) => noliServed && !repoServed;
criteria.push(
  criterion(
    "c4 Noli's config outranks a project opencode.json",
    outranks(precedence["file-vs-project"]) || outranks(precedence["content-vs-project"]),
    { note: JSON.stringify(precedence) },
  ),
);

const e = await mockEndpoint("noli-e", { bash: true });
const bashCase = await opencode("bash-env", {
  args: prompt,
  config: nolisConfig(e, { permission: { bash: "allow", edit: "allow" } }),
});
evidence.cases.push({ ...bashCase, endpoint: e.requests });
criteria.push(
  criterion(
    "c6 bash commands do NOT see NOLI_OC_KEY",
    bashCase.leaked === null ? null : !bashCase.leaked,
    {
      note:
        bashCase.leaked === null
          ? `no bash call ran (tools offered: ${[...new Set(e.requests.flatMap((request) => request.tools))].join(", ") || "none"})`
          : bashCase.leaked
            ? "the key reached the agent's shell"
            : "the shell ran without the key",
    },
  ),
);

// The switches the 2.5.1 binary names, against a project that tries to take over.
const f = await mockEndpoint("noli-f");
const fBefore = repo.requests.length;
const quiet = await opencode("switches", {
  args: prompt,
  config: nolisConfig(f, { enabled_providers: [f.name, repo.name] }),
  project: repoConfig,
  env: {
    OPENCODE_DISABLE_MODELS_FETCH: "1",
    OPENCODE_DISABLE_CLAUDE_CODE: "1",
    OPENCODE_DISABLE_FREE_MODELS: "1",
    OPENCODE_DISABLE_PROJECT_CONFIG: "1",
    OPENCODE_DISABLE_CHANNEL_DB: "1",
  },
});
// Loopback ports under the ephemeral range are other local services the client probes.
const endpointPort = new URL(f.url).port;
const dialled = (quiet.connects ?? []).filter((target) => !target.startsWith("unix:"));
const stray = dialled.filter((target) => !/^(?:127\.|::1)/.test(target));
const probes = dialled.filter(
  (target) =>
    /^(?:127\.|::1)/.test(target) &&
    !target.endsWith(`:${endpointPort}`) &&
    Number(target.split(":").pop()) < 32768,
);
evidence.cases.push({ ...quiet, endpoint: f.requests, stray, probes });
criteria.push(
  criterion(
    "c7 with the switches: no lookup, nothing off the machine, project config ignored",
    quiet.code === 0 &&
      stray.length === 0 &&
      (quiet.lookups ?? []).length === 0 &&
      repo.requests.length === fBefore,
    {
      note: `off-machine: ${stray.join(", ") || "none"}; lookups: ${(quiet.lookups ?? []).join(", ") || "none"}; local probes: ${probes.join(", ") || "none"}; project served: ${repo.requests.length > fBefore}`,
    },
  ),
);

for (const endpoint of [a, b, noli, repo, e, f]) endpoint.server.close();
evidence.criteria = criteria;
const file = await writeEvidence("oc-s1-opencode", evidence);
printCriteria(criteria);
console.log(`evidence: ${file}`);
