#!/usr/bin/env node
// Spike S9, second machine (port plan, section 15): does an Antigravity token file
// exported on another machine run on this Mac, with nothing put in the OS keychain?
//
// Self-contained: copy this one file to the Mac (Apple silicon), with the token file that
// `s9-antigravity.mjs --export <file>` wrote on the Linux machine. Node 26, no packages.
//
// What it does:
//   1. installs the pinned Antigravity client for darwin-arm64 into
//      ~/.cache/noli-s9/tools/antigravity/<version>/ (SHA-512 checked), or reuses it
//   2. writes the token file into a fresh private profile (its own HOME, no ambient Google
//      or Antigravity variables, file token storage forced, updater off)
//   3. runs `antigravity usage --json` and one print-mode prompt in that profile
//   4. checks the login keychain: its file's modification time, and whether any of the item
//      names the client might use exists, before and after (presence only, never a secret)
//   5. prints one line of JSON to paste back, then deletes the profile
//
// Run on the Mac:
//   node s9-second-machine.mjs /path/to/antigravity-token.json
// Then delete the token file.
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { chmod, mkdir, readFile, readdir, rm, stat, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

const VERSION = "1.5.29";
const PAYLOAD = {
  url: "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.29-4984632496750592/darwin-arm/cli_mac_arm64.tar.gz",
  sha512:
    "262f2eaadd97abf27d27a313240c83a05179ea1904c85ab9454d8c0da13ec4ff5dc40d7d1e0ce7ea158805c8c1c5c6ac57b57361199d11f4ece618b23da590b5",
};
// Item names checked for presence only. The client's real name, if it used the
// keychain, is not documented; the file's modification time catches any write.
const KEYCHAIN_SERVICES = [
  "antigravity",
  "Antigravity",
  "antigravity-cli",
  "antigravity-oauth-token",
  "gemini-cli-oauth",
  "agy",
];

const result = {
  spike: "S9-second-machine",
  version: VERSION,
  platform: `${process.platform}-${process.arch}`,
  at: new Date().toISOString(),
};
const finish = (code) => {
  console.log(JSON.stringify(result));
  process.exit(code);
};
const hash8 = (value) => createHash("sha256").update(value).digest("hex").slice(0, 8);
const classify = (text) => {
  const t = String(text).toLowerCase();
  if (/expired|invalid_grant/.test(t)) return "auth_expired";
  if (/authentication|sign in|not signed|unauthori[sz]ed|\b401\b/.test(t)) return "auth_invalid";
  if (/\b429\b|quota|resource_exhausted|rate.?limit/.test(t)) return "rate_limited";
  if (/eligib|verif/.test(t)) return "verification_required";
  return t.trim() ? "other" : "none";
};

function run(command, args, { env, cwd, timeout = 180000 } = {}) {
  return new Promise((resolve) => {
    const started = performance.now();
    const child = spawn(command, args, { env, cwd, stdio: ["ignore", "pipe", "pipe"] });
    let stdout = "",
      stderr = "";
    const timer = setTimeout(() => child.kill("SIGKILL"), timeout);
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
    });
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    child.on("error", () => {});
    child.on("close", (code) => {
      clearTimeout(timer);
      resolve({ code, stdout, stderr, ms: Math.round(performance.now() - started) });
    });
  });
}

async function keychain() {
  const file = path.join(os.homedir(), "Library", "Keychains", "login.keychain-db");
  const state = {
    loginKeychainMtime: existsSync(file) ? (await stat(file)).mtimeMs : null,
    items: {},
  };
  for (const service of KEYCHAIN_SERVICES) {
    const probe = await run("/usr/bin/security", ["find-generic-password", "-s", service], {
      env: { PATH: "/usr/bin:/bin", HOME: os.homedir() },
      timeout: 10000,
    });
    state.items[service] =
      probe.code === 0 ? "present" : probe.code === 44 ? "absent" : `exit ${probe.code}`;
  }
  return state;
}

if (process.platform !== "darwin" || process.arch !== "arm64") {
  result.error = "run this on an Apple-silicon Mac";
  finish(2);
}
const tokenPath = process.argv[2];
if (!tokenPath || !existsSync(tokenPath)) {
  result.error = "usage: node s9-second-machine.mjs <token-file>";
  finish(2);
}
const token = JSON.parse(await readFile(tokenPath, "utf8"));
if (typeof token?.token?.access_token !== "string") {
  result.error = "not an Antigravity token file";
  finish(2);
}
result.token = {
  hasRefreshToken: !!token.token.refresh_token,
  expiry: token.token.expiry,
  minutesLeft: Math.round((Date.parse(token.token.expiry) - Date.now()) / 60000),
};
if (result.token.minutesLeft < 2) {
  result.error = "the token has expired: export a new one";
  finish(2);
}

// 1. Install.
const cache = path.join(os.homedir(), ".cache", "noli-s9");
const toolDir = path.join(cache, "tools", "antigravity", VERSION);
const bin = path.join(toolDir, "antigravity");
if (!existsSync(bin)) {
  await rm(toolDir, { recursive: true, force: true });
  await mkdir(toolDir, { recursive: true, mode: 0o700 });
  const response = await fetch(PAYLOAD.url);
  if (!response.ok) {
    result.error = `download failed ${response.status}`;
    finish(1);
  }
  const buffer = Buffer.from(await response.arrayBuffer());
  if (createHash("sha512").update(buffer).digest("hex") !== PAYLOAD.sha512) {
    result.error = "SHA-512 mismatch";
    finish(1);
  }
  const archive = path.join(toolDir, ".payload.tgz");
  await writeFile(archive, buffer, { mode: 0o600 });
  const untar = await run("/usr/bin/tar", ["-xzf", archive, "-C", toolDir], {
    env: { PATH: "/usr/bin:/bin" },
  });
  await rm(archive, { force: true });
  if (untar.code !== 0 || !existsSync(bin)) {
    result.error = "extraction failed";
    finish(1);
  }
}

// 2. Fresh profile, built from scratch.
const home = path.join(cache, `profile-${Date.now()}`);
const work = path.join(home, "work");
const tokenFile = path.join(home, ".gemini", "antigravity-cli", "antigravity-oauth-token");
for (const dir of [
  home,
  work,
  path.dirname(tokenFile),
  path.join(home, "tmp"),
  path.join(home, ".config"),
  path.join(home, ".cache"),
  path.join(home, ".local", "share"),
]) {
  await mkdir(dir, { recursive: true, mode: 0o700 });
}
const tokenText = JSON.stringify({ ...token, token: { ...token.token, refresh_token: undefined } });
await writeFile(tokenFile, tokenText, { mode: 0o600 });
await chmod(tokenFile, 0o600);
const env = {
  HOME: home,
  USER: os.userInfo().username,
  LOGNAME: os.userInfo().username,
  PATH: `${toolDir}:/usr/bin:/bin`,
  TMPDIR: path.join(home, "tmp"),
  XDG_CONFIG_HOME: path.join(home, ".config"),
  XDG_CACHE_HOME: path.join(home, ".cache"),
  XDG_DATA_HOME: path.join(home, ".local", "share"),
  LANG: process.env.LANG || "en_US.UTF-8",
  TERM: "dumb",
  NO_COLOR: "1",
  AGY_CLI_FORCE_FILE_TOKEN_STORAGE: "1",
  AGY_CLI_DISABLE_AUTO_UPDATE: "true",
  AGY_CLI_MODEL_API_MAX_RETRIES: "0",
};

try {
  const before = await keychain();
  result.clientVersion = (
    await run(bin, ["--version"], { env, cwd: work, timeout: 30000 })
  ).stdout.trim();

  // 3. Quota read and one prompt.
  const usage = await run(bin, ["usage", "--json"], { env, cwd: work, timeout: 60000 });
  let groups = null;
  try {
    const value = JSON.parse(usage.stdout);
    if (value?.status === "SUCCESS")
      groups = (value.command?.data?.groups ?? []).map((g) => g.name);
  } catch {
    /* not JSON */
  }
  result.usage = {
    ok: !!groups,
    exitCode: usage.code,
    groups,
    errorClass: groups ? "none" : classify(usage.stderr),
  };
  const prompt = await run(
    bin,
    [
      "-p",
      "Reply with the single word OK.",
      "--output-format",
      "json",
      "--dangerously-skip-permissions",
    ],
    { env, cwd: work },
  );
  let reply = null;
  try {
    reply = JSON.parse(prompt.stdout.trim().split("\n").pop());
  } catch {
    /* not JSON */
  }
  const body = reply?.result ?? reply;
  const ok = prompt.code === 0 && body?.status !== "ERROR";
  result.prompt = {
    ok,
    exitCode: prompt.code,
    ms: prompt.ms,
    status: body?.status ?? null,
    errorClass: ok ? "none" : classify(`${body?.error ?? ""} ${prompt.stderr}`),
  };

  // 4. Keychain and token file.
  const after = await keychain();
  const newItems = Object.keys(after.items).filter(
    (service) => after.items[service] === "present" && before.items[service] !== "present",
  );
  result.keychain = {
    loginKeychainModified: before.loginKeychainMtime !== after.loginKeychainMtime,
    newItems,
    note: "a modified login keychain can be another app; newItems names the client",
  };
  const now = await readFile(tokenFile, "utf8").catch(() => null);
  result.tokenFile = {
    present: now !== null,
    rewritten: now !== tokenText,
    sha8Before: hash8(tokenText),
    sha8After: now === null ? null : hash8(now),
  };
  result.profileFiles = (await readdir(path.join(home, ".gemini"), { recursive: true }))
    .map(String)
    .filter((n) => !n.includes("conversations/"))
    .sort();
  result.pass =
    result.usage.ok && result.prompt.ok && newItems.length === 0 && result.tokenFile.present;
} finally {
  await rm(home, { recursive: true, force: true });
}
finish(result.pass ? 0 : 1);
