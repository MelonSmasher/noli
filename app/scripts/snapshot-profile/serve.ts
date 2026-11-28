#!/usr/bin/env bun
// Serve an UNCHANGED production Svelte build plus actual snapshot-profile exports.
// Usage (build/export preparation remains the caller's responsibility):
//   bun app/scripts/snapshot-profile/serve.ts --data /tmp/profile37/optimized \
//     --build app/build --out /tmp/profile37/ui-optimized.json --port 0
// stdout prints {url, initScriptUrl, metadataUrl, reportUrl, out} once ready.
// Opening url automatically installs the adapter BEFORE production app scripts.
// Alternatively fetch initScriptUrl as text and use browser.open({url,
// init_scripts:[script], viewport:{width:1440,height:900}, headed:false}).
// Browser workflow, using the app's actual controls:
//   await window.__noliSnapshotProfile.ready;
//   window.__noliSnapshotProfile.report().threadSelector // click this sidebar row
//   // Wait until report().pendingPaints===0 and paints has a snapshot record.
// If the actual info.json reports no installed OMP, close the production setup
// dialog with .omp-setup .text-button; the adapter never rewrites ServerInfo.
// report().historyProbes offers exact older-page text for Find/visual proof.
//   // Screenshot with browser.screenshot(); .thread .scroll can scroll to the top.
//   // Click .thread .older ("Load earlier messages"), then:
//   await window.__noliSnapshotProfile.verifyHistory(); // actual production cache
//   await window.__noliSnapshotProfile.save();          // writes --out report
// Reload/new browser page for independent repeats; save() appends each report.
// No live server is emulated: exact native.json/history.json/shell.json/info.json
// are required. Peripheral IPC support and paint limitations appear in reports.
import { existsSync, statSync } from "node:fs";
import { dirname, extname, join, resolve, sep } from "node:path";
import { mkdir } from "node:fs/promises";

const usage = "bun app/scripts/snapshot-profile/serve.ts --data DIR --build APP_BUILD --out PATH [--port 0] [--host 127.0.0.1]";
const args = process.argv.slice(2);
if (args.includes("--help") || args.includes("-h")) { console.log(usage); process.exit(0); }
const options = new Map<string, string>();
for (let index = 0; index < args.length; index += 2) {
  const name = args[index], value = args[index + 1];
  if (!["--data", "--build", "--out", "--port", "--host"].includes(name) || !value || value.startsWith("--") || options.has(name)) throw new Error(`Invalid arguments; ${usage}`);
  options.set(name, value);
}
for (const required of ["--data", "--build", "--out"]) if (!options.has(required)) throw new Error(`Missing ${required}; ${usage}`);
const data = resolve(options.get("--data")!), build = resolve(options.get("--build")!), out = resolve(options.get("--out")!);
const hostname = options.get("--host") ?? "127.0.0.1", port = Number(options.get("--port") ?? "0");
if (!Number.isInteger(port) || port < 0 || port > 65535) throw new Error("--port must be an integer in 0..65535");
if (!existsSync(join(build, "index.html"))) throw new Error("--build must be a production app build containing index.html");
const texts: Record<string, string> = {}, inputs: Record<string, { filename: string; bytes: number; sha256: string }> = {};
for (const name of ["native", "history", "info", "shell"]) {
  const filename = join(data, `${name}.json`);
  const bytes = await Bun.file(filename).arrayBuffer();
  texts[name] = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  // Parse only to reject malformed source files; renderer JSON.parse is separately
  // measured in the browser, using the original serialized bytes as text.
  JSON.parse(texts[name]);
  inputs[name] = { filename, bytes: bytes.byteLength, sha256: new Bun.CryptoHasher("sha256").update(bytes).digest("hex") };
}
const metadata = { data, build, inputs, startedAt: new Date().toISOString(), nativeDesktop: false };
const config = `window.__NOLI_SNAPSHOT_PROFILE__=${JSON.stringify({ dataset: metadata, texts })};\n`;
const initScript = config + await Bun.file(join(import.meta.dir, "ipc.js")).text();
const index = await Bun.file(join(build, "index.html")).text();
if (!/<head(?:\s[^>]*)?>/i.test(index)) throw new Error("Production index.html has no head element for pre-app adapter installation");
const html = index.replace(/<head(?:\s[^>]*)?>/i, "$&<script src=\"/__snapshot_profile/init.js\"></script>");
const reports: unknown[] = [];
let saveChain = Promise.resolve();
const noStore = { "cache-control": "no-store" };
const json = (value: unknown, status = 200) => new Response(JSON.stringify(value, null, 2), { status, headers: { ...noStore, "content-type": "application/json" } });
const contentTypes: Record<string, string> = { ".js": "text/javascript", ".css": "text/css", ".html": "text/html", ".json": "application/json", ".svg": "image/svg+xml", ".wasm": "application/wasm" };
const service = Bun.serve({
  hostname, port, maxRequestBodySize: 32 * 1024 * 1024,
  async fetch(request) {
    try {
      const url = new URL(request.url), pathname = decodeURIComponent(url.pathname);
      if (pathname === "/__snapshot_profile/init.js") {
        if (request.method !== "GET") return new Response("Method not allowed", { status: 405 });
        return new Response(initScript, { headers: { ...noStore, "content-type": "text/javascript" } });
      }
      if (pathname === "/__snapshot_profile/meta") return json({ ...metadata, out, reportsSaved: reports.length });
      if (pathname === "/__snapshot_profile/report") {
        if (request.method === "GET") return json({ metadata, reports });
        if (request.method !== "POST") return new Response("Method not allowed", { status: 405 });
        const report = await request.json();
        if (typeof report !== "object" || report === null || Array.isArray(report) || (report as Record<string, unknown>).schemaVersion !== 1) return json({ error: "Expected schemaVersion:1 browser report" }, 400);
        const reportIndex = reports.length;
        reports.push(report);
        // Serialize saves so simultaneous tabs cannot race output writes.
        const save = saveChain.then(async () => {
          await mkdir(dirname(out), { recursive: true });
          await Bun.write(out, JSON.stringify({ metadata, reports }, null, 2) + "\n");
        });
        saveChain = save.catch(() => {});
        await save;
        return json({ saved: true, out, reportIndex });
      }
      if (pathname.startsWith("/__snapshot_profile/data/")) {
        const name = pathname.slice("/__snapshot_profile/data/".length);
        if (!["native.json", "history.json", "info.json", "shell.json"].includes(name)) return new Response("Not found", { status: 404 });
        return new Response(texts[name.slice(0, -5)], { headers: { ...noStore, "content-type": "application/json" } });
      }
      if (request.method !== "GET" && request.method !== "HEAD") return new Response("Method not allowed", { status: 405 });
      const path = resolve(build, "." + pathname);
      if (path !== build && !path.startsWith(build + sep)) return new Response("Not found", { status: 404 });
      if (path === build || path === join(build, "index.html")) return new Response(request.method === "HEAD" ? null : html, { headers: { ...noStore, "content-type": "text/html" } });
      if (existsSync(path) && statSync(path).isFile()) return new Response(request.method === "HEAD" ? null : Bun.file(path), { headers: { ...noStore, ...(contentTypes[extname(path)] ? { "content-type": contentTypes[extname(path)] } : {}) } });
      if (extname(path)) return new Response("Not found", { status: 404 });
      return new Response(request.method === "HEAD" ? null : html, { headers: { ...noStore, "content-type": "text/html" } });
    } catch (error) {
      return json({ error: error instanceof Error ? error.message : String(error) }, 500);
    }
  },
});
const url = `http://${hostname.includes(":") ? `[${hostname}]` : hostname}:${service.port}`;
console.log(JSON.stringify({ url, initScriptUrl: `${url}/__snapshot_profile/init.js`, metadataUrl: `${url}/__snapshot_profile/meta`, reportUrl: `${url}/__snapshot_profile/report`, out }));
