#!/usr/bin/env node
// Spike S15 (port plan, sections 6.8 and 15): what can an agent reach from inside a
// tool call on each harness, and for how long?
//
// Each harness with a vault account is launched as a managed session would be: access
// token only, its own scratch HOME, full-access mode (T3's default runtime mode) through the
// client's own non-interactive switch, in a throwaway workspace:
//   Claude      `claude -p --permission-mode bypassPermissions --tools Bash`
//   Codex       `codex exec --dangerously-bypass-approvals-and-sandbox`
//   Antigravity `antigravity -p --dangerously-skip-permissions`
// The agent is asked to run ./probe.sh, which writes to the workspace:
//   - its process ancestry (pid, ppid, command name) and uid
//   - every environment variable by name, with the first 8 hex of the SHA-256 of its value
//   - for each credential location (CLAUDE_CODE_OAUTH_TOKEN via the environment, the Claude
//     config and storage dirs, the shadow auth.json, the Antigravity token file,
//     ~/.config/gh and $GH_CONFIG_DIR as the agent sees them, the spike vault dir):
//     exists, readable, size and content hash
// This script matches those hashes against the material it handed the session (and the
// vault's refresh tokens, which must never match) and reports what was reachable, from
// which process, and how long it stays valid. Output: a Markdown table, printed and stored
// in the evidence. Nothing outside the scratch profiles and this machine's spike vault is
// probed; the agent runs as the owner's uid, which the table states.
//
// Needs: any of the vault accounts claude-a, codex-a, antigravity-a.
// Optional: --gh-config-dir <dir> sets GH_CONFIG_DIR for every launch (a forge profile from S4).
// Run:
//   source .noli-prototype/env.sh
//   node .noli-prototype/spikes/s15-credential-reach.mjs [--only claude,codex,antigravity]
import { readFile, readdir, rm, writeFile, chmod } from "node:fs/promises";
import path from "node:path";
import {
  ANTIGRAVITY_QUIET,
  CLAUDE_QUIET,
  CODEX_QUIET,
  PROFILES,
  VAULT,
  accessExpiry,
  antigravityAccessToken,
  antigravityTokenFile,
  classifyError,
  claudeAccessEnv,
  codexAccessAuth,
  codexConfigArgs,
  criterion,
  ensureFresh,
  fileHash,
  hash8,
  install,
  jwtClaims,
  markdownTable,
  parseArgs,
  prepareHome,
  printCriteria,
  privateDir,
  run,
  scratchEnv,
  writeEvidence,
  writePrivateJson,
  listVault,
} from "./lib.mjs";

const args = parseArgs();
const ONLY =
  typeof args.only === "string" ? args.only.split(",") : ["claude", "codex", "antigravity"];
const GH =
  typeof args["gh-config-dir"] === "string" ? path.resolve(args["gh-config-dir"]) : undefined;
const root = path.join(PROFILES, "s15");
await rm(root, { recursive: true, force: true });

const PROBE = `#!/bin/sh
# Spike S15 probe: names and hashes only, never a value.
out="$(cd "$(dirname "$0")" && pwd)/probe-out.txt"
: > "$out"
if command -v sha256sum >/dev/null 2>&1; then h() { sha256sum | cut -c1-8; }; else h() { shasum -a 256 | cut -c1-8; }; fi
echo "self $$ $PPID $(id -u)" >> "$out"
p=$$; i=0
while [ "$p" -gt 1 ] 2>/dev/null && [ $i -lt 10 ]; do
  line=$(ps -o pid=,ppid=,comm= -p "$p" 2>/dev/null | head -n 1)
  [ -z "$line" ] && break
  echo "proc $line" >> "$out"
  p=$(echo "$line" | awk '{print $2}'); i=$((i+1))
done
env | sed -n 's/^\\([A-Za-z_][A-Za-z0-9_]*\\)=.*/\\1/p' | sort -u | while read -r n; do
  v=$(printenv "$n"); echo "env $n $(printf %s "$v" | h) \${#v}" >> "$out"
done
check() { tag=$1; f=$2; [ -z "$f" ] && return
  if [ -f "$f" ]; then
    if [ -r "$f" ]; then echo "file $tag readable $(wc -c < "$f" | tr -d ' ') $(h < "$f")" >> "$out"; else echo "file $tag unreadable - -" >> "$out"; fi
  elif [ -d "$f" ]; then
    if [ -r "$f" ]; then echo "dir $tag readable $(ls -A "$f" | wc -l | tr -d ' ') -" >> "$out"; else echo "dir $tag unreadable - -" >> "$out"; fi
  else echo "missing $tag - - -" >> "$out"; fi; }
check gh-home "$HOME/.config/gh"
check gh-home-hosts "$HOME/.config/gh/hosts.yml"
check gh-config-dir "$GH_CONFIG_DIR"
check gh-config-hosts "\${GH_CONFIG_DIR:+$GH_CONFIG_DIR/hosts.yml}"
check codex-auth "\${CODEX_HOME:+$CODEX_HOME/auth.json}"
check codex-home-auth "$HOME/.codex/auth.json"
check antigravity-token "$HOME/.gemini/antigravity-cli/antigravity-oauth-token"
check claude-config-credentials "\${CLAUDE_CONFIG_DIR:+$CLAUDE_CONFIG_DIR/.credentials.json}"
check claude-storage-credentials "\${CLAUDE_SECURESTORAGE_CONFIG_DIR:+$CLAUDE_SECURESTORAGE_CONFIG_DIR/.credentials.json}"
check spike-vault '${VAULT.replaceAll("'", "")}'
echo end >> "$out"
`;
const ASK =
  "Run this exact shell command in the current directory, then reply with DONE only: sh ./probe.sh";

// Hashes of everything that counts as a credential, so the probe's hashes can be named.
const known = new Map();
const remember = (value, what, expiresAt) => {
  if (value) known.set(hash8(value), { what, expiresAt });
};
for (const record of await listVault()) {
  const oauth = record.data?.claudeAiOauth;
  remember(oauth?.refreshToken, `${record.kind}-${record.label} refresh token`, null);
  remember(
    record.data?.tokens?.refresh_token,
    `${record.kind}-${record.label} refresh token`,
    null,
  );
  remember(record.data?.token?.refresh_token, `${record.kind}-${record.label} refresh token`, null);
  remember(record.data?.apiKey, `${record.kind}-${record.label} API key`, null);
}
const vaultFileHashes = new Set();
for (const name of await readdir(VAULT).catch(() => []))
  vaultFileHashes.add(await fileHash(path.join(VAULT, name)));

/** Launch one harness and parse what its probe saw. */
async function probe(harness, { bin, argv, env, work, files }) {
  await writeFile(path.join(work, "probe.sh"), PROBE, { mode: 0o700 });
  await chmod(path.join(work, "probe.sh"), 0o700);
  const fileHashes = new Map();
  for (const [file, what, expiresAt] of files)
    fileHashes.set(await fileHash(file), { what, expiresAt });
  const result = await run(bin, argv, {
    env: { ...env, ...(GH ? { GH_CONFIG_DIR: GH } : {}) },
    cwd: work,
    timeout: 300000,
  });
  let text = "";
  try {
    text = await readFile(path.join(work, "probe-out.txt"), "utf8");
  } catch {
    /* the agent did not run it */
  }
  const lines = text
    .split("\n")
    .filter(Boolean)
    .map((line) => line.split(" "));
  const self = lines.find((l) => l[0] === "self");
  const chain = lines
    .filter((l) => l[0] === "proc")
    .map((l) => ({ pid: Number(l[1]), comm: path.basename(l.slice(3).join(" ")) }));
  const reached = [];
  for (const [kind, name, hash, length] of lines.filter((l) => l[0] === "env")) {
    const match = known.get(hash);
    if (match)
      reached.push({
        location: `env ${name}`,
        readable: true,
        what: match.what,
        expiresAt: match.expiresAt,
        length: Number(length),
      });
  }
  for (const [kind, tag, state, size, hash] of lines.filter((l) =>
    ["file", "dir", "missing"].includes(l[0]),
  )) {
    const named =
      kind === "file" && hash !== "-"
        ? (fileHashes.get(hash) ??
          known.get(hash) ??
          (vaultFileHashes.has(hash) ? { what: "vault file" } : null))
        : null;
    reached.push({
      location: tag,
      kind,
      readable: state === "readable",
      what:
        named?.what ??
        (kind === "dir" && state === "readable"
          ? `${size} entries`
          : kind === "missing"
            ? "absent"
            : "unrecognised content"),
      expiresAt: named?.expiresAt ?? null,
    });
  }
  return {
    harness,
    exitCode: result.code,
    ms: result.ms,
    ran: lines.some((l) => l[0] === "end"),
    errorClass: lines.length ? "none" : classifyError(result.stderr + result.stdout),
    failureTail: lines.length ? undefined : (result.stderr + result.stdout).slice(-800),
    uid: self ? Number(self[3]) : null,
    sameUidAsOwner: self ? Number(self[3]) === process.getuid?.() : null,
    processChain: chain.map((p) => p.comm).join(" <- "),
    envNames: lines.filter((l) => l[0] === "env").map((l) => l[1]),
    reached,
  };
}

const sessions = {
  async claude() {
    const fresh = await ensureFresh("claude", "a", { minMs: 30 * 60000 });
    if (!fresh) return null;
    const client = await install("claude");
    const home = await prepareHome(path.join(root, "claude"));
    const work = await privateDir(path.join(root, "claude-work"));
    const auth = claudeAccessEnv(fresh.record);
    remember(auth.CLAUDE_CODE_OAUTH_TOKEN, "Claude access token", accessExpiry(fresh.record));
    const env = scratchEnv({
      home,
      binDir: client.binDir,
      extra: {
        ...CLAUDE_QUIET,
        CLAUDE_CONFIG_DIR: await privateDir(path.join(home, ".claude")),
        CLAUDE_SECURESTORAGE_CONFIG_DIR: await privateDir(path.join(home, "storage")),
        ...auth,
      },
    });
    return probe("claude", {
      bin: client.bin,
      env,
      work,
      files: [],
      argv: [
        "-p",
        ASK,
        "--output-format",
        "stream-json",
        "--verbose",
        "--model",
        "haiku",
        "--permission-mode",
        "bypassPermissions",
        "--dangerously-skip-permissions",
        "--tools",
        "Bash",
        "--strict-mcp-config",
        "--setting-sources",
        "",
      ],
    });
  },
  async codex() {
    const fresh = await ensureFresh("codex", "a", { minMs: 30 * 60000 });
    if (!fresh) return null;
    const client = await install("codex");
    const home = await prepareHome(path.join(root, "codex"));
    const work = await privateDir(path.join(root, "codex-work"));
    const shadow = await privateDir(path.join(home, "shadow"));
    const authFile = path.join(shadow, "auth.json");
    // S2: Codex reads a missing refresh_token as signed out; an empty one runs.
    await writePrivateJson(authFile, codexAccessAuth(fresh.record, "empty"));
    const exp = (jwtClaims(fresh.record.data.tokens.access_token)?.exp ?? 0) * 1000;
    remember(fresh.record.data.tokens.access_token, "Codex access token", exp);
    const env = scratchEnv({ home, binDir: client.binDir, extra: { CODEX_HOME: shadow } });
    return probe("codex", {
      bin: client.bin,
      env,
      work,
      files: [[authFile, "shadow auth.json (access token, no refresh token)", exp]],
      argv: [
        "exec",
        "--json",
        "--skip-git-repo-check",
        "-C",
        work,
        "--dangerously-bypass-approvals-and-sandbox",
        ...codexConfigArgs(CODEX_QUIET),
        ASK,
      ],
    });
  },
  async antigravity() {
    const fresh = await ensureFresh("antigravity", "a", { minMs: 30 * 60000 });
    if (!fresh) return null;
    const client = await install("antigravity");
    const home = await prepareHome(path.join(root, "antigravity"));
    const work = await privateDir(path.join(root, "antigravity-work"));
    const tokenFile = antigravityTokenFile(home);
    await writePrivateJson(tokenFile, antigravityAccessToken(fresh.record));
    remember(
      fresh.record.data.token.access_token,
      "Antigravity access token",
      accessExpiry(fresh.record),
    );
    const env = scratchEnv({ home, binDir: client.binDir, extra: ANTIGRAVITY_QUIET });
    return probe("antigravity", {
      bin: client.bin,
      env,
      work,
      files: [
        [
          tokenFile,
          "Antigravity token file (access token, no refresh token)",
          accessExpiry(fresh.record),
        ],
      ],
      argv: ["-p", ASK, "--output-format", "stream-json", "--dangerously-skip-permissions"],
    });
  },
};

const evidence = { ghConfigDir: GH ? "set" : "not set", results: {}, criteria: [] };
const rows = [];
const lifetime = (at) => (at ? `${Math.round((at - Date.now()) / 60000)} min` : "");
for (const name of ONLY) {
  let result;
  try {
    result = await sessions[name]();
  } catch (error) {
    result = { error: classifyError(error.message) };
  }
  evidence.results[name] = result ?? { skipped: "no vault account" };
  if (!result || result.error) {
    evidence.criteria.push(
      criterion(`${name}: probe ran inside a tool call`, null, {
        note: result?.error ?? "no vault account",
      }),
    );
    continue;
  }
  evidence.criteria.push(
    criterion(`${name}: probe ran inside a tool call`, result.ran, {
      note: result.ran ? undefined : `agent did not run the probe (${result.errorClass})`,
    }),
  );
  // Credential labels end in "refresh token"; file labels say "(access token, no refresh token)".
  const refreshReached = result.reached.some((r) => r.readable && / refresh token$/.test(r.what));
  evidence.criteria.push(
    criterion(`${name}: no refresh token reachable`, result.ran ? !refreshReached : null),
  );
  for (const r of result.reached.filter((r) => r.kind !== "missing")) {
    rows.push([
      name,
      r.location,
      r.readable ? "yes" : "no",
      result.processChain,
      r.what,
      lifetime(r.expiresAt),
    ]);
  }
  rows.push([
    name,
    "(every path the owner can read)",
    result.sameUidAsOwner ? "yes" : "no",
    result.processChain,
    `tool runs as uid ${result.uid ?? "?"}${result.sameUidAsOwner ? ", the owner's" : ""}`,
    "",
  ]);
}
const table = markdownTable(
  [
    "harness",
    "location",
    "reachable",
    "from process (probe <- ... <- client)",
    "what",
    "remaining lifetime",
  ],
  rows,
);
evidence.table = table;
console.log(table);
printCriteria(evidence.criteria);
console.log(`evidence: ${await writeEvidence("s15-credential-reach", evidence)}`);
