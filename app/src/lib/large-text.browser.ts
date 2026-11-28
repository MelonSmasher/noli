// Browser suite (`bun run test:browser`): 4 MiB text in the production
// Markdown and CodeBlock components, mounted in Chrome (#277). Counters, not
// clocks: no Markdown render or highlight call, a chunked DOM holding all of
// the text, and Copy handing over exactly that text. Small text is the
// positive control that the counters see the ordinary paths.
import { afterAll, expect, test } from "bun:test";
import { compile, compileModule } from "svelte/compiler";
import { existsSync } from "node:fs";
import { createHash } from "node:crypto";

const lib = new URL("./", import.meta.url).pathname;
const transpiler = new Bun.Transpiler({ loader: "ts" });
// Counted stand-ins for the parsers; everything else is production code.
// Markdown's store, forge and context dependencies are never reached by a
// render without links, so they are inert stubs.
const stubs: Record<string, string> = {
  "$lib/markdown": `const counts = (globalThis.__counts ??= { markdown: 0, highlight: 0 });
    export function renderMarkdown(source) { counts.markdown++; return "<p>" + source.replaceAll("&", "&amp;").replaceAll("<", "&lt;") + "</p>"; }
    export function renderMessageBlocks(source) { counts.markdown++; return { html: "<p>" + source.replaceAll("&", "&amp;").replaceAll("<", "&lt;") + "</p>", blocks: null }; }
    export function clickedLink() { return null; }`,
  "highlight.js/lib/common": `const counts = (globalThis.__counts ??= { markdown: 0, highlight: 0 });
    export default { getLanguage: () => true, highlight(text) { counts.highlight++; return { value: text.replaceAll("&", "&amp;").replaceAll("<", "&lt;") }; } };`,
  "$lib/store.svelte": "export const store = { repositoryReferenceContext: null, servers: {}, open: null };",
  "$lib/forge-links": "export function decorateForgeLinks() {}",
  "$lib/forge-resources": "export function selectForgeResource() { return null; } export function isForgeResourceOwner() { return false; } export function decorateForgeResources() {}",
  "$lib/context-navigation": "export function revealContextFile() {}",
  "./ContextDetails.svelte": "export default function ContextDetails() {}",
  "./ForgeResourceDetails.svelte": "export default function ForgeResourceDetails() {}",
};
const entry = `import { mount, flushSync } from "svelte";
  import Markdown from "$lib/components/Markdown.svelte";
  import CodeBlock from "$lib/components/CodeBlock.svelte";
  window.__copied = [];
  Object.defineProperty(navigator, "clipboard", { value: { writeText: async text => { window.__copied.push(text); } } });
  window.__mount = (id, component, props) => { mount(component === "markdown" ? Markdown : CodeBlock, { target: document.getElementById(id), props }); flushSync(); };`;
const built = await Bun.build({
  entrypoints: ["entry.js"],
  target: "browser",
  plugins: [{
    name: "large-text-browser-test",
    setup(build) {
      build.onResolve({ filter: /^entry\.js$/ }, () => ({ path: "entry.js", namespace: "entry" }));
      build.onLoad({ filter: /.*/, namespace: "entry" }, () => ({ contents: entry, loader: "js", resolveDir: lib }));
      build.onResolve({ filter: /.*/ }, args => {
        if (args.path in stubs) return { path: args.path, namespace: "stub" };
        if (!args.path.startsWith("$lib/")) return undefined;
        const path = lib + args.path.slice(5);
        return { path: existsSync(path) ? path : `${path}.ts` };
      });
      build.onLoad({ filter: /.*/, namespace: "stub" }, args => ({ contents: stubs[args.path]!, loader: "js" }));
      build.onLoad({ filter: /\.svelte\.ts$/ }, async args => ({ contents: compileModule(transpiler.transformSync(await Bun.file(args.path).text()), { filename: args.path, generate: "client", dev: false }).js.code, loader: "js" }));
      build.onLoad({ filter: /\.svelte$/ }, async args => ({ contents: compile(await Bun.file(args.path).text(), { filename: args.path, generate: "client", css: "injected", dev: false }).js.code, loader: "js" }));
    },
  }],
});
if (!built.success) throw new AggregateError(built.logs, "large-text browser bundle failed");
const script = await built.outputs[0]!.text();
const css = await Bun.file(new URL("../app.css", import.meta.url)).text();
const page = `<!doctype html><meta charset="utf-8"><style>${css}</style><body>
<div id="reply" style="width: 760px"></div><div id="output" style="width: 760px"></div><div id="small"></div><div id="small-code"></div>
<script>${script.replaceAll("</script", "<\\/script")}</script></body>`;

const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
let view: Bun.WebView | null = null;
try {
  const noSandbox = process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0;
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(noSandbox ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1000, height: 800 });
  await view.navigate(`data:text/html;base64,${Buffer.from(page).toString("base64")}`);
} catch (error) {
  view?.close();
  view = null;
  const reason = `Browser tests need Chrome or Chromium (install it or set BUN_CHROME_PATH): ${error instanceof Error ? error.message : String(error)}`;
  if (required) throw new Error(reason);
  console.warn(`Skipping large-text browser tests. ${reason}`);
}
afterAll(() => view?.close());
const browserTest = test.skipIf(!view);

// The packaged campaign's reply: hex with no spaces or newlines, one unbreakable paragraph.
const reply = Array.from({ length: (4 << 20) / 64 }, (_, index) => createHash("sha256").update(`noli-native-qualification-${index}`).digest("hex")).join("");
const output = `${"x".repeat(79)}\n`.repeat((4 << 20) / 80);
interface Shown { counts: { markdown: number; highlight: number }; chunks: number; longest: number; exact: boolean; copied: boolean }
/** Mounts `component` with `text` in `id`, clicks its Copy control and reports counters, chunk shape and exactness. */
async function shown(id: string, component: "markdown" | "code", text: string): Promise<Shown> {
  await view!.evaluate(`(() => { window.__text = ${JSON.stringify(text)}; window.__copied = []; window.__mount(${JSON.stringify(id)}, ${JSON.stringify(component)}, ${component === "markdown" ? "{ source: window.__text, message: true }" : "{ text: window.__text }"}); })()`);
  return await view!.evaluate(`(async () => {
    const root = document.getElementById(${JSON.stringify(id)}), body = root.querySelector(".large-text-body");
    root.querySelector(".code-copy-button")?.click();
    for (let i = 0; i < 50 && !window.__copied.length; i++) await new Promise(resolve => setTimeout(resolve, 10));
    const chunks = body ? [...body.children] : [];
    return { counts: { ...globalThis.__counts }, chunks: chunks.length, longest: Math.max(0, ...chunks.map(chunk => chunk.textContent.length)),
      exact: body?.textContent === window.__text, copied: window.__copied[0] === window.__text };
  })()`) as Shown;
}

browserTest("a 4 MiB reply is never parsed, shows every byte in chunks and copies exactly", async () => {
  const result = await shown("reply", "markdown", reply);
  expect(result).toEqual({ counts: { markdown: 0, highlight: 0 }, chunks: 256, longest: 16384, exact: true, copied: true });
});

browserTest("4 MiB of tool output is never highlighted, shows every byte in chunks and copies exactly", async () => {
  const result = await shown("output", "code", output);
  expect(result.counts).toEqual({ markdown: 0, highlight: 0 });
  expect(result.chunks).toBeGreaterThanOrEqual(256);
  expect(result.longest).toBeLessThanOrEqual(16384);
  expect([result.exact, result.copied]).toEqual([true, true]);
  await view!.evaluate(`document.querySelector('#output .code-wrap-button').click()`);
  const wrapped = await view!.evaluate(`document.querySelector('#output .code-wrap-button').getAttribute('aria-pressed') === 'true' && getComputedStyle(document.querySelector('#output .large-text-body span')).whiteSpace === 'pre-wrap'`);
  expect(wrapped).toBe(true);
  await view!.evaluate(`document.querySelector('#output .code-wrap-button').click()`);
  expect(await view!.evaluate<string>(`getComputedStyle(document.querySelector('#output .large-text-body span')).whiteSpace`)).toBe("pre");
});

browserTest("text under the threshold still takes the Markdown and highlight paths", async () => {
  const markdown = await shown("small", "markdown", "x".repeat(64 * 1024));
  const code = await shown("small-code", "code", "y".repeat(64 * 1024));
  expect([markdown.counts.markdown, code.counts.highlight, markdown.chunks, code.chunks, code.copied]).toEqual([1, 1, 0, 0, true]);
});
