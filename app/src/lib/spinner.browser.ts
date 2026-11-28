// Browser suite: `bun run test:browser`. Not matched by plain `bun test`; needs Chrome or Chromium.
import { afterAll, expect, test } from "bun:test";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const css = await Bun.file(new URL("../app.css", import.meta.url)).text();
const dataModule = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
const serverRuntime = JSON.stringify(new URL("../../node_modules/svelte/src/internal/server/index.js", import.meta.url).href);

/** Compiles a production component for server rendering; returns its module URL and scoped CSS. */
async function compiled(path: URL, imports: Record<string, string> = {}) {
  const output = compile(await Bun.file(path).text(), { filename: path.pathname, generate: "server", css: "external", dev: false });
  let js = output.js.code.replace(/['"]svelte\/internal\/server['"]/g, serverRuntime);
  for (const [from, to] of Object.entries(imports)) js = js.replaceAll(JSON.stringify(from), JSON.stringify(to));
  return { url: dataModule(js), css: output.css?.code ?? "" };
}

const surface = new URL("./surface.ts", import.meta.url).href;
const omp = await compiled(new URL("./components/OmpProgress.svelte", import.meta.url), { "$lib/surface": surface });
// The production surface context, provided the way a conversation surface does.
const host = compile(`<script>import { provideSurfaceVisibility } from "$lib/surface"; import OmpProgress from "./OmpProgress.svelte"; let { visible, ...rest } = $props(); provideSurfaceVisibility(() => visible);</script><OmpProgress {...rest} />`, { filename: "Host.svelte", generate: "server", dev: false })
  .js.code.replace(/['"]svelte\/internal\/server['"]/g, serverRuntime).replace('"$lib/surface"', JSON.stringify(surface)).replace('"./OmpProgress.svelte"', JSON.stringify(omp.url));
const Host = (await import(dataModule(host))).default;
const cursor = await compiled(new URL("./components/StreamDraftView.svelte", import.meta.url), { "./Markdown.svelte": dataModule("export default function Markdown() {}") });
const StreamDraftView = (await import(cursor.url)).default;

const icon = await compiled(new URL("./components/Icon.svelte", import.meta.url), { "@melonsmasher/noli-presentation/brand": import.meta.resolve("@melonsmasher/noli-presentation/brand") });
const status = await compiled(new URL("./components/ThreadStatus.svelte", import.meta.url), { "./Icon.svelte": icon.url, "./OmpProgress.svelte": omp.url });
// The SSR module is compiled above into a runtime-generated data URL, not a file.
const ThreadStatus = (await import(status.url)).default;
const outcome = (activity: string, unread: boolean) => render(ThreadStatus, { props: { activity, unread, attention: false, settled: false } }).body;

const progress = (props: { visible: boolean; active?: boolean; color?: string }) => render(Host, { props }).body;
const page = `<!doctype html><meta charset="utf-8"><style>${css}${omp.css}${cursor.css}${status.css}</style><body style="color: rgb(1, 2, 3)">
<div id="active">${progress({ visible: true, active: true })}</div>
<div id="inactive">${progress({ visible: true })}</div>
<div id="custom">${progress({ visible: true, active: true, color: "rgb(10, 20, 30)" })}</div>
<div id="inherited" style="color: rgb(40, 50, 60)">${progress({ visible: true, active: true, color: "currentColor" })}</div>
<div id="hidden">${progress({ visible: false, active: true })}</div>
<div id="cursor">${render(StreamDraftView, { props: { draft: { blocks: [], ended: false } } }).body}</div>
<div id="done">${outcome("idle", true)}</div>
<div id="read">${outcome("idle", false)}</div>
<div id="failed">${outcome("failed", true)}</div></body>`;

// Measured in a real browser engine: the rendered markup with app.css and the components' scoped CSS.
// Chrome comes from BUN_CHROME_PATH or Bun's auto-detection; a fresh instance is always spawned.
const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
let view: Bun.WebView | null = null;
try {
  // Chrome refuses to run as root with its sandbox; only the root Docker CI lane opts out of it.
  const noSandbox = process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0;
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(noSandbox ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 400, height: 300 });
  await view.navigate(`data:text/html;base64,${Buffer.from(page).toString("base64")}`);
} catch (error) {
  view?.close();
  view = null;
  const reason = `Browser tests need Chrome or Chromium (install it or set BUN_CHROME_PATH): ${error instanceof Error ? error.message : String(error)}`;
  if (required) throw new Error(reason);
  console.warn(`Skipping spinner browser tests. ${reason}`);
}
afterAll(() => view?.close());
const browserTest = test.skipIf(!view);

const measure = <T>(body: string) => view!.evaluate<T>(`(() => {
  const at = (id, selector) => document.querySelector("#" + id + " " + selector);
  const before = element => getComputedStyle(element, "::before");
  const frame = key => [...document.styleSheets].flatMap(sheet => [...sheet.cssRules]).find(rule => rule.type === CSSRule.KEYFRAMES_RULE && rule.name === "omp-progress").findRule(key).style.getPropertyValue("mask-image");
  const dots = mask => [...decodeURIComponent(mask).matchAll(/<circle cx="([\\d.]+)" cy="([\\d.]+)"/g)].map(match => match[1] + "," + match[2]).join(" ");
  ${body}
})()`);

browserTest("OMP progress renders round-dot frames in an 18px box with a 1 s cycle, and π when inactive", async () => {
  const state = await measure<Record<string, unknown>>(`
    const glyph = at("active", ".glyph"), spinner = glyph.querySelector(".spinner"), paint = before(spinner), box = glyph.getBoundingClientRect();
    const inactive = at("inactive", ".glyph");
    return { text: glyph.textContent.trim(), box: [box.width, box.height], spinner: [spinner.getBoundingClientRect().width, spinner.getBoundingClientRect().height],
      animation: [paint.animationName, paint.animationDuration, paint.animationTimingFunction, paint.animationPlayState], round: paint.maskImage.includes("circle"),
      accent: getComputedStyle(glyph).color === getComputedStyle(document.documentElement).getPropertyValue("--accent").trim().replace(/^#(..)(..)(..)$/, (_, r, g, b) => "rgb(" + [r, g, b].map(hex => parseInt(hex, 16)).join(", ") + ")"),
      paint: paint.backgroundColor === getComputedStyle(glyph).color,
      inactive: inactive.textContent.trim(), inactiveSpinner: !!inactive.querySelector(".spinner") };`);
  expect(state).toEqual({ text: "", box: [18, 18], spinner: [18, 18], animation: ["omp-progress", "1s", "steps(1)", "running"], round: true, accent: true, paint: true, inactive: "π", inactiveSpinner: false });
});

browserTest("OMP progress dots take a custom or inherited colour", async () => {
  const colours = await measure<string[]>(`return ["custom", "inherited"].map(id => before(at(id, ".spinner")).backgroundColor);`);
  expect(colours).toEqual(["rgb(10, 20, 30)", "rgb(40, 50, 60)"]);
});

browserTest("OMP progress pauses while its surface is hidden", async () => {
  expect(await measure<string[]>(`return ["active", "hidden"].map(id => before(at(id, ".spinner")).animationPlayState);`)).toEqual(["running", "paused"]);
});

browserTest("the streaming cursor holds the round ⠇ frame and blinks every second", async () => {
  const state = await measure<Record<string, unknown>>(`
    const element = at("cursor", ".cursor"), style = getComputedStyle(element), paint = before(element);
    const blink = element.getAnimations().find(animation => animation.animationName === "cursor-blink");
    blink.pause(); blink.currentTime = 0; const shown = getComputedStyle(element).opacity; blink.currentTime = 500; const hidden = getComputedStyle(element).opacity; blink.play();
    return { text: element.textContent, box: [element.getBoundingClientRect().width, element.getBoundingClientRect().height], blink: [style.animationName, style.animationDuration, style.animationTimingFunction],
      opacity: [shown, hidden], frame: [paint.animationPlayState, paint.animationDelay], dots: dots(paint.maskImage), expected: dots(frame("80%")), colour: paint.backgroundColor === style.color };`);
  expect(state).toEqual({ text: "", box: [18, 18], blink: ["cursor-blink", "1s", "steps(1)"], opacity: ["1", "0"], frame: ["paused", "-0.68s"], dots: "2.5,3 2.5,7 2.5,11", expected: "2.5,3 2.5,7 2.5,11", colour: true });
});

browserTest("unread outcomes retain status meaning and colour without idle animation", async () => {
  const state = await measure<{ labels: string[]; colours: string[]; shadows: string[]; animations: number[] }>(`
    const elements = ["done", "read", "failed"].map(id => at(id, ".status"));
    return {
      labels: elements.map(element => element.getAttribute("aria-label")),
      colours: elements.map(element => getComputedStyle(element).color),
      shadows: elements.map(element => getComputedStyle(element).textShadow),
      animations: elements.map(element => element.getAnimations({ subtree: true }).length),
    };`);
  expect(state.labels).toEqual(["Done", "Read", "Problem"]);
  expect(new Set(state.colours).size).toBe(3);
  expect(state.shadows[0]).not.toBe("none");
  expect(state.shadows[1]).toBe("none");
  expect(state.shadows[2]).not.toBe("none");
  expect(state.animations).toEqual([0, 0, 0]);
});

browserTest("reduced motion stills OMP progress on its first frame and stops the cursor blinking on ⠇", async () => {
  await view!.cdp("Emulation.setEmulatedMedia", { features: [{ name: "prefers-reduced-motion", value: "reduce" }] });
  try {
    const state = await measure<Record<string, unknown>>(`
      const paint = before(at("active", ".spinner")), element = at("cursor", ".cursor");
      return { animation: paint.animationName, dots: dots(paint.maskImage), first: dots(frame("0%, 100%")), box: at("active", ".glyph").getBoundingClientRect().width,
        cursor: getComputedStyle(element).animationName, opacity: getComputedStyle(element).opacity, cursorDots: dots(before(element).maskImage) };`);
    expect(state).toEqual({ animation: "none", dots: "2.5,3 2.5,7 7.5,3", first: "2.5,3 2.5,7 7.5,3", box: 18, cursor: "none", opacity: "1", cursorDots: "2.5,3 2.5,7 2.5,11" });
  } finally {
    await view!.cdp("Emulation.setEmulatedMedia", { features: [] });
  }
});
