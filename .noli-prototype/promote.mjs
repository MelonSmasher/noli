// Runs one promotion (port plan, section 18) of a fixed commit in its own reused worktree.
// Usage: node .noli-prototype/promote.mjs [--commit <ref>] [--worktree <path>]
//                                         [--only <step,...>] [--skip <step,...>]
// Defaults: origin/staging as last fetched (fetch first); the worktree is `<this checkout>-promote`.
// Logs, captures and report.json go to ~/.cache/noli-t3-prototype/promotion/<short sha>/, never
// into the repository: the captures hold LAN addresses. Every step runs even after a failure;
// the exit code is 1 when any step failed.
import { execFileSync, spawn, spawnSync } from "node:child_process";
import * as fs from "node:fs";
import * as net from "node:net";
import * as os from "node:os";
import * as path from "node:path";

// Promotions and upstream rehearsals share one lock (NOLI_HEAVY_LOCK, set by env.sh), so a
// scheduled rehearsal waits instead of loading the machine under a promotion's browser tests.
if (process.env.NOLI_HEAVY_LOCK && !process.env.NOLI_HEAVY_LOCK_HELD) {
  const held = spawnSync(
    "flock",
    [process.env.NOLI_HEAVY_LOCK, process.execPath, ...process.argv.slice(1)],
    { stdio: "inherit", env: { ...process.env, NOLI_HEAVY_LOCK_HELD: "1" } },
  );
  process.exit(held.status ?? 1);
}

// The main checkout, even when this script is run from a linked worktree's copy.
const MAIN = path.dirname(
  path.resolve(
    import.meta.dirname,
    execFileSync("git", ["-C", import.meta.dirname, "rev-parse", "--git-common-dir"], {
      encoding: "utf8",
    }).trim(),
  ),
);
const HOME = os.homedir();
const proto = path.join(HOME, ".cache/noli-t3-prototype");
const STEPS = [
  "install",
  "format",
  "lint",
  "typecheck",
  "tests",
  "build",
  "identity",
  "gates",
  "mesh",
  "outbound",
];
// Shared with the main checkout, never copied: the envs hold the enrolled Mesh identities.
const LINKED = [".noli-prototype/envs", "mesh/staged"];
const SERVERS = { a: 3811, b: 3812 };
const ONLINE_TIMEOUT_MS = 90_000;
const IDLE_MS = 120_000;
const STOP_GRACE_MS = 15_000;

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

// --- arguments -------------------------------------------------------------------------------
const options = { commit: "origin/staging", worktree: `${MAIN}-promote`, only: null, skip: [] };
const argv = process.argv.slice(2);
for (let i = 0; i < argv.length; i++) {
  const flag = argv[i];
  const value = argv[++i];
  if (value === undefined) throw new Error(`${flag} needs a value`);
  if (flag === "--commit") options.commit = value;
  else if (flag === "--worktree") options.worktree = path.resolve(value);
  else if (flag === "--only") options.only = value.split(",").filter(Boolean);
  else if (flag === "--skip") options.skip = value.split(",").filter(Boolean);
  else throw new Error(`unknown argument ${flag}`);
}
for (const name of [...(options.only ?? []), ...options.skip]) {
  if (!STEPS.includes(name)) throw new Error(`unknown step ${name}; steps: ${STEPS.join(",")}`);
}
const selected = (name) =>
  (options.only === null || options.only.includes(name)) && !options.skip.includes(name);

// --- worktree --------------------------------------------------------------------------------
const git = (cwd, ...args) =>
  execFileSync("git", ["-C", cwd, ...args], {
    encoding: "utf8",
    env,
    stdio: ["ignore", "pipe", "inherit"],
  }).trim();

const sha = git(MAIN, "rev-parse", "--verify", `${options.commit}^{commit}`);
const TREE = options.worktree;
if (!fs.existsSync(TREE)) {
  git(MAIN, "worktree", "add", "--detach", TREE, sha);
} else {
  const common = (cwd) => path.resolve(cwd, git(cwd, "rev-parse", "--git-common-dir"));
  if (common(TREE) !== common(MAIN)) throw new Error(`${TREE} is not a worktree of ${MAIN}`);
  git(TREE, "reset", "--hard", "--quiet");
  // Ignored files (node_modules, build caches) survive without -x; the two links are untracked
  // symlinks, so they are excluded by name.
  git(
    TREE,
    "clean",
    "-fd",
    "--quiet",
    "-e",
    "node_modules",
    ...LINKED.flatMap((link) => ["-e", `/${link}`]),
  );
  git(TREE, "checkout", "--detach", "--quiet", sha);
}
for (const link of LINKED) {
  const target = path.join(MAIN, link);
  const at = path.join(TREE, link);
  if (!fs.existsSync(target))
    throw new Error(`${target} does not exist (mesh/staged: run node mesh/stage-helper.ts)`);
  const stat = fs.lstatSync(at, { throwIfNoEntry: false });
  if (stat?.isSymbolicLink() && fs.readlinkSync(at) === target) continue;
  if (stat !== undefined && !stat.isSymbolicLink()) {
    // A real directory here could hold a copy of a Mesh identity; refuse instead of guessing.
    throw new Error(
      `${at} is a real ${stat.isDirectory() ? "directory" : "file"}, not a link to ${target}; move it away`,
    );
  }
  if (stat !== undefined) fs.unlinkSync(at);
  fs.mkdirSync(path.dirname(at), { recursive: true });
  fs.symlinkSync(target, at);
}
const short = git(TREE, "rev-parse", "--short", "HEAD");
const OUT = path.join(proto, "promotion", short);
const CAPTURE = path.join(OUT, "capture");
fs.mkdirSync(OUT, { recursive: true });
console.log(`promotion of ${options.commit} at ${sha}\n  worktree ${TREE}\n  output   ${OUT}\n`);

// --- running commands ------------------------------------------------------------------------
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const started = new Set();

/** Runs a command to completion, appending its output to `log`; resolves to its exit code. */
function run(log, command, args, cwd = TREE) {
  fs.appendFileSync(log, `\n$ ${[command, ...args].join(" ")}   (in ${cwd})\n`);
  return new Promise((resolve) => {
    const fd = fs.openSync(log, "a");
    const child = spawn(command, args, { cwd, env, stdio: ["ignore", fd, fd] });
    fs.closeSync(fd);
    child.on("error", (error) => {
      fs.appendFileSync(log, `could not start: ${error.message}\n`);
      resolve(127);
    });
    child.on("close", (code, signal) => {
      fs.appendFileSync(log, `exit ${code ?? signal}\n`);
      resolve(code ?? 1);
    });
  });
}

/** Runs each command in order; every one runs, and the result lists their exit codes. */
async function runAll(log, commands) {
  const results = [];
  for (const [label, command, args] of commands) {
    const code = await run(log, command, args);
    results.push({ step: label, exit: code });
  }
  return { ok: results.every((result) => result.exit === 0), details: results };
}

const portTaken = (port) =>
  new Promise((resolve) => {
    const socket = net.connect({ host: "127.0.0.1", port });
    socket.once("connect", () => {
      socket.destroy();
      resolve(true);
    });
    socket.once("error", () => resolve(false));
  });

// The server runs as strace's child; signal it (found by parent pid, never by name) so it stops
// its helper cleanly, then kill the whole process group strace leads.
const childrenOf = (pid) =>
  fs
    .readdirSync("/proc")
    .filter((entry) => /^\d+$/.test(entry))
    .filter((entry) => {
      try {
        const stat = fs.readFileSync(`/proc/${entry}/stat`, "utf8");
        return Number(stat.slice(stat.lastIndexOf(")") + 2).split(" ")[1]) === pid;
      } catch {
        return false;
      }
    })
    .map(Number);
const signal = (pid, name) => {
  try {
    process.kill(pid, name);
  } catch {}
};
async function stopServer(server, log) {
  if (!server.exited) {
    const targets = childrenOf(server.child.pid);
    fs.appendFileSync(
      log,
      `stopping env ${server.name}: SIGTERM to ${targets.join(", ") || server.child.pid}\n`,
    );
    for (const pid of targets.length > 0 ? targets : [server.child.pid]) signal(pid, "SIGTERM");
    const exited = await Promise.race([
      server.done.then(() => true),
      sleep(STOP_GRACE_MS).then(() => false),
    ]);
    if (!exited) {
      fs.appendFileSync(
        log,
        `env ${server.name} still running after ${STOP_GRACE_MS} ms: SIGKILL to its group\n`,
      );
      signal(-server.child.pid, "SIGKILL");
      await server.done;
    }
  }
  started.delete(server);
}
for (const name of ["SIGINT", "SIGTERM"]) {
  process.on(name, () => {
    for (const server of started) signal(-server.child.pid, "SIGKILL");
    process.exit(130);
  });
}

function startServer(name, log) {
  const output = fs.openSync(path.join(OUT, `server-${name}.log`), "w");
  const base = path.join(TREE, ".noli-prototype/envs", name);
  // The managed tools' scheduled checks reach their publishers (npm, GitHub, Google) behind CDNs
  // whose addresses change, so the outbound gate could only allow them too broadly. They stay off
  // in these environments; the managed-tools tests cover those calls against a local feed.
  const settingsFile = path.join(base, "userdata/settings.json");
  const settings = fs.existsSync(settingsFile)
    ? JSON.parse(fs.readFileSync(settingsFile, "utf8"))
    : {};
  if (settings.managedToolChecks !== false) {
    fs.writeFileSync(
      settingsFile,
      `${JSON.stringify({ ...settings, managedToolChecks: false }, null, 2)}\n`,
    );
  }
  // The server reads the login shell's environment (`zsh -ilc`), which runs the owner's dotfiles,
  // and those may reach the network (an `hf` update check in promotion 22). The gate checks Noli,
  // so its shell starts from an empty ZDOTDIR.
  const zdotdir = path.join(OUT, "zdotdir");
  fs.mkdirSync(zdotdir, { recursive: true });
  const child = spawn(
    "strace",
    [
      "-f",
      "-tt",
      "--decode-pids=comm",
      "-e",
      "trace=connect,sendto,sendmsg,sendmmsg,execve",
      "-s",
      "256",
      "-o",
      path.join(CAPTURE, `strace-${name}.log`),
      process.execPath,
      "apps/server/dist/bin.mjs",
      "serve",
      "--base-dir",
      base,
      "--port",
      String(SERVERS[name]),
      `${base}-work`,
    ],
    {
      cwd: TREE,
      env: { ...env, ZDOTDIR: zdotdir },
      detached: true,
      stdio: ["ignore", output, output],
    },
  );
  fs.closeSync(output);
  const server = { name, base, child, exited: false };
  server.done = new Promise((resolve) => child.on("close", () => resolve((server.exited = true))));
  started.add(server);
  fs.appendFileSync(log, `started env ${name} under strace, pid ${child.pid}\n`);
  return server;
}

/** Waits until the server answers /api/mesh/status with its helper online. */
async function waitOnline(server, deadline, log) {
  let token;
  let last = "no answer";
  while (Date.now() < deadline && !server.exited) {
    if (token === undefined && (await portTaken(SERVERS[server.name]))) {
      try {
        token = execFileSync(
          process.execPath,
          [
            "apps/server/dist/bin.mjs",
            "auth",
            "session",
            "issue",
            "--base-dir",
            server.base,
            "--token-only",
            "--label",
            "promotion",
            "--ttl",
            "10m",
          ],
          { cwd: TREE, env, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
        )
          .trim()
          .split("\n")
          .at(-1);
      } catch (error) {
        last = `token: ${String(error.stderr ?? error.message)
          .trim()
          .split("\n")
          .at(-1)}`;
      }
    }
    if (token !== undefined) {
      try {
        const response = await fetch(`http://127.0.0.1:${SERVERS[server.name]}/api/mesh/status`, {
          headers: { authorization: `Bearer ${token}` },
          signal: AbortSignal.timeout(5000),
        });
        const status = response.ok ? await response.json() : null;
        last = status
          ? `${status.available ? "available" : "unavailable"} ${status.state}`
          : `HTTP ${response.status}`;
        if (status?.available && status.state === "online") {
          fs.appendFileSync(log, `env ${server.name}: helper online\n`);
          return true;
        }
      } catch (error) {
        last = error.message;
      }
    }
    await sleep(1000);
  }
  fs.appendFileSync(
    log,
    `env ${server.name}: not online (${server.exited ? "server exited" : last})\n`,
  );
  return false;
}

// --- steps -----------------------------------------------------------------------------------
const node = process.execPath;
const STEP_RUNNERS = {
  async install(log) {
    const offline = await run(log, "pnpm", ["install", "--frozen-lockfile", "--offline"]);
    if (offline === 0) return { ok: true, details: { offline: true } };
    const online = await run(log, "pnpm", ["install", "--frozen-lockfile"]);
    return { ok: online === 0, details: { offline: false, exit: online } };
  },
  format: (log) => runAll(log, [["fmt", "pnpm", ["exec", "vp", "fmt", "--check"]]]),
  // Upstream's lint config loads the Effect rules plugin, which only `effect-tsgo vp` provides.
  lint: (log) =>
    runAll(log, [
      ["lint", "pnpm", ["exec", "effect-tsgo", "vp", "lint", "--report-unused-disable-directives"]],
    ]),
  typecheck: (log) => runAll(log, [["typecheck", node, [".noli-prototype/checks/typecheck.mjs"]]]),
  async tests(log) {
    // run-tests.sh appends to summary.txt in this same directory; start it empty.
    const summaryFile = path.join(OUT, "summary.txt");
    fs.rmSync(summaryFile, { force: true });
    const code = await run(log, "bash", [path.join(TREE, ".noli-prototype/run-tests.sh"), TREE]);
    const lines = fs.existsSync(summaryFile)
      ? fs.readFileSync(summaryFile, "utf8").split("\n")
      : [];
    const packages = lines
      .map((line) => line.match(/^(\S+) exit=(\d+) (\d+)s ?(.*)$/))
      .filter(Boolean)
      .map(([, pkg, exit, seconds, result]) => ({
        package: pkg,
        exit: Number(exit),
        seconds: Number(seconds),
        result: result.trim(),
        log: path.join(OUT, `${pkg.replaceAll("/", "_")}.log`),
      }));
    const finished = lines.includes("DONE");
    return {
      ok: code === 0 && finished && packages.length > 0 && packages.every((p) => p.exit === 0),
      details: {
        exit: code,
        finished,
        failed: packages.filter((p) => p.exit !== 0).map((p) => p.package),
        packages,
      },
    };
  },
  build: (log) => runAll(log, [["gate build", node, [".noli-prototype/checks/gate.mjs", "build"]]]),
  identity: (log) =>
    runAll(log, [["check-identity --built", node, ["scripts/check-identity.ts", "--built"]]]),
  gates: (log) =>
    runAll(log, [
      ["gate typecheck", node, [".noli-prototype/checks/gate.mjs", "typecheck"]],
      ["gate rename", node, [".noli-prototype/checks/gate.mjs", "rename"]],
    ]),
  async mesh(log) {
    for (const [name, port] of Object.entries(SERVERS)) {
      if (await portTaken(port)) {
        fs.appendFileSync(
          log,
          `port ${port} (env ${name}) is already in use; stop that server first\n`,
        );
        return { ok: false, details: { error: `port ${port} already in use` } };
      }
    }
    fs.rmSync(CAPTURE, { recursive: true, force: true });
    fs.mkdirSync(CAPTURE, { recursive: true });
    const servers = Object.keys(SERVERS).map((name) => startServer(name, log));
    try {
      const deadline = Date.now() + ONLINE_TIMEOUT_MS;
      const online = await Promise.all(servers.map((server) => waitOnline(server, deadline, log)));
      if (!online.every(Boolean))
        return { ok: false, details: { error: "the servers did not come online within 90 s" } };
      // Run in this order so that A and B are paired again at the end.
      const result = await runAll(log, [
        ["gate removal", node, [".noli-prototype/checks/gate.mjs", "removal"]],
        ...[
          ["route"],
          ["helper-stop", "a"],
          ["helper-stop", "b"],
          ["revoke"],
          ["pair"],
          ["fleet"],
        ].map((args) => [
          `mesh-api ${args.join(" ")}`,
          node,
          [".noli-prototype/checks/mesh-api.mjs", ...args],
        ]),
      ]);
      fs.appendFileSync(log, `idle for ${IDLE_MS / 1000} s under capture\n`);
      await sleep(IDLE_MS);
      return { ...result, details: { capture: CAPTURE, checks: result.details } };
    } finally {
      await Promise.all(servers.map((server) => stopServer(server, log)));
    }
  },
  outbound: (log) =>
    runAll(log, [
      [
        "outbound --allow",
        node,
        [
          ".noli-prototype/checks/outbound.mjs",
          CAPTURE,
          path.join(CAPTURE, "destinations.json"),
          "--allow",
          ".noli-prototype/checks/outbound-allowed.json",
        ],
      ],
    ]),
};

// --- the run ---------------------------------------------------------------------------------
const report = {
  commit: options.commit,
  sha,
  worktree: TREE,
  output: OUT,
  startedAt: new Date().toISOString(),
  steps: [],
};
const writeReport = () =>
  fs.writeFileSync(path.join(OUT, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
for (const name of STEPS) {
  if (!selected(name)) {
    report.steps.push({ step: name, status: "skipped", durationMs: 0 });
    continue;
  }
  const log = path.join(OUT, `step-${name}.log`);
  fs.writeFileSync(log, "");
  console.log(`> ${name} (log ${log})`);
  const begin = Date.now();
  let result;
  try {
    result = await STEP_RUNNERS[name](log);
  } catch (error) {
    fs.appendFileSync(log, `${error.stack ?? error}\n`);
    result = { ok: false, details: { error: String(error.message ?? error) } };
  }
  const entry = {
    step: name,
    status: result.ok ? "passed" : "failed",
    durationMs: Date.now() - begin,
    log,
    details: result.details,
  };
  report.steps.push(entry);
  writeReport();
  console.log(`  ${entry.status} in ${(entry.durationMs / 1000).toFixed(1)} s`);
  if (!result.ok) {
    const tail = fs.readFileSync(log, "utf8").trimEnd().split("\n").slice(-15);
    console.log(tail.map((line) => `    | ${line.slice(0, 200)}`).join("\n"));
  }
}
report.finishedAt = new Date().toISOString();
report.passed = report.steps.every((step) => step.status !== "failed");
writeReport();

console.log(`\n${"step".padEnd(12)}${"status".padEnd(10)}duration`);
for (const step of report.steps) {
  const duration = step.status === "skipped" ? "" : `${(step.durationMs / 1000).toFixed(1)} s`;
  console.log(`${step.step.padEnd(12)}${step.status.padEnd(10)}${duration}`);
}
const tests = report.steps.find((step) => step.step === "tests" && step.status === "failed");
if (tests?.details?.failed?.length)
  console.log(`\nfailing test packages: ${tests.details.failed.join(", ")}`);
console.log(`\nreport: ${path.join(OUT, "report.json")}`);
process.exit(report.passed ? 0 : 1);
