// Shared helpers for the M0 account spikes (port plan, section 15).
//
// What it holds: state paths, a from-scratch environment builder, the pinned
// client installer, the private vault (one 0600 JSON file per account), access
// token refresh in a separate refresh profile, the evidence writer and the
// one-line prompt used for the owner's pastes.
//
// Needs: Node 26 built-ins, /usr/bin/tar, network for the first install.
// Run directly to install every pinned client and print versions:
//   node .noli-prototype/spikes/lib.mjs install
//
// Never prints a token, code, cookie or credential file content: only lengths,
// expiry times, field names and the first 8 hex of a SHA-256.
import { spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { constants, existsSync } from "node:fs";
import {
  chmod,
  mkdir,
  open,
  readFile,
  readdir,
  rename,
  rm,
  stat,
  writeFile,
} from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
export const STATE = path.join(os.homedir(), ".cache", "noli-t3-prototype", "spikes");
export const TOOLS = path.join(STATE, "tools");
export const VAULT = path.join(STATE, "vault");
export const PROFILES = path.join(STATE, "profiles");
export const RUNS = path.join(STATE, "runs");
export const EVIDENCE = path.join(REPO, ".noli-prototype", "evidence", "spikes");
export const PLATFORM = `${process.platform}-${process.arch}`;

// --- Pins. Change a version here and every spike uses it. ---
export const PINS = {
  claude: {
    version: "2.1.346",
    npm: {
      "linux-x64": "@anthropic-ai/claude-code-linux-x64",
      "linux-arm64": "@anthropic-ai/claude-code-linux-arm64",
      "darwin-arm64": "@anthropic-ai/claude-code-darwin-arm64",
      "darwin-x64": "@anthropic-ai/claude-code-darwin-x64",
    },
  },
  codex: {
    version: "0.177.3",
    npm: Object.fromEntries(
      ["linux-x64", "linux-arm64", "darwin-arm64", "darwin-x64"].map((platform) => [
        platform,
        `@openai/codex@0.177.3-${platform}`,
      ]),
    ),
  },
  // Google's updater manifest serves only the newest release; these payload
  // URLs are versioned, so the pin keeps working after the manifest moves on.
  antigravity: {
    version: "1.5.29",
    payloads: {
      "linux-x64": {
        url: "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.29-4984632496750592/linux-x64/cli_linux_x64.tar.gz",
        sha512:
          "c1a8daa2fba8a7e03d2281c524bf48ff8f76d83d8f91b8dda24d9638b913eed3c98a83bc7b2d3e46ca285ce908bc363ac0d04332a37b53ffa24bab989f892c26",
      },
      "darwin-arm64": {
        url: "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.29-4984632496750592/darwin-arm/cli_mac_arm64.tar.gz",
        sha512:
          "262f2eaadd97abf27d27a313240c83a05179ea1904c85ab9454d8c0da13ec4ff5dc40d7d1e0ce7ea158805c8c1c5c6ac57b57361199d11f4ece618b23da590b5",
      },
    },
  },
  // The 2.x npm wrapper runs a postinstall script; the platform package is the binary alone.
  opencode: {
    version: "2.5.1",
    npm: {
      "linux-x64": "@opencode/cli-linux-x64",
      "linux-arm64": "@opencode/cli-linux-arm64",
      "darwin-arm64": "@opencode/cli-darwin-arm64",
      "darwin-x64": "@opencode/cli-darwin-x64",
    },
  },
};

// Variables a client must never inherit (port plan 6.8; task rules).
// D-Bus is handled separately: scratchEnv sets a dead private address on purpose.
const PROVIDER_VARIABLES =
  /^(ANTHROPIC_|CLAUDE_|OPENAI_|CODEX_|GEMINI_|GOOGLE_|GCLOUD_|CLOUDSDK_|VERTEX|AGY_|ANTIGRAVITY_|JETSKI_|GH_|GITHUB_|GLAB_|GITLAB_|AWS_)|^OAUTH_TOKEN$/i;
export const isProviderVariable = (name) => PROVIDER_VARIABLES.test(name);

// --- Small utilities. ---
export const hash8 = (value) =>
  createHash("sha256").update(String(value)).digest("hex").slice(0, 8);
export const nonce = () => `n${randomBytes(4).toString("hex")}`;
export const stamp = () =>
  new Date()
    .toISOString()
    .replace(/[-:]/g, "")
    .replace(/\.\d+Z$/, "Z");
export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
export const log = (...parts) => console.error("·", ...parts);

export async function privateDir(dir) {
  await mkdir(dir, { recursive: true, mode: 0o700 });
  await chmod(dir, 0o700);
  return dir;
}

/** Atomic 0600 JSON write; the temporary file never holds group/other bits. */
export async function writePrivateJson(file, value) {
  await privateDir(path.dirname(file));
  const temporary = `${file}.${randomUUID()}.tmp`;
  const handle = await open(
    temporary,
    constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL,
    0o600,
  );
  try {
    await handle.writeFile(JSON.stringify(value, null, 2));
    await handle.sync();
  } finally {
    await handle.close();
  }
  await rename(temporary, file);
  await chmod(file, 0o600);
}

export async function readJsonFile(file) {
  try {
    return JSON.parse(await readFile(file, "utf8"));
  } catch (error) {
    if (error.code === "ENOENT") return null;
    throw error;
  }
}

export async function fileHash(file) {
  try {
    return hash8(await readFile(file));
  } catch (error) {
    if (error.code === "ENOENT") return null;
    throw error;
  }
}

/** Shape of a secret: never its value. */
export const describeSecret = (value) =>
  typeof value === "string" && value ? { length: value.length, sha8: hash8(value) } : null;

/** Payload of a JWT, for its claims only (exp, iat). Never logged whole. */
export function jwtClaims(token) {
  try {
    return JSON.parse(Buffer.from(String(token).split(".")[1], "base64url").toString("utf8"));
  } catch {
    return null;
  }
}

/** Replace this machine's identifiers in text bound for evidence. */
export function redact(text) {
  let result = String(text);
  for (const [value, mark] of [
    [os.homedir(), "~"],
    [os.hostname(), "<host>"],
    [os.userInfo().username, "<user>"],
  ]) {
    if (value && value.length > 2) result = result.split(value).join(mark);
  }
  return result
    .replace(/[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/g, "<email>")
    .replace(
      /\b(sk-ant-[A-Za-z0-9_-]+|sk-[A-Za-z0-9_-]{16,}|ya29\.[A-Za-z0-9._-]+|eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9._-]+)/g,
      (m) => `<secret:${hash8(m)}>`,
    );
}

/** Bucket an error text into a class a server could route on. The text itself is not kept. */
export function classifyError(text) {
  const t = String(text ?? "").toLowerCase();
  if (!t) return "none";
  if (/signature|thinking block|redacted_thinking/.test(t)) return "thinking_signature";
  if (/expired|token has expired|token_expired|invalid_grant|refresh token/.test(t))
    return "auth_expired";
  if (
    /\b401\b|unauthori[sz]ed|invalid (api key|bearer|token|x-api-key)|authentication|not (signed|logged) in|login|oauth|credential/.test(
      t,
    )
  )
    return "auth_invalid";
  if (/\b403\b|forbidden|permission/.test(t)) return "forbidden";
  if (/\b429\b|rate.?limit|quota|usage limit|resource_exhausted/.test(t)) return "rate_limited";
  if (/enotfound|econnrefused|etimedout|network|fetch failed|socket/.test(t)) return "network";
  if (/\b5\d\d\b|overloaded|internal server/.test(t)) return "server";
  return "other";
}

export const percentile = (values, p) => {
  if (!values.length) return null;
  const sorted = [...values].sort((a, b) => a - b);
  return sorted[Math.min(sorted.length - 1, Math.ceil((p / 100) * sorted.length) - 1)];
};

export function markdownTable(headers, rows) {
  const cell = (value) =>
    String(value ?? "")
      .replace(/\|/g, "\\|")
      .replace(/\n/g, " ");
  return [
    `| ${headers.map(cell).join(" | ")} |`,
    `|${headers.map(() => "---").join("|")}|`,
    ...rows.map((row) => `| ${row.map(cell).join(" | ")} |`),
  ].join("\n");
}

export function parseArgs(argv = process.argv.slice(2)) {
  const options = { _: [] };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (!arg.startsWith("--")) {
      options._.push(arg);
      continue;
    }
    const [key, inline] = arg.slice(2).split("=", 2);
    if (inline !== undefined) options[key] = inline;
    else if (argv[i + 1] !== undefined && !argv[i + 1].startsWith("--")) options[key] = argv[++i];
    else options[key] = true;
  }
  return options;
}

// --- Environment. ---

/**
 * A client environment built from scratch: nothing is inherited except the
 * locale. HOME, XDG_* and TMPDIR point into `home`; XDG_RUNTIME_DIR is a private
 * empty dir; PATH is the client's own bin dir plus /usr/bin:/bin; no provider variable.
 * DBUS_SESSION_BUS_ADDRESS is SET to a socket that does not exist: left unset,
 * libdbus and godbus fall back to /run/user/<uid>/bus, the owner's real session bus.
 */
export function scratchEnv({ home, binDir, extra = {} }) {
  const runtime = path.join(home, "run");
  const env = {
    HOME: home,
    USERPROFILE: home,
    USER: os.userInfo().username,
    LOGNAME: os.userInfo().username,
    PATH: [binDir, "/usr/bin", "/bin"].filter(Boolean).join(":"),
    TMPDIR: path.join(home, "tmp"),
    XDG_CONFIG_HOME: path.join(home, ".config"),
    XDG_CACHE_HOME: path.join(home, ".cache"),
    XDG_DATA_HOME: path.join(home, ".local", "share"),
    XDG_STATE_HOME: path.join(home, ".local", "state"),
    XDG_RUNTIME_DIR: runtime,
    DBUS_SESSION_BUS_ADDRESS: `unix:path=${path.join(runtime, "dead-bus")}`,
    LANG: process.env.LANG || "C.UTF-8",
    TERM: "dumb",
    NO_COLOR: "1",
    DO_NOT_TRACK: "1",
  };
  for (const [key, value] of Object.entries(extra)) {
    if (/^DBUS_/.test(key))
      throw new Error("scratch environments never take a D-Bus address from callers");
    if (value === undefined || value === null) delete env[key];
    else env[key] = String(value);
  }
  return env;
}

/** Create the directories a scratch environment points at. */
export async function prepareHome(home) {
  for (const dir of [
    home,
    path.join(home, "tmp"),
    path.join(home, "run"),
    path.join(home, ".config"),
    path.join(home, ".cache"),
    path.join(home, ".local", "share"),
    path.join(home, ".local", "state"),
  ])
    await privateDir(dir);
  return home;
}

/** What an environment would hand a child, by name, for evidence. */
export function envAudit(env) {
  const names = Object.keys(env).sort();
  return { names, providerVariables: names.filter(isProviderVariable), ...busState(env) };
}

/** Where a client's D-Bus lookup would land. Recorded from the environment and the file system; never connects. */
function busState(env) {
  const address = env.DBUS_SESSION_BUS_ADDRESS;
  const socket = /^unix:path=([^,;]+)/.exec(address ?? "")?.[1] ?? null;
  const runtime = env.XDG_RUNTIME_DIR ?? null;
  const privateRuntime = !!runtime && !!env.HOME && runtime.startsWith(env.HOME + path.sep);
  return {
    busAddressSet: typeof address === "string",
    busSocketPrivate: !!socket && privateRuntime && socket.startsWith(runtime + path.sep),
    busSocketExists: socket ? existsSync(socket) : null,
    runtimeDirPrivate: privateRuntime,
    // Reachable means a lookup could find a live socket: an address that exists,
    // or no address at all (the /run/user/<uid>/bus fallback).
    busReachable: typeof address !== "string" || (!!socket && existsSync(socket)),
  };
}

/** Is a session bus (and so a keyring) reachable from this environment? Recorded, never used. */
export async function keyringReach(env) {
  return { platform: process.platform, ...busState(env) };
}

// Clients' own switches: updater and telemetry off.
export const CLAUDE_QUIET = {
  DISABLE_AUTOUPDATER: "1",
  DISABLE_TELEMETRY: "1",
  DISABLE_ERROR_REPORTING: "1",
  CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
  CLAUDE_CODE_MAX_RETRIES: "0",
};
export const ANTIGRAVITY_QUIET = {
  AGY_CLI_DISABLE_AUTO_UPDATE: "true",
  AGY_CLI_FORCE_FILE_TOKEN_STORAGE: "1",
  AGY_CLI_MODEL_API_MAX_RETRIES: "0",
};
// Codex reads these from -c overrides; see codexConfigArgs.
export const CODEX_QUIET = {
  cli_auth_credentials_store: "file",
  check_for_update_on_startup: false,
  "analytics.enabled": false,
  "feedback.enabled": false,
};
const toml = (value) =>
  Array.isArray(value)
    ? `[${value.map(toml).join(", ")}]`
    : typeof value === "string"
      ? JSON.stringify(value)
      : String(value);
export const codexConfigArgs = (config = CODEX_QUIET) =>
  Object.entries(config).flatMap(([key, value]) => ["-c", `${key}=${toml(value)}`]);

// --- Processes. ---

/**
 * Run one command to completion with bounded output. `onLine(line, stream)`
 * sees output as it arrives; `input` is written to stdin then closed unless
 * `keepStdin` is set (the caller then owns `child.stdin` through `onSpawn`).
 */
export function run(
  command,
  args,
  {
    env,
    cwd,
    input,
    timeout = 120000,
    onLine,
    onSpawn,
    keepStdin = false,
    limit = 32 * 1024 * 1024,
  } = {},
) {
  return new Promise((resolve) => {
    const started = performance.now();
    const child = spawn(command, args, { env, cwd, stdio: ["pipe", "pipe", "pipe"] });
    let stdout = "",
      stderr = "",
      size = 0,
      timedOut = false,
      spawnError;
    const pending = { stdout: "", stderr: "" };
    const timer = setTimeout(() => {
      timedOut = true;
      child.kill("SIGTERM");
      setTimeout(() => child.kill("SIGKILL"), 2000).unref();
    }, timeout);
    const consume = (stream, chunk) => {
      size += chunk.length;
      if (size > limit) {
        child.kill("SIGKILL");
        return;
      }
      const text = chunk.toString("utf8");
      if (stream === "stdout") stdout += text;
      else stderr += text;
      if (!onLine) return;
      const lines = (pending[stream] + text).split(/\r?\n/);
      pending[stream] = lines.pop();
      for (const line of lines) onLine(line, stream, child);
      // Prompts end without a newline: offer the partial line too.
      if (pending[stream]) onLine(pending[stream], `${stream}-partial`, child);
    };
    child.stdout.on("data", (chunk) => consume("stdout", chunk));
    child.stderr.on("data", (chunk) => consume("stderr", chunk));
    child.stdin.on("error", () => {});
    child.on("error", (error) => {
      spawnError = error.code ?? "spawn_failed";
    });
    child.on("close", (code, signal) => {
      clearTimeout(timer);
      for (const stream of ["stdout", "stderr"])
        if (onLine && pending[stream]) onLine(pending[stream], stream, child);
      resolve({
        code,
        signal,
        stdout,
        stderr,
        timedOut,
        spawnError,
        ms: Math.round(performance.now() - started),
      });
    });
    onSpawn?.(child);
    if (input !== undefined) child.stdin.write(input);
    if (!keepStdin) child.stdin.end();
  });
}

/** Newline-delimited JSON from text, skipping anything that is not JSON. */
export const jsonLines = (text) =>
  String(text)
    .split("\n")
    .flatMap((line) => {
      try {
        return line.trim().startsWith("{") ? [JSON.parse(line)] : [];
      } catch {
        return [];
      }
    });

// --- Installer. ---

async function download(url) {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`download failed: ${response.status} ${url}`);
  return Buffer.from(await response.arrayBuffer());
}

function verifyIntegrity(buffer, integrity) {
  const [algorithm, expected] = integrity.split("-", 2);
  const actual = createHash(algorithm).update(buffer).digest("base64");
  if (actual !== expected) throw new Error(`integrity mismatch (${algorithm})`);
}

async function extractTarball(buffer, directory) {
  const archive = path.join(directory, ".payload.tgz");
  await writeFile(archive, buffer, { mode: 0o600 });
  const result = await run("/usr/bin/tar", ["-xzf", archive, "-C", directory], {
    env: { PATH: "/usr/bin:/bin" },
  });
  await rm(archive, { force: true });
  if (result.code !== 0) throw new Error(`tar failed: ${result.stderr.slice(0, 200)}`);
}

async function findExecutable(directory, names) {
  const queue = [directory];
  while (queue.length) {
    const current = queue.shift();
    for (const entry of await readdir(current, { withFileTypes: true })) {
      const full = path.join(current, entry.name);
      if (entry.isDirectory()) queue.push(full);
      else if (entry.isFile() && names.includes(entry.name) && (await stat(full)).mode & 0o111)
        return full;
    }
  }
  return null;
}

/**
 * Install one pinned client into tools/<tool>/<version>/ and return
 * { tool, version, bin, binDir }. Reuses an existing install.
 * `platform` installs another platform's payload (the Mac script uses it).
 */
export async function install(tool, { platform = PLATFORM, root = TOOLS } = {}) {
  const pin = PINS[tool];
  if (!pin) throw new Error(`unknown tool ${tool}`);
  const directory = path.join(
    root,
    tool,
    platform === PLATFORM ? pin.version : `${pin.version}-${platform}`,
  );
  const marker = path.join(directory, ".installed.json");
  const done = await readJsonFile(marker);
  if (done?.bin && existsSync(done.bin))
    return { tool, version: pin.version, platform, bin: done.bin, binDir: path.dirname(done.bin) };
  await rm(directory, { recursive: true, force: true });
  await privateDir(directory);
  let source;
  if (pin.npm) {
    const spec = pin.npm[platform];
    if (!spec) throw new Error(`${tool} has no payload for ${platform}`);
    const [name, version] =
      spec.lastIndexOf("@") > 0
        ? [spec.slice(0, spec.lastIndexOf("@")), spec.slice(spec.lastIndexOf("@") + 1)]
        : [spec, pin.version];
    const meta = await (
      await fetch(`https://registry.npmjs.org/${name.replace("/", "%2f")}/${version}`)
    ).json();
    if (!meta?.dist?.tarball || !meta.dist.integrity)
      throw new Error(`no registry entry for ${name}@${version}`);
    const buffer = await download(meta.dist.tarball);
    verifyIntegrity(buffer, meta.dist.integrity);
    await extractTarball(buffer, directory);
    source = { tarball: meta.dist.tarball, integrity: meta.dist.integrity };
  } else {
    const payload = pin.payloads[platform];
    if (!payload) throw new Error(`${tool} has no payload for ${platform}`);
    const buffer = await download(payload.url);
    verifyIntegrity(buffer, `sha512-${Buffer.from(payload.sha512, "hex").toString("base64")}`);
    await extractTarball(buffer, directory);
    source = { url: payload.url, sha512: payload.sha512 };
  }
  const names = {
    claude: ["claude", "claude.exe"],
    codex: ["codex"],
    antigravity: ["antigravity"],
    opencode: ["opencode", "opencode.exe"],
  }[tool];
  const found = await findExecutable(directory, names);
  if (!found) throw new Error(`${tool}: executable not found after extraction`);
  // One stable name on PATH: <dir>/bin/<tool>.
  const binDir = await privateDir(path.join(directory, "bin"));
  const bin = path.join(binDir, tool);
  if (found !== bin) {
    await rm(bin, { force: true });
    await (await import("node:fs/promises")).symlink(found, bin);
  }
  await writePrivateJson(marker, {
    tool,
    version: pin.version,
    platform,
    bin,
    source,
    installedAt: new Date().toISOString(),
  });
  return { tool, version: pin.version, platform, bin, binDir };
}

/** `--version` of an installed client, run in a scratch home. */
export async function clientVersion(client) {
  const home = await prepareHome(path.join(STATE, "scratch", `version-${client.tool}`));
  const extra =
    client.tool === "claude"
      ? CLAUDE_QUIET
      : client.tool === "antigravity"
        ? ANTIGRAVITY_QUIET
        : { CODEX_HOME: path.join(home, ".codex") };
  if (client.tool === "codex") await privateDir(path.join(home, ".codex"));
  const result = await run(client.bin, ["--version"], {
    env: scratchEnv({ home, binDir: client.binDir, extra }),
    cwd: home,
    timeout: 30000,
  });
  return (result.stdout || result.stderr).trim().split("\n")[0];
}

// --- Vault. ---

const LABEL = /^[a-z0-9][a-z0-9-]{0,31}$/;
export const vaultFile = (kind, label) => {
  if (!LABEL.test(kind) || !LABEL.test(label))
    throw new Error("vault kind and label are lowercase words");
  return path.join(VAULT, `${kind}-${label}.json`);
};
/** { kind, label, format, data, account, createdAt, refreshedAt, previous? } or null. */
export const readVault = (kind, label) => readJsonFile(vaultFile(kind, label));
export async function writeVault(kind, label, record) {
  await privateDir(VAULT);
  await writePrivateJson(vaultFile(kind, label), {
    kind,
    label,
    ...record,
    updatedAt: new Date().toISOString(),
  });
}
export async function listVault(kind) {
  let names = [];
  try {
    names = await readdir(VAULT);
  } catch (error) {
    if (error.code !== "ENOENT") throw error;
  }
  const records = [];
  for (const name of names.filter((name) => name.endsWith(".json")).sort()) {
    const record = await readJsonFile(path.join(VAULT, name));
    if (record && (!kind || record.kind === kind)) records.push(record);
  }
  return records;
}

/** When a vault record's access token stops working, in ms since the epoch. */
export function accessExpiry(record) {
  if (!record) return 0;
  if (record.kind === "claude") return record.data?.claudeAiOauth?.expiresAt ?? 0;
  if (record.kind === "codex")
    return (jwtClaims(record.data?.tokens?.access_token)?.exp ?? 0) * 1000;
  if (record.kind === "antigravity") return Date.parse(record.data?.token?.expiry) || 0;
  return Number.MAX_SAFE_INTEGER;
}

/** Evidence-safe summary of a vault record. */
export function describeRecord(record) {
  if (!record) return null;
  const at = accessExpiry(record);
  return {
    kind: record.kind,
    label: record.label,
    format: record.format,
    accessExpiresAt: at && at < Number.MAX_SAFE_INTEGER ? new Date(at).toISOString() : null,
    accessRemainingMin:
      at && at < Number.MAX_SAFE_INTEGER ? Math.round((at - Date.now()) / 60000) : null,
    plan:
      record.account?.subscriptionType ?? record.account?.planType ?? record.account?.plan ?? null,
  };
}

// --- Access-only launch material, per harness. ---

/** The environment Noli passes Claude Code for an access-only launch (claude.mjs authEnv). */
export function claudeAccessEnv(record) {
  const oauth = record.data.claudeAiOauth;
  const scopes =
    Array.isArray(oauth.scopes) &&
    oauth.scopes.length &&
    oauth.scopes.every((s) => typeof s === "string" && s && !/\s/.test(s))
      ? oauth.scopes.join(" ")
      : undefined;
  return {
    CLAUDE_CODE_OAUTH_TOKEN: oauth.accessToken,
    ...(scopes && { CLAUDE_CODE_OAUTH_SCOPES: scopes }),
    ...(oauth.subscriptionType && { CLAUDE_CODE_SUBSCRIPTION_TYPE: oauth.subscriptionType }),
    ...(oauth.rateLimitTier && { CLAUDE_CODE_RATE_LIMIT_TIER: oauth.rateLimitTier }),
  };
}

/**
 * Codex auth.json for a session: refresh token emptied (`'empty'`) or removed (`'delete'`).
 * S2: Codex reads a removed refresh_token as signed out, so sessions use the empty form.
 */
export function codexAccessAuth(record, mode = "empty") {
  const data = structuredClone(record.data);
  if (mode === "delete") delete data.tokens.refresh_token;
  else data.tokens.refresh_token = "";
  return data;
}

/** Antigravity token file for a session: refresh token removed (antigravity.mjs importCredentials). */
export function antigravityAccessToken(record) {
  const data = structuredClone(record.data);
  delete data.token.refresh_token;
  return data;
}
export const antigravityTokenFile = (home) =>
  path.join(home, ".gemini", "antigravity-cli", "antigravity-oauth-token");

// --- Refresh, one machine, in a profile only the refresher uses. ---

async function refreshProfile(kind, label) {
  const home = path.join(PROFILES, `refresh-${kind}-${label}`);
  await rm(home, { recursive: true, force: true });
  return prepareHome(home);
}

async function refreshClaude(record) {
  // On macOS the client keeps a renewed sign-in in the Keychain, not in this file.
  if (process.platform !== "linux") return { ok: false, errorClass: "unsupported_platform" };
  const client = await install("claude");
  const home = await refreshProfile("claude", record.label);
  const configDir = await privateDir(path.join(home, ".claude"));
  const storage = await privateDir(path.join(home, "storage"));
  const before = record.data.claudeAiOauth;
  // The client renews only a token it believes expired: mark this private copy due.
  await writePrivateJson(path.join(storage, ".credentials.json"), {
    claudeAiOauth: { ...before, expiresAt: Date.now() - 3600000 },
  });
  const env = scratchEnv({
    home,
    binDir: client.binDir,
    extra: {
      ...CLAUDE_QUIET,
      CLAUDE_CONFIG_DIR: configDir,
      CLAUDE_SECURESTORAGE_CONFIG_DIR: storage,
    },
  });
  const result = await run(
    client.bin,
    ["-p", "Reply with the single word OK.", "--model", "haiku", "--output-format", "json"],
    { env, cwd: home, timeout: 120000 },
  );
  const after = (await readJsonFile(path.join(storage, ".credentials.json")))?.claudeAiOauth;
  await rm(home, { recursive: true, force: true });
  if (
    !after?.accessToken ||
    after.accessToken === before.accessToken ||
    !(after.expiresAt > Date.now() + 60000)
  ) {
    return {
      ok: false,
      errorClass: classifyError(result.stderr + result.stdout),
      code: result.code,
    };
  }
  return {
    ok: true,
    data: { claudeAiOauth: after },
    rotatedRefresh: after.refreshToken !== before.refreshToken,
  };
}

async function refreshCodex(record) {
  const client = await install("codex");
  const home = await refreshProfile("codex", record.label);
  const codexHome = await privateDir(path.join(home, ".codex"));
  await writePrivateJson(path.join(codexHome, "auth.json"), record.data);
  const env = scratchEnv({ home, binDir: client.binDir, extra: { CODEX_HOME: codexHome } });
  const app = await appServer(client, env, home);
  let account, failure;
  try {
    await app.initialize();
    // account/read with refreshToken:true is Codex's own renewal (codex.mjs refresh).
    account = (await app.rpc("account/read", { refreshToken: true }))?.account;
  } catch (error) {
    failure = error;
  } finally {
    await app.close();
  }
  const after = await readJsonFile(path.join(codexHome, "auth.json"));
  await rm(home, { recursive: true, force: true });
  const changed =
    after?.tokens?.access_token && after.tokens.access_token !== record.data.tokens.access_token;
  if (!changed)
    return {
      ok: false,
      errorClass: failure ? classifyError(failure.message) : "not_renewed",
      account: !!account,
    };
  return {
    ok: true,
    data: after,
    rotatedRefresh: after.tokens.refresh_token !== record.data.tokens.refresh_token,
  };
}

/** antigravity.mjs refresh(): mark the token expired, run `usage --json`, confirm the access token changed. */
export async function refreshAntigravity(record, { keepProfile } = {}) {
  const client = await install("antigravity");
  const home = keepProfile ?? (await refreshProfile("antigravity", record.label));
  const file = antigravityTokenFile(home);
  await privateDir(path.dirname(file));
  const before = record.data;
  await writePrivateJson(file, {
    ...before,
    token: { ...before.token, expiry: new Date(Date.now() - 3600000).toISOString(), expires_in: 0 },
  });
  const env = scratchEnv({ home, binDir: client.binDir, extra: ANTIGRAVITY_QUIET });
  const result = await run(client.bin, ["usage", "--json"], { env, cwd: home, timeout: 60000 });
  const after = await readJsonFile(file);
  if (!keepProfile) await rm(home, { recursive: true, force: true });
  const renewed =
    after?.token?.access_token &&
    after.token.access_token !== before.token.access_token &&
    Date.parse(after.token.expiry) > Date.now() + 30000;
  if (!renewed) return { ok: false, errorClass: classifyError(result.stderr), code: result.code };
  return {
    ok: true,
    data: after,
    rotatedRefresh: after.token.refresh_token !== before.token.refresh_token,
  };
}

/**
 * Make sure a vault account's access token has at least `minMs` left,
 * renewing it with its refresh token if not. Keeps the replaced access token
 * under `previous` so a later run can test a genuinely expired one.
 */
export async function ensureFresh(kind, label, { minMs = 20 * 60000, force = false } = {}) {
  const record = await readVault(kind, label);
  if (!record) return null;
  if (!force && accessExpiry(record) > Date.now() + minMs) return { record, refreshed: false };
  const renew = { claude: refreshClaude, codex: refreshCodex, antigravity: refreshAntigravity }[
    kind
  ];
  if (!renew) return { record, refreshed: false };
  const result = await renew(record);
  if (!result.ok) return { record, refreshed: false, failure: result };
  const previous = {
    data: record.data,
    expiresAt: accessExpiry(record),
    replacedAt: new Date().toISOString(),
  };
  const next = { ...record, data: result.data, refreshedAt: new Date().toISOString(), previous };
  await writeVault(kind, label, next);
  return {
    record: { kind, label, ...next },
    refreshed: true,
    rotatedRefresh: result.rotatedRefresh,
  };
}

// --- Codex app-server over stdio (JSON-RPC lines). ---

/** Start `codex app-server` and return { rpc, notify, onMessage, initialize, close, child }. */
export async function appServer(client, env, cwd, { config = CODEX_QUIET, onMessage } = {}) {
  const child = spawn(
    client.bin,
    ["app-server", "--listen", "stdio://", ...codexConfigArgs(config)],
    { env, cwd, stdio: ["pipe", "pipe", "pipe"] },
  );
  const pending = new Map();
  const listeners = new Set(onMessage ? [onMessage] : []);
  let serial = 0,
    buffer = "",
    stderr = "",
    exited = false;
  child.stderr.on("data", (chunk) => {
    stderr = (stderr + chunk).slice(-8192);
  });
  child.stdin.on("error", () => {});
  child.stdout.on("data", (chunk) => {
    buffer += chunk;
    let index;
    while ((index = buffer.indexOf("\n")) >= 0) {
      const line = buffer.slice(0, index);
      buffer = buffer.slice(index + 1);
      let message;
      try {
        message = JSON.parse(line);
      } catch {
        continue;
      }
      if (message.id != null && message.method == null && pending.has(message.id)) {
        const { resolve, reject, timer } = pending.get(message.id);
        pending.delete(message.id);
        clearTimeout(timer);
        if (message.error)
          reject(
            Object.assign(new Error(JSON.stringify(message.error).slice(0, 2000)), {
              rpcError: message.error,
            }),
          );
        else resolve(message.result);
      } else for (const listener of listeners) listener(message);
    }
  });
  const closed = new Promise((resolve) =>
    child.on("close", (code) => {
      exited = true;
      for (const p of pending.values()) p.reject(new Error(`app-server exited ${code}`));
      pending.clear();
      resolve(code);
    }),
  );
  const send = (message) => child.stdin.write(JSON.stringify(message) + "\n");
  const rpc = (method, params, timeout = 60000) =>
    new Promise((resolve, reject) => {
      if (exited) return reject(new Error("app-server exited"));
      const id = ++serial;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`timeout ${method}`));
      }, timeout);
      pending.set(id, { resolve, reject, timer });
      send({ id, method, params });
    });
  return {
    child,
    rpc,
    send,
    listeners,
    get stderr() {
      return stderr;
    },
    async initialize() {
      const result = await rpc("initialize", {
        clientInfo: { name: "noli_spike", title: "Noli spike", version: "1" },
        capabilities: { experimentalApi: true },
      });
      send({ method: "initialized", params: {} });
      return result;
    },
    async close() {
      child.stdin.end();
      const t = setTimeout(() => child.kill("SIGKILL"), 3000);
      child.kill("SIGTERM");
      await closed;
      clearTimeout(t);
    },
  };
}

// --- ACP client for `antigravity acp` (JSON-RPC lines). ---

/** Start an ACP agent and return { rpc, listeners, close, child }. Host requests are answered by `onRequest`. */
export function acpClient(command, args, { env, cwd, onRequest } = {}) {
  const child = spawn(command, args, { env, cwd, stdio: ["pipe", "pipe", "pipe"] });
  const pending = new Map();
  const listeners = new Set();
  let serial = 0,
    buffer = "",
    stderr = "",
    exited = false;
  child.stderr.on("data", (chunk) => {
    stderr = (stderr + chunk).slice(-8192);
  });
  child.stdin.on("error", () => {});
  const send = (message) =>
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
  child.stdout.on("data", (chunk) => {
    buffer += chunk;
    let index;
    while ((index = buffer.indexOf("\n")) >= 0) {
      const line = buffer.slice(0, index);
      buffer = buffer.slice(index + 1);
      let message;
      try {
        message = JSON.parse(line);
      } catch {
        continue;
      }
      if (message.id != null && message.method == null && pending.has(message.id)) {
        const { resolve, reject, timer } = pending.get(message.id);
        pending.delete(message.id);
        clearTimeout(timer);
        if (message.error)
          reject(
            Object.assign(new Error(JSON.stringify(message.error).slice(0, 2000)), {
              rpcError: message.error,
            }),
          );
        else resolve(message.result);
      } else if (message.id != null && message.method) {
        Promise.resolve(onRequest ? onRequest(message) : null)
          .then((result) => send({ id: message.id, result: result ?? {} }))
          .catch((error) =>
            send({
              id: message.id,
              error: { code: -32603, message: String(error?.message ?? error) },
            }),
          );
      } else for (const listener of listeners) listener(message);
    }
  });
  const closed = new Promise((resolve) =>
    child.on("close", (code) => {
      exited = true;
      for (const p of pending.values()) p.reject(new Error(`acp exited ${code}`));
      pending.clear();
      resolve(code);
    }),
  );
  const rpc = (method, params, timeout = 120000) =>
    new Promise((resolve, reject) => {
      if (exited) return reject(new Error("acp exited"));
      const id = ++serial;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`timeout ${method}`));
      }, timeout);
      pending.set(id, { resolve, reject, timer });
      send({ id, method, params });
    });
  return {
    child,
    rpc,
    listeners,
    get stderr() {
      return stderr;
    },
    async close() {
      child.stdin.end();
      const t = setTimeout(() => child.kill("SIGKILL"), 3000);
      child.kill("SIGTERM");
      await closed;
      clearTimeout(t);
    },
  };
}

/** Grant every ACP permission request (spike workspaces only). */
export function acpAllow(message) {
  if (message.method === "session/request_permission") {
    const options = message.params?.options ?? [];
    const pick =
      options.find((option) => /allow_always/.test(option.kind)) ??
      options.find((option) => /allow/.test(option.kind)) ??
      options[0];
    return {
      outcome: pick ? { outcome: "selected", optionId: pick.optionId } : { outcome: "cancelled" },
    };
  }
  return {};
}

// --- Evidence. ---

/** Write .noli-prototype/evidence/spikes/<id>-<UTC>.json (0600) and return its path. */
export async function writeEvidence(id, evidence) {
  await mkdir(EVIDENCE, { recursive: true });
  const file = path.join(EVIDENCE, `${id}-${stamp()}.json`);
  const body = {
    spike: id,
    writtenAt: new Date().toISOString(),
    platform: PLATFORM,
    node: process.version,
    ...evidence,
  };
  await writeFile(file, redact(JSON.stringify(body, null, 2)) + "\n", { mode: 0o600 });
  return file;
}

/** A pass/fail entry for one criterion of the plan's table. `pass` is true, false or null (not run). */
export const criterion = (name, pass, detail = {}) => ({ criterion: name, pass, ...detail });

export function printCriteria(criteria) {
  for (const item of criteria)
    console.log(
      `${item.pass === true ? "PASS" : item.pass === false ? "FAIL" : "SKIP"}  ${item.criterion}${item.note ? ` — ${item.note}` : ""}`,
    );
}

// --- The owner's paste. ---

/**
 * Read one line from the terminal without echoing it. Falls back to a plain
 * line read when stdin is not a terminal.
 */
export function prompt(question, { hidden = true } = {}) {
  return new Promise((resolve, reject) => {
    process.stderr.write(question);
    const stdin = process.stdin;
    let value = "";
    const raw = hidden && stdin.isTTY;
    if (raw) stdin.setRawMode(true);
    stdin.setEncoding("utf8");
    stdin.resume();
    const finish = (error) => {
      stdin.off("data", onData);
      if (raw) stdin.setRawMode(false);
      stdin.pause();
      process.stderr.write(raw ? ` [${value.length} chars]\n` : "");
      if (error) reject(error);
      else resolve(value.trim());
    };
    const onData = (chunk) => {
      // Strip bracketed-paste markers a terminal may add.
      for (const ch of chunk.replace(/\x1b\[20[01]~/g, "")) {
        if (ch === "\r" || ch === "\n") return finish();
        if (ch === "\u0003") return finish(new Error("cancelled"));
        if (ch === "\u007f" || ch === "\b") value = value.slice(0, -1);
        else if (ch >= " ") value += ch;
      }
    };
    stdin.on("data", onData);
  });
}

if (process.argv[1] === fileURLToPath(import.meta.url) && process.argv[2] === "install") {
  for (const tool of ["claude", "codex", "antigravity"]) {
    const client = await install(tool);
    console.log(`${tool} ${client.version} -> ${await clientVersion(client)}`);
  }
}
