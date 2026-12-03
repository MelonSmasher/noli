import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdir } from "node:fs/promises";
import { createServer, type ViteDevServer } from "vite";

const enabled = process.env.NOLI_BROWSER_TESTS === "1";
let view: Bun.WebView | undefined;
let server: ViteDevServer | undefined;
let base: string;

beforeAll(async () => {
  if (!enabled) return;
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined,
    argv: process.env.NOLI_BROWSER_NO_SANDBOX === "1" ? ["--no-sandbox"] : [] }, width: 1040, height: 1120 });
  server = await createServer({ server: { host: "127.0.0.1", port: 0, fs: { allow: [new URL("../../test", import.meta.url).pathname] } }, clearScreen: false, plugins: [{
    name: "software-update-fixture",
    configureServer(vite) {
      vite.middlewares.use((req, res, next) => {
        if (!req.url?.startsWith("/software-update-fixture?")) return next();
        res.setHeader("Content-Type", "text/html; charset=utf-8");
        res.end(`<!doctype html><html lang="en"><head><title>Software updates fixture</title></head><body>
          <main style="width: min(630px, 65vw); max-height: 100dvh; overflow: auto;"></main>
          <script type="module" src="/test/software-updates-browser-fixture.ts"></script></body></html>`);
      });
    },
  }] });
  await server.listen();
  const address = server.httpServer?.address();
  if (!address || typeof address === "string") throw new Error("Fixture server did not bind");
  base = `http://127.0.0.1:${address.port}/software-update-fixture`;
}, 30_000);

afterAll(async () => { view?.close(); await server?.close(); });
const js = <T = unknown>(code: string) => view!.evaluate<T>(code);
const element = (selector: string) => `document.querySelector(${JSON.stringify(selector)})`;
const stack = 'aside[aria-label="Software updates"]';
const desktop = '[aria-label="Noli desktop update"]';
const codex = 'section[aria-label="Codex update"]';
const settingsUpdate = "#machine-studio-codex-install";

async function until(code: string) {
  const end = performance.now() + 15_000;
  while (!await js<boolean>(code)) {
    if (performance.now() > end) throw new Error(`Browser condition did not become true: ${code} (${await js(`document.body.innerText`)})`);
    await Bun.sleep(20);
  }
}

async function visit(query = "") {
  await view!.navigate(`${base}?${query}`);
  await until(`!!${element(codex)}`);
}

async function capture(name: string) {
  const shots = process.env.NOLI_BROWSER_SCREENSHOT_DIR;
  if (!shots) return;
  await mkdir(shots, { recursive: true });
  const clip = await js<{ x: number; y: number; width: number; height: number }>(`(async () => {
    const notice = ${element(stack)};
    await Promise.allSettled([...notice.querySelectorAll('.update-toast')].flatMap(card => card.getAnimations().map(animation => animation.finished)));
    const r = notice.getBoundingClientRect();
    return { x: Math.max(0, r.left), y: r.top, width: Math.min(r.width, innerWidth - r.left), height: r.height };
  })()`);
  const shot = await view!.cdp("Page.captureScreenshot", { format: "png", clip: { ...clip, scale: 1 } }) as { data: string };
  await Bun.write(`${shots}/${name}.png`, Buffer.from(shot.data, "base64"));
}

test.skipIf(!enabled)("providers group by release and share optimistic admission and errors with Settings", async () => {
  await visit("settings");
  await until(`!!${element(desktop)}`);
  expect(await js<number>(`${element(codex)}.querySelectorAll('.machine-update').length`)).toBe(2);
  expect(await js<string>(`${element(codex)}.innerText`)).not.toContain("Older server");
  expect(await js<string>(`${element(stack)}.innerText`)).toContain("OMP update");
  expect(await js<string>(`${element(stack)}.innerText`)).toContain("Bridge update");
  const sdkCard = '[aria-label="Claude Code update, SDK 0.2.16"]';
  expect(await js<string>(`${element(sdkCard)}.innerText`)).toContain("SDK 0.2.16 update");
  expect(await js<boolean>(`!!${element(`${sdkCard} .version-arrow`)}`)).toBe(false);
  expect(await js<boolean>(`!!${element(`${codex} .version-arrow[aria-label="to"]`)}`)).toBe(true);
  const studioUpdate = '[aria-label="Update Codex on Studio"]';
  await js(`(() => { ${element(settingsUpdate)}.click(); ${element(studioUpdate)}.click(); })()`);
  await until(`${element(codex)}.innerText.includes("Updating…") && ${element(settingsUpdate)}.disabled`);
  expect(await js<Record<string, unknown>[]>(`updateFixture.calls.filter(c => c.name === "client_call")`)).toEqual([
    { name: "client_call", args: { machineId: "studio", call: { command: { command: "codex.update", offer: "codex-studio", operation_id: expect.any(String) }, expected: null } } },
  ]);
  expect(await js<boolean>(`${element('[aria-label="Update Codex on Build server"]')}.disabled`)).toBe(false);
  await js(`updateFixture.provider.reject(new Error("Codex could not download. Reconnect the server and try again."))`);
  await until(`!!${element('[aria-label="Retry Codex on Studio"]')} && ${element('#machine-studio-codex [role="alert"]')}.innerText.includes("Reconnect")`);
  await capture("software-updates-provider-failure");
  await js(`${element('[aria-label="Dismiss Codex update on Studio"]')}.click()`);
  await until(`!${element(codex)}.innerText.includes("Studio")`);
  await js(`updateFixture.replaceOffer("codex-studio-next", "1.4")`);
  await until(`!![...document.querySelectorAll(${JSON.stringify(codex)})].find(section => section.innerText.includes("1.4") && section.innerText.includes("Studio"))`);
  await js(`updateFixture.store.servers.build.info.omp_setup.claude_code_update = updateFixture.offer("claude-build", "1.0", "0.2.17")`);
  await until(`!!${element('[aria-label="Claude Code update, SDK 0.2.16"]')} && !!${element('[aria-label="Claude Code update, SDK 0.2.17"]')}`);
  await js(`(() => { const current = updateFixture.store.servers.studio.info.omp_setup.codex_update;
    Object.assign(current, { current_version: "1.4", available_version: null, offer: null,
      operation: { id: "completed", offer: "codex-studio-next", state: "succeeded", version: "1.4", started_ms: 101, finished_ms: 102 } }); })()`);
  await until(`${element(stack)}.innerText.includes("Updated to 1.4") && ${element('#machine-studio-codex')}.innerText.includes("Updated to 1.4")`);
}, 45_000);

test.skipIf(!enabled)("desktop install is optimistic, reconciles its offer and preserves the native link-only and recovery paths", async () => {
  await visit();
  await until(`!!${element(`${desktop} .primary`)}`);
  await capture("software-updates");
  await js(`${element(`${desktop} .primary`)}.click()`);
  await until(`${element(desktop)}.innerText.includes("Starting update…") && !${element(`${desktop} .primary`)}`);
  expect(await js<Record<string, unknown>[]>(`updateFixture.calls.filter(c => c.name === "desktop_update_install")`)).toEqual([
    { name: "desktop_update_install", args: { offerId: "0.2.0" } },
  ]);
  await js(`updateFixture.setDesktop(updateFixture.desktopOffer("0.3.0")).then(() => updateFixture.native.reject({
    class: "conflict", code: "desktop_update.offer_changed", message: "Review the new release.", correlation_id: "test", retry: { kind: "never" }
  }))`);
  await until(`${element(desktop)}.innerText.includes("0.3.0") && ${element(`${desktop} .primary`)}?.textContent === "Update and relaunch" && !${element(`${desktop} .primary`)}.disabled`);
  expect(await js<number>(`updateFixture.calls.filter(c => c.name === "desktop_update_install").length`)).toBe(1);
  await js(`updateFixture.setDesktop({ ...updateFixture.desktopOffer("0.3.0"), operation: { offer_id: "0.3.0", version: "0.3.0", phase: "downloading", downloaded_bytes: 50331648, total_bytes: 125829120 } })`);
  await until(`${element(`${desktop} progress`)}?.value === 50331648`);
  await capture("software-updates-desktop-download");
  await js(`updateFixture.setDesktop({ ...updateFixture.desktopOffer("0.3.0"), offer: null, recovery: { attempt_id: "attempt", from_version: "0.1.0", to_version: "0.3.0", state: "interrupted", message: "The update was interrupted.", backup_path: "/home/user/Noli.backup", docs_url: "https://github.com/MelonSmasher/noli/blob/main/docs/desktop-updates.md#recovery" } })`);
  await until(`${element(desktop)}.innerText.includes("/home/user/Noli.backup")`);
  await js(`${element(`${desktop} button`)}.click()`);
  await until(`!${element(desktop)}`);
  expect(await js<Record<string, unknown>>(`updateFixture.calls.find(c => c.name === "desktop_update_resolve")`)).toEqual({ name: "desktop_update_resolve", args: { attemptId: "attempt" } });
  await js(`updateFixture.setDesktop({ ...updateFixture.desktopOffer("0.3.0"), current_version: "0.3.0", offer: null, completed: { from_version: "0.1.0", version: "0.3.0" } })`);
  await until(`${element(desktop)}?.innerText.includes("Updated to 0.3.0")`);
  await js(`${element(`${desktop} button`)}.click()`);
  await until(`!${element(desktop)}`);
  await visit("link");
  await until(`${element(desktop)}?.innerText.includes("Download")`);
  expect(await js<string>(`${element(desktop)}.innerText`)).toContain("Update Noli through Flatpak.");
  expect(await js(`${element(`${desktop} .primary`)}`)).toBeNull();
  await js(`[...${element(desktop)}.querySelectorAll("a")].find(a => a.textContent === "Download").click()`);
  expect(await js<string>(`updateFixture.calls.find(c => c.name === "links_open")?.args.url`)).toBe("https://github.com/MelonSmasher/noli/releases/tag/v0.2.0");
  await visit("web");
  expect(await js<boolean>(`!!${element(desktop)} || updateFixture.calls.some(c => c.name.startsWith("desktop_update_"))`)).toBe(false);
}, 70_000);

test.skipIf(!enabled)("the layout reports update progress and distinguishes update cancellation from draft failure", async () => {
  await visit("shutdown");
  await until(`updateFixture.calls.some(c => c.name === "drafts_shutdown_ready")`);
  const overlay = element(".draft-shutdown-overlay");
  const draftError = element(".draft-lifecycle-notice");
  await js(`updateFixture.emit("noli://drafts-flush", { request_id: "update", intent: "update" })`);
  await until(`${overlay}?.innerText === "Saving drafts before updating Noli…"`);
  await until(`updateFixture.calls.some(c => c.name === "drafts_shutdown_complete" && c.args.requestId === "update" && c.args.saved)`);
  await js(`updateFixture.emit("noli://drafts-flush-cancelled", { request_id: "older", reason: "drafts" })`);
  expect(await js<string>(`${overlay}.innerText`)).toBe("Saving drafts before updating Noli…");

  await js(`updateFixture.setDesktop({ ...updateFixture.desktopOffer("0.2.0"), operation: { offer_id: "0.2.0", version: "0.2.0", phase: "installing", downloaded_bytes: 1, total_bytes: 1 } })`);
  await until(`${overlay}?.innerText === "Installing…"`);
  await js(`updateFixture.setDesktop({ ...updateFixture.desktopOffer("0.2.0"), failure: { offer_id: "0.2.0", version: "0.2.0", stage: "install", message: "Local work could not be drained.", retryable: true } })`);
  await until(`${overlay}?.innerText === "Local work could not be drained."`);
  await js(`updateFixture.emit("noli://drafts-flush-cancelled", { request_id: "update", reason: "update" })`);
  await until(`!${overlay} && !${draftError} && ${element(desktop)}?.innerText.includes("Local work could not be drained.")`);

  await js(`updateFixture.emit("noli://drafts-flush", { request_id: "quit", intent: "quit" })`);
  await until(`${overlay}?.innerText === "Saving drafts before quitting…"`);
  await js(`updateFixture.emit("noli://drafts-flush-cancelled", { request_id: "quit", reason: "drafts" })`);
  await until(`!${overlay} && ${draftError}?.innerText.includes("Draft saving did not complete. Noli stayed open; retry storage and quit again.")`);
}, 45_000);
