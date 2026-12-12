#!/usr/bin/env node
// The owner's one sitting: sign every spike account in once and keep its
// credential in the private spike vault. Each account costs one link and one
// paste (Codex: one link and one code typed into the browser).
//
// Steps, in order (each skippable with --only, resumable: an account already
// in the vault is skipped unless --redo names it):
//   claude-a       Claude Code, first subscription account
//   claude-b       Claude Code, second subscription account (another login)
//   anthropic-api  Optional Anthropic API key, pasted (S1's mixed-session check)
//   codex          Codex, ChatGPT sign-in by device code
//   antigravity    Antigravity, Google sign-in with --no-browser
//
// Each sign-in runs the vendor's own client, pinned, in a private profile
// built from scratch. Afterwards the credential is copied into
// ~/.cache/noli-t3-prototype/spikes/vault/<kind>-<label>.json (0600) and the
// sign-in profile is deleted, so the only copy is the vault's.
//
// Needs: Linux (Claude Code keeps its sign-in in a file only there), network,
// a browser you can paste from.
// Run:
//   source .noli-prototype/env.sh
//   node .noli-prototype/spikes/signin.mjs                     # every step
//   node .noli-prototype/spikes/signin.mjs --only claude-b,codex
//   node .noli-prototype/spikes/signin.mjs --redo antigravity
//   node .noli-prototype/spikes/signin.mjs --codex-browser     # Codex by browser callback instead of device code
import path from "node:path";
import { rm } from "node:fs/promises";
import {
  ANTIGRAVITY_QUIET,
  CLAUDE_QUIET,
  CODEX_QUIET,
  PROFILES,
  antigravityTokenFile,
  appServer,
  classifyError,
  describeRecord,
  install,
  parseArgs,
  prepareHome,
  privateDir,
  prompt,
  readJsonFile,
  readVault,
  run,
  scratchEnv,
  sleep,
  stamp,
  writeVault,
} from "./lib.mjs";

const STEPS = ["claude-a", "claude-b", "anthropic-api", "codex", "antigravity"];
const VAULT_KEY = {
  "claude-a": ["claude", "a"],
  "claude-b": ["claude", "b"],
  "anthropic-api": ["anthropic", "api"],
  codex: ["codex", "a"],
  antigravity: ["antigravity", "a"],
};

const args = parseArgs();
const only =
  typeof args.only === "string"
    ? args.only
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean)
    : STEPS;
const redo = new Set(
  typeof args.redo === "string" ? args.redo.split(",").map((s) => s.trim()) : [],
);
for (const step of [...only, ...redo])
  if (!STEPS.includes(step)) {
    console.error(`unknown step ${step}; steps: ${STEPS.join(", ")}`);
    process.exit(2);
  }

const say = (text) => process.stderr.write(`${text}\n`);
const summary = [];

async function signinHome(name) {
  const home = path.join(PROFILES, `signin-${name}-${stamp()}`);
  await rm(home, { recursive: true, force: true });
  return prepareHome(home);
}

// --- Claude Code: exactly Noli's claude.mjs login(). ---
function claudeAuthorizationUrl(line) {
  for (const match of line.matchAll(/https:\/\/[^\s<>"']+/g)) {
    let url;
    try {
      url = new URL(match[0]);
    } catch {
      continue;
    }
    const authorization =
      (["claude.ai", "console.anthropic.com", "platform.claude.com"].includes(url.hostname) &&
        /^\/oauth\/authorize\/?$/.test(url.pathname)) ||
      (url.hostname === "claude.com" && /^\/cai\/oauth\/authorize\/?$/.test(url.pathname));
    if (
      !authorization ||
      url.username ||
      url.password ||
      [...url.searchParams].some(
        ([key, value]) => /token|secret/i.test(key) || (key === "code" && value !== "true"),
      )
    )
      continue;
    return url.href;
  }
  return null;
}

async function claude(label) {
  if (process.platform !== "linux")
    throw new Error(
      "Claude sign-in here relies on the Linux file store; run it on the Linux machine.",
    );
  const client = await install("claude");
  const home = await signinHome(`claude-${label}`);
  const configDir = await privateDir(path.join(home, ".claude"));
  const storage = await privateDir(path.join(home, "storage"));
  const env = scratchEnv({
    home,
    binDir: client.binDir,
    extra: {
      ...CLAUDE_QUIET,
      CLAUDE_CONFIG_DIR: configDir,
      CLAUDE_SECURESTORAGE_CONFIG_DIR: storage,
    },
  });
  try {
    say(
      `\nClaude Code account ${label.toUpperCase()} (client ${client.version}).${label === "b" ? " Use a DIFFERENT Claude account than A: sign out in the browser first or use a private window." : ""}`,
    );
    let shown = false,
      asked = false;
    const result = await run(client.bin, ["auth", "login", "--claudeai"], {
      env,
      cwd: home,
      keepStdin: true,
      timeout: 10 * 60000,
      onLine(line, stream, child) {
        if (!shown) {
          const url = claudeAuthorizationUrl(line);
          if (url && !stream.endsWith("partial")) {
            shown = true;
            say(`  1. Open this link and approve:\n     ${url}`);
          }
        }
        // The native prompt has no trailing newline.
        if (!asked && /Paste code here(?: if prompted)? > ?$/.test(line)) {
          asked = true;
          prompt("  2. Paste the code shown after approving (code#state), then Enter: ")
            .then((code) => {
              if (!code || /[\r\n\0]/.test(code) || code.length > 8192)
                throw new Error("empty or malformed code");
              child.stdin.write(`${code}\n`);
            })
            .catch(() => child.kill("SIGTERM"));
        }
      },
    });
    if (result.code !== 0)
      throw new Error(
        `claude auth login exited ${result.code} (${classifyError(result.stderr + result.stdout)})`,
      );
    const status = await run(client.bin, ["auth", "status", "--json"], {
      env,
      cwd: home,
      timeout: 30000,
    });
    let account;
    try {
      account = JSON.parse(status.stdout);
    } catch {
      throw new Error("claude auth status did not return JSON");
    }
    if (status.code !== 0 || account.loggedIn !== true)
      throw new Error("claude auth status does not report a sign-in");
    const credentials = await readJsonFile(path.join(storage, ".credentials.json"));
    if (!credentials?.claudeAiOauth?.accessToken || !credentials.claudeAiOauth.refreshToken)
      throw new Error("no renewable credential in the private storage dir");
    const keep = Object.fromEntries(
      ["email", "organization", "subscriptionType", "tokenSource", "apiProvider"]
        .filter((k) => typeof account[k] === "string")
        .map((k) => [k, account[k]]),
    );
    await writeVault("claude", label, {
      format: "claude-code",
      data: { claudeAiOauth: credentials.claudeAiOauth },
      account: keep,
      client: { tool: "claude", version: client.version },
      createdAt: new Date().toISOString(),
    });
    return `Claude ${label.toUpperCase()}: ${keep.subscriptionType ?? "signed in"}`;
  } finally {
    // The vault holds the only copy: the sign-in profile goes, credential file and all.
    await rm(home, { recursive: true, force: true });
  }
}

async function anthropicApi() {
  say(
    "\nAnthropic API key (optional; used only by S1 to mix a subscription and a key on one session).",
  );
  const key = await prompt("  Paste the API key, or press Enter to skip: ");
  if (!key) return "Anthropic API key: skipped";
  if (!/^sk-ant-[A-Za-z0-9_-]{20,}$/.test(key))
    throw new Error("that does not look like an Anthropic API key");
  await writeVault("anthropic", "api", {
    format: "anthropic-api-key",
    data: { apiKey: key },
    createdAt: new Date().toISOString(),
  });
  return "Anthropic API key: stored";
}

// --- Codex: Noli's codex.mjs login() through the app-server. ---
async function codex() {
  const client = await install("codex");
  const home = await signinHome("codex");
  const codexHome = await privateDir(path.join(home, ".codex"));
  const env = scratchEnv({ home, binDir: client.binDir, extra: { CODEX_HOME: codexHome } });
  let completed;
  const finished = new Promise((resolve, reject) => {
    completed = { resolve, reject };
  });
  const app = await appServer(client, env, home, {
    config: CODEX_QUIET,
    onMessage(message) {
      if (message.method === "account/login/completed") {
        if (message.params?.success) completed.resolve();
        else completed.reject(new Error("Codex reported the sign-in failed"));
      }
    },
  });
  try {
    say(`\nCodex (client ${client.version}).`);
    await app.initialize();
    const browser = args["codex-browser"] === true;
    const started = await app.rpc("account/login/start", {
      type: browser ? "chatgpt" : "chatgptDeviceCode",
    });
    if (browser) {
      say(
        `  1. Open this link on this machine and sign in (it returns to a local port):\n     ${started.authUrl}`,
      );
    } else {
      const url = new URL(started.verificationUrl);
      if (url.protocol !== "https:") throw new Error("unexpected verification link");
      say(`  1. Open ${url.href}\n  2. Enter the code ${started.userCode}`);
      say(
        "     (If ChatGPT refuses device codes, enable device code sign-in for Codex in ChatGPT security settings, or rerun with --codex-browser.)",
      );
    }
    const timer = setTimeout(
      () => completed.reject(new Error("Codex sign-in timed out")),
      15 * 60000,
    );
    try {
      await finished;
    } finally {
      clearTimeout(timer);
    }
    const account = (await app.rpc("account/read", { refreshToken: false }))?.account;
    if (account?.type !== "chatgpt") throw new Error("Codex does not report a ChatGPT account");
    const auth = await readJsonFile(path.join(codexHome, "auth.json"));
    if (!auth?.tokens?.access_token || !auth.tokens.refresh_token || !auth.tokens.account_id)
      throw new Error("no renewable auth.json in the private CODEX_HOME");
    const keep = Object.fromEntries(
      ["email", "planType", "workspaceName"]
        .filter((k) => typeof account[k] === "string")
        .map((k) => [k, account[k]]),
    );
    await writeVault("codex", "a", {
      format: "codex",
      data: auth,
      account: keep,
      client: { tool: "codex", version: client.version },
      createdAt: new Date().toISOString(),
    });
    return `Codex: ${keep.planType ?? "signed in"}`;
  } finally {
    await app.close().catch(() => {});
    await rm(home, { recursive: true, force: true });
  }
}

// --- Antigravity: the reference worker's login() and loginInput(). ---
function verificationLink(text) {
  if (!/Eligibility check failed/.test(text)) return undefined;
  for (const match of text.matchAll(/https:\/\/[^\s<>"']+/g)) {
    try {
      const url = new URL(match[0]);
      if (url.hostname === "accounts.google.com" && !url.username && !url.password) return url.href;
    } catch {
      /* not a link */
    }
  }
  return null;
}

async function antigravity() {
  const client = await install("antigravity");
  const home = await signinHome("antigravity");
  const env = scratchEnv({ home, binDir: client.binDir, extra: ANTIGRAVITY_QUIET });
  const tokenFile = antigravityTokenFile(home);
  const started = Date.now();
  try {
    say(`\nAntigravity (client ${client.version}).`);
    let shown = false,
      asked = false;
    const result = await run(client.bin, ["login", "--no-browser"], {
      env,
      cwd: home,
      keepStdin: true,
      timeout: 330000,
      onLine(line, stream, child) {
        if (!stream.startsWith("stdout")) return;
        // Only whole lines: a partial one can hold a cut-off link.
        if (!shown && !stream.endsWith("partial")) {
          for (const match of line.matchAll(
            /https:\/\/accounts\.google\.com\/o\/oauth2\/[^\s<>"']+/g,
          )) {
            let url;
            try {
              url = new URL(match[0]);
            } catch {
              continue;
            }
            if (
              !url.searchParams.get("client_id") ||
              !url.searchParams.get("code_challenge") ||
              stream.endsWith("partial")
            )
              continue;
            shown = true;
            say(`  1. Open this link and approve:\n     ${url.href}`);
            break;
          }
        }
        if (shown && !asked && /Paste the authorization code[^\n]*:\s*$/.test(line)) {
          asked = true;
          prompt("  2. Paste the authorization code, then Enter: ")
            .then((code) => {
              if (!code || /[\r\n\0]/.test(code) || code.length > 4096)
                throw new Error("empty or malformed code");
              child.stdin.write(`${code}\n`);
            })
            .catch(() => child.kill("SIGTERM"));
        }
      },
    });
    const token = await readJsonFile(tokenFile);
    if (result.code !== 0 || !token?.token?.access_token)
      throw new Error(`antigravity login exited ${result.code} without a token file`);
    if (!token.token.refresh_token) throw new Error("the token file has no refresh token");
    // A new Google account may first need verifying for Antigravity.
    let announced;
    for (;;) {
      const usage = await run(client.bin, ["usage", "--json"], { env, cwd: home, timeout: 20000 });
      if (usage.code === 0) break;
      const link = verificationLink(usage.stderr + usage.stdout);
      if (!link || Date.now() > started + 9 * 60000)
        throw new Error(`antigravity usage failed (${classifyError(usage.stderr)})`);
      if (announced !== link) {
        announced = link;
        say(`  3. Google asks to verify this account for Antigravity. Open:\n     ${link}`);
      }
      await sleep(5000);
    }
    const after = await readJsonFile(tokenFile);
    await writeVault("antigravity", "a", {
      format: "antigravity",
      data: after,
      account: typeof after.id_token_email === "string" ? { email: after.id_token_email } : {},
      client: { tool: "antigravity", version: client.version },
      createdAt: new Date().toISOString(),
    });
    return "Antigravity: signed in";
  } finally {
    await rm(home, { recursive: true, force: true });
  }
}

const RUNNERS = {
  "claude-a": () => claude("a"),
  "claude-b": () => claude("b"),
  "anthropic-api": anthropicApi,
  codex,
  antigravity,
};

for (const step of STEPS.filter((step) => only.includes(step))) {
  const [kind, label] = VAULT_KEY[step];
  const existing = await readVault(kind, label);
  if (existing && !redo.has(step)) {
    summary.push(`${step}: already in the vault, skipped (--redo ${step} to replace)`);
    continue;
  }
  try {
    summary.push(`${step}: ${await RUNNERS[step]()}`);
  } catch (error) {
    summary.push(`${step}: FAILED — ${error.message}`);
  }
}

console.log("\nSummary");
summary.forEach((line, index) => console.log(`${index + 1}. ${line}`));
for (const step of STEPS) {
  const record = await readVault(...VAULT_KEY[step]);
  const shape = describeRecord(record);
  if (shape?.accessExpiresAt)
    console.log(`   ${step}: access token valid until ${shape.accessExpiresAt}`);
}
process.exit(summary.some((line) => line.includes("FAILED")) ? 1 : 0);
