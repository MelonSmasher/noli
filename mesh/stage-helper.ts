/// <reference types="node" />
// DIAGNOSTIC ONLY (draft PR, never merged): why background fetch tests hang under `vp run` on macOS.
import { spawn, spawnSync } from "node:child_process";

const root = new URL("../", import.meta.url).pathname;
const server = new URL("../apps/server/", import.meta.url).pathname;
const psSnapshot = () =>
  spawnSync("sh", ["-c", "ps -A -o pid,ppid,pgid,stat,etime,command | grep -E 'git|dd |sh -c|upload-pack|index-pack' | grep -v grep | cut -c1-260"], { stdio: "inherit" });
const run = (title: string, cmd: string, args: string[], env: NodeJS.ProcessEnv, cwd: string) =>
  new Promise<void>((resolve) => {
    console.log(`::group::${title}`);
    const child = spawn(cmd, args, { cwd, stdio: "inherit", env });
    const timers = [25_000, 50_000].map((ms) =>
      setTimeout(() => {
        console.log(`--- ${title}: processes at ${ms / 1000}s`);
        psSnapshot();
      }, ms),
    );
    child.on("exit", (code) => {
      for (const timer of timers) clearTimeout(timer);
      console.log("::endgroup::");
      console.log(`${title}: exit ${code}`);
      resolve();
    });
  });
const tests = ["src/vcs/GitVcsDriverCore.test.ts", "-t", "background upstream fetch", "--testTimeout=40000"];
console.log("TMPDIR=" + (process.env.TMPDIR ?? "<unset>"));
await run("via-vp-run", "pnpm", ["exec", "vp", "run", "--filter", "noli", "--cache", "test", ...tests], { ...process.env, VP_DIAG_GIT: "1" }, root);
const { TMPDIR: _tmp, ...noTmp } = process.env;
await run("direct-no-tmpdir", "pnpm", ["exec", "vp", "test", "run", ...tests], { ...noTmp, VP_DIAG_GIT: "1" }, server);
await run("direct", "pnpm", ["exec", "vp", "test", "run", ...tests], { ...process.env, VP_DIAG_GIT: "1" }, server);
process.exit(1);
