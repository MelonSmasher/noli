/// <reference types="node" />
// DIAGNOSTIC ONLY (draft PR, never merged): runs the macOS-only failing server tests with logging.
import { spawnSync } from "node:child_process";

const server = new URL("../apps/server/", import.meta.url).pathname;
const run = (title: string, args: string[], env: Record<string, string> = {}) => {
  console.log(`::group::${title}`);
  const result = spawnSync("pnpm", ["exec", "vp", "test", "run", ...args], {
    cwd: server,
    stdio: "inherit",
    env: { ...process.env, ...env },
  });
  console.log(`::endgroup::`);
  console.log(`${title}: exit ${result.status}`);
};
spawnSync("sh", ["-c", "sw_vers; git --version; which -a git bash sh; echo SHELL=$SHELL"], { stdio: "inherit" });
run("restore-empty", ["src/vcs/GitVcsDriver.test.ts", "-t", "restores empty checkpoints without"]);
run("lane", ["src/vcs/GitVcsDriverCore.test.ts", "-t", "own lane", "--testTimeout=60000"]);
run("fetch-objects", ["src/vcs/GitVcsDriverCore.test.ts", "-t", "cut short", "--testTimeout=45000"], { DIAG_GIT: "1" });
run("claude-detached", ["src/orchestration-v2/Adapters/ClaudeAgentSdkQueryRunner.test.ts", "-t", "detached before a poll", "--testTimeout=45000"]);
process.exit(1);
