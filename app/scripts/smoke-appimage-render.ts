import { spawn } from "node:child_process";
import { chmod, copyFile, mkdir, mkdtemp, readdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, resolve } from "node:path";

if (process.platform !== "linux") throw new Error("AppImage renderer smoke requires Linux");
const args = process.argv.slice(2);
const liveDisplay = args.includes("--display");
const images = args.filter(argument => argument !== "--display");
if (images.length > 1 || args.filter(argument => argument === "--display").length > 1 || images.some(argument => argument.startsWith("--"))) {
  throw new Error("Usage: bun scripts/smoke-appimage-render.ts [AppImage] [--display]");
}
if (liveDisplay && !process.env.DISPLAY) throw new Error("--display requires the current X11 DISPLAY");
const bundles = resolve(import.meta.dir, "../../target/release/bundle/appimage");
const image = images[0] ? resolve(images[0]) : await (async () => {
  const files = (await readdir(bundles)).filter(name => name.endsWith(".AppImage"));
  if (files.length !== 1) throw new Error("Renderer smoke requires exactly one AppImage");
  return resolve(bundles, files[0]!);
})();
const temporary = await mkdtemp(resolve(tmpdir(), "noli-render-smoke-"));
const environment: NodeJS.ProcessEnv = {
  PATH: process.env.PATH ?? "/usr/local/bin:/usr/bin:/bin", LANG: "C.UTF-8",
  HOME: resolve(temporary, "home"), TMPDIR: resolve(temporary, "tmp"),
  XDG_DATA_HOME: resolve(temporary, "data"), XDG_CONFIG_HOME: resolve(temporary, "config"),
  XDG_CACHE_HOME: resolve(temporary, "cache"), XDG_RUNTIME_DIR: resolve(temporary, "runtime"),
  GDK_BACKEND: "x11", NO_AT_BRIDGE: "1",
  DBUS_SESSION_BUS_ADDRESS: "unix:path=/nonexistent/noli-render-bus",
  PULSE_SERVER: "unix:/nonexistent/noli-render-audio",
  // Do not inherit graphics overrides: this must test the installed launch path.
  ...(liveDisplay ? { DISPLAY: process.env.DISPLAY, XAUTHORITY: process.env.XAUTHORITY } : {}),
  // Only root CI opts out; this is never an installed launcher setting.
  ...(process.env.WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS === "1"
    ? { WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS: "1" } : {}),
};
const groups = new Set<number>();
function killGroup(pid: number) {
  try { process.kill(-pid, "SIGKILL"); } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ESRCH") throw error;
  }
}
async function run(command: string[], cwd = temporary, env = environment): Promise<string> {
  const child = spawn(command[0]!, command.slice(1), { cwd, env, detached: true, stdio: ["ignore", "pipe", "pipe"] });
  const pid = child.pid;
  if (pid) groups.add(pid);
  let output = "", bytes = 0;
  let failure: Error | undefined;
  const stop = (message: string) => { failure ??= new Error(message); if (pid) killGroup(pid); };
  const timer = setTimeout(() => stop(`Renderer smoke timed out: ${command[0]}`), 60_000);
  const collect = (chunk: Buffer) => {
    bytes += chunk.length;
    if (bytes > 1024 * 1024) { stop("Renderer smoke output limit exceeded"); return; }
    output += chunk.toString();
  };
  child.stdout.on("data", collect);
  child.stderr.on("data", collect);
  return await new Promise((accept, reject) => {
    child.on("error", error => { failure = error; });
    child.on("close", code => {
      clearTimeout(timer);
      if (pid) { killGroup(pid); groups.delete(pid); }
      if (failure || code !== 0) reject(new Error(`${failure?.message ?? `Renderer smoke failed (${code}): ${command[0]}`}\n${output}`));
      else accept(output);
    });
  });
}
const interrupted = (signal: NodeJS.Signals) => {
  for (const pid of groups) killGroup(pid);
  void rm(temporary, { recursive: true, force: true }).finally(() => process.exit(signal === "SIGINT" ? 130 : 143));
};
const onInterrupt = () => interrupted("SIGINT");
const onTerminate = () => interrupted("SIGTERM");
process.once("SIGINT", onInterrupt);
process.once("SIGTERM", onTerminate);
try {
  for (const key of ["HOME", "TMPDIR", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR"]) {
    await mkdir(environment[key]!, { recursive: true, mode: 0o700 });
  }
  await chmod(environment.XDG_RUNTIME_DIR!, 0o700);
  await run([image, "--appimage-extract"]);
  const appdir = resolve(temporary, "squashfs-root");
  const flags = (await run(["pkg-config", "--cflags", "--libs", "webkit2gtk-4.1"])).trim().split(/\s+/);
  const probe = resolve(temporary, "render-probe");
  await run(["cc", resolve(import.meta.dir, "appimage-render-probe.c"), "-o", probe, ...flags]);
  await copyFile(probe, resolve(appdir, "usr/bin/noli-app"));
  const helpers = await Array.fromAsync(new Bun.Glob("usr/**/WebKitWebProcess").scan({ cwd: appdir, onlyFiles: true, followSymlinks: true }));
  if (helpers.length !== 1) throw new Error(`Expected one packaged WebKit helper, found ${helpers.length}`);
  const packaged = { ...environment, APPDIR: appdir, WEBKIT_EXEC_PATH: dirname(resolve(appdir, helpers[0]!)) };
  const launch = [resolve(appdir, "AppRun")];
  const output = await run(liveDisplay ? launch : ["xvfb-run", "-a", ...launch], appdir, packaged);
  if (!output.split(/\r?\n/).some(line => line.startsWith("APPIMAGE_RENDER_OK "))) throw new Error(`Missing presented-frame result\n${output}`);
  console.log(output.trim());
} finally {
  process.removeListener("SIGINT", onInterrupt);
  process.removeListener("SIGTERM", onTerminate);
  for (const pid of groups) killGroup(pid);
  await rm(temporary, { recursive: true, force: true });
}
