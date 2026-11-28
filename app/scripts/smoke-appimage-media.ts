import { copyFile, mkdtemp, readdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { resolve } from "node:path";

if (process.platform !== "linux") throw new Error("AppImage media smoke requires Linux");
if (process.argv.length > 3) throw new Error("Usage: bun scripts/smoke-appimage-media.ts [AppImage]");
const root = resolve(import.meta.dir, "../..");
const bundles = resolve(root, "target/release/bundle/appimage");
const image = process.argv[2] ? resolve(process.argv[2]) : await (async () => {
  const files = (await readdir(bundles)).filter(name => name.endsWith(".AppImage"));
  if (files.length !== 1) throw new Error("Media smoke requires exactly one AppImage");
  return resolve(bundles, files[0]!);
})();
const temporary = await mkdtemp(resolve(tmpdir(), "noli-media-smoke-"));
async function run(command: string[], cwd = temporary, env = process.env) {
  const child = Bun.spawn(command, { cwd, env, stdout: "inherit", stderr: "inherit" });
  const timer = setTimeout(() => child.kill("SIGKILL"), 60_000);
  try {
    if (await child.exited !== 0) throw new Error(`Media smoke command failed: ${command[0]}`);
  } finally { clearTimeout(timer); }
}
try {
  await run([image, "--appimage-extract"]);
  const appdir = resolve(temporary, "squashfs-root");
  const flags = Bun.spawnSync(["pkg-config", "--cflags", "--libs", "webkit2gtk-4.1"], { stdout: "pipe", stderr: "inherit" });
  if (flags.exitCode !== 0) throw new Error("WebKit development files are required for the smoke probe");
  const probe = resolve(temporary, "media-probe");
  await run(["cc", resolve(import.meta.dir, "appimage-media-probe.c"), "-o", probe, ...flags.stdout.toString().trim().split(/\s+/)]);
  // Replace only the disposable extracted GUI executable. Keep the real package
  // launcher, hooks, libraries, WebKit helper and plugin search configuration.
  await copyFile(probe, resolve(appdir, "usr/bin/noli-app"));
  const wav = Buffer.alloc(44 + 48000 * 2 * 3);
  wav.write("RIFF"); wav.writeUInt32LE(wav.length - 8, 4); wav.write("WAVEfmt ", 8);
  wav.writeUInt32LE(16, 16); wav.writeUInt16LE(1, 20); wav.writeUInt16LE(1, 22);
  wav.writeUInt32LE(48000, 24); wav.writeUInt32LE(96000, 28);
  wav.writeUInt16LE(2, 32); wav.writeUInt16LE(16, 34); wav.write("data", 36);
  wav.writeUInt32LE(wav.length - 44, 40);
  for (let i = 0; i < 48000 * 3; i++) wav.writeInt16LE(Math.round(Math.sin(i * 2 * Math.PI * 440 / 48000) * 1000), 44 + i * 2);
  const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch(request) {
    if (new URL(request.url).pathname === "/tone.wav") return new Response(wav, { headers: { "Content-Type": "audio/wav" } });
    return new Response(`<audio src="/tone.wav"></audio><script>
      const audio = document.querySelector('audio');
      audio.onerror = () => document.title = 'media-failed: ' + audio.error?.message;
      audio.ontimeupdate = () => { if (!audio.paused && audio.currentTime > 0.5) document.title = 'media-passed'; };
      audio.play().catch(error => document.title = 'media-failed: ' + error);
    </script>`, { headers: { "Content-Type": "text/html" } });
  }});
  try {
    await run(["xvfb-run", "-a", resolve(appdir, "AppRun"), `http://127.0.0.1:${server.port}/`], appdir, {
      ...process.env, APPDIR: appdir, GDK_BACKEND: "x11",
      XDG_CACHE_HOME: resolve(temporary, "cache"), XDG_CONFIG_HOME: resolve(temporary, "config"),
    });
  } finally { await server.stop(true); }
} finally { await rm(temporary, { recursive: true, force: true }); }
