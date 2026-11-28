import { spawn } from "node:child_process";
import { chmod, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { resolve } from "node:path";

if (process.platform !== "linux") throw new Error("Composer drafts native smoke requires Linux");
if (process.argv.length > 2) throw new Error("Usage: bun scripts/smoke-composer-drafts.ts");
const temporary = await mkdtemp(resolve(tmpdir(), "noli-composer-smoke-"));
const groups = new Set<number>();
function killGroup(pid: number) {
  try { process.kill(-pid, "SIGKILL"); } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ESRCH") throw error;
  }
}
const environment: NodeJS.ProcessEnv = {
  PATH: process.env.PATH ?? "/usr/local/bin:/usr/bin:/bin", LANG: "C.UTF-8",
  HOME: resolve(temporary, "home"), TMPDIR: resolve(temporary, "tmp"),
  XDG_DATA_HOME: resolve(temporary, "data"), XDG_CONFIG_HOME: resolve(temporary, "config"),
  XDG_CACHE_HOME: resolve(temporary, "cache"), XDG_RUNTIME_DIR: resolve(temporary, "runtime"),
  GDK_BACKEND: "x11", DBUS_SESSION_BUS_ADDRESS: "unix:path=/nonexistent/noli-composer-bus",
  PULSE_SERVER: "unix:/nonexistent/noli-composer-audio", NO_AT_BRIDGE: "1",
  ...(process.env.WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS === "1"
    ? { WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS: "1" } : {}),
};
async function run(command: string[]) {
  const { promise, resolve: accept, reject } = Promise.withResolvers<string>();
  const child = spawn(command[0]!, command.slice(1), { cwd: temporary, env: environment, detached: true, stdio: ["ignore", "pipe", "pipe"] });
  const pid = child.pid;
  if (pid) groups.add(pid);
  let output = "";
  let failure: Error | undefined;
  const stop = (message: string) => { failure ??= new Error(message); if (pid) killGroup(pid); };
  const timer = setTimeout(() => stop(`Native smoke timed out: ${command[0]}`), 60_000);
  const collect = (chunk: Buffer) => {
    if (output.length + chunk.length > 1024 * 1024) { stop("Native smoke output limit exceeded"); return; }
    output += chunk.toString();
  };
  child.stdout.on("data", collect); child.stderr.on("data", collect);
  child.on("error", error => { failure = error; });
  child.on("close", (code, signal) => {
    clearTimeout(timer);
    if (pid) { killGroup(pid); groups.delete(pid); }
    if (failure || code !== 0) reject(new Error(`${failure?.message ?? `Command failed (${code ?? signal}): ${command[0]}`}\n${output}`));
    else accept(output);
  });
  return await promise;
}
const interrupted = (signal: NodeJS.Signals) => {
  for (const pid of groups) killGroup(pid);
  void rm(temporary, { recursive: true, force: true }).finally(() => process.exit(signal === "SIGINT" ? 130 : 143));
};
const onInterrupt = () => interrupted("SIGINT");
const onTerminate = () => interrupted("SIGTERM");
process.once("SIGINT", onInterrupt); process.once("SIGTERM", onTerminate);
try {
  for (const key of ["HOME", "TMPDIR", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR"]) {
    await mkdir(environment[key]!, { recursive: true, mode: 0o700 });
  }
  await chmod(environment.XDG_RUNTIME_DIR!, 0o700);
  const built = await Bun.build({ entrypoints: [resolve(import.meta.dir, "composer-drafts-scenario.ts")], target: "browser", format: "iife", write: false });
  if (!built.success) throw new AggregateError(built.logs, "Could not bundle actual composer drafts implementation");
  const source = await built.outputs[0]!.text();
  const flags = (await run(["pkg-config", "--cflags", "--libs", "webkit2gtk-4.1"])).trim().split(/\s+/);
  const probe = resolve(temporary, "storage-probe");
  await run(["cc", resolve(import.meta.dir, "appimage-storage-probe.c"), "-o", probe, ...flags]);
  for (const phase of ["write", "read"]) {
    const script = resolve(temporary, `${phase}.js`);
    await writeFile(script, `globalThis.draftSmoke = ${JSON.stringify({ phase })};\n${source}`);
    // Separate native processes share only this private on-disk profile.
    const output = await run(["xvfb-run", "-a", probe, resolve(temporary, "profile"), script]);
    if (!output.split(/\r?\n/).includes(`IDB_OK ${phase}`)) throw new Error(`Missing native ${phase} completion\n${output}`);
    console.log(output.trim());
  }
  console.log("COMPOSER_DRAFTS_WEBKIT_OK");
} finally {
  process.removeListener("SIGINT", onInterrupt); process.removeListener("SIGTERM", onTerminate);
  for (const pid of groups) killGroup(pid);
  await rm(temporary, { recursive: true, force: true });
}
