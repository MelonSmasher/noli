/// <reference types="bun" />
// Predictive echo while retyping a line zsh-autosuggestions already suggests,
// parsed by a real (headless) xterm. `fixtures/zsh-suggestion-retype.json` is
// the real server's terminal stream (output with its echo fences, and input
// state) while `echo abcdefghijklmnopqrst` was typed eight times, one key at
// a time, at a clean zsh 5.9 with zsh-autosuggestions and
// fast-syntax-highlighting and Noli's integration, whose history holds that
// line, over a link with 100 ms round trip (recorded by
// `terminal_suggestion_fixture` in crates/noli-server/tests/terminal_latency.rs).
// Each typed character lands on the grey suggestion of itself, so its echo
// only recolours a character that is already there. Items are replayed at
// their recorded arrival times; input positions count keystrokes (one byte each).
import { expect, test } from "bun:test";
import { Terminal } from "@xterm/xterm";
import { EchoPredictor, type Discipline } from "../terminal/terminal-prediction";
import { shellMarks, xtermScreen } from "./terminal-overlay";
import fixture from "./fixtures/zsh-suggestion-retype.json";

interface WireDiscipline { canonical: boolean; echo: boolean; echo_erase: boolean; erase: number | null }
type Item =
  | { at: number; type: "output"; keys: number; discipline: WireDiscipline; data: string }
  | { at: number; type: "input"; settled: number; muted: number; discipline: WireDiscipline };

const discipline = ({ canonical, echo, echo_erase: echoErase, erase }: WireDiscipline): Discipline => ({ canonical, echo, echoErase, erase });

/** Per typed character (Enter excluded): whether the overlay showed it before its echo was drawn. */
async function replay(): Promise<boolean[]> {
  // zsh pads its prompt to the line end at the recording's width.
  const term = new Terminal({ cols: 120, rows: 30, allowProposedApi: true });
  const write = (data: string) => new Promise<void>(resolve => term.write(data, resolve));
  const screen = xtermScreen(term);
  let now = -1000;
  const predictor = new EchoPredictor("always", () => now);
  shellMarks(term, () => fixture.mark, kind => {
    if (kind === "input") predictor.inputStarted(screen); else predictor.inputEnded();
  });
  await write(fixture.prompt);
  predictor.writeRtt(fixture.rtt_ms);
  type Event = { at: number; order: number; run: () => void | Promise<void> };
  const events: Event[] = [];
  let order = 0;
  const at = (time: number, run: Event["run"]) => events.push({ at: time, order: order++, run });
  const keys = fixture.typed.map(key => key.key);
  const where: ({ line: number; col: number } | null)[] = keys.map(() => null);
  const predicted = keys.map(() => false);
  const echoed = keys.map(() => false);
  for (const [i, key] of fixture.typed.entries()) {
    at(key.at, () => {
      const caret = predictor.overlay(screen).caret;
      where[i] = { line: screen.cursorLine, col: caret?.line === screen.cursorLine ? caret.col : screen.cursorX };
      predictor.typed(key.key, i + 1, screen);
    });
  }
  for (const item of fixture.items as Item[]) {
    if (item.type === "output") {
      at(item.at, async () => {
        predictor.outputFence(item.keys, discipline(item.discipline), item.data);
        await write(item.data);
        predictor.outputParsed(screen);
      });
    } else {
      at(item.at, () => predictor.inputState({ settledBytes: item.settled, mutedBytes: item.muted, discipline: discipline(item.discipline) }, screen));
    }
  }
  events.sort((a, b) => a.at - b.at || a.order - b.order);
  for (const [index, event] of events.entries()) {
    now = event.at;
    await event.run();
    if (events[index + 1]?.at === now) continue;
    const overlay = predictor.overlay(screen);
    for (const [i, key] of keys.entries()) {
      const cell = where[i];
      if (!cell || echoed[i] || key === "\r") continue;
      const drawn = screen.cell(cell.line, cell.col);
      // The suggestion draws the same character in grey (palette 8) before it is typed.
      if (drawn?.chars === key && drawn.fg !== 8) { echoed[i] = true; continue; }
      const shown = key === " "
        ? overlay.caret !== null && overlay.caret.line === cell.line && overlay.caret.col > cell.col
        : overlay.cells.some(c => c.line === cell.line && c.col === cell.col && c.chars === key);
      if (shown) predicted[i] = true;
    }
  }
  const text = Array.from({ length: term.buffer.active.length }, (_, line) => term.buffer.active.getLine(line)?.translateToString(true) ?? "").join("\n");
  // Every line ran: eight command lines, each followed by its output.
  expect(text.split(`${fixture.line}\nabcdefghijklmnopqrst\n`).length - 1).toBe(8);
  term.dispose();
  return predicted.filter((_, i) => keys[i] !== "\r");
}

test("retyping a suggested line is predicted once the row earns trust from a recoloured echo", async () => {
  const predicted = await replay();
  expect(predicted).toHaveLength(200);
  // The first key of each line waits for its echo: a new prompt's row earns trust anew.
  expect([0, 25, 50, 75, 100, 125, 150, 175].map(i => predicted[i])).toEqual(Array(8).fill(false));
  // Every other key shows before its echo, except around the nine keys whose
  // input the server reported settled before their echo arrived (each
  // withdraws the guesses; the row earns trust again on the next echo).
  // Before a recoloured echo could earn trust, 112 of 200 were.
  expect(predicted.filter(Boolean).length).toBe(177);
});
