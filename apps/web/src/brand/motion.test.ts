// oxlint-disable effecttsgo/node-builtin-import -- reads the stylesheet the brand glyphs ship with.
import * as NodeFS from "node:fs";
import { describe, expect, it } from "vite-plus/test";

import { BRAILLE_CELL, brailleFrameSvg, brailleSvg, type LitDot } from "@noli/shared/brand/braille";
import {
  EFFORT_RAINBOW_COLORS,
  EFFORT_RAINBOW_CYCLE,
  EFFORT_SPARKLES,
  EFFORT_TWINKLE,
} from "@noli/shared/brand/effort";
import { GHOST_BOB_CYCLE_MS, GHOST_BOB_TRAVEL_PERCENT } from "@noli/shared/brand/ghost";
import {
  ATTENTION_CYCLE_MS,
  ATTENTION_MOTION_MS,
  LIVE_TOOL_SCAN,
  STREAM_CURSOR,
} from "@noli/shared/brand/glyphs";
import {
  COST_SETTLING_DIM_DELAY_MS,
  SKELETON_REVEAL_DELAY_MS,
  SKELETON_SWEEP_MS,
  SKELETON_SWEEP_STEPS,
} from "@noli/shared/brand/meter";
import {
  RUNNING_SPINNER_CYCLE_MS,
  SPINNER_FRAMES,
  SPINNER_FRAME_MS,
} from "@noli/shared/brand/spinner";
import { svgMarkup } from "@noli/shared/brand/svg";
import { TASK_GLYPH_FRAMES, TASK_GLYPH_FRAME_MS } from "@noli/shared/brand/taskGlyph";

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

describe("streaming cursor", () => {
  const selector =
    ":is( .chat-markdown[data-streaming] > :last-child:not(ul, ol, pre, table, div), .chat-markdown[data-streaming] > :is(ul, ol):last-child > li:last-child )::after";
  it("draws STREAM_CURSOR's cell and blinks it every STREAM_CURSOR.blinkMs", () => {
    const cursor = all[selector]!;
    expect(cursor.animation).toBe(
      `stream-cursor-blink ${seconds(STREAM_CURSOR.blinkMs)} step-end infinite`,
    );
    expect(cursor["animation-play-state"]).toBe(visiblePlayState);
    const mask = `url("data:image/svg+xml,${encodeURIComponent(svgMarkup(brailleSvg(STREAM_CURSOR.pattern)))}") center / contain no-repeat`;
    expect([cursor["-webkit-mask"], cursor.mask]).toEqual([mask, mask]);
    expect(reduced[selector]).toEqual({ animation: "none" });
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

describe("effort picker meter", () => {
  it("cycles the top level's rows through the brain's rainbow, a stop phase per row", () => {
    expect(all['[data-effort-meter="rainbow"] [data-effort-meter-row]']).toEqual({
      animation: `effort-rainbow ${seconds(EFFORT_RAINBOW_CYCLE.durationMs)} linear infinite`,
      "animation-play-state": visiblePlayState,
    });
    for (const [row, delay] of EFFORT_RAINBOW_CYCLE.stopDelaysMs.entries())
      if (row > 0)
        expect(
          all[`[data-effort-meter="rainbow"] [data-effort-meter-row="${row}"]`]!["animation-delay"],
        ).toBe(seconds(delay));
    expect(reduced['[data-effort-meter="rainbow"] [data-effort-meter-row]']).toEqual({
      animation: "none",
    });
  });
});

describe("skeleton", () => {
  it("stays hidden for SKELETON_REVEAL_DELAY_MS, then sweeps in SKELETON_SWEEP_STEPS steps per SKELETON_SWEEP_MS", () => {
    expect(all["[data-skeleton]"]!.animation).toBe(
      `skeleton-reveal 0s ${SKELETON_REVEAL_DELAY_MS}ms both`,
    );
    expect(keyframes("skeleton-reveal")).toEqual([
      { offset: 0, visibility: "hidden" },
      { offset: 1, visibility: "visible" },
    ]);
    expect(all["[data-skeleton]::after"]).toMatchObject({
      animation: `skeleton-sweep ${seconds(SKELETON_SWEEP_MS)} steps(${SKELETON_SWEEP_STEPS}) ${SKELETON_REVEAL_DELAY_MS}ms infinite`,
      "animation-play-state": visiblePlayState,
    });
    expect(keyframes("skeleton-sweep").map(({ offset }) => offset)).toEqual([0, 1]);
    expect(reduced["[data-skeleton]::after"]).toEqual({ animation: "none", opacity: "0" });
  });
});

describe("cost settling", () => {
  it("dims only once settling has lasted COST_SETTLING_DIM_DELAY_MS", () => {
    expect(all["[data-cost-settling]"]!.animation).toBe(
      `cost-settling-dim 0s ${COST_SETTLING_DIM_DELAY_MS}ms forwards`,
    );
    // No start frame, so the segment keeps its own color until the delay ends.
    expect(keyframes("cost-settling-dim")).toEqual([
      {
        offset: 1,
        color: "var(--instrument-dim)",
      },
    ]);
  });
});

describe("live tool scan", () => {
  it("steps the lit band LIVE_TOOL_SCAN.steps times over LIVE_TOOL_SCAN.durationMs while on screen", () => {
    const indexCss = NodeFS.readFileSync(new URL("../index.css", import.meta.url), "utf8").replace(
      /\/\*[\s\S]*?\*\//g,
      "",
    );
    // The utility body is bare declarations, so wrap it as a rule to reuse the parser.
    const body = block(
      block(indexCss, "@utility live-tool-shine"),
      "@media (prefers-reduced-motion: no-preference) and (forced-colors: none)",
    );
    const declarations = rules(`scan {${body}}`).scan!;
    expect(declarations.animation).toBe(
      `live-tool-shine ${seconds(LIVE_TOOL_SCAN.durationMs)} steps(${LIVE_TOOL_SCAN.steps}) infinite`,
    );
    expect(declarations["animation-play-state"]).toBe(visiblePlayState);
  });
});
