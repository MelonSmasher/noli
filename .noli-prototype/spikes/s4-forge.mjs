#!/usr/bin/env node
// Spike S4 (PORT-PLAN.md section 15; design in section 7, items 2 to 5):
// `gh` and `glab` in private profiles written from a vault.
//
// What it tests, against the plan's pass criteria:
//   C1  No keyring or D-Bus use. Every client call runs with XDG_RUNTIME_DIR pointing
//       at an empty private directory and DBUS_SESSION_BUS_ADDRESS set (not inherited)
//       to a dead socket inside it, under `strace -f -e trace=connect,execve` when
//       strace exists. (Unset is unsafe: go-keyring's D-Bus client then falls back to
//       /run/user/<uid>/bus, the user's real session bus, and glab deletes keyring
//       entries for the host whenever it writes a credential to its file.) Any AF_UNIX
//       connect to a bus socket, any dbus-launch exec or any file appearing in the
//       runtime directory fails it. A positive control first proves the trace sees a
//       connect to that socket.
//   C2  The access-only profile works. A profile holding only the access token
//       (file storage, mode 0600, no keyring) runs `gh api user`, `gh auth status`,
//       `glab api user` and `glab auth status`.
//   C3  The refresh profile rotates the GitLab token. A separate profile holds the
//       refresh token with its stored expiry moved into the past; one `glab api user`
//       must rotate the token pair (hashes before and after), store a future expiry,
//       and the access-only profile must then work with the rotated access token.
//   Also observed, not a criterion: whether the pre-rotation GitLab access token is
//   still accepted after the refresh, and whether GitHub issued an expiring token
//   (gh 2.107 can; the plan assumes it does not). An expiring GitHub token goes
//   through the same refresh-profile experiment.
//
// What it needs: Linux x86-64, Node 26, network access to github.com, gitlab.com
// (client downloads) and the GitLab host, `strace` for C1 (without it C1 is
// recorded as unverified), and the owner's accounts, once, through `signin`.
//
// Clients: pinned `gh` and `glab` release archives, verified against the release's
// published checksum file and installed into
// ~/.cache/noli-t3-prototype/spikes/tools/{gh,glab}/<version>/ (reused if present).
// The system `gh` and `glab` are never used.
//
// State: ~/.cache/noli-t3-prototype/spikes/ (directories 0700, files 0600).
//   vault/github-<label>.json, vault/gitlab-<label>.json  credentials (0600)
//   state/s4/<profile>/                                   scratch profiles, deleted after use
// Evidence: .noli-prototype/evidence/spikes/s4-<UTC>.json (run) and
// s4-signin-<UTC>.json (sign-in). Tokens are never printed or recorded; only
// lengths, expiry times and the first 8 hex digits of their sha256.
//
// Run order:
//   0. node .noli-prototype/spikes/s4-forge.mjs install
//        Installs and verifies both clients, prints their versions. No account.
//   1. Owner, once: node .noli-prototype/spikes/s4-forge.mjs signin --github
//        Prints a one-time code and https://github.com/login/device. Open the URL on
//        any machine, enter the code, approve. The token goes into the vault and is
//        deleted from the sign-in profile.
//   2. Owner, once, one of:
//        node .noli-prototype/spikes/s4-forge.mjs signin --gitlab <host> --pat
//          Paste a personal access token (scope `api`); input is not echoed.
//        node .noli-prototype/spikes/s4-forge.mjs signin --gitlab <host> --web [--client-id <id>]
//          glab OAuth with a loopback callback (http://localhost:7171): open the printed
//          URL in a browser on THIS machine. A self-managed host needs the Application
//          ID of a non-confidential OAuth application (redirect URI
//          http://localhost:7171/auth/redirect); glab asks for it if --client-id is absent.
//        node .noli-prototype/spikes/s4-forge.mjs signin --gitlab <host> --device [--client-id <id>]
//          glab OAuth device flow (GitLab 17.9 or later); works from a remote shell.
//      Only an OAuth sign-in (--web or --device) can pass C3; a PAT records C3 as not applicable.
//   3. node .noli-prototype/spikes/s4-forge.mjs run
//        No owner involvement. Writes evidence and exits 0 only when every criterion
//        passes. A rotated token pair is written back to the vault immediately, so the
//        run can be repeated.
//   Options: --label <name> selects vault/<kind>-<name>.json (default "default");
//   `run --only github|gitlab` runs one forge; `run --no-strace` skips tracing.

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const SPIKE_ID = "s4";
const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
const EVIDENCE_DIR = path.join(REPO_ROOT, ".noli-prototype", "evidence", "spikes");
const SPIKES_HOME = path.join(os.homedir(), ".cache", "noli-t3-prototype", "spikes");
const TOOLS_DIR = path.join(SPIKES_HOME, "tools");
const VAULT_DIR = path.join(SPIKES_HOME, "vault");
const STATE_DIR = path.join(SPIKES_HOME, "state", SPIKE_ID);
const STRACE = "/usr/bin/strace";
const GITHUB_HOST = "github.com";

const PINS = {
  gh: {
    version: "2.107.0",
    archive: "gh_2.107.0_linux_amd64.tar.gz",
    archiveUrl:
      "https://github.com/cli/cli/releases/download/v2.107.0/gh_2.107.0_linux_amd64.tar.gz",
    checksumsUrl: "https://github.com/cli/cli/releases/download/v2.107.0/gh_2.107.0_checksums.txt",
  },
  glab: {
    version: "1.138.0",
    archive: "glab_1.138.0_linux_amd64.tar.gz",
    archiveUrl:
      "https://gitlab.com/api/v4/projects/gitlab-org%2Fcli/packages/generic/glab/1.138.0/glab_1.138.0_linux_amd64.tar.gz",
    checksumsUrl:
      "https://gitlab.com/api/v4/projects/gitlab-org%2Fcli/packages/generic/glab/1.138.0/checksums.txt",
  },
};

// Client switches for update checks, telemetry and prompts. Set by this script into a
// from-scratch environment; nothing is inherited.
const CLIENT_ENV = {
  gh: {
    GH_NO_UPDATE_NOTIFIER: "1",
    GH_NO_EXTENSION_UPDATE_NOTIFIER: "1",
    GH_TELEMETRY: "0",
    DO_NOT_TRACK: "1",
    GH_SPINNER_DISABLED: "1",
  },
  glab: {
    GLAB_CHECK_UPDATE: "false",
    GLAB_SEND_TELEMETRY: "false",
    GLAB_SHOW_WHATS_NEW: "false",
    GLAB_NOTIFY_SKILL_UPDATES: "false",
    GLAB_NO_MINDER_PROMPT: "1",
    GLAB_DUO_CLI_AUTO_RUN: "false",
    GLAB_DUO_CLI_AUTO_DOWNLOAD: "false",
    GLAB_ORBIT_CLI_AUTO_RUN: "false",
    GLAB_ORBIT_CLI_AUTO_DOWNLOAD: "false",
    GLAB_MINDER_CLI_AUTO_RUN: "false",
    GLAB_MINDER_CLI_AUTO_DOWNLOAD: "false",
    DO_NOT_TRACK: "1",
    // `glab config --help`: keeps glab from probing the keyring over D-Bus (the product sets it too).
    GLAB_USE_KEYRING: "false",
  },
};

// ---------------------------------------------------------------------------
// Small helpers

const sha8 = (value) => createHash("sha256").update(String(value)).digest("hex").slice(0, 8);
const sha256File = (file) => createHash("sha256").update(fs.readFileSync(file)).digest("hex");
const utcStamp = (d = new Date()) =>
  d
    .toISOString()
    .replace(/[-:]/g, "")
    .replace(/\.\d+Z$/, "Z");
const log = (...args) => console.error("[s4]", ...args);

function fail(message) {
  console.error(`[s4] error: ${message}`);
  process.exit(2);
}

function mkdirPrivate(dir) {
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  fs.chmodSync(dir, 0o700);
  return dir;
}

function writePrivate(file, content) {
  mkdirPrivate(path.dirname(file));
  const tmp = `${file}.tmp-${process.pid}`;
  fs.writeFileSync(tmp, content, { mode: 0o600 });
  fs.chmodSync(tmp, 0o600);
  fs.renameSync(tmp, file);
}

function removeTree(dir) {
  fs.rmSync(dir, { recursive: true, force: true });
}

function parseArgs(argv) {
  const out = { _: [] };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (!arg.startsWith("--")) {
      out._.push(arg);
      continue;
    }
    const key = arg.slice(2);
    const next = argv[i + 1];
    if (["gitlab", "label", "client-id", "only"].includes(key)) {
      if (next === undefined || next.startsWith("--")) fail(`--${key} needs a value`);
      out[key] = next;
      i += 1;
    } else {
      out[key] = true;
    }
  }
  return out;
}

function validLabel(label) {
  if (!/^[a-z0-9][a-z0-9-]{0,31}$/.test(label))
    fail("label must be a lowercase word: [a-z0-9][a-z0-9-]{0,31}");
  return label;
}

// ---------------------------------------------------------------------------
// Minimal YAML for the two clients' config files: nested maps of scalars.

function parseYamlScalar(raw) {
  const value = raw.trim();
  if (value.startsWith('"')) return JSON.parse(value);
  if (value.startsWith("'")) return value.slice(1, value.lastIndexOf("'")).replaceAll("''", "'");
  if (value === "{}") return {};
  return value.replace(/\s+#.*$/, "");
}

function parseYaml(text) {
  const root = {};
  const stack = [{ indent: -1, obj: root }];
  for (const line of text.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (trimmed === "" || trimmed.startsWith("#") || trimmed.startsWith("- ") || trimmed === "-")
      continue;
    const indent = line.length - line.trimStart().length;
    const match = /^("(?:[^"\\]|\\.)*"|'[^']*'|.+?):(?:\s+(.*))?$/.exec(trimmed);
    if (!match) continue;
    const key = parseYamlScalar(match[1]);
    while (stack.at(-1).indent >= indent) stack.pop();
    const parent = stack.at(-1).obj;
    if (match[2] === undefined || match[2].trim() === "" || match[2].trim().startsWith("#")) {
      const obj = {};
      parent[key] = obj;
      stack.push({ indent, obj });
    } else {
      parent[key] = parseYamlScalar(match[2]);
    }
  }
  return root;
}

function emitYaml(obj, depth = 0) {
  const pad = "    ".repeat(depth);
  const lines = [];
  for (const [key, value] of Object.entries(obj)) {
    if (value === undefined || value === null) continue;
    const k = /^[A-Za-z0-9_.-]+$/.test(key) ? key : JSON.stringify(key);
    if (typeof value === "object") {
      const inner = emitYaml(value, depth + 1);
      lines.push(inner === "" ? `${pad}${k}: {}` : `${pad}${k}:\n${inner}`);
    } else {
      lines.push(`${pad}${k}: ${JSON.stringify(String(value))}`);
    }
  }
  return lines.join("\n");
}

// ---------------------------------------------------------------------------
// Pinned, checksum-verified client installs

async function download(url, file) {
  const response = await fetch(url, { redirect: "follow" });
  if (!response.ok) throw new Error(`download ${url} failed: HTTP ${response.status}`);
  fs.writeFileSync(file, Buffer.from(await response.arrayBuffer()));
}

function findFile(dir, name) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      const hit = findFile(full, name);
      if (hit) return hit;
    } else if (entry.isFile() && entry.name === name) {
      return full;
    }
  }
  return null;
}

async function installTool(tool) {
  if (process.platform !== "linux" || process.arch !== "x64") {
    fail(`S4 pins linux-amd64 builds; this is ${process.platform}-${process.arch}`);
  }
  const pin = PINS[tool];
  const versionDir = path.join(TOOLS_DIR, tool, pin.version);
  const bin = path.join(versionDir, "bin", tool);
  const markerFile = path.join(versionDir, ".installed.json");
  if (fs.existsSync(bin) && fs.existsSync(markerFile)) {
    const marker = JSON.parse(fs.readFileSync(markerFile, "utf8"));
    if (marker.binarySha256 === sha256File(bin)) return { ...marker, bin, reused: true };
    log(`${tool} ${pin.version}: installed binary does not match its record; reinstalling`);
  }
  mkdirPrivate(path.join(TOOLS_DIR, tool));
  const work = mkdirPrivate(path.join(TOOLS_DIR, tool, `.download-${process.pid}`));
  try {
    log(`downloading ${tool} ${pin.version}`);
    const archive = path.join(work, pin.archive);
    const checksums = path.join(work, "checksums.txt");
    await download(pin.checksumsUrl, checksums);
    await download(pin.archiveUrl, archive);
    const expected = fs
      .readFileSync(checksums, "utf8")
      .split("\n")
      .map((line) => line.trim().split(/\s+/))
      .find(([, name]) => name === pin.archive || name === `*${pin.archive}`)?.[0];
    if (!expected) throw new Error(`${pin.archive} is not listed in ${pin.checksumsUrl}`);
    const actual = sha256File(archive);
    if (actual !== expected)
      throw new Error(`${pin.archive}: sha256 ${actual} does not match published ${expected}`);
    const extract = mkdirPrivate(path.join(work, "extract"));
    const tar = spawnSync("/usr/bin/tar", ["-xzf", archive, "-C", extract], { encoding: "utf8" });
    if (tar.status !== 0) throw new Error(`tar failed: ${tar.stderr}`);
    const found = findFile(extract, tool);
    if (!found) throw new Error(`${tool} binary not found in ${pin.archive}`);
    removeTree(versionDir);
    mkdirPrivate(path.join(versionDir, "bin"));
    fs.copyFileSync(found, bin);
    fs.chmodSync(bin, 0o755);
    const marker = {
      tool,
      version: pin.version,
      platform: "linux-x64",
      bin,
      source: { url: pin.archiveUrl, checksumsUrl: pin.checksumsUrl, sha256: actual },
      archive: pin.archive,
      archiveSha256: actual,
      binarySha256: sha256File(bin),
      installedAt: new Date().toISOString(),
    };
    writePrivate(markerFile, `${JSON.stringify(marker, null, 2)}\n`);
    return { ...marker, bin, reused: false };
  } finally {
    removeTree(work);
  }
}

// ---------------------------------------------------------------------------
// Scratch profiles and environments

// A profile is a private directory tree: home, XDG dirs, an empty runtime dir and the
// client's config dir. Nothing from the caller's environment is inherited.
function makeProfile(name) {
  const root = mkdirPrivate(path.join(STATE_DIR, `${name}-${utcStamp()}-${process.pid}`));
  const dirs = {
    root,
    home: path.join(root, "home"),
    config: path.join(root, "xdg", "config"),
    cache: path.join(root, "xdg", "cache"),
    data: path.join(root, "xdg", "data"),
    state: path.join(root, "xdg", "state"),
    runtime: path.join(root, "run"),
    tmp: path.join(root, "tmp"),
    gh: path.join(root, "gh"),
    glab: path.join(root, "glab"),
    traces: path.join(root, "traces"),
  };
  for (const dir of Object.values(dirs)) mkdirPrivate(dir);
  return dirs;
}

function clientEnv(tool, install, profile, extra = {}) {
  const env = {
    HOME: profile.home,
    USER: os.userInfo().username,
    LOGNAME: os.userInfo().username,
    LANG: "C.UTF-8",
    TERM: process.env.TERM || "dumb",
    PATH: `${path.dirname(install.bin)}:/usr/bin:/bin`,
    TMPDIR: profile.tmp,
    XDG_CONFIG_HOME: profile.config,
    XDG_CACHE_HOME: profile.cache,
    XDG_DATA_HOME: profile.data,
    XDG_STATE_HOME: profile.state,
    XDG_RUNTIME_DIR: profile.runtime,
    // Not inherited: a dead address inside the private runtime dir. With the variable
    // unset, godbus (behind go-keyring in gh and glab) falls back to
    // /run/user/<uid>/bus and reaches the user's real session bus and keyring; glab
    // then deletes keyring copies whenever it writes a credential to its file.
    // A keyring attempt now fails, and shows in the trace as a connect to this path.
    DBUS_SESSION_BUS_ADDRESS: `unix:path=${path.join(profile.runtime, "bus")}`,
    NO_COLOR: "1",
    ...CLIENT_ENV[tool],
    ...extra,
  };
  if (tool === "gh") env.GH_CONFIG_DIR = profile.gh;
  if (tool === "glab") env.GLAB_CONFIG_DIR = profile.glab;
  return env;
}

// Owner-facing browser hook for sign-in: print the URL instead of launching anything,
// since the environment has no D-Bus and no display variables.
function writeBrowserHook(profile) {
  const hook = path.join(profile.root, "print-url.sh");
  const script = [
    "#!/bin/sh",
    `{ printf '\\nOpen this URL in a browser:\\n  %s\\n\\n' "$1"; } 2>/dev/null >/dev/tty || printf '\\nOpen this URL in a browser:\\n  %s\\n\\n' "$1" >&2`,
    "",
  ].join("\n");
  fs.writeFileSync(hook, script, { mode: 0o700 });
  return hook;
}

function straceVersion() {
  if (!fs.existsSync(STRACE)) return null;
  const result = spawnSync(STRACE, ["-V"], { encoding: "utf8", env: { PATH: "/usr/bin:/bin" } });
  return result.status === 0 ? result.stdout.split("\n")[0].trim() : null;
}

function runClient(install, args, { env, cwd, traceDir, label, timeoutMs = 120_000 }) {
  const trace = Boolean(traceDir);
  const traceFile = trace ? path.join(traceDir, `${label}.trace`) : null;
  const command = trace ? STRACE : install.bin;
  const argv = trace
    ? [
        "-f",
        "-qq",
        "-s",
        "256",
        "-e",
        "trace=connect,execve",
        "-e",
        "signal=none",
        "-o",
        traceFile,
        "--",
        install.bin,
        ...args,
      ]
    : args;
  const started = Date.now();
  const result = spawnSync(command, argv, {
    env,
    cwd,
    encoding: "utf8",
    timeout: timeoutMs,
    maxBuffer: 16 * 1024 * 1024,
  });
  const out = {
    exitCode: result.status,
    signal: result.signal,
    timedOut: result.error?.code === "ETIMEDOUT",
    ms: Date.now() - started,
    stdout: result.stdout ?? "",
    stderr: result.stderr ?? "",
  };
  if (traceFile) out.trace = summarizeTrace(traceFile, install.bin, env.XDG_RUNTIME_DIR);
  return out;
}

// Classify the AF_UNIX connects and execs a traced client made.
function summarizeTrace(file, bin, runtimeDir) {
  if (!fs.existsSync(file)) return { available: false, reason: "strace wrote no trace" };
  const text = fs.readFileSync(file, "utf8");
  const unixConnects = [];
  const execs = [];
  for (const line of text.split("\n")) {
    const connect =
      /connect\(\d+, \{sa_family=AF_UNIX, sun_path=(@?)"([^"]*)"\}[^=]*=\s*(-?\d+)(?:\s+(\w+))?/.exec(
        line,
      );
    if (connect) {
      const socketPath = `${connect[1]}${connect[2]}`;
      const ok = Number(connect[3]) === 0;
      const bus =
        /dbus|\/bus$|bus\b/i.test(socketPath) ||
        socketPath.startsWith(runtimeDir) ||
        socketPath.startsWith("/run/user/");
      unixConnects.push({
        path: socketPath,
        result: ok ? "ok" : connect[4] || connect[3],
        bus,
        // A bus socket outside the private runtime dir that accepted the connection
        // is the user's real session or system bus.
        realBus: bus && ok && !socketPath.startsWith(runtimeDir),
      });
      continue;
    }
    const exec = /execve\("([^"]+)"/.exec(line);
    if (exec && exec[1] !== bin) execs.push(exec[1]);
  }
  const unique = (list) => [...new Map(list.map((item) => [JSON.stringify(item), item])).values()];
  const connects = unique(unixConnects);
  const childExecs = [...new Set(execs)];
  return {
    available: true,
    unixConnects: connects,
    childExecs,
    busConnects: connects.filter((c) => c.bus).length,
    realBusConnects: connects.filter((c) => c.realBus).length,
    dbusExecs: childExecs.filter((e) => /dbus/i.test(e)).length,
  };
}

function runtimeDirEntries(profile) {
  return fs.readdirSync(profile.runtime);
}

// ---------------------------------------------------------------------------
// Vault: one 0600 JSON file per account, in the shape lib.mjs uses:
// { kind, label, format, data, account, createdAt, refreshedAt, updatedAt }.
// In this script a record is handled flat; these two functions map it.

const vaultFile = (kind, label) => path.join(VAULT_DIR, `${kind}-${label}.json`);
const ACCOUNT_KEYS = ["host", "apiHost", "apiProtocol", "login", "method", "flow", "scopes"];
const META_KEYS = ["kind", "label", "format", "obtainedAt", "refreshedAt", "updatedAt", "client"];

function readVault(kind, label) {
  const file = vaultFile(kind, label);
  if (!fs.existsSync(file)) return null;
  const mode = fs.statSync(file).mode & 0o777;
  if (mode & 0o077) fail(`${file} has mode ${mode.toString(8)}; expected 0600`);
  const record = JSON.parse(fs.readFileSync(file, "utf8"));
  return {
    ...record.data,
    ...record.account,
    kind: record.kind,
    label: record.label,
    format: record.format,
    client: record.client,
    obtainedAt: record.createdAt,
    refreshedAt: record.refreshedAt ?? null,
  };
}

function writeVault(kind, label, flat, { refreshed = false } = {}) {
  const account = {};
  const data = {};
  for (const [key, value] of Object.entries(flat)) {
    if (META_KEYS.includes(key)) continue;
    (ACCOUNT_KEYS.includes(key) ? account : data)[key] = value;
  }
  const record = {
    kind,
    label,
    format: `${kind}-${flat.method}`,
    data,
    account,
    client: flat.client,
    createdAt: flat.obtainedAt,
    refreshedAt: refreshed ? new Date().toISOString() : (flat.refreshedAt ?? null),
    updatedAt: new Date().toISOString(),
  };
  mkdirPrivate(VAULT_DIR);
  writePrivate(vaultFile(kind, label), `${JSON.stringify(record, null, 2)}\n`);
}

// ---------------------------------------------------------------------------
// Evidence

function makeRedactor(secrets, words) {
  const pairs = [
    ...secrets.filter((s) => typeof s === "string" && s.length >= 8).map((s) => [s, "[REDACTED]"]),
    ...words.filter(([w]) => typeof w === "string" && w.length > 0),
    [os.homedir(), "~"],
    [os.hostname(), "<machine>"],
  ].sort((a, b) => b[0].length - a[0].length);
  return (text) => {
    let out = String(text ?? "");
    for (const [needle, replacement] of pairs) out = out.split(needle).join(replacement);
    return out.length > 4000 ? `${out.slice(0, 4000)}…[truncated]` : out;
  };
}

function writeEvidence(name, evidence) {
  fs.mkdirSync(EVIDENCE_DIR, { recursive: true });
  const file = path.join(EVIDENCE_DIR, `${name}-${utcStamp()}.json`);
  fs.writeFileSync(file, `${JSON.stringify(evidence, null, 2)}\n`);
  log(`evidence: ${path.relative(REPO_ROOT, file)}`);
  return file;
}

function tokenFacts(value) {
  return value ? { length: value.length, sha8: sha8(value) } : null;
}

function clientFacts(install) {
  return {
    version: install.version,
    archive: install.archive,
    archiveSha256: install.archiveSha256,
    binarySha256: install.binarySha256,
    reused: install.reused,
  };
}

// ---------------------------------------------------------------------------
// Hidden paste

function promptHidden(question) {
  if (!process.stdin.isTTY) fail("the paste needs an interactive terminal");
  return new Promise((resolve) => {
    process.stderr.write(question);
    const stdin = process.stdin;
    let value = "";
    stdin.setRawMode(true);
    stdin.resume();
    stdin.setEncoding("utf8");
    const onData = (chunk) => {
      for (const ch of chunk) {
        if (ch === "\r" || ch === "\n") {
          stdin.setRawMode(false);
          stdin.pause();
          stdin.off("data", onData);
          process.stderr.write("\n");
          resolve(value.trim());
          return;
        }
        if (ch === "\u0003") {
          stdin.setRawMode(false);
          process.stderr.write("\n");
          process.exit(130);
        }
        if (ch === "\u007f" || ch === "\b") value = value.slice(0, -1);
        else value += ch;
      }
    };
    stdin.on("data", onData);
  });
}

// ---------------------------------------------------------------------------
// Profile writers

function writeGhConfig(profile, extra = {}) {
  writePrivate(
    path.join(profile.gh, "config.yml"),
    `${emitYaml({ version: "1", git_protocol: "https", prompt: "disabled", telemetry: "disabled", ...extra })}\n`,
  );
}

// Access-only GitHub profile: the plain-text oauth_token form `gh auth login
// --insecure-storage` writes, holding only the access token.
function writeGhAccessProfile(profile, account, accessToken) {
  writeGhConfig(profile);
  const hosts = {
    [account.host]: {
      git_protocol: "https",
      user: account.login,
      oauth_token: accessToken,
      users: { [account.login]: { oauth_token: accessToken } },
    },
  };
  writePrivate(path.join(profile.gh, "hosts.yml"), `${emitYaml(hosts)}\n`);
}

// Refresh GitHub profile: gh's refreshable_oauth_token record for the user.
function writeGhRefreshProfile(profile, account, expiresAt) {
  writeGhConfig(profile);
  const r = account.refreshable;
  const record = {
    access_token: account.token,
    refresh_token: r.refreshToken,
    expires_in: r.expiresIn ? String(r.expiresIn) : undefined,
    expires_at: expiresAt,
    refresh_token_expires_in: r.refreshTokenExpiresIn ? String(r.refreshTokenExpiresIn) : undefined,
    refresh_token_expires_at: r.refreshTokenExpiresAt || undefined,
  };
  const hosts = {
    [account.host]: {
      git_protocol: "https",
      user: account.login,
      users: { [account.login]: { refreshable_oauth_token: record } },
    },
  };
  writePrivate(path.join(profile.gh, "hosts.yml"), `${emitYaml(hosts)}\n`);
}

function readGhHost(profile, host) {
  const file = path.join(profile.gh, "hosts.yml");
  if (!fs.existsSync(file)) return null;
  return parseYaml(fs.readFileSync(file, "utf8"))[host] ?? null;
}

const GLAB_GLOBALS = {
  check_update: "false",
  telemetry: "false",
  no_prompt: "true",
  display_hyperlinks: "false",
};

function glabHostBase(account) {
  return {
    api_host: account.apiHost || account.host,
    api_protocol: account.apiProtocol || "https",
    git_protocol: "https",
    user: account.login,
  };
}

// Access-only GitLab profile: the access token in the config file, no refresh token,
// no use_keyring. An OAuth token keeps is_oauth2 so glab sends it as a Bearer token.
function writeGlabAccessProfile(profile, account, accessToken, expiry) {
  const host = { ...glabHostBase(account), token: accessToken };
  if (account.method === "oauth") {
    host.is_oauth2 = "true";
    if (expiry) host.oauth2_expiry_date = expiry;
  }
  writePrivate(
    path.join(profile.glab, "config.yml"),
    `${emitYaml({ ...GLAB_GLOBALS, hosts: { [account.host]: host } })}\n`,
  );
}

function writeGlabRefreshProfile(profile, account, expiry) {
  const host = {
    ...glabHostBase(account),
    token: account.token,
    is_oauth2: "true",
    oauth2_refresh_token: account.refreshToken,
    oauth2_expiry_date: expiry,
    oauth2_issuing_client_id: account.issuingClientId || undefined,
    client_id: account.clientId || undefined,
  };
  writePrivate(
    path.join(profile.glab, "config.yml"),
    `${emitYaml({ ...GLAB_GLOBALS, hosts: { [account.host]: host } })}\n`,
  );
}

function readGlabHost(profile, host) {
  const file = path.join(profile.glab, "config.yml");
  if (!fs.existsSync(file)) return null;
  return parseYaml(fs.readFileSync(file, "utf8")).hosts?.[host] ?? null;
}

function parseJson(text) {
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

// ---------------------------------------------------------------------------
// install

async function commandInstall() {
  const evidence = {
    id: SPIKE_ID,
    kind: "install",
    startedAt: new Date().toISOString(),
    clients: {},
  };
  for (const tool of ["gh", "glab"]) {
    const install = await installTool(tool);
    const profile = makeProfile(`version-${tool}`);
    try {
      const result = runClient(install, ["--version"], {
        env: clientEnv(tool, install, profile),
        cwd: profile.home,
        label: "version",
      });
      const version = result.stdout.split("\n")[0].trim();
      console.log(
        `${tool}: ${version} (${install.reused ? "reused" : "installed"}, sha256 verified)`,
      );
      evidence.clients[tool] = {
        ...clientFacts(install),
        versionOutput: version,
        exitCode: result.exitCode,
      };
      if (result.exitCode !== 0) fail(`${tool} --version exited ${result.exitCode}`);
    } finally {
      removeTree(profile.root);
    }
  }
  return evidence;
}

// ---------------------------------------------------------------------------
// signin

async function signinGithub(label) {
  const install = await installTool("gh");
  const profile = makeProfile("signin-github");
  const evidence = {
    id: SPIKE_ID,
    kind: "signin",
    forge: "github",
    label,
    startedAt: new Date().toISOString(),
    client: clientFacts(install),
  };
  try {
    writeGhConfig(profile);
    const hook = writeBrowserHook(profile);
    const env = clientEnv("gh", install, profile, { GH_BROWSER: hook, BROWSER: hook });
    // stdin is not a terminal, so gh takes its non-interactive device flow: it prints the
    // one-time code and the URL and polls, with no Enter prompt and no git setup prompt.
    const args = [
      "auth",
      "login",
      "--web",
      "--hostname",
      GITHUB_HOST,
      "--git-protocol",
      "https",
      "--insecure-storage",
      "--skip-ssh-key",
      "--expiring=false",
    ];
    evidence.command = `gh ${args.join(" ")}`;
    log("GitHub sign-in: enter the one-time code below at the printed URL, on any machine.");
    const result = spawnSync(install.bin, args, {
      env,
      cwd: profile.home,
      stdio: ["ignore", "inherit", "inherit"],
    });
    evidence.exitCode = result.status;
    if (result.status !== 0) fail(`gh auth login exited ${result.status}`);

    const host = readGhHost(profile, GITHUB_HOST);
    if (!host) fail("gh wrote no hosts.yml entry for github.com (did it use the keyring?)");
    const login = host.user;
    const user = host.users?.[login] ?? {};
    const refreshable = user.refreshable_oauth_token ?? host.refreshable_oauth_token ?? null;
    const token = host.oauth_token || user.oauth_token || refreshable?.access_token;
    evidence.observedFields = {
      host: Object.keys(host),
      user: Object.keys(user),
      refreshable: refreshable ? Object.keys(refreshable) : null,
    };
    if (!login || !token) fail("hosts.yml holds no user or token for github.com");

    const record = {
      kind: "github",
      label,
      host: GITHUB_HOST,
      login,
      method: "device",
      token,
      refreshable: refreshable
        ? {
            refreshToken: refreshable.refresh_token,
            expiresIn: Number(refreshable.expires_in) || null,
            expiresAt: refreshable.expires_at || null,
            refreshTokenExpiresIn: Number(refreshable.refresh_token_expires_in) || null,
            refreshTokenExpiresAt: refreshable.refresh_token_expires_at || null,
          }
        : null,
      obtainedAt: new Date().toISOString(),
      client: { gh: install.version },
    };
    writeVault("github", label, record);
    evidence.vault = {
      file: `vault/github-${label}.json`,
      loginSha8: sha8(login),
      token: tokenFacts(token),
      tokenPrefix: token.split("_")[0],
      refreshable: Boolean(refreshable),
      expiresAt: record.refreshable?.expiresAt ?? null,
    };
    console.log(
      `GitHub account stored: token length ${token.length}, sha8 ${sha8(token)}, ${
        refreshable
          ? `expiring (access token expires ${record.refreshable.expiresAt})`
          : "non-expiring"
      }.`,
    );
  } finally {
    removeTree(profile.root);
    log("sign-in profile deleted");
  }
  evidence.finishedAt = new Date().toISOString();
  return evidence;
}

async function signinGitlab(label, opts) {
  const hostname = String(opts.gitlab).trim().toLowerCase();
  if (!/^[a-z0-9.-]+(:\d+)?$/.test(hostname))
    fail("--gitlab takes a bare host name, e.g. gitlab.example.com");
  const method = opts.pat ? "pat" : opts.device ? "device" : "web";
  const install = await installTool("glab");
  const profile = makeProfile("signin-gitlab");
  const evidence = {
    id: SPIKE_ID,
    kind: "signin",
    forge: "gitlab",
    label,
    method,
    hostSha8: sha8(hostname),
    isGitlabCom: hostname === "gitlab.com",
    startedAt: new Date().toISOString(),
    client: clientFacts(install),
  };
  try {
    let record;
    if (method === "pat") {
      const token = await promptHidden(
        `Paste the GitLab personal access token for ${hostname} (not echoed): `,
      );
      if (!token) fail("no token pasted");
      const account = { host: hostname, method: "pat", login: undefined };
      writeGlabAccessProfile(profile, account, token);
      const env = clientEnv("glab", install, profile);
      const user = runClient(install, ["api", "user", "--hostname", hostname], {
        env,
        cwd: profile.home,
        label: "user",
      });
      const parsed = parseJson(user.stdout);
      if (user.exitCode !== 0 || !parsed?.username) {
        fail(
          `glab api user failed with the pasted token (exit ${user.exitCode}); nothing was stored`,
        );
      }
      const self = runClient(
        install,
        ["api", "personal_access_tokens/self", "--hostname", hostname],
        {
          env,
          cwd: profile.home,
          label: "self",
        },
      );
      const selfInfo = parseJson(self.stdout) ?? {};
      record = {
        kind: "gitlab",
        label,
        host: hostname,
        login: parsed.username,
        method: "pat",
        token,
        expiresAt: selfInfo.expires_at ?? null,
        scopes: selfInfo.scopes ?? null,
      };
      evidence.pat = { expiresAt: record.expiresAt, scopes: record.scopes };
    } else {
      const hook = writeBrowserHook(profile);
      const globals = { ...GLAB_GLOBALS, no_prompt: "false" };
      const hosts = opts["client-id"]
        ? { [hostname]: { client_id: String(opts["client-id"]) } }
        : undefined;
      writePrivate(path.join(profile.glab, "config.yml"), `${emitYaml({ ...globals, hosts })}\n`);
      const env = clientEnv("glab", install, profile, { GLAB_BROWSER: hook, BROWSER: hook });
      const args = [
        "auth",
        "login",
        "--hostname",
        hostname,
        method === "device" ? "--device" : "--web",
        "--insecure-storage",
        "--git-protocol",
        "https",
        "--api-protocol",
        "https",
        "--api-host",
        hostname,
      ];
      evidence.command = `glab ${args.join(" ").replace(hostname, "<host>").replace(hostname, "<host>")}`;
      if (method === "web") {
        log(
          "GitLab sign-in: open the printed URL in a browser on THIS machine; it returns to http://localhost:7171.",
        );
      } else {
        log("GitLab sign-in: open the printed URL on any machine and enter the code glab shows.");
      }
      const result = spawnSync(install.bin, args, { env, cwd: profile.home, stdio: "inherit" });
      evidence.exitCode = result.status;
      if (result.status !== 0) fail(`glab auth login exited ${result.status}`);
      const host = readGlabHost(profile, hostname);
      if (!host) fail("glab wrote no config entry for the host");
      evidence.observedFields = Object.keys(host);
      if (host.use_keyring === "true")
        fail("glab stored the token in the keyring despite --insecure-storage");
      if (host.is_oauth2 !== "true" || !host.token || !host.oauth2_refresh_token) {
        fail("glab's config holds no OAuth token pair for the host");
      }
      record = {
        kind: "gitlab",
        label,
        host: hostname,
        apiHost: host.api_host || hostname,
        apiProtocol: host.api_protocol || "https",
        login: host.user,
        method: "oauth",
        flow: method,
        token: host.token,
        refreshToken: host.oauth2_refresh_token,
        expiry: host.oauth2_expiry_date,
        issuingClientId: host.oauth2_issuing_client_id || null,
        clientId: host.client_id || null,
      };
      evidence.oauth = {
        flow: method,
        expiry: record.expiry,
        refreshToken: tokenFacts(record.refreshToken),
        issuingClientIdPresent: Boolean(record.issuingClientId),
        clientIdConfigured: Boolean(record.clientId),
      };
    }
    record.obtainedAt = new Date().toISOString();
    record.client = { glab: install.version };
    writeVault("gitlab", label, record);
    evidence.vault = {
      file: `vault/gitlab-${label}.json`,
      loginSha8: record.login ? sha8(record.login) : null,
      token: tokenFacts(record.token),
    };
    console.log(
      `GitLab account stored (${record.method}): token length ${record.token.length}, sha8 ${sha8(record.token)}${
        record.expiry
          ? `, access token expires ${record.expiry}`
          : record.expiresAt
            ? `, expires ${record.expiresAt}`
            : ""
      }.`,
    );
  } finally {
    removeTree(profile.root);
    log("sign-in profile deleted");
  }
  evidence.finishedAt = new Date().toISOString();
  return evidence;
}

// ---------------------------------------------------------------------------
// run

function recordCommand(steps, redact, name, result, extra = {}) {
  const step = {
    name,
    exitCode: result.exitCode,
    signal: result.signal,
    timedOut: result.timedOut,
    ms: result.ms,
    ...extra,
    trace: result.trace?.available
      ? {
          ...result.trace,
          unixConnects: result.trace.unixConnects.map((c) => ({ ...c, path: redact(c.path) })),
        }
      : (result.trace ?? { available: false, reason: "not traced" }),
  };
  if (result.exitCode !== 0) {
    step.stderr = redact(result.stderr);
    step.stdout = redact(result.stdout);
  }
  steps.push(step);
  return step;
}

function noBusUse(step) {
  return (
    step.trace.available &&
    step.trace.busConnects === 0 &&
    step.trace.dbusExecs === 0 &&
    step.runtimeDirEntries.length === 0
  );
}

async function commandRun(opts) {
  const label = validLabel(opts.label ?? "default");
  const only = opts.only ?? null;
  if (only && !["github", "gitlab"].includes(only)) fail("--only takes github or gitlab");
  const traceVersion = opts["no-strace"] ? null : straceVersion();
  const trace = Boolean(traceVersion);

  const github = only === "gitlab" ? null : readVault("github", label);
  const gitlab = only === "github" ? null : readVault("gitlab", label);
  const secrets = [];
  const remember = (...values) => secrets.push(...values.filter(Boolean));
  remember(github?.token, github?.refreshable?.refreshToken, gitlab?.token, gitlab?.refreshToken);
  const words = [];
  if (github?.login) words.push([github.login, "<github-login>"]);
  if (gitlab?.login) words.push([gitlab.login, "<gitlab-login>"]);
  if (gitlab?.host && gitlab.host !== "gitlab.com") words.push([gitlab.host, "<gitlab-host>"]);
  if (gitlab?.apiHost && gitlab.apiHost !== gitlab.host)
    words.push([gitlab.apiHost, "<gitlab-api-host>"]);
  const redact = (text) => makeRedactor(secrets, words)(text);

  const installs = {};
  // gh is installed even for `--only gitlab`: it runs the strace positive control.
  installs.gh = await installTool("gh");
  if (only !== "github") installs.glab = await installTool("glab");

  const evidence = {
    id: SPIKE_ID,
    kind: "run",
    plan: ".noli-prototype/PORT-PLAN.md section 15 (S4), section 7 items 2-5",
    startedAt: new Date().toISOString(),
    platform: {
      os: process.platform,
      arch: process.arch,
      kernel: os.release(),
      node: process.version,
    },
    clients: Object.fromEntries(
      Object.entries(installs).map(([tool, install]) => [tool, clientFacts(install)]),
    ),
    strace: traceVersion ? { path: STRACE, version: traceVersion } : { available: false },
    environment: {
      built: "from scratch per profile",
      inherited: ["USER", "LOGNAME", "TERM"],
      dbusSessionBusAddress:
        "not inherited; set to unix:path=$XDG_RUNTIME_DIR/bus (dead socket in the private runtime dir) because unset lets godbus fall back to /run/user/<uid>/bus",
      xdgRuntimeDir: "empty private directory per profile",
      path: "<client bin dir>:/usr/bin:/bin",
      clientSwitches: Object.fromEntries(
        Object.entries(CLIENT_ENV).map(([tool, env]) => [tool, Object.keys(env)]),
      ),
    },
    accounts: {},
    steps: [],
    observations: {},
    criteria: [],
  };
  const steps = evidence.steps;
  const profiles = [];
  const newProfile = (name) => {
    const profile = makeProfile(name);
    profiles.push(profile);
    return profile;
  };

  // Run one client command in a profile and record it, with runtime-dir check.
  const exec = (tool, profile, name, args) => {
    const env = clientEnv(tool, installs[tool], profile);
    const before = runtimeDirEntries(profile);
    const result = runClient(installs[tool], args, {
      env,
      cwd: profile.home,
      traceDir: trace ? profile.traces : null,
      label: name.replace(/\W+/g, "-"),
    });
    const after = runtimeDirEntries(profile);
    const step = recordCommand(steps, redact, name, result, {
      runtimeDirEntries: after.filter((entry) => !before.includes(entry)),
    });
    return { result, step };
  };

  try {
    // --- strace positive control ---------------------------------------------
    // C1 rests on the absence of bus connects, so first prove the trace would see one:
    // gh's http_unix_socket setting makes it connect to a socket named like a session
    // bus inside the private runtime directory. Not counted as a step.
    if (trace) {
      const profile = newProfile("strace-control");
      // gh refuses to send a request without a token; a placeholder gets it to dial.
      writeGhAccessProfile(
        profile,
        { host: GITHUB_HOST, login: "strace-control" },
        "strace-control-placeholder",
      );
      writeGhConfig(profile, { http_unix_socket: path.join(profile.runtime, "bus") });
      const result = runClient(installs.gh, ["api", "meta"], {
        env: clientEnv("gh", installs.gh, profile),
        cwd: profile.home,
        traceDir: profile.traces,
        label: "strace-control",
      });
      evidence.strace.control = {
        command: "gh api meta with http_unix_socket=$XDG_RUNTIME_DIR/bus",
        exitCode: result.exitCode,
        busConnectDetected: result.trace.available && result.trace.busConnects > 0,
        unixConnects: (result.trace.unixConnects ?? []).map((c) => ({
          ...c,
          path: redact(c.path),
        })),
      };
    }

    // --- GitHub ---------------------------------------------------------------
    if (only !== "gitlab") {
      evidence.accounts.github = github
        ? {
            label,
            method: github.method,
            loginSha8: sha8(github.login),
            token: tokenFacts(github.token),
            refreshable: Boolean(github.refreshable),
            expiresAt: github.refreshable?.expiresAt ?? null,
            obtainedAt: github.obtainedAt,
          }
        : { missing: `vault/github-${label}.json` };
    }
    let githubAccessOk = null;
    const githubAccessSteps = [];
    if (github) {
      // An expiring GitHub token goes through a forced refresh first, as GitLab does below.
      if (github.refreshable?.refreshToken) {
        const profile = newProfile("gh-refresh");
        const before = {
          access: sha8(github.token),
          refresh: sha8(github.refreshable.refreshToken),
        };
        writeGhRefreshProfile(profile, github, new Date(Date.now() - 3_600_000).toISOString());
        const { result, step } = exec(
          "gh",
          profile,
          "github refresh profile: gh api user (expiry forced past)",
          ["api", "user", "--hostname", github.host],
        );
        const host = readGhHost(profile, github.host);
        const rec = host?.users?.[github.login]?.refreshable_oauth_token;
        if (result.exitCode === 0 && rec?.access_token) {
          remember(rec.access_token, rec.refresh_token);
          github.token = rec.access_token;
          github.refreshable = {
            ...github.refreshable,
            refreshToken: rec.refresh_token,
            expiresAt: rec.expires_at ?? null,
            refreshTokenExpiresAt:
              rec.refresh_token_expires_at ?? github.refreshable.refreshTokenExpiresAt,
          };
          writeVault("github", label, github, { refreshed: true });
        }
        evidence.observations.githubRefresh = {
          exitCode: result.exitCode,
          accessRotated: rec?.access_token ? sha8(rec.access_token) !== before.access : false,
          refreshRotated: rec?.refresh_token ? sha8(rec.refresh_token) !== before.refresh : false,
          newExpiresAt: rec?.expires_at ?? null,
          noBusUse: noBusUse(step),
        };
      }
      const profile = newProfile("gh-access");
      writeGhAccessProfile(profile, github, github.token);
      const mode = fs.statSync(path.join(profile.gh, "hosts.yml")).mode & 0o777;
      const user = exec("gh", profile, "github access-only: gh api user", [
        "api",
        "user",
        "--hostname",
        github.host,
      ]);
      user.step.loginMatches = parseJson(user.result.stdout)?.login === github.login;
      const status = exec("gh", profile, "github access-only: gh auth status", [
        "auth",
        "status",
        "--hostname",
        github.host,
      ]);
      if (status.result.exitCode === 0)
        status.step.output = redact(`${status.result.stdout}${status.result.stderr}`);
      githubAccessSteps.push(user.step, status.step);
      githubAccessOk =
        user.result.exitCode === 0 && user.step.loginMatches && status.result.exitCode === 0;
      evidence.accounts.github.accessProfile = {
        hostsYmlMode: mode.toString(8),
        keyringConfigured: false,
      };
    }

    // --- GitLab ---------------------------------------------------------------
    if (only !== "github") {
      evidence.accounts.gitlab = gitlab
        ? {
            label,
            method: gitlab.method,
            flow: gitlab.flow ?? null,
            hostSha8: sha8(gitlab.host),
            isGitlabCom: gitlab.host === "gitlab.com",
            loginSha8: sha8(gitlab.login),
            token: tokenFacts(gitlab.token),
            refreshToken: tokenFacts(gitlab.refreshToken),
            expiry: gitlab.expiry ?? gitlab.expiresAt ?? null,
            obtainedAt: gitlab.obtainedAt,
          }
        : { missing: `vault/gitlab-${label}.json` };
    }

    // One refresh in a profile holding the refresh token; writes the rotated pair back
    // to the vault before anything else happens.
    const refreshGitlab = (name, expiry) => {
      const profile = newProfile("glab-refresh");
      const before = { token: gitlab.token, refresh: gitlab.refreshToken, expiry: gitlab.expiry };
      writeGlabRefreshProfile(profile, gitlab, expiry);
      const { result, step } = exec("glab", profile, name, [
        "api",
        "user",
        "--hostname",
        gitlab.host,
      ]);
      const host = readGlabHost(profile, gitlab.host) ?? {};
      remember(host.token, host.oauth2_refresh_token);
      const rotatedAccess = Boolean(host.token) && host.token !== before.token;
      const rotatedRefresh =
        Boolean(host.oauth2_refresh_token) && host.oauth2_refresh_token !== before.refresh;
      if (rotatedAccess || rotatedRefresh) {
        gitlab.token = host.token || gitlab.token;
        gitlab.refreshToken = host.oauth2_refresh_token || gitlab.refreshToken;
        gitlab.expiry = host.oauth2_expiry_date || gitlab.expiry;
        if (host.oauth2_issuing_client_id) gitlab.issuingClientId = host.oauth2_issuing_client_id;
        writeVault("gitlab", label, gitlab, { refreshed: true });
      }
      const newExpiry = host.oauth2_expiry_date ? new Date(host.oauth2_expiry_date) : null;
      const observed = {
        exitCode: result.exitCode,
        loginMatches: parseJson(result.stdout)?.username === gitlab.login,
        storedExpiryBefore: expiry,
        before: { access: tokenFacts(before.token), refresh: tokenFacts(before.refresh) },
        after: { access: tokenFacts(host.token), refresh: tokenFacts(host.oauth2_refresh_token) },
        accessRotated: rotatedAccess,
        refreshRotated: rotatedRefresh,
        newExpiry: host.oauth2_expiry_date ?? null,
        newLifetimeSeconds: newExpiry
          ? Math.round((newExpiry.getTime() - Date.now()) / 1000)
          : null,
        refreshTokenCleared: !host.oauth2_refresh_token,
        noBusUse: noBusUse(step),
      };
      step.refresh = observed;
      return { observed, oldAccessToken: before.token };
    };

    const gitlabAccess = (name, token, expiry) => {
      const profile = newProfile("glab-access");
      writeGlabAccessProfile(profile, gitlab, token, expiry);
      const mode = fs.statSync(path.join(profile.glab, "config.yml")).mode & 0o777;
      const user = exec("glab", profile, `${name}: glab api user`, [
        "api",
        "user",
        "--hostname",
        gitlab.host,
      ]);
      user.step.loginMatches = parseJson(user.result.stdout)?.username === gitlab.login;
      return { user, mode, profile };
    };

    let gitlabAccessOk = null;
    const gitlabAccessSteps = [];
    let refreshCriterion = { pass: null, detail: "no GitLab account in the vault" };
    if (gitlab) {
      const isOauth = gitlab.method === "oauth";
      // An OAuth access token lasts about two hours; refresh first when the stored one is spent.
      if (isOauth && (!gitlab.expiry || new Date(gitlab.expiry).getTime() < Date.now() + 120_000)) {
        evidence.observations.gitlabPreRefresh = refreshGitlab(
          "gitlab refresh profile: glab api user (stored token already expired)",
          gitlab.expiry || new Date(Date.now() - 3_600_000).toISOString(),
        ).observed;
      }

      const access = gitlabAccess("gitlab access-only", gitlab.token, gitlab.expiry);
      const status = exec("glab", access.profile, "gitlab access-only: glab auth status", [
        "auth",
        "status",
        "--hostname",
        gitlab.host,
      ]);
      if (status.result.exitCode === 0)
        status.step.output = redact(`${status.result.stdout}${status.result.stderr}`);
      gitlabAccessSteps.push(access.user.step, status.step);
      gitlabAccessOk =
        access.user.result.exitCode === 0 &&
        access.user.step.loginMatches &&
        status.result.exitCode === 0;
      evidence.accounts.gitlab.accessProfile = {
        configYmlMode: access.mode.toString(8),
        keyringConfigured: false,
      };

      if (gitlab.method === "pat") {
        const self = exec(
          "glab",
          access.profile,
          "gitlab access-only: glab api personal_access_tokens/self",
          ["api", "personal_access_tokens/self", "--hostname", gitlab.host],
        );
        const info = parseJson(self.result.stdout) ?? {};
        evidence.observations.gitlabPat = {
          expiresAt: info.expires_at ?? null,
          scopes: info.scopes ?? null,
          active: info.active ?? null,
        };
      }

      if (isOauth) {
        const { observed, oldAccessToken } = refreshGitlab(
          "gitlab refresh profile: glab api user (expiry forced past)",
          new Date(Date.now() - 3_600_000).toISOString(),
        );
        evidence.observations.gitlabRefresh = observed;
        // Observation: does the pre-rotation access token still work anywhere it was copied?
        const stale = gitlabAccess(
          "gitlab access-only with the pre-rotation token",
          oldAccessToken,
          undefined,
        );
        evidence.observations.gitlabOldAccessTokenAcceptedAfterRefresh =
          stale.user.result.exitCode === 0 && stale.user.step.loginMatches;
        // The rotated access token written into a fresh access-only profile.
        const rotated = gitlabAccess(
          "gitlab access-only with the rotated token",
          gitlab.token,
          gitlab.expiry,
        );
        const rotatedOk = rotated.user.result.exitCode === 0 && rotated.user.step.loginMatches;
        const futureExpiry = observed.newExpiry
          ? new Date(observed.newExpiry).getTime() > Date.now()
          : false;
        refreshCriterion = {
          pass:
            observed.exitCode === 0 &&
            observed.accessRotated &&
            observed.refreshRotated &&
            futureExpiry &&
            rotatedOk,
          detail: {
            refreshExit: observed.exitCode,
            accessRotated: observed.accessRotated,
            refreshRotated: observed.refreshRotated,
            newExpiry: observed.newExpiry,
            newExpiryInFuture: futureExpiry,
            accessOnlyWorksWithRotatedToken: rotatedOk,
          },
        };
      } else {
        refreshCriterion = {
          pass: null,
          detail:
            "not applicable: the GitLab account is a personal access token; sign in with --web or --device to test",
        };
      }
    }

    // --- Criteria -------------------------------------------------------------
    const allSteps = steps;
    const traced = allSteps.every((step) => step.trace.available);
    const busFree = allSteps.every(
      (step) => step.trace.busConnects === 0 && step.trace.dbusExecs === 0,
    );
    const runtimeEmpty = allSteps.every((step) => step.runtimeDirEntries.length === 0);
    const controlSeen = evidence.strace.control?.busConnectDetected === true;
    evidence.criteria.push({
      id: "C1",
      criterion: "No keyring or D-Bus use",
      pass: !trace ? null : controlSeen && traced && busFree && runtimeEmpty && allSteps.length > 0,
      detail: {
        traced: trace ? traced : "strace unavailable; unverified",
        straceControlDetectedBusConnect: trace ? controlSeen : null,
        commands: allSteps.length,
        busConnects: allSteps.filter((s) => s.trace.busConnects > 0).map((s) => s.name),
        realBusReached: allSteps.filter((s) => s.trace.realBusConnects > 0).map((s) => s.name),
        dbusExecs: allSteps.filter((s) => s.trace.dbusExecs > 0).map((s) => s.name),
        runtimeDirWrites: allSteps.filter((s) => s.runtimeDirEntries.length > 0).map((s) => s.name),
      },
    });
    const accessDetail = {
      github: github
        ? {
            ok: githubAccessOk,
            steps: githubAccessSteps.map((s) => ({ name: s.name, exitCode: s.exitCode })),
          }
        : "missing",
      gitlab: gitlab
        ? {
            ok: gitlabAccessOk,
            steps: gitlabAccessSteps.map((s) => ({ name: s.name, exitCode: s.exitCode })),
          }
        : "missing",
    };
    const wanted = [
      only !== "gitlab" ? githubAccessOk : true,
      only !== "github" ? gitlabAccessOk : true,
    ];
    evidence.criteria.push({
      id: "C2",
      criterion: "The access-only profile works",
      pass: wanted.every((v) => v === true),
      detail: accessDetail,
    });
    if (only !== "github") {
      evidence.criteria.push({
        id: "C3",
        criterion: "The refresh profile rotates the GitLab token",
        ...refreshCriterion,
      });
    }
  } finally {
    for (const profile of profiles) removeTree(profile.root);
  }
  evidence.finishedAt = new Date().toISOString();
  evidence.result = evidence.criteria.every((c) => c.pass === true) ? "pass" : "fail";
  return evidence;
}

// ---------------------------------------------------------------------------

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const [command] = opts._;
  mkdirPrivate(SPIKES_HOME);
  if (command === "install") {
    writeEvidence(`${SPIKE_ID}-install`, await commandInstall());
    return 0;
  }
  if (command === "signin") {
    const label = validLabel(opts.label ?? "default");
    if (opts.github && opts.gitlab) fail("sign in to one forge at a time");
    let evidence;
    if (opts.github) evidence = await signinGithub(label);
    else if (opts.gitlab) evidence = await signinGitlab(label, opts);
    else fail("signin needs --github or --gitlab <host>");
    writeEvidence(`${SPIKE_ID}-signin`, evidence);
    return 0;
  }
  if (command === "run") {
    const evidence = await commandRun(opts);
    writeEvidence(SPIKE_ID, evidence);
    for (const criterion of evidence.criteria) {
      console.log(
        `${criterion.id} ${criterion.pass === true ? "PASS" : criterion.pass === null ? "N/A " : "FAIL"} ${criterion.criterion}`,
      );
    }
    return evidence.result === "pass" ? 0 : 1;
  }
  console.error(
    "usage: node s4-forge.mjs install | signin --github | signin --gitlab <host> [--pat|--web|--device] [--client-id <id>] | run [--only github|gitlab] [--no-strace]   (all take --label <name>)",
  );
  return 2;
}

process.exitCode = await main();
