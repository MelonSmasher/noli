import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { chmod, copyFile, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, resolve } from "node:path";

if (process.platform !== "linux") throw new Error("AppImage storage smoke requires Linux");
if (process.argv.length > 3) throw new Error("Usage: bun scripts/smoke-appimage-storage.ts [AppImage]");
const root = resolve(import.meta.dir, "../..");
const bundles = resolve(root, "target/release/bundle/appimage");
const image = process.argv[2] ? resolve(process.argv[2]) : await (async () => {
  const files = (await readdir(bundles)).filter(name => name.endsWith(".AppImage"));
  if (files.length !== 1) throw new Error("Storage smoke requires exactly one AppImage");
  return resolve(bundles, files[0]!);
})();
const fixture = resolve(import.meta.dir, "appimage-storage-fixture.sql");
// Lossless export of the synthetic WebKit 2.52.6 profile: NUL-containing IDBKEY
// uses CAST(hex AS TEXT), and the generator supplied the sentinel with ASCII JS escapes.
const sql = await readFile(fixture);
if (createHash("sha256").update(sql).digest("hex") !== "555f4ccbe885162269447188d5700eb717a4b8b9a4f8fc4d995a3baf1e9e7b7b") {
  throw new Error("Synthetic metadata-v2 fixture checksum mismatch");
}
const temporary = await mkdtemp(resolve(tmpdir(), "noli-storage-smoke-"));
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
  GDK_BACKEND: "x11",
  // Never connect to the user's session bus, audio server or accessibility bus.
  DBUS_SESSION_BUS_ADDRESS: "unix:path=/nonexistent/noli-storage-bus",
  PULSE_SERVER: "unix:/nonexistent/noli-storage-audio", NO_AT_BRIDGE: "1",
  // CI explicitly opts out only for its root Docker smoke; never install this flag.
  ...(process.env.WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS === "1"
    ? { WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS: "1" } : {}),
};
async function run(command: string[], cwd = temporary, env = environment, timeout = 60_000): Promise<string> {
  const { promise, resolve: accept, reject } = Promise.withResolvers<string>();
  const child = spawn(command[0]!, command.slice(1), { cwd, env, detached: true, stdio: ["ignore", "pipe", "pipe"] });
  let output = "";
  let failure: Error | undefined;
  const pid = child.pid;
  if (pid) groups.add(pid);
  const stop = (message: string) => {
    failure ??= new Error(message);
    if (pid) killGroup(pid);
  };
  const timer = setTimeout(() => stop(`Storage smoke timed out: ${command[0]}`), timeout);
  const collect = (chunk: Buffer) => {
    if (output.length + chunk.length > 1024 * 1024) { stop("Storage smoke output limit exceeded"); return; }
    output += chunk.toString();
  };
  child.stdout.on("data", collect);
  child.stderr.on("data", collect);
  child.on("error", error => { failure = error; });
  child.on("close", (code, signal) => {
    clearTimeout(timer);
    if (pid) { killGroup(pid); groups.delete(pid); }
    if (failure || code !== 0) reject(new Error(`${failure?.message ?? `Command failed (${code ?? signal}): ${command[0]}`}\n${output}`));
    else accept(output);
  });
  return await promise;
}
const profile = resolve(temporary, "profile");
const database = resolve(profile, "databases/indexeddb/v1/tauri_localhost_0/325EE1B42BB85EB7105EB9A28FF211A59D5DCE0A76F583F9EBF6A9D5077B2674/IndexedDB.sqlite3");

// Real IDB requests and transaction completion, not source matching or echoed markers.
function phaseScript(phase: "write" | "read" | "retained") {
  return `
(async () => {
  const phase = ${JSON.stringify(phase)};
  const goldenKey = 'local/golden-upgrade-thread#binding';
  const golden = {text: 'Saved before the packaged runtime upgrade — preserved', images: []};
  const drafts = [
    ['local/storage-compatibility#binding', {text: 'Local saved draft — café 🐝\\nsecond line', images: []}],
    ['mesh-diagnostic/storage-compatibility#binding', {text: 'Mesh diagnostic draft — 東京 🌻\\nindependent scope', images: []}],
  ];
  function exact(actual, expected, label) {
    if (!actual || Object.keys(actual).sort().join(',') !== 'images,text' ||
        actual.text !== expected.text || !Array.isArray(actual.images) || actual.images.length !== 0) {
      throw new Error(label + ': decoded draft mismatch ' + JSON.stringify(actual));
    }
  }
  const opened = Promise.withResolvers();
  const request = indexedDB.open('noli-composer-drafts', 1);
  request.onupgradeneeded = () => { request.transaction.abort(); opened.reject(new Error('Missing existing database/origin: upgradeneeded')); };
  request.onblocked = () => opened.reject(new Error('Existing database open blocked'));
  request.onerror = () => opened.reject(new Error('Existing metadata-v2 open failed: ' + request.error?.name + ': ' + request.error?.message));
  request.onsuccess = () => opened.resolve(request.result);
  const db = await opened.promise;
  db.onversionchange = () => { throw new Error('Unexpected database version change'); };
  async function transaction(mode, action) {
    const completed = Promise.withResolvers();
    const tx = db.transaction('drafts', mode);
    tx.oncomplete = () => completed.resolve();
    tx.onabort = tx.onerror = () => completed.reject(new Error('Transaction failed: ' + tx.error?.message));
    try { action(tx.objectStore('drafts')); } catch (error) { tx.abort(); completed.reject(error); }
    return await completed.promise;
  }
  await transaction('readonly', store => {
    const request = store.get(goldenKey);
    request.onsuccess = () => { try { exact(request.result, golden, 'Original sentinel'); } catch (error) { window.probeError = error; } };
    for (const [key, value] of drafts) {
      const request = store.get(key);
      request.onsuccess = () => {
        try {
          if (phase === 'read') exact(request.result, value, key);
          else if (request.result !== undefined) throw new Error('Unexpected diagnostic row: ' + key);
        } catch (error) { window.probeError = error; }
      };
    }
  });
  if (window.probeError) throw window.probeError;
  if (phase !== 'retained') {
    await transaction('readwrite', store => {
      for (const [key, value] of drafts) {
        if (phase === 'write') store.put(value, key);
        else store.delete(key);
      }
    });
  }
  db.close();
  document.title = 'IDB_OK ' + phase;
})().catch(error => { document.title = 'IDB_FAIL ' + error.message; });
window.onerror = (_message, _source, _line, _column, error) => { document.title = 'IDB_FAIL ' + (error?.message || _message); };
window.onunhandledrejection = event => { document.title = 'IDB_FAIL ' + event.reason; };
`;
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
  const probe = resolve(temporary, "storage-probe");
  await run(["cc", resolve(import.meta.dir, "appimage-storage-probe.c"), "-o", probe, ...flags]);
  // Only the disposable GUI is replaced: launch hooks, helpers and runtime stay packaged.
  await copyFile(probe, resolve(appdir, "usr/bin/noli-app"));
  await mkdir(dirname(database), { recursive: true });
  await run(["python3", "-c", `
import pathlib, sqlite3, sys
sql = pathlib.Path(sys.argv[1]).read_text(encoding='utf-8')
with sqlite3.connect(sys.argv[2]) as db:
    db.create_collation('IDBKEY', lambda a, b: (a > b) - (a < b))
    db.executescript(sql)
    assert db.execute("SELECT value FROM IDBDatabaseInfo WHERE key='MetadataVersion'").fetchone() == ('2',)
    assert db.execute("SELECT typeof(value) FROM IDBDatabaseInfo WHERE key='DatabaseName'").fetchone() == ('blob',)
    assert db.execute('SELECT count(*) FROM Records').fetchone() == (1,)
`, fixture, database]);
  const helpers = await Array.fromAsync(new Bun.Glob("usr/**/WebKitWebProcess").scan({ cwd: appdir, onlyFiles: true, followSymlinks: true }));
  if (helpers.length !== 1) throw new Error(`Expected one packaged WebKit helper, found ${helpers.length}`);
  const packaged = { ...environment, APPDIR: appdir, WEBKIT_EXEC_PATH: dirname(resolve(appdir, helpers[0]!)) };
  for (const phase of ["write", "read", "retained"] as const) {
    const script = resolve(temporary, `${phase}.js`);
    await writeFile(script, phaseScript(phase));
    const output = await run(["xvfb-run", "-a", resolve(appdir, "AppRun"), profile, script], appdir, packaged);
    if (!output.split(/\r?\n/).includes(`IDB_OK ${phase}`)) throw new Error(`Missing native ${phase} completion\n${output}`);
    console.log(output.trim());
  }
  console.log("APPIMAGE_STORAGE_COMPATIBILITY_OK");
} finally {
  process.removeListener("SIGINT", onInterrupt);
  process.removeListener("SIGTERM", onTerminate);
  for (const pid of groups) killGroup(pid);
  await rm(temporary, { recursive: true, force: true });
}
