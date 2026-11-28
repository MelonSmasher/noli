#!/usr/bin/env bun
// Uses an existing production renderer build and isolated synthetic IPC. Never launches a native app.
// bun app/scripts/qualification/optimistic-queue.ts --build app/build --out /tmp/noli-queue-ui
import assert from "node:assert/strict";
import { existsSync, mkdirSync, statSync } from "node:fs";
import { extname, join, resolve, sep } from "node:path";
import { chromium } from "playwright";
import type { Locator, Page } from "playwright";

type Phase = "delivering" | "native" | "cleared" | "history";
interface FixtureMessage { id: string; text: string; images: { name: string }[] }
interface FixtureTurn { id: string; text: string; state: string; delivery: string; history: boolean }
interface Snapshot {
  queue: { revision: number; held: string | null; items: FixtureMessage[] };
  calls: { command: string; id?: string; turn_id?: string; expected_revision?: number }[];
  turns: FixtureTurn[];
  gated: { command: string; count: number }[];
}
interface Frame { at: number; phase: string; count: number; node: number | null; rowId: string | null; cancel: boolean }
interface ProbeReport { text: string; kind: string; frames: Frame[] }
interface QueueProbe {
  hold(command: string): void;
  release(command: string): number;
  snapshot(): Snapshot;
  request(command: Record<string, unknown>): Promise<{ result?: { status: string } }>;
  begin(text: string, kind?: "timeline" | "queue"): void;
  phase(phase: string): void;
  finish(): ProbeReport;
  advance(id: string, phase: Phase): void;
  holdQueue(reason?: string): void;
}
interface Fixture { queueProbe: QueueProbe; startReply(): string; endReply(id: string): void; unhandled: string[]; THREAD: string }
interface FixtureWindow { __noliPerf: Fixture }

const args = process.argv.slice(2);
const option = (name: string, fallback?: string) => { const index = args.indexOf(`--${name}`); return index < 0 ? fallback : args[index + 1]; };
if (args.includes("--help")) {
  console.log("bun optimistic-queue.ts --build PRODUCTION_BUILD [--out /tmp/noli-queue-ui] [--chromium PATH] [--headed]");
  process.exit(0);
}
const buildArg = option("build");
if (!buildArg) throw new Error("Pass --build with an already built production renderer directory.");
const build = resolve(buildArg);
if (!existsSync(join(build, "index.html"))) throw new Error(`No production index.html at ${build}`);
const out = resolve(option("out", "/tmp/noli-queue-ui")!);
mkdirSync(out, { recursive: true });
const fixture = await Bun.file(join(import.meta.dir, "../background-profile/ipc.js")).text();
const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch(request) {
  const path = resolve(build, "." + decodeURIComponent(new URL(request.url).pathname));
  if (path !== build && !path.startsWith(build + sep)) return new Response("Not found", { status: 404 });
  const file = existsSync(path) && !statSync(path).isDirectory() ? path : join(build, "index.html");
  return new Response(Bun.file(file), { headers: { "cache-control": "no-store", ...(extname(file) === ".js" ? { "content-type": "text/javascript" } : {}) } });
} });
const browser = await chromium.launch({ headless: !args.includes("--headed"), ...(option("chromium") ? { executablePath: option("chromium") } : {}) });
const COMPOSER = ".thread .composer-slot .prompt-input, .thread .composer-slot textarea";
const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=", "base64");

async function frames(page: Page, count = 5) {
  await page.evaluate(count => new Promise<void>(resolve => {
    const next = () => { if (--count <= 0) resolve(); else requestAnimationFrame(next); };
    requestAnimationFrame(next);
  }), count);
}
async function snapshot(page: Page): Promise<Snapshot> {
  return page.evaluate(() => (window as unknown as FixtureWindow).__noliPerf.queueProbe.snapshot());
}
async function hold(page: Page, command: string) {
  await page.evaluate(command => (window as unknown as FixtureWindow).__noliPerf.queueProbe.hold(command), command);
}
async function release(page: Page, command: string) {
  const released = await page.evaluate(command => (window as unknown as FixtureWindow).__noliPerf.queueProbe.release(command), command);
  assert.equal(released, 1, `Expected one gated ${command} request`);
  await frames(page);
}
async function waitGate(page: Page, command: string) {
  await page.waitForFunction(command => (window as unknown as FixtureWindow).__noliPerf.queueProbe.snapshot().gated.some(gate => gate.command === command && gate.count === 1), command);
}
function row(page: Page, id: string) { return page.locator(`[data-queued-id="${id}"]`); }
function prompt(page: Page, text: string) { return page.locator(".thread .row.user").filter({ hasText: text }); }
async function beginClick(button: Locator, text: string, kind: "timeline" | "queue") {
  // Arm in the same event task as the actual production handler, before its first frame.
  await button.evaluate((element, { text, kind }) => {
    (window as unknown as FixtureWindow).__noliPerf.queueProbe.begin(text, kind);
    (element as HTMLButtonElement).click();
  }, { text, kind });
}
async function finish(page: Page, phases: string[]): Promise<ProbeReport> {
  await frames(page);
  const report = await page.evaluate(() => (window as unknown as FixtureWindow).__noliPerf.queueProbe.finish());
  const evidence = join(out, `frames-${page.viewportSize()?.width}-${report.text.replace(/[^a-z0-9]+/gi, "-")}.json`);
  await Bun.write(evidence, JSON.stringify(report, null, 2));
  assert.ok(report.frames.length >= phases.length * 3, `Insufficient frames for ${report.text}`);
  assert.ok(report.frames.every(frame => frame.count === 1), `Missing or duplicated row: ${JSON.stringify(report.frames.filter(frame => frame.count !== 1))}`);
  assert.equal(new Set(report.frames.map(frame => frame.node)).size, 1, "The rendered row DOM node must survive every acknowledgement boundary");
  assert.equal(new Set(report.frames.map(frame => frame.rowId)).size, 1, "The rendered row key must survive every acknowledgement boundary");
  assert.ok(report.frames[0]?.rowId, "A stable DOM row identifier is required");
  for (const phase of phases) assert.ok(report.frames.filter(frame => frame.phase === phase).length >= 3, `No sustained ${phase} frame evidence`);
  return report;
}

const results: { viewport: string; probes: ProbeReport[]; calls: Snapshot["calls"]; screenshots: string[] }[] = [];
try {
  for (const viewport of [{ name: "desktop", width: 1440, height: 1000 }, { name: "mobile", width: 390, height: 844 }]) {
    const context = await browser.newContext({ viewport: { width: viewport.width, height: viewport.height }, deviceScaleFactor: 1, reducedMotion: "reduce" });
    await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, route => route.abort());
    await context.addInitScript({ content: fixture });
    const page = await context.newPage();
    const errors: string[] = [];
    const probes: ProbeReport[] = [], screenshots: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    const shot = async (name: string) => {
      const path = join(out, `${viewport.name}-${name}.png`);
      await page.screenshot({ path, fullPage: true }); screenshots.push(path);
    };
    try {
      await page.goto(`http://127.0.0.1:${server.port}/?replies=2&older=0&backgroundThreads=0&seed=7`);
      await page.locator('[data-thread-key="local/thread-long"] .row-hit').click();
      if (viewport.width < 600) await page.getByRole("button", { name: "Collapse sidebar", exact: true }).click();
      const composer = page.locator(COMPOSER).first();
      await composer.waitFor({ state: "visible" });
      await frames(page);
      const busy = await page.evaluate(() => (window as unknown as FixtureWindow).__noliPerf.startReply());
      await frames(page);
      const add = async (text: string, attachment = false) => {
        if (attachment) await page.getByLabel("Choose files", { exact: true }).setInputFiles({ name: "queued.png", mimeType: "image/png", buffer: png });
        await composer.fill(text);
        await hold(page, "queued.add");
        await beginClick(page.getByRole("button", { name: "Queue for after this turn", exact: true }), text, "queue");
        await waitGate(page, "queued.add");
        await frames(page);
        const pending = await snapshot(page);
        const id = pending.calls.findLast(call => call.command === "queued.add")?.id;
        assert.ok(id, "queued.add requires a caller-created stable ID");
        assert.equal(pending.queue.items.some(message => message.id === id), false, "Admission remains gated while the optimistic queue row is visible");
        assert.equal(await row(page, id).getAttribute("aria-busy"), "true");
        assert.equal(await row(page, id).locator(".q-saving").innerText(), "Saving…");
        if (attachment) await shot("queue-before-admission");
        await page.evaluate(() => (window as unknown as FixtureWindow).__noliPerf.queueProbe.phase("admitted"));
        await release(page, "queued.add");
        assert.equal((await snapshot(page)).queue.items.find(message => message.id === id)?.text, text);
        assert.equal(await row(page, id).locator(".q-saving").count(), 0, "Saving clears only after durable queue publication");
        probes.push(await finish(page, ["click", "admitted"]));
        return id;
      };
      const first = await add("queue proof alpha", true);
      const second = await add("queue proof beta");
      const third = await add("queue proof gamma");
      assert.equal(await row(page, first).getByAltText("queued.png").count(), 1);
      await shot("queue-expanded");
      await page.getByRole("button", { name: "Collapse queued messages", exact: true }).click();
      assert.equal(await row(page, first).isVisible(), false);
      await shot("queue-collapsed");
      await page.getByRole("button", { name: "Expand queued messages", exact: true }).click();

      await composer.fill("unsent draft survives queue edits");
      await page.getByLabel("Choose files", { exact: true }).setInputFiles({ name: "draft.png", mimeType: "image/png", buffer: png });
      await row(page, first).getByRole("button", { name: "Edit queued message", exact: true }).click();
      assert.equal(await page.locator(".attachments").getByAltText("queued.png").count(), 1);
      await composer.fill("queue proof alpha edited");
      await hold(page, "queued.edit");
      await page.getByRole("button", { name: "Save queued message", exact: true }).click();
      await waitGate(page, "queued.edit");
      await page.waitForFunction(id => document.querySelector(`[data-queued-id="${id}"] .q-text`)?.textContent === "queue proof alpha edited", first);
      await release(page, "queued.edit");
      assert.equal((await composer.innerText()).replaceAll("\u00a0", " ").trim(), "unsent draft survives queue edits");
      assert.equal(await page.locator(".attachments").getByAltText("draft.png").count(), 1);
      assert.equal((await snapshot(page)).queue.items.find(message => message.id === first)?.images[0]?.name, "queued.png");
      await row(page, second).getByRole("button", { name: "Edit queued message", exact: true }).click();
      await composer.fill("do not save this edit");
      await row(page, second).getByRole("button", { name: "Cancel editing queued message", exact: true }).click();
      assert.equal((await composer.innerText()).replaceAll("\u00a0", " "), "unsent draft survives queue edits");
      assert.equal(await page.locator(".attachments").getByAltText("draft.png").count(), 1);
      await row(page, third).getByRole("button", { name: "Edit queued message", exact: true }).click();
      await composer.fill("my stale queue edit stays recoverable");
      const editBase = await snapshot(page);
      await page.evaluate(async ({ id, revision }) => {
        const perf = (window as unknown as FixtureWindow).__noliPerf;
        await perf.queueProbe.request({ command: "queued.edit", thread_id: perf.THREAD, id, expected_revision: revision, text: "another device edited gamma", context_source: null, images: [] });
      }, { id: third, revision: editBase.queue.revision });
      await frames(page);
      await page.getByRole("button", { name: "Save queued message", exact: true }).click();
      await page.getByRole("alert").filter({ hasText: "The queue changed" }).waitFor();
      assert.equal((await composer.innerText()).replaceAll("\u00a0", " "), "my stale queue edit stays recoverable");
      assert.equal((await snapshot(page)).queue.items.find(message => message.id === third)?.text, "another device edited gamma");
      assert.equal((await snapshot(page)).calls.findLast(call => call.command === "queued.edit")?.expected_revision, editBase.queue.revision);
      await shot("queue-stale-edit-conflict");
      await row(page, third).getByRole("button", { name: "Cancel editing queued message", exact: true }).click();
      await page.getByRole("button", { name: "Dismiss", exact: true }).last().click();
      assert.equal((await composer.innerText()).replaceAll("\u00a0", " "), "unsent draft survives queue edits");
      await composer.fill("");
      await page.getByRole("button", { name: "Remove draft.png", exact: true }).click();

      await row(page, third).getByRole("button", { name: /^Reorder queued message/ }).focus();
      await page.keyboard.press("ArrowUp");
      await page.waitForFunction(third => (window as unknown as FixtureWindow).__noliPerf.queueProbe.snapshot().queue.items[1]?.id === third, third);
      assert.deepEqual((await snapshot(page)).queue.items.map(message => message.id), [first, third, second]);
      const grip = await row(page, second).getByRole("button", { name: /^Reorder queued message/ }).boundingBox();
      const target = await row(page, first).boundingBox();
      assert.ok(grip && target);
      await page.mouse.move(grip.x + grip.width / 2, grip.y + grip.height / 2);
      await page.mouse.down();
      await page.mouse.move(target.x + 10, target.y + 2, { steps: 8 });
      await page.mouse.up();
      await page.waitForFunction(second => (window as unknown as FixtureWindow).__noliPerf.queueProbe.snapshot().queue.items[0]?.id === second, second);
      assert.deepEqual((await snapshot(page)).queue.items.map(message => message.id), [second, first, third]);
      await shot("queue-reordered");

      const stale = await snapshot(page);
      const conflict = await page.evaluate(async ({ id, revision }) => {
        const perf = (window as unknown as FixtureWindow).__noliPerf;
        try { await perf.queueProbe.request({ command: "queued.remove", thread_id: perf.THREAD, id, expected_revision: revision - 1 }); return null; }
        catch (error) { return error && typeof error === "object" && "code" in error ? error.code : String(error); }
      }, { id: third, revision: stale.queue.revision });
      assert.equal(conflict, "queued.conflict");
      assert.deepEqual((await snapshot(page)).queue, stale.queue, "Stale CAS must not mutate the queue");
      await hold(page, "queued.remove");
      await row(page, third).getByRole("button", { name: "Remove queued message", exact: true }).click();
      await waitGate(page, "queued.remove");
      assert.equal(await row(page, third).count(), 0, "Delete should render before admission");
      await release(page, "queued.remove");
      assert.deepEqual((await snapshot(page)).queue.items.map(message => message.id), [second, first]);

      const lifecycle = async (turnId: string, text: string, label: string) => {
        for (const phase of ["delivering", "native", "cleared", "history"] as const) {
          await page.evaluate(({ turnId, phase }) => {
            const probe = (window as unknown as FixtureWindow).__noliPerf.queueProbe;
            probe.phase(phase); probe.advance(turnId, phase);
          }, { turnId, phase });
          await frames(page, 8);
          assert.equal(await prompt(page, text).count(), 1);
          assert.equal(await prompt(page, text).getByRole("button", { name: "Cancel pending message", exact: true }).count(), 0);
          assert.equal(await page.locator(".queue .q-text").filter({ hasText: text }).count(), 0, "A timeline steer must not also appear as a queue notification");
          if (phase === "delivering") {
            const result = await page.evaluate(async turnId => {
              const perf = (window as unknown as FixtureWindow).__noliPerf;
              return perf.queueProbe.request({ command: "turns.cancel", thread_id: perf.THREAD, turn_id: turnId });
            }, turnId);
            assert.equal(result.result?.status, "delivered", "After native transfer cancellation must never report success");
          }
          await shot(`${label}-${phase}`);
        }
        probes.push(await finish(page, ["click", "pending", "delivering", "native", "cleared", "history"]));
      };
      await hold(page, "queued.steer");
      await beginClick(row(page, first).getByRole("button", { name: "Send queued message now", exact: true }), "queue proof alpha edited", "timeline");
      await waitGate(page, "queued.steer");
      await frames(page);
      const steer = (await snapshot(page)).calls.findLast(call => call.command === "queued.steer");
      assert.ok(steer?.turn_id, "Promotion requires a caller-created turn ID");
      await page.evaluate(() => (window as unknown as FixtureWindow).__noliPerf.queueProbe.phase("pending"));
      await release(page, "queued.steer");
      await frames(page);
      assert.equal(await prompt(page, "queue proof alpha edited").getByRole("button", { name: "Cancel pending message", exact: true }).count(), 1);
      await shot("queued-steer-pending");
      await lifecycle(steer.turn_id, "queue proof alpha edited", "queued-steer");

      await page.evaluate(() => (window as unknown as FixtureWindow).__noliPerf.queueProbe.holdQueue("restarted"));
      await page.getByRole("button", { name: "Resume", exact: true }).click();
      await page.waitForFunction(() => (window as unknown as FixtureWindow).__noliPerf.queueProbe.snapshot().queue.held === null);
      await shot("queue-resumed");
      await row(page, second).getByRole("button", { name: "Remove queued message", exact: true }).click();
      await page.waitForFunction(() => (window as unknown as FixtureWindow).__noliPerf.queueProbe.snapshot().queue.items.length === 0);

      await page.evaluate(() => {
        localStorage.setItem("noli.composer.followUpBehavior", "steer");
        window.dispatchEvent(new StorageEvent("storage", { key: "noli.composer.followUpBehavior" }));
      });
      const directSend = async (text: string, label: string, cancel = false) => {
        await composer.fill(text);
        await hold(page, "turns.send");
        await beginClick(page.getByRole("button", { name: label, exact: true }), text, "timeline");
        await waitGate(page, "turns.send");
        await frames(page);
        const turnId = (await snapshot(page)).calls.findLast(call => call.command === "turns.send")?.turn_id;
        assert.ok(turnId, "turns.send must retain its caller-created ID");
        await page.evaluate(() => (window as unknown as FixtureWindow).__noliPerf.queueProbe.phase("pending"));
        await release(page, "turns.send");
        await frames(page);
        await shot(cancel ? "cancel-pending-steer" : label === "Send message" ? "idle-prompt-pending" : "direct-steer-pending");
        if (!cancel) return turnId;
        await hold(page, "turns.cancel");
        await prompt(page, text).getByRole("button", { name: "Cancel pending message", exact: true }).click();
        await waitGate(page, "turns.cancel");
        await release(page, "turns.cancel");
        assert.equal((await snapshot(page)).turns.find(turn => turn.id === turnId)?.state, "cancelled");
        assert.ok((await prompt(page, text).innerText()).includes("Cancelled"));
        await shot("cancelled-before-delivery");
        const blocked = await page.evaluate(turnId => {
          try { (window as unknown as FixtureWindow).__noliPerf.queueProbe.advance(turnId, "delivering"); return false; }
          catch { return true; }
        }, turnId);
        assert.equal(blocked, true, "Cancelled turns cannot cross the native boundary");
        probes.push(await finish(page, ["click", "pending"]));
        return turnId;
      };
      const direct = await directSend("direct steer frame proof", "Steer the running turn");
      await lifecycle(direct, "direct steer frame proof", "direct-steer");
      await directSend("cancel pending steer proof", "Steer the running turn", true);
      await page.evaluate(busy => (window as unknown as FixtureWindow).__noliPerf.endReply(busy), busy);
      const idle = await directSend("idle prompt frame proof", "Send message");
      await lifecycle(idle, "idle prompt frame proof", "idle-prompt");
      assert.deepEqual(errors, [], "Renderer errors invalidate queue qualification");
      const unhandled = await page.evaluate(() => (window as unknown as FixtureWindow).__noliPerf.unhandled);
      assert.deepEqual(unhandled, [], "Unsupported IPC invalidates the fixture");
      const final = await snapshot(page);
      for (const command of ["queued.add", "queued.edit", "queued.move", "queued.remove", "queued.steer", "queued.resume", "turns.send", "turns.cancel"]) assert.ok(final.calls.some(call => call.command === command), `Missing ${command} acceptance evidence`);
      results.push({ viewport: viewport.name, probes, calls: final.calls, screenshots });
    } catch (error) {
      await shot("failure");
      await Bun.write(join(out, `${viewport.name}-failure.json`), JSON.stringify({ error: String(error), errors, fixture: await snapshot(page).catch(() => null) }, null, 2));
      throw error;
    } finally { await context.close(); }
  }
  await Bun.write(join(out, "report.json"), JSON.stringify({ build, results }, null, 2));
  console.log(`OPTIMISTIC_QUEUE_PASS ${join(out, "report.json")}`);
} finally {
  await browser.close();
  await server.stop(true);
}
