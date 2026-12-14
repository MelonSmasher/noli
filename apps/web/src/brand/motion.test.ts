// oxlint-disable effecttsgo/node-builtin-import -- reads the stylesheet the brand glyphs ship with.
import * as NodeFS from "node:fs";
import { describe, expect, it } from "vite-plus/test";

import { BRAILLE_CELL, brailleFrameSvg, type LitDot } from "./braille";
import {
  EFFORT_RAINBOW_COLORS,
  EFFORT_RAINBOW_CYCLE,
  EFFORT_SPARKLES,
  EFFORT_TWINKLE,
} from "./effort";
import { GHOST_BOB_CYCLE_MS, GHOST_BOB_TRAVEL_PERCENT } from "./ghost";
import { ATTENTION_CYCLE_MS, ATTENTION_MOTION_MS } from "./glyphs";
import { RUNNING_SPINNER_CYCLE_MS, SPINNER_FRAMES, SPINNER_FRAME_MS } from "./spinner";
import { svgMarkup } from "./svg";
import { TASK_GLYPH_FRAMES, TASK_GLYPH_FRAME_MS } from "./taskGlyph";

const css = NodeFS.readFileSync(new URL("./motion.css", import.meta.url), "utf8").replace(
  /\/\*[\s\S]*?\*\//g,
  "",
);

/** Body of the first `{ … }` block opened by `header`, braces balanced. */
function block(source: string, header: string): string {
  const start = source.indexOf(`${header} {`);
  expect(start).toBeGreaterThanOrEqual(0);
  const open = source.indexOf("{", start);
  let depth = 0;
  for (let at = open; at < source.length; at++) {
    if (source[at] === "{") depth++;
    if (source[at] === "}" && --depth === 0) return source.slice(open + 1, at);
  }
  throw new Error(`unclosed ${header}`);
}

/** Declarations of the plain rules at the top level of `source` (at-rules skipped), by selector. */
function rules(source: string): Record<string, Record<string, string>> {
  const out: Record<string, Record<string, string>> = {};
  let flat = "";
  let depth = 0;
  let atRule = false;
  for (const char of source) {
    if (depth === 0 && char === "@") atRule = true;
    if (!atRule) flat += char;
    if (char === "{") depth++;
    if (char === "}" && --depth === 0) atRule = false;
  }
  for (const [, selector, body] of flat.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const key = selector!.trim().replace(/\s+/g, " ");
    const declarations = Object.fromEntries(
      body!
        .split(";")
        .map((part) => part.trim().replace(/\s+/g, " "))
        .filter(Boolean)
        .map((part) => {
          const colon = part.indexOf(":");
          return [part.slice(0, colon).trim(), part.slice(colon + 1).trim()];
        }),
    );
    out[key] = { ...out[key], ...declarations };
  }
  return out;
}

/** A keyframes block as `{ offset, …declarations }` rows sorted by offset. */
function keyframes(name: string): Record<string, string | number>[] {
  return Object.entries(rules(block(css, `@keyframes ${name}`)))
    .flatMap(([selector, declarations]) =>
      selector.split(",").map((stop) => ({
        offset: stop.trim() === "to" ? 1 : Number.parseFloat(stop) / 100,
        ...declarations,
      })),
    )
    .toSorted((a, b) => a.offset - b.offset);
}

const all = rules(css);
const reduced = rules(block(css, "@media (prefers-reduced-motion: reduce)"));
const seconds = (ms: number) => `${ms / 1000}s`;
const maskUrl = (frame: readonly LitDot[]) =>
  `url("data:image/svg+xml,${encodeURIComponent(svgMarkup(brailleFrameSvg(frame)))}")`;
const visiblePlayState = "var(--visible-animation-state, paused)";

describe("braille spinner", () => {
  it("swaps the trail frames of SPINNER_FRAMES every SPINNER_FRAME_MS", () => {
    const spinner = all["[data-braille-spinner]"]!;
    const cycle = SPINNER_FRAMES.length * SPINNER_FRAME_MS;
    expect(spinner.animation).toBe(`braille-spinner ${cycle}ms step-end infinite`);
    expect(spinner["animation-play-state"]).toBe(visiblePlayState);
    const first = `${maskUrl(SPINNER_FRAMES[0]!)} center / contain no-repeat`;
    expect([spinner["-webkit-mask"], spinner.mask]).toEqual([first, first]);
    expect(keyframes("braille-spinner")).toEqual(
      [...SPINNER_FRAMES, SPINNER_FRAMES[0]!].map((lit, frame) => ({
        offset: (frame * SPINNER_FRAME_MS * 100) / cycle / 100,
        "-webkit-mask-image": maskUrl(lit),
        "mask-image": maskUrl(lit),
      })),
    );
  });

  it("runs a running thread's spinner at RUNNING_SPINNER_CYCLE_MS and stills on the first frame", () => {
    expect(all['[data-braille-spinner="running"]']).toEqual({
      "animation-duration": seconds(RUNNING_SPINNER_CYCLE_MS),
    });
    expect(reduced["[data-braille-spinner]"]).toEqual({ animation: "none" });
  });
});

describe("held glyph", () => {
  it("pulses in stepped beats for ATTENTION_MOTION_MS of every ATTENTION_CYCLE_MS, then rests lit", () => {
    expect(all['[data-braille-glyph="held"]']).toEqual({
      animation: `braille-held ${seconds(ATTENTION_CYCLE_MS)} step-end infinite`,
      "animation-play-state": visiblePlayState,
    });
    const frames = keyframes("braille-held");
    const lastBeat = frames.filter(({ offset }) => Number(offset) < 1).at(-1)!;
    expect(Number(lastBeat.offset)).toBeCloseTo(ATTENTION_MOTION_MS / ATTENTION_CYCLE_MS, 4);
    expect(lastBeat.opacity).toBe("1");
    expect(frames.filter(({ opacity }) => opacity !== "1").length).toBeGreaterThan(0);
    expect(reduced['[data-braille-glyph="held"]']).toEqual({ animation: "none" });
  });
});

describe("task glyph equalizer", () => {
  it("steps the frame strip one braille cell per TASK_GLYPH_FRAME_MS", () => {
    const frames = TASK_GLYPH_FRAMES.length;
    expect(all["[data-task-glyph-frames]"]).toEqual({
      animation: `task-glyph-eq ${frames * TASK_GLYPH_FRAME_MS}ms steps(${frames}, end) infinite`,
      "animation-play-state": visiblePlayState,
    });
    expect(keyframes("task-glyph-eq")).toEqual([
      { offset: 1, transform: `translateY(-${frames * BRAILLE_CELL.height}px)` },
    ]);
    expect(reduced["[data-task-glyph-frames]"]).toEqual({ animation: "none" });
  });
});

describe("running-subagents ghost", () => {
  it("bobs GHOST_BOB_TRAVEL_PERCENT of its height each way over GHOST_BOB_CYCLE_MS", () => {
    expect(all["[data-ghost-bob]"]).toEqual({
      animation: `ghost-bob ${seconds(GHOST_BOB_CYCLE_MS)} ease-in-out infinite`,
      "animation-play-state": visiblePlayState,
      "will-change": "var(--visible-animation-will-change, auto)",
    });
    expect(keyframes("ghost-bob")).toEqual([
      { offset: 0, transform: `translateY(${GHOST_BOB_TRAVEL_PERCENT}%)` },
      { offset: 0.5, transform: `translateY(-${GHOST_BOB_TRAVEL_PERCENT}%)` },
      { offset: 1, transform: `translateY(${GHOST_BOB_TRAVEL_PERCENT}%)` },
    ]);
    expect(reduced["[data-ghost-bob]"]).toEqual({ animation: "none" });
  });
});

describe("effort brain", () => {
  const twinkle = `effort-twinkle ${seconds(EFFORT_TWINKLE.durationMs)} ease-in-out infinite`;
  const rainbow = `effort-rainbow ${seconds(EFFORT_RAINBOW_CYCLE.durationMs)} linear infinite`;
  const ms = (value: string) => Math.round(Number(value.replace(/s$/, "")) * 1000);

  it("twinkles each sparkle over EFFORT_TWINKLE with its phases and keyframes", () => {
    expect(all["[data-effort-spark]"]).toMatchObject({
      animation: twinkle,
      "animation-play-state": visiblePlayState,
    });
    expect(all['[data-effort-spark="first"]']).toBeUndefined();
    for (const sparkle of EFFORT_SPARKLES.slice(1))
      expect(ms(all[`[data-effort-spark="${sparkle.name}"]`]!["animation-delay"]!)).toBe(
        sparkle.twinkleDelayMs,
      );
    expect(
      keyframes("effort-twinkle").map(({ offset, opacity, transform }) => ({
        offset,
        opacity: Number(opacity),
        scale: Number(/^scale\(([\d.]+)\)$/.exec(String(transform))![1]),
      })),
    ).toEqual(EFFORT_TWINKLE.keyframes.map((frame) => ({ ...frame })));
  });

  it("cycles the rainbow sparkles and gradient through EFFORT_RAINBOW_COLORS", () => {
    expect(all['[data-effort-sparkles="rainbow"] [data-effort-spark]']).toEqual({
      animation: `${twinkle}, ${rainbow}`,
      "animation-play-state": visiblePlayState,
    });
    for (const sparkle of EFFORT_SPARKLES.slice(1))
      expect(
        all[`[data-effort-sparkles="rainbow"] [data-effort-spark="${sparkle.name}"]`]![
          "animation-delay"
        ]!.split(",").map(ms),
      ).toEqual([sparkle.twinkleDelayMs, sparkle.rainbowDelayMs]);
    expect(all["[data-effort-rainbow] stop"]).toEqual({
      animation: `effort-rainbow-gradient ${seconds(EFFORT_RAINBOW_CYCLE.durationMs)} linear infinite`,
      "animation-play-state": visiblePlayState,
    });
    expect(
      EFFORT_RAINBOW_CYCLE.stopDelaysMs.map((delay, index) =>
        index === 0
          ? delay
          : ms(all[`[data-effort-rainbow] stop:nth-child(${index + 1})`]!["animation-delay"]!),
      ),
    ).toEqual([...EFFORT_RAINBOW_CYCLE.stopDelaysMs]);
    const cycle = [...EFFORT_RAINBOW_COLORS, EFFORT_RAINBOW_COLORS[0]].map((color, step) => ({
      offset: (step * 100) / EFFORT_RAINBOW_COLORS.length / 100,
      color,
    }));
    expect(
      keyframes("effort-rainbow").map(({ offset, fill }) => ({ offset, color: fill })),
    ).toEqual(cycle);
    expect(
      keyframes("effort-rainbow-gradient").map(({ offset, "stop-color": color }) => ({
        offset,
        color,
      })),
    ).toEqual(cycle);
  });

  it("holds a finished brain at the reduced-motion frame", () => {
    expect(
      all[
        '[data-effort-still] [data-effort-spark], [data-effort-still] [data-effort-sparkles="rainbow"] [data-effort-spark]'
      ],
    ).toEqual(reduced['[data-effort-spark], [data-effort-sparkles="rainbow"] [data-effort-spark]']);
    expect(all["[data-effort-still] [data-effort-rainbow] stop"]).toEqual(
      reduced["[data-effort-rainbow] stop"],
    );
    for (const sparkle of EFFORT_SPARKLES)
      expect(
        all[
          `[data-effort-still] [data-effort-sparkles="rainbow"] [data-effort-spark="${sparkle.name}"]`
        ],
      ).toEqual({ fill: sparkle.stillColor });
  });

  it("holds sparkles still at their still colours under reduced motion", () => {
    expect(
      reduced['[data-effort-spark], [data-effort-sparkles="rainbow"] [data-effort-spark]'],
    ).toEqual({
      animation: "none",
      opacity: "1",
      transform: "none",
    });
    expect(reduced["[data-effort-rainbow] stop"]).toEqual({ animation: "none" });
    for (const sparkle of EFFORT_SPARKLES)
      expect(
        reduced[`[data-effort-sparkles="rainbow"] [data-effort-spark="${sparkle.name}"]`],
      ).toEqual({
        fill: sparkle.stillColor,
      });
  });
});
