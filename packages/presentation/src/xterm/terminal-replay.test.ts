/// <reference types="bun" />
// Predictive echo against a real zsh line editor, parsed by a real (headless)
// xterm. `fixtures/zsh-line-editor.json` is zsh 5.9's output while "ls -la"
// was typed at a `> ` prompt with zsh-autosuggestions and
// fast-syntax-highlighting loaded, started with Noli's zsh integration
// (recorded by `terminal_latency_report` in
// crates/noli-server/tests/terminal_latency.rs). `prompt` is the prompt line
// with its input-start mark; each item's `keys` is how many keystrokes its
// echo fence covers. ZLE keeps the PTY raw with ECHO off, recolours the typed
// text on every key and draws the suggestion after the cursor.
import { expect, test } from "bun:test";
import { Terminal } from "@xterm/xterm";
import { EchoPredictor, type Discipline, type Mode } from "../terminal/terminal-prediction";
import { shellMarks, xtermScreen } from "./terminal-overlay";
import fixture from "./fixtures/zsh-line-editor.json";

const RAW: Discipline = { canonical: false, echo: false, echoErase: false, erase: 0x7f };
/** Where the prompt leaves the cursor. */
const PROMPT = "> ";
const RTT_MS = 150;
const SPACING_MS = 60;

type Event = { at: number; order: number; run: () => void | Promise<void> };

/**
 * Types the fixture's keys `SPACING_MS` apart over a link with `RTT_MS` round
 * trip and returns, per key, the milliseconds until its character was visible
 * at its column (predicted in the overlay, or echoed in the buffer).
 */
async function replay(mode: Mode, secret: string = fixture.mark): Promise<number[]> {
  // The recording's width: zsh pads its prompt to the line end.
  const term = new Terminal({ cols: 120, rows: 6, allowProposedApi: true });
  const write = (data: string) => new Promise<void>(resolve => term.write(data, resolve));
  const screen = xtermScreen(term);
  let now = 0;
  const predictor = new EchoPredictor(mode, () => now);
  shellMarks(term, () => secret, kind => {
    if (kind === "input") predictor.inputStarted(screen); else predictor.inputEnded();
  });
  predictor.inputState({ settledBytes: 0, mutedBytes: 0, discipline: RAW }, screen);
  predictor.outputFence(0, RAW, fixture.prompt);
  await write(fixture.prompt);
  predictor.outputParsed(screen);
  expect(screen.cursorX).toBe(PROMPT.length);
  predictor.writeRtt(RTT_MS);
  const typed: string = fixture.typed;
  const typedAt = [...typed].map((_, i) => i * SPACING_MS);
  const visibleAt: (number | null)[] = typedAt.map(() => null);
  const events: Event[] = [];
  let order = 0;
  const at = (time: number, run: Event["run"]) => events.push({ at: time, order: order++, run });
  for (const [i, ch] of [...typed].entries()) at(typedAt[i]!, () => predictor.typed(ch, i + 1, screen));
  for (const item of fixture.items) {
    at(typedAt[item.keys - 1]! + RTT_MS, async () => {
      predictor.outputFence(item.keys, RAW, item.data);
      await write(item.data);
      predictor.outputParsed(screen);
    });
  }
  // The server settles each key once its output has been quiet for a moment.
  for (let keys = 1; keys <= typed.length; keys++) {
    at(typedAt[keys - 1]! + RTT_MS + 20, () => predictor.inputState({ settledBytes: keys, mutedBytes: 0, discipline: RAW }, screen));
  }
  events.sort((a, b) => a.at - b.at || a.order - b.order);
  for (const [index, event] of events.entries()) {
    now = event.at;
    await event.run();
    // What is painted once everything due at this instant has run.
    if (events[index + 1]?.at === now) continue;
    const overlay = predictor.overlay(screen);
    for (const [i, ch] of [...typed].entries()) {
      if (visibleAt[i] !== null || now < typedAt[i]!) continue;
      const col = PROMPT.length + i;
      const predicted = overlay.cells.some(cell => cell.line === screen.cursorLine && cell.col === col && cell.chars === ch);
      // The suggestion draws the same characters in grey (palette 8) before they are typed.
      const echoed = screen.cell(screen.cursorLine, col)?.chars === ch && screen.cell(screen.cursorLine, col)?.fg !== 8;
      // A typed space is visible as the caret moving past it.
      const passed = ch === " " && (overlay.caret?.col ?? screen.cursorX) > col;
      if (predicted || echoed || passed) visibleAt[i] = now - typedAt[i]!;
    }
  }
  expect(term.buffer.active.getLine(screen.cursorLine)?.translateToString(true)).toBe(`${PROMPT}${typed}`);
  term.dispose();
  return visibleAt.map(ms => ms ?? Infinity);
}

test("typing at a zsh prompt with highlighting and suggestions is shown before the echo returns", async () => {
  // The first key on the row waits for its echo, which earns trust and shows
  // the keys typed meanwhile; every later key shows as it is typed.
  expect(await replay("adaptive")).toEqual([RTT_MS, RTT_MS - SPACING_MS, RTT_MS - 2 * SPACING_MS, 0, 0, 0]);
  expect(await replay("always")).toEqual([RTT_MS, RTT_MS - SPACING_MS, RTT_MS - 2 * SPACING_MS, 0, 0, 0]);
  // Without prediction each key waits for its echo.
  expect(await replay("never")).toEqual(Array(fixture.typed.length).fill(RTT_MS));
});

test("without the input-start mark, the same zsh output is never predicted", async () => {
  expect(await replay("always", "not-this-terminal")).toEqual(Array(fixture.typed.length).fill(RTT_MS));
});
