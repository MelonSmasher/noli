// Own only the launch boundary; the selected official SDK owns CLI/worker dispatch.
// Keep this prefix synchronous: Bun workers flush their inbox at the first yield.
const root = process.env.NOLI_OMP_SDK_ROOT;
const keys = JSON.parse(process.env.NOLI_OMP_STRIPPED_ENV);
if (!root || !Array.isArray(keys) || !keys.every(key => typeof key === "string" && /^[A-Za-z_][A-Za-z0-9_]*$/.test(key))) {
  throw new Error("Invalid managed OMP environment metadata");
}
// Finish and cache the SDK's dotenv import before erasing its results. Pinning
// during import would poison the non-procfs launch snapshot used by native bash.
require(Bun.resolveSync("@oh-my-pi/pi-utils/env.js", root));
for (const key of keys) delete process.env[key];

const { declareWorkerHostEntry } = require(Bun.resolveSync("@oh-my-pi/pi-utils/worker-host.js", root));
// Nested worker subprocesses must re-enter this boundary even from a Worker.
declareWorkerHostEntry();
const { runCli } = require(root + "/src/cli.ts");
// The official CLI dispatches worker threads on import, before its first await.
if (Bun.isMainThread) {
  const postmortem = require(Bun.resolveSync("@oh-my-pi/pi-utils/postmortem.js", root));
  postmortem.registerStdioDisconnectHandling();
  const entry = runCli(process.argv.slice(2));
  postmortem.reportUnsettledEntry(entry, () => undefined);
  entry.catch(async error => {
    const { fatal } = await import(Bun.resolveSync("@oh-my-pi/pi-utils/postmortem", root));
    fatal(error);
  });
}
