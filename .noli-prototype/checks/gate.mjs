// Gate checks for GATES.md. Usage: node .noli-prototype/checks/gate.mjs <build|typecheck|removal|rename>
// Each prints its success marker only after every assertion passed.
import { execFileSync, spawnSync } from "node:child_process";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

const ROOT = path.resolve(import.meta.dirname, "../..");
const HOME = os.homedir();
const proto = path.join(HOME, ".cache/noli-t3-prototype");
// Same environment as .noli-prototype/env.sh.
const env = {
  ...process.env,
  DO_NOT_TRACK: "1",
  T3CODE_TELEMETRY_ENABLED: "false",
  NOLI_TELEMETRY_ENABLED: "false",
  PKG_CONFIG_PATH: `${proto}/libsecret-dev/pc${process.env.PKG_CONFIG_PATH ? `:${process.env.PKG_CONFIG_PATH}` : ""}`,
  XDG_DATA_HOME: `${proto}/xdg/data`,
  XDG_CACHE_HOME: `${proto}/xdg/cache`,
  XDG_CONFIG_HOME: `${proto}/xdg/config`,
  XDG_STATE_HOME: `${proto}/xdg/state`,
  XDG_RUNTIME_DIR: `${proto}/xdg/run`,
};
delete env.BUN_INSTALL;
delete env.BUN_INSTALL_CACHE_DIR;

const failures = [];
const check = (condition, message) => {
  console.log(`  ${condition ? "ok" : "FAILED"}: ${message}`);
  if (!condition) failures.push(message);
};
const run = (command, args, options = {}) =>
  spawnSync(command, args, { cwd: ROOT, env, encoding: "utf8", maxBuffer: 256 << 20, ...options });
const finish = (marker) => {
  if (failures.length > 0) {
    console.log(`${failures.length} assertion(s) failed`);
    process.exit(1);
  }
  console.log(marker);
};
const SOURCE = ["apps/server/src", "apps/web/src", "apps/desktop/src", "packages", "scripts"];
const SOURCE_GLOBS = [
  "!node_modules",
  // The rename's table lists the removed paths by name.
  "!rebrand-table.ts",
  "!*.test.*",
  "!*.json",
  "!*.graphql",
  "!*.gen.ts",
  "!*.ndjson",
  "!**/testkit/**",
].flatMap((glob) => ["--glob", glob]);
const hits = (pattern) => {
  const result = run("rg", ["-il", pattern, ...SOURCE, ...SOURCE_GLOBS]);
  return result.stdout.split("\n").filter(Boolean);
};

const gate = process.argv[2];
// Package names change with the rename (scripts/rebrand.ts); read them instead of spelling them.
const packageName = (dir) =>
  JSON.parse(fs.readFileSync(path.join(ROOT, dir, "package.json"), "utf8")).name;

if (gate === "build") {
  const result = run("pnpm", [
    "exec",
    "vp",
    "run",
    ...["apps/web", "apps/server", "apps/desktop"].flatMap((dir) => ["--filter", packageName(dir)]),
    "build",
  ]);
  check(result.status === 0, `vp run build exited ${result.status}`);
  check(
    /vp run: 6\/6 successful/.test(result.stdout + result.stderr),
    "web, server and desktop tasks: 6/6 successful",
  );
  for (const file of [
    "apps/server/dist/bin.mjs",
    "apps/server/dist/client/index.html",
    "apps/desktop/dist-electron/main.cjs",
    "apps/desktop/dist-electron/preload.cjs",
  ]) {
    const stat = fs.statSync(path.join(ROOT, file), { throwIfNoEntry: false });
    check(stat !== undefined && Date.now() - stat.mtimeMs < 10 * 60_000, `${file} was just built`);
  }
  const version = run(process.execPath, ["apps/server/dist/bin.mjs", "--version"]);
  check(
    version.status === 0,
    `the built server CLI runs (${version.stdout.trim().split("\n").at(-1)})`,
  );
  finish("build verification passed");
}

if (gate === "typecheck") {
  const TEST = /\.test\.|\/test\/|testkit|Testkit|\.spec\.|testUtils|\.e2e\./;
  for (const pkg of [
    "apps/server",
    "apps/web",
    "apps/desktop",
    "packages/client-runtime",
    "packages/shared",
    "packages/contracts",
    "packages/provider-core",
  ]) {
    const result = run("pnpm", ["exec", "effect-tsgo", "tsrs", "--noEmit"], {
      cwd: path.join(ROOT, pkg),
    });
    const errors = (result.stdout + result.stderr)
      .split("\n")
      .filter((line) => /\berror TS\d+/.test(line));
    const product = errors.filter((line) => !TEST.test(line));
    check(
      product.length === 0,
      `${pkg}: ${product.length} type errors outside tests (${errors.length - product.length} in tests of removed features)`,
    );
    for (const line of product.slice(0, 3)) console.log(`      ${line.slice(0, 200)}`);
  }
  finish("typecheck verification passed");
}

if (gate === "removal") {
  // Positive control: the same search must find something known to exist.
  check(
    hits("MeshIngress").length > 0,
    "control: the source search finds a symbol that exists (MeshIngress)",
  );
  for (const dir of [
    "apps/server/src/cloud",
    "apps/server/src/relay",
    "apps/server/src/telemetry",
    "apps/server/src/feedback",
    "infra",
    "packages/ssh",
    "packages/tailscale",
    "apps/desktop/src/ssh",
    "apps/web/src/cloud",
    "apps/web/src/components/clerk",
    "apps/web/src/components/cloud",
    "packages/client-runtime/src/relay",
  ]) {
    check(!fs.existsSync(path.join(ROOT, dir)), `${dir} is gone`);
  }
  // Noli's updater lives in apps/desktop/src/updates now; T3's own files there must stay gone.
  for (const file of [
    "DesktopRemoteUpdates.ts",
    "DesktopUpdatePolicy.ts",
    "githubUpdateFeed.ts",
    "releaseNotes.ts",
    "remoteUpdateFlow.ts",
    "updateChannels.ts",
    "updateMachine.ts",
  ]) {
    const at = `apps/desktop/src/updates/${file}`;
    check(!fs.existsSync(path.join(ROOT, at)), `${at} (T3's updater) is gone`);
  }
  const manifests = execFileSync(
    "git",
    [
      "ls-files",
      "package.json",
      "apps/server/package.json",
      "apps/web/package.json",
      "apps/desktop/package.json",
      "packages/*/package.json",
      "scripts/package.json",
      "pnpm-lock.yaml",
      "pnpm-workspace.yaml",
    ],
    { cwd: ROOT, encoding: "utf8" },
  )
    .split("\n")
    .filter(Boolean);
  const manifestText = manifests
    .map((file) => fs.readFileSync(path.join(ROOT, file), "utf8"))
    .join("\n");
  check(
    manifests.length > 20 && manifestText.includes('"effect"'),
    `control: ${manifests.length} manifests read and they name a real dependency (effect)`,
  );
  for (const name of [
    "clerk",
    "cloudflared",
    "posthog",
    "electron-updater",
    '"ssh2"',
    "node-ssh",
    "@sentry",
    "packages/ssh",
    "packages/tailscale",
    "infra/relay",
  ]) {
    check(!manifestText.toLowerCase().includes(name), `no manifest or lockfile names ${name}`);
  }
  for (const pattern of [
    "clerk",
    "cloudflared|trycloudflare",
    "posthog",
    "tailscaleServe",
    "SshEnvironment|ssh-environment|sshConnectionTarget|SshConnectionTarget",
    "RelayConnectionTarget|ManagedRelay|relay\\.t3|RelayTunnel",
    'electron-updater\'|from "electron-updater"',
    "ingest\\.t3\\.codes",
  ]) {
    const found = hits(pattern);
    check(
      found.length === 0,
      `no product source matches /${pattern}/i${found.length ? `: ${found.slice(0, 3).join(", ")}` : ""}`,
    );
  }
  const help = run(process.execPath, ["apps/server/dist/bin.mjs", "--help"]).stdout;
  const subcommands = help
    .slice(help.indexOf("SUBCOMMANDS"))
    .split("\n")
    .slice(1)
    .map((line) => line.trim().split(/\s+/)[0])
    .filter(Boolean);
  check(
    subcommands.includes("mesh") && subcommands.includes("serve"),
    `control: CLI subcommands parsed (${subcommands.join(" ")})`,
  );
  for (const gone of ["connect", "cloud", "relay", "ssh", "tunnel", "tailscale", "login", "pair"]) {
    check(!subcommands.includes(gone), `the CLI has no top-level "${gone}" command`);
  }
  const routes = fs.readdirSync(path.join(ROOT, "apps/web/src/routes"));
  check(routes.includes("__root.tsx"), `control: web routes read (${routes.length})`);
  // connect-agent (local MCP sign-in approval) and pair (this machine's startup token) stay.
  for (const gone of ["connect", "guest", "approve-agent", "new", "ssh"]) {
    check(
      !routes.some(
        (route) =>
          route
            .replace(/^_chat\./, "")
            .replace(/\.tsx$/, "")
            .split(".")[0] === gone,
      ),
      `no web route named "${gone}"`,
    );
  }
  // Both servers must be running: every TCP listener of the server itself is loopback.
  const listeners = run("ss", ["-H", "-ltnp"]).stdout.split("\n");
  const serving = run("pgrep", ["-f", `bin.mjs serve --base-dir ${ROOT}`])
    .stdout.split("\n")
    .filter(Boolean)
    .map((pid) => ({
      pid,
      own: listeners
        .filter((line) => line.includes(`pid=${pid},`))
        .map((line) => line.trim().split(/\s+/)[3]),
    }))
    .filter((server) => server.own.length > 0);
  check(
    serving.length >= 2,
    `both prototype servers are running and listening (${serving.length})`,
  );
  for (const { pid, own } of serving) {
    check(
      own.every((address) => address.startsWith("127.0.0.1:")),
      `server pid ${pid} listens only on loopback (${own.join(", ")})`,
    );
  }
  finish("removal verification passed");
}

if (gate === "rename") {
  const identity = run(process.execPath, ["scripts/check-identity.ts", "--built"]);
  console.log(
    identity.stdout
      .trim()
      .split("\n")
      .slice(-12)
      .map((line) => `      ${line}`)
      .join("\n"),
  );
  check(
    identity.status === 0,
    "no T3 identity in the tracked sources or the built server, web and desktop bundles",
  );
  const html = fs.readFileSync(path.join(ROOT, "apps/server/dist/client/index.html"), "utf8");
  check(
    /<title>Noli( \([A-Za-z]+\))?<\/title>/.test(html),
    `the web shell title is ${html.match(/<title>[^<]*<\/title>/)?.[0]}`,
  );
  const help = run(process.execPath, ["apps/server/dist/bin.mjs", "--help"]).stdout;
  check(help.includes("Noli"), "the CLI describes itself as Noli");
  check(
    JSON.parse(fs.readFileSync(path.join(ROOT, "apps/web/public/manifest.webmanifest"), "utf8"))
      .name === "Noli",
    "the web manifest is named Noli",
  );
  check(
    JSON.parse(
      fs.readFileSync(path.join(ROOT, "apps/desktop/package.json"), "utf8"),
    ).productName.startsWith("Noli"),
    "the desktop product name starts with Noli",
  );
  const license = fs.readFileSync(path.join(ROOT, "LICENSE"), "utf8");
  check(
    license.includes("Copyright (c) 2026 T3 Tools Inc.") &&
      license.includes("Permission is hereby granted"),
    "LICENSE keeps T3 Tools' copyright notice and the MIT text",
  );
  check(
    /T3 Code/.test(fs.readFileSync(path.join(ROOT, "NOTICE"), "utf8")),
    "NOTICE credits T3 Code",
  );
  finish("rename verification passed");
}
