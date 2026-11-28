#!/usr/bin/env bun
// Renderer-only alignment check using the synthetic Tauri IPC backend.
import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { resolve } from "node:path";
import { chromium } from "playwright";

const args = process.argv.slice(2);
const arg = (name: string, fallback: string) => { const index = args.indexOf(`--${name}`); return index < 0 ? fallback : args[index + 1]!; };
const url = arg("url", "http://127.0.0.1:4265");
const out = resolve(arg("out", "/tmp/noli-265"));
const phase = arg("phase", "after");
assert.ok(phase === "before" || phase === "after");
mkdirSync(out, { recursive: true });
const item = (id: string, body: unknown) => ({ id, binding_id: "binding-1", entry_id: `entry-${id}`, turn_id: "turn-alignment", created_ms: 1, on_path: true, body });
const items = [
  item("alignment-prompt", { kind: "prompt", delivery: "prompt", state: "sent", text: "Check the issue scope." }),
  item("alignment-tool", { kind: "assistant", aborted: false, model: null, usage: null, blocks: [{ type: "tool_call", call_id: "alignment-call", name: "bash", intent: "Listing all open issues", arguments: {}, result: { text: "265", is_error: false } }] }),
  item("alignment-answer", { kind: "input", request_id: "alignment-question", title: "", state: "answered", answer: "scope: current repository", prompt: { kind: "confirm", message: "Use the current repository?" } }),
  item("alignment-thinking", { kind: "assistant", aborted: false, model: null, usage: null, blocks: [{ type: "thinking", text: "Check the selected scope before continuing." }] }),
  item("alignment-end", { kind: "turn_ended", end: "completed", retryable: false }),
];
const ipc = await Bun.file(new URL("./ipc.js", import.meta.url)).text();
const browser = await chromium.launch({ headless: true });
const results = [];
try {
  for (const viewport of [{ width: 1440, height: 900 }, { width: 480, height: 850 }]) {
    const context = await browser.newContext({ viewport, reducedMotion: "reduce", deviceScaleFactor: 1 });
    await context.route("**/*", route => new URL(route.request().url()).hostname === "127.0.0.1" ? route.continue() : route.abort());
    await context.addInitScript({ content: `window.__NOLI_FIXTURE__ = ${JSON.stringify({ replies: 0, older: 0, threads: { "thread-alignment": { title: "Answer row alignment", items } } })};\n${ipc}` });
    const page = await context.newPage();
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    await page.goto(`${url}/?backgroundThreads=0`);
    await page.locator('[data-thread-key="local/thread-alignment"] .row-hit').click();
    await page.locator(".input-line.state-answered").waitFor();
    // A completed turn folds its work; open it so the tool and thinking rows are measured.
    const fold = page.locator('.turn-fold[aria-expanded="false"]');
    if (await fold.count()) await fold.first().click();
    await page.locator('.tool-head').waitFor();
    await page.locator('[data-category="thinking"] summary').waitFor();
    if (viewport.width < 600) {
      await page.getByRole("button", { name: "Collapse sidebar", exact: true }).click();
      await page.locator("#inbox-sidebar").waitFor({ state: "hidden" });
    }
    const geometry = await page.evaluate(() => {
      const measure = (head: string, icon: string, label: string) => {
        const row = document.querySelector(head)!;
        const glyph = row.querySelector(icon)!;
        const svg = glyph.querySelector("svg")!;
        const iconBox = glyph.getBoundingClientRect();
        // Empty question titles must not introduce an extra flex gap before the arrow.
        const labelNode = row.querySelector(label)!;
        const style = getComputedStyle(glyph);
        return { iconCenter: iconBox.x + iconBox.width / 2, labelX: labelNode.getBoundingClientRect().x, iconSize: Number(svg.getAttribute("width")), stroke: getComputedStyle(svg).strokeWidth, background: style.backgroundColor, radius: style.borderRadius };
      };
      return {
        tool: measure(".tool-head", ".tool-icon", ".intent"),
        answer: measure(".input-line > .summary", ".glyph", ".arrow"),
        thinking: measure('[data-category="thinking"] summary', ".category-icon", ".group-label"),
      };
    });
    const width = viewport.width === 1440 ? "desktop" : "narrow";
    await page.screenshot({ path: `${out}/${phase}-${width}.png`, fullPage: true });
    results.push({ phase, viewport, geometry, errors });
    if (phase === "after") {
      assert.deepEqual(errors, []);
      for (const row of [geometry.answer, geometry.thinking]) {
        assert.ok(Math.abs(row.iconCenter - geometry.tool.iconCenter) < .1, `${width}: icon centers match`);
        assert.ok(Math.abs(row.labelX - geometry.tool.labelX) < .1, `${width}: label starts match`);
      }
      assert.equal(geometry.answer.iconSize, geometry.tool.iconSize);
      assert.equal(geometry.answer.stroke, geometry.tool.stroke);
      assert.equal(geometry.answer.background, "rgba(0, 0, 0, 0)");
      assert.equal(geometry.answer.radius, "0px");
    }
    await context.close();
  }
} finally {
  await Bun.write(`${out}/${phase}-geometry.json`, JSON.stringify(results, null, 2));
  await browser.close();
}
console.log(JSON.stringify(results, null, 2));
