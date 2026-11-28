// The brand animations stay CSS (static stylesheets and scoped component
// styles); these tests hold that CSS equal to the package timing and frame tables.
import { describe, expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { parse } from "svelte/compiler";
import {
  BRAILLE_CELL,
  EFFORT_RAINBOW_COLORS,
  EFFORT_RAINBOW_CYCLE,
  EFFORT_SPARKLES,
  EFFORT_TWINKLE,
  LOGO_TRAIL,
  TASK_GLYPH_FRAMES,
  TASK_GLYPH_FRAME_MS,
} from "@melonsmasher/noli-presentation/brand";

const components = new URL("../src/lib/components/", import.meta.url);
const stylesheet = (path: string) => readFile(new URL(path, components), "utf8");
async function componentStyles(path: string): Promise<string> {
  const ast = parse(await stylesheet(path), { modern: true });
  return ast.css!.content.styles;
}

/** Body of the first `{ … }` block opened by `header`, braces balanced. */
function block(css: string, header: string): string {
  const start = css.indexOf(`${header} {`);
  expect(start).toBeGreaterThanOrEqual(0);
  let depth = 0;
  for (let at = css.indexOf("{", start); at < css.length; at++) {
    if (css[at] === "{") depth++;
    if (css[at] === "}" && --depth === 0) return css.slice(css.indexOf("{", start) + 1, at);
  }
  throw new Error(`unclosed ${header}`);
}

/** Declarations of the plain rules at the top level of `css` (at-rule blocks skipped), keyed by selector. */
function rules(css: string): Record<string, Record<string, string>> {
  const out: Record<string, Record<string, string>> = {};
  let flat = "";
  let depth = 0;
  let atRule = false;
  for (const char of css.replace(/\/\*[\s\S]*?\*\//g, "")) {
    if (depth === 0 && char === "@") atRule = true;
    if (!atRule) flat += char;
    if (char === "{") depth++;
    if (char === "}" && --depth === 0) atRule = false;
  }
  for (const [, selector, body] of flat.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const declarations = Object.fromEntries(body!.split(";").map(part => part.trim()).filter(Boolean).map(part => {
      const colon = part.indexOf(":");
      return [part.slice(0, colon).trim(), part.slice(colon + 1).trim()];
    }));
    out[selector!.trim()] = { ...out[selector!.trim()], ...declarations };
  }
  return out;
}

/** A keyframes block as `{ offset, …declarations }` rows sorted by offset (`to` = 1, `0%, 100%` = two rows). */
function keyframes(css: string, name: string): Record<string, string | number>[] {
  return Object.entries(rules(block(css, `@keyframes ${name}`)))
    .flatMap(([selector, declarations]) => selector.split(",").map(stop => ({
      offset: stop.trim() === "to" ? 1 : stop.trim() === "from" ? 0 : Number.parseFloat(stop) / 100,
      ...declarations,
    })))
    .sort((a, b) => a.offset - b.offset);
}

const ms = (seconds: string) => Math.round(Number(seconds.replace(/s$/, "")) * 1000);

describe("noli-logo-trail", () => {
  test("cycle, delays and opacity stops match LOGO_TRAIL", async () => {
    const css = await stylesheet("brand/noli-logo.css");
    const all = rules(css);
    expect(all[".noli-logo"]!["--_noli-speed"]).toBe(`var(--noli-logo-speed, ${LOGO_TRAIL.durationMs / 1000}s)`);
    expect(all[".noli-logo[data-working] .noli-logo__dot"]!.animation).toBe("noli-logo-trail var(--_noli-speed) linear infinite");
    expect(all[".noli-logo[data-working] .noli-logo__dot--near"]!["animation-delay"]).toBe(`calc(var(--_noli-speed) * ${LOGO_TRAIL.delay.near})`);
    expect(all[".noli-logo[data-working] .noli-logo__dot--far"]!["animation-delay"]).toBe(`calc(var(--_noli-speed) * ${LOGO_TRAIL.delay.far})`);
    expect(keyframes(css, "noli-logo-trail").map(({ offset, opacity }) => ({ offset, opacity: Number(opacity) }))).toEqual(
      LOGO_TRAIL.keyframes.map(frame => ({ ...frame })),
    );
    expect(rules(block(css, "@media (prefers-reduced-motion: reduce)"))[".noli-logo[data-working] .noli-logo__dot"]).toEqual({ animation: "none" });
  });
});

describe("task-eq", () => {
  test("steps the frame strip one braille cell per TASK_GLYPH_FRAME_MS", async () => {
    const css = await componentStyles("TaskGlyph.svelte");
    const frames = TASK_GLYPH_FRAMES.length;
    expect(rules(css)[".frames"]!.animation).toBe(`task-eq ${frames * TASK_GLYPH_FRAME_MS}ms steps(${frames}, end) infinite`);
    expect(keyframes(css, "task-eq")).toEqual([{ offset: 1, transform: `translateY(-${frames * BRAILLE_CELL.height}px)` }]);
  });
});

describe("effort twinkle and rainbow", () => {
  test("twinkle timing, phases and keyframes match EFFORT_TWINKLE and EFFORT_SPARKLES", async () => {
    const css = await componentStyles("ThinkingEffort.svelte");
    const all = rules(css);
    const twinkle = /^twinkle ([\d.]+s) ease-in-out infinite$/.exec(all[".spark"]!.animation!);
    expect(ms(twinkle![1]!)).toBe(EFFORT_TWINKLE.durationMs);
    const [, second, third] = EFFORT_SPARKLES;
    expect(all[".first"]).toBeUndefined();
    expect(ms(all[".second"]!["animation-delay"]!)).toBe(second.twinkleDelayMs);
    expect(ms(all[".third"]!["animation-delay"]!)).toBe(third.twinkleDelayMs);
    expect(keyframes(css, "twinkle").map(({ offset, opacity, transform }) => ({ offset, opacity: Number(opacity), scale: Number(/^scale\(([\d.]+)\)$/.exec(String(transform))![1]) }))).toEqual(
      EFFORT_TWINKLE.keyframes.map(frame => ({ ...frame })),
    );
  });

  test("rainbow sparkle and gradient cycles match EFFORT_RAINBOW_CYCLE", async () => {
    const css = await componentStyles("ThinkingEffort.svelte");
    const all = rules(css);
    const both = /^twinkle ([\d.]+s) ease-in-out infinite, rainbow ([\d.]+s) linear infinite$/.exec(all[".rainbow .spark"]!.animation!);
    expect([ms(both![1]!), ms(both![2]!)]).toEqual([EFFORT_TWINKLE.durationMs, EFFORT_RAINBOW_CYCLE.durationMs]);
    expect(all[".rainbow .first"]).toBeUndefined();
    for (const sparkle of EFFORT_SPARKLES.slice(1)) {
      expect(all[`.rainbow .${sparkle.name}`]!["animation-delay"]!.split(",").map(ms)).toEqual([sparkle.twinkleDelayMs, sparkle.rainbowDelayMs]);
    }
    expect(all[".cycling stop"]!.animation).toBe(`rainbow-gradient ${EFFORT_RAINBOW_CYCLE.durationMs / 1000}s linear infinite`);
    expect([0, 1, 2, 3].map(index => index === 0 ? 0 : ms(all[`.cycling stop:nth-child(${index + 1})`]!["animation-delay"]!))).toEqual([...EFFORT_RAINBOW_CYCLE.stopDelaysMs]);
    const cycle = [...EFFORT_RAINBOW_COLORS, EFFORT_RAINBOW_COLORS[0]].map((color, step) => ({ offset: step / EFFORT_RAINBOW_COLORS.length, color }));
    expect(keyframes(css, "rainbow").map(({ offset, fill }) => ({ offset, color: fill }))).toEqual(cycle);
    expect(keyframes(css, "rainbow-gradient").map(({ offset, "stop-color": color }) => ({ offset, color }))).toEqual(cycle);
  });

  test("reduced motion holds each rainbow sparkle at its still colour", async () => {
    const reduced = rules(block(await componentStyles("ThinkingEffort.svelte"), "@media (prefers-reduced-motion: reduce)"));
    for (const sparkle of EFFORT_SPARKLES) expect(reduced[`.rainbow .${sparkle.name}`]).toEqual({ fill: sparkle.stillColor });
    expect(reduced[".cycling stop"]).toEqual({ animation: "none" });
  });
});
