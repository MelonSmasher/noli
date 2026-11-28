import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const module = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
const runtime = (path: string) => JSON.stringify(new URL(`../../../node_modules/svelte/src/${path}`, import.meta.url).href);
async function serverComponent(file: string, replacements: [RegExp, string][] = []) {
  const source = file.endsWith(".svelte") ? await readFile(new URL(file, import.meta.url), "utf8") : file;
  let code = compile(source, { filename: file.endsWith(".svelte") ? file : "Stub.svelte", generate: "server", dev: false }).js.code
    .replace(/['"]svelte\/internal\/server['"]/g, runtime("internal/server/index.js"))
    .replace(/['"]svelte['"]/g, runtime("index-server.js"));
  for (const [from, to] of replacements) code = code.replace(from, to);
  return module(code);
}

// data: modules are cached by URL, so every render shares these stand-ins.
const radio: Record<string, unknown> = {};
const store: Record<string, unknown> = { view: "inbox" };
Object.assign(globalThis as Record<string, unknown>, { __radioToolState: radio, __radioToolStore: store });
const icon = await serverComponent(`<script lang="ts">let { name } = $props();</script><i data-icon={name}></i>`);
const radioUrl = await serverComponent("RadioTool.svelte", [
  [/['"]\$lib\/radio\/radio\.svelte['"]/g, JSON.stringify(module("export const radio = globalThis.__radioToolState; export const radioStorage = { get: (_, fallback) => fallback, set() {} };"))],
  [/['"]\$lib\/radio\/player['"]/g, JSON.stringify(module("export const radioNetwork = {}; export function artistLookup() { return {}; }"))],
  [/['"]\$lib\/surface['"]/g, JSON.stringify(module("export function surfaceVisibility() { return () => true; }"))],
  [/['"]\$lib\/escape-layers['"]/g, JSON.stringify(module("export function openEscapeLayer() { return () => {}; }"))],
  [/['"]\$lib\/api['"]/g, JSON.stringify(module("export async function openLink() {}"))],
  [/['"]@melonsmasher\/noli-presentation\/radio['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/radio"))],
  [/['"]\.\/Icon\.svelte['"]/g, JSON.stringify(icon)],
]);
// The compiled production components are runtime data: URLs; no static import can name them.
const RadioTool = (await import(radioUrl)).default;
const AppNav = (await import(await serverComponent("AppNav.svelte", [
  [/['"]\$lib\/store\.svelte['"]/g, JSON.stringify(module("export const store = globalThis.__radioToolStore;"))],
  [/['"]\.\/Icon\.svelte['"]/g, JSON.stringify(icon)],
  [/['"]\.\/RadioTool\.svelte['"]/g, JSON.stringify(radioUrl)],
]))).default;

function state(status: string, overrides: Record<string, unknown> = {}) {
  Object.assign(radio, {
    enabled: true, player: {}, status, active: status === "live" || status === "connecting", mode: "levels", freshness: "fresh", freshnessLabel: "",
    station: { id: "nightride", name: "Nightride FM", url: "https://stream.nightride.fm/nightride.mp3" }, favorites: [], volume: 25, pageVisible: true, drawing: true,
    connect: () => () => {}, show: () => () => {},
  }, overrides);
}
const tool = (body: string) => body.match(/<button[^>]*class="sidebar-tool radio-tool[^"]*"[^>]*>[\s\S]*?<\/button>/)?.[0] ?? "";

test("the rail shows no radio button while the radio is disabled in settings", () => {
  state("paused", { enabled: false, player: null });
  expect(render(RadioTool).body).not.toContain("radio-tool");
  expect(render(AppNav).body).not.toContain("radio-tool");
});

test("a stopped radio is a plain rail tool with the radio glyph", () => {
  state("paused");
  const button = tool(render(RadioTool).body);
  expect(button).toContain('aria-label="Radio"');
  expect(button).toContain('data-tooltip="Radio"');
  expect(button).toContain('aria-expanded="false"');
  expect(button).toContain('data-icon="radio"');
  expect(button).not.toMatch(/class="[^"]*\blive\b/);
});

test("a playing radio is accent-tinted, names its station and shows the waveform instead of the glyph", () => {
  state("live");
  const button = tool(render(RadioTool).body);
  expect(button).toContain('aria-label="Radio, playing"');
  expect(button).toMatch(/class="sidebar-tool radio-tool[^"]*\blive\b/);
  expect(button).toContain('data-tooltip="Radio: Nightride FM"');
  expect(button).toMatch(/<span class="mini[^"]*" aria-hidden="true">[⠀-⣿]{6}<\/span>/);
  expect(button).not.toContain("data-icon");

  state("live", { freshness: "stale", freshnessLabel: "Visualization delayed" });
  const late = tool(render(RadioTool).body);
  expect(late).toContain(">LATE</span>");
  expect(late).toContain(`data-tooltip="Radio: Nightride FM\nVisualization delayed"`);
});

test("connecting is not yet playing", () => {
  state("connecting");
  expect(tool(render(RadioTool).body)).toContain('aria-label="Radio"');
});

test("the radio button follows Settings and Metrics in the rail's tab order", () => {
  state("paused");
  const body = render(AppNav).body;
  const settings = body.indexOf('data-view="settings"'), metrics = body.indexOf('data-view="usage"'), radioButton = body.indexOf("radio-tool");
  expect(settings).toBeGreaterThan(-1);
  expect(metrics).toBeGreaterThan(settings);
  expect(radioButton).toBeGreaterThan(metrics);
  // Same rail tool as its neighbours: shared size, hover, pressed and focus styling.
  expect(body.match(/class="sidebar-tool[ "]/g)).toHaveLength(3);
});
