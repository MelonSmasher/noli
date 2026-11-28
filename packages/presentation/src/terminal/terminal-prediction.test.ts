/// <reference types="bun" />
import { expect, test } from "bun:test";
import { CONCEALED, EchoPredictor, type Discipline, type Mode, type Screen, type ScreenCell } from "./terminal-prediction";

const KERNEL: Discipline = { canonical: true, echo: true, echoErase: true, erase: 0x7f };
const RAW: Discipline = { canonical: false, echo: false, echoErase: false, erase: 0x7f };
const PASSWORD: Discipline = { canonical: true, echo: false, echoErase: true, erase: 0x7f };

/** A plain character grid standing in for the renderer's buffer. */
class Grid implements Screen {
  cursorX = 0;
  cursorLine = 0;
  screenTop = 0;
  alternate = false;
  concealing = false;
  /** Set by a test to report a conceal or cursor restore during the next output. */
  hazard = false;
  takeHazard() { const taken = this.hazard; this.hazard = false; return taken; }
  private lines: string[][];
  /** Foreground overrides by "line:col"; the default foreground is the line number + 1 (0 is the background). */
  private fgs = new Map<string, number>();
  /** Concealed cells by "line:col". */
  private concealed = new Set<string>();

  constructor(public cols = 10, public rows = 3) { this.lines = Array.from({ length: rows }, () => Array<string>(cols).fill("")); }

  cell(line: number, col: number): ScreenCell | undefined {
    const chars = this.lines[line]?.[col];
    const key = `${line}:${col}`;
    return chars === undefined || col >= this.cols ? undefined
      : { chars, width: 1, fg: this.fgs.get(key) ?? line + 1, bg: 0, flags: this.concealed.has(key) ? CONCEALED : 0 };
  }

  /** Recolour cells on the cursor row without moving the cursor. */
  paint(from: number, to: number, fg: number) {
    for (let col = from; col < to; col++) this.fgs.set(`${this.cursorLine}:${col}`, fg);
  }

  /** Conceal (SGR 8) cells on the cursor row without moving the cursor. */
  conceal(from: number, to: number) {
    for (let col = from; col < to; col++) this.concealed.add(`${this.cursorLine}:${col}`);
  }

  /** Draw `text` from the cursor in `fg` and put the cursor back, as a line editor's suggestion. */
  suggest(text: string, fg: number) {
    const x = this.cursorX;
    this.echo(text);
    this.paint(x, this.cursorX, fg);
    this.cursorX = x;
  }

  /** Overwrite cells at the cursor and move it, as an echo would. */
  echo(text: string) {
    for (const ch of text) this.lines[this.cursorLine]![this.cursorX++] = ch;
  }

  /** Scroll the screen up one line, as a newline on the bottom row would. */
  scroll() {
    this.lines.push(Array<string>(this.cols).fill(""));
    this.screenTop += 1;
    this.cursorLine += 1;
  }

  text(line = this.cursorLine) { return this.lines[line]!.map(ch => ch || " ").join("").trimEnd(); }
}

function setup(mode: Mode = "always", discipline: Discipline | null = KERNEL, grid = new Grid()) {
  let now = 0;
  const predictor = new EchoPredictor(mode, () => now);
  let typed = 0;
  let settled = 0;
  let muted = 0;
  const h = {
    predictor,
    grid,
    advance(ms: number) { now += ms; },
    type(text: string) { typed += new TextEncoder().encode(text).length; predictor.typed(text, typed, grid); return typed; },
    /** Server output of `text` whose fence covers input through `fence`. */
    output(text: string, fence = typed) { predictor.outputFence(fence, undefined, text); grid.echo(text); predictor.outputParsed(grid); },
    state(update: { settled?: number; muted?: number; discipline?: Discipline } = {}) {
      settled = update.settled ?? settled;
      muted = update.muted ?? muted;
      if (update.discipline) discipline = update.discipline;
      predictor.inputState({ settledBytes: settled, mutedBytes: muted, discipline: discipline! }, grid);
    },
    shown() {
      const overlay = predictor.overlay(grid);
      return overlay.cells.sort((a, b) => a.line - b.line || a.col - b.col).map(cell => `${cell.col}:${cell.chars ?? "?"}`).join(" ");
    },
    caret() { return predictor.overlay(grid).caret; },
  };
  if (discipline) h.state();
  // Raw mode is predicted only while a shell's line editor reads input.
  if (discipline && !discipline.canonical) predictor.inputStarted(grid);
  return h;
}

/** The cursor row trusted by a confirmed, settled echo of "a" typed at the cursor. */
function earned(mode: Mode = "always", discipline: Discipline = KERNEL, grid = new Grid()) {
  const h = setup(mode, discipline, grid);
  const end = h.type("a");
  h.output("a");
  h.state({ settled: end });
  return h;
}

/** Raw mode with the current generation already trusted by a confirmed echo of "a". */
const trustedRaw = (mode: Mode = "always", grid = new Grid()) => earned(mode, RAW, grid);

test("the first keystroke on a line waits for a confirmed echo, in every discipline", () => {
  for (const discipline of [KERNEL, RAW]) {
    const h = setup("always", discipline);
    h.type("h");
    expect(h.shown()).toBe("");
    expect(h.caret()).toBeNull();
    h.output("h");
    h.type("i");
    expect(h.shown()).toBe("1:i");
    expect(h.caret()).toEqual({ line: 0, col: 2 });
  }
});
test("raw mode hides the first keystroke until confirmed, then shows the rest immediately", () => {
  const h = setup("always", RAW);
  h.type("l");
  expect(h.shown()).toBe("");
  expect(h.caret()).toBeNull();
  h.output("l");
  h.type("s");
  expect(h.shown()).toBe("1:s");
  expect(h.caret()).toEqual({ line: 0, col: 2 });
});

test("confirmation happens on fenced output before settlement", () => {
  const h = setup("adaptive", RAW);
  h.advance(100);
  h.type("a");
  h.advance(40);
  h.output("a");
  // No inputState yet. The echo earned trust and measured 40 ms, which opens the gate.
  h.type("b");
  expect(h.shown()).toBe("1:b");
});

test("unfenced output never confirms a guess", () => {
  const h = setup("always", RAW);
  h.type("a");
  h.output("a", 0);
  h.type("b");
  expect(h.shown()).toBe("");
  // The later fence confirms both.
  h.output("b", 2);
  h.type("c");
  expect(h.shown()).toBe("2:c");
});

test("untrusted mismatch at settlement withdraws only that and later generations", () => {
  const h = trustedRaw();
  h.type("b"); // trusted generation
  h.predictor.distrust();
  h.type("c"); // untrusted generation, settles wrong
  h.type("d");
  h.predictor.distrust();
  h.type("e"); // later generation
  expect(h.shown()).toBe("1:b");
  h.output("bX", 3);
  h.state({ settled: 3 });
  // "b" was right and was not thrown away with a reset: it confirmed. "d" and "e" are withdrawn.
  expect(h.shown()).toBe("");
  expect(h.caret()).toBeNull();
  // A new keystroke must earn trust again.
  h.type("f");
  expect(h.shown()).toBe("");
});

test("trusted mismatch at settlement resets everything", () => {
  const h = trustedRaw();
  h.type("b");
  h.type("c");
  expect(h.shown()).toBe("1:b 2:c");
  h.output("Z", 2); // the app drew something else where "b" was expected
  h.state({ settled: 2 });
  expect(h.shown()).toBe("");
  expect(h.caret()).toBeNull();
  h.type("d");
  expect(h.shown()).toBe("");
});

test("canonical no-echo discipline clears and suppresses guesses without needing a mismatch", () => {
  const h = earned();
  h.type("p");
  expect(h.shown()).toBe("1:p");
  h.state({ discipline: PASSWORD });
  expect(h.shown()).toBe("");
  h.type("w");
  expect(h.shown()).toBe("");
  expect(h.caret()).toBeNull();
  expect(h.predictor.nextTick()).toBeNull();
  // Back to kernel echo: the line must earn trust again.
  h.state({ discipline: KERNEL });
  h.type("x");
  expect(h.shown()).toBe("");
  h.output("x");
  h.type("y");
  expect(h.shown()).toBe("2:y");
});
test("input delivered while muted is dropped silently", () => {
  const h = earned();
  h.type("s");
  const end = h.type("e");
  expect(h.shown()).toBe("1:s 2:e");
  // Both delivered while nothing echoed; the screen still shows nothing there.
  h.state({ settled: end, muted: end });
  expect(h.shown()).toBe("");
  expect(h.caret()).toBeNull();
  // Not judged as a mismatch: the next key is predicted at the real cursor and earns trust normally.
  h.type("x");
  expect(h.shown()).toBe("");
  h.output("x");
  h.type("y");
  expect(h.shown()).toBe("2:y");
});
test("alternate screen suppresses guesses", () => {
  const h = earned();
  h.type("b");
  expect(h.shown()).toBe("1:b");
  h.grid.alternate = true;
  expect(h.shown()).toBe("");
  h.type("c");
  expect(h.shown()).toBe("");
  h.grid.alternate = false;
  expect(h.shown()).toBe("");
});
test("erase in kernel-echo mode stays trusted; in raw mode it uses the current generation", () => {
  const prompt = new Grid();
  prompt.echo("$ ");
  const kernel = earned("always", KERNEL, prompt);
  kernel.type("bc");
  kernel.type("\x7f");
  expect(kernel.shown()).toBe("3:b 4: ");
  expect(kernel.caret()).toEqual({ line: 0, col: 4 });
  kernel.type("\x7f\x7f");
  expect(kernel.caret()).toEqual({ line: 0, col: 2 });
  // Erasing past what was typed on this line (into the prompt) is not predicted.
  kernel.type("\x7f");
  expect(kernel.caret()).toBeNull();

  const raw = trustedRaw();
  raw.type("\x7f");
  expect(raw.shown()).toBe("0: ");
  expect(raw.caret()).toEqual({ line: 0, col: 0 });

  const untrusted = setup("always", RAW);
  untrusted.grid.echo("ab");
  untrusted.type("\x7f");
  expect(untrusted.shown()).toBe("");
  expect(untrusted.caret()).toBeNull();
});

test("arrows end the line editor's turn in raw mode and distrust in canonical mode", () => {
  const raw = trustedRaw();
  const end = raw.type("\x1b[D");
  expect(raw.caret()).toBeNull();
  raw.state({ settled: end });
  raw.type("b");
  expect(raw.predictor.overlay(raw.grid)).toEqual({ cells: [], caret: null });

  const canonical = earned();
  canonical.type("b");
  canonical.type("\x1b[D");
  expect(canonical.caret()).toBeNull();
  canonical.type("c");
  expect(canonical.shown()).toBe("1:b");
});

test("controls, other escapes and binary input distrust", () => {
  for (const disrupt of ["\x01", "\x1b[A", "binary"]) {
    const h = trustedRaw();
    const end = disrupt === "binary" ? (h.predictor.distrust(), 1) : h.type(disrupt);
    h.state({ settled: end });
    h.type("b");
    expect(h.shown()).toBe("");
  }
});

test("bracketed or 64-byte paste resets without guessing", () => {
  const bracketed = earned();
  bracketed.type("b");
  expect(bracketed.shown()).toBe("1:b");
  bracketed.type("\x1b[200~hi\x1b[201~");
  expect(bracketed.shown()).toBe("");
  expect(bracketed.caret()).toBeNull();

  const big = earned("always", KERNEL, new Grid(100));
  big.type("x".repeat(65));
  expect(big.shown()).toBe("");
  expect(big.caret()).toBeNull();
  // Nothing is predicted until the paste settles.
  const end = big.type("y");
  expect(big.shown()).toBe("");
  big.output("x".repeat(65) + "y");
  big.state({ settled: end });
  // The reset opened a new generation: it earns trust again.
  big.type("z");
  expect(big.shown()).toBe("");
  big.output("z");
  big.type("w");
  expect(big.shown()).toBe("68:w");
});
test("last-column input distrusts instead of predicting wrap", () => {
  const h = earned("always", KERNEL, new Grid(5));
  h.type("bcd");
  expect(h.shown()).toBe("1:b 2:c 3:d");
  h.type("e");
  expect(h.shown()).toBe("1:b 2:c 3:d");
  expect(h.caret()).toBeNull();
});
test("insert shifts the row and marks the last column unknown", () => {
  const grid = new Grid(6);
  grid.echo("xyz");
  grid.cursorX = 0;
  const h = setup("always", RAW, grid);
  h.type("a");
  // The app redraws the row as "axyz" with the cursor after "a"; that earns trust.
  h.predictor.outputFence(1, undefined, "");
  grid.echo("axyz");
  grid.cursorX = 1;
  h.predictor.outputParsed(grid);
  expect(grid.text()).toBe("axyz");
  h.type("b");
  expect(h.shown()).toBe("1:b 2:x 3:y 4:z 5:?");
  const style = h.predictor.overlay(grid).cells.find(cell => cell.col === 1)!.like;
  expect(style).toEqual(grid.cell(0, 0)!);
});

test("adaptive gate follows measured echo latency with hysteresis and shows stalled guesses on fast links", () => {
  const h = earned("adaptive", KERNEL, new Grid(40)); // instant echo: a fast link
  h.type("b");
  expect(h.shown()).toBe("");
  h.advance(34); // stalled for max(2 frames, 2 × latency)
  expect(h.shown()).toBe("1:b");
  h.output("b");
  h.advance(10);

  // Slow echoes open the gate.
  for (const ch of "cde") { h.type(ch); h.advance(80); h.output(ch); }
  h.type("f");
  expect(h.shown()).toBe("5:f");
  h.output("f");

  // Fast echoes: still shown while above 12 ms (hysteresis), hidden once below with nothing pending.
  let hidden = -1;
  for (const [i, ch] of [..."ghijklmnopq"].entries()) {
    const end = h.type(ch);
    if (h.shown() === "" && hidden < 0) hidden = i;
    h.advance(2);
    h.output(ch);
    h.state({ settled: end }); // nothing pending, including the caret
  }
  expect(hidden).toBeGreaterThan(0);
  h.type("r");
  expect(h.caret()).toBeNull();
  expect(h.predictor.overlay(h.grid).cells).toEqual([]);
  h.advance(34);
  expect(h.shown()).toBe("17:r");
});
test("only overdue guesses are underlined", () => {
  const h = earned();
  h.type("b");
  h.advance(60);
  h.type("c");
  h.advance(50);
  const cells = h.predictor.overlay(h.grid).cells.sort((a, b) => a.col - b.col);
  expect(cells.map(cell => cell.overdue)).toEqual([true, false]);
});
test("always requires trust; never shows nothing", () => {
  const always = setup("always", RAW);
  always.type("a");
  always.advance(1000);
  expect(always.shown()).toBe("");

  const never = setup("never");
  never.predictor.writeRtt(200);
  never.type("a");
  never.advance(1000);
  expect(never.shown()).toBe("");
  expect(never.predictor.nextTick()).toBeNull();
  never.predictor.setMode("always");
  never.type("b");
  expect(never.shown()).toBe("");
  never.output("b");
  never.type("c");
  expect(never.shown()).toBe("1:c");
});

test("resize resets", () => {
  const h = earned();
  h.type("bc");
  expect(h.shown()).toBe("1:b 2:c");
  h.grid.cols = 8;
  expect(h.shown()).toBe("");
  expect(h.caret()).toBeNull();
});
test("nextTick reports the next gate change", () => {
  const h = earned("adaptive"); // instant echo: stall gate at two 60 Hz frames, overdue at 100 ms
  expect(h.predictor.nextTick()).toBeNull();
  const stall = 2000 / 60;
  h.type("b");
  expect(h.predictor.nextTick()).toBeCloseTo(stall);
  h.advance(stall);
  h.predictor.tick(h.grid);
  expect(h.shown()).toBe("1:b");
  expect(h.predictor.nextTick()).toBeCloseTo(100 - stall);
  h.advance(100 - stall);
  expect(h.predictor.overlay(h.grid).cells[0]!.overdue).toBe(true);
  expect(h.predictor.nextTick()).toBeNull();
  h.output("b");
  expect(h.predictor.nextTick()).toBeNull();
});

test("a prompt drawn in response to an unechoed key revokes trust", () => {
  const h = trustedRaw("always", new Grid(30));
  h.type("b");
  expect(h.shown()).toBe("1:b");
  // "b" was a command key: the app draws a prompt where "b" was guessed.
  h.output("Password: ");
  expect(h.shown()).toBe("");
  h.type("s");
  expect(h.shown()).toBe("");
  expect(h.caret()).toBeNull();
});

test("readline-style pure echo keeps raw-mode trust", () => {
  const h = trustedRaw("always", new Grid(30));
  for (const [i, ch] of [..."bcd"].entries()) {
    h.type(ch);
    expect(h.shown()).toBe(`${i + 1}:${ch}`);
    h.output(ch);
  }
  h.type("e");
  expect(h.shown()).toBe("4:e");
});

test("readline redraw of a mid-line insert keeps raw-mode trust", () => {
  const h = trustedRaw("always", new Grid(10));
  const typed = h.type("bcd");
  h.output("bcd");
  h.state({ settled: typed });
  // The line editor moves the cursor back two columns (a mouse click, a widget).
  h.predictor.outputFence(4, undefined, "");
  h.grid.cursorX = 2;
  h.predictor.outputParsed(h.grid);
  h.type("X");
  expect(h.shown()).toBe("2:X 3:c 4:d 9:?");
  // Readline redraws the tail and moves the cursor back after the inserted character.
  h.predictor.outputFence(5, undefined, "");
  h.grid.echo("Xcd");
  h.grid.cursorX = 3;
  h.predictor.outputParsed(h.grid);
  h.type("Y");
  expect(h.shown()).toBe("3:Y 4:c 5:d 9:?");
});

test("discipline sent with output suppresses before any input state", () => {
  const h = earned();
  h.type("b");
  expect(h.shown()).toBe("1:b");
  h.predictor.outputFence(2, PASSWORD, "");
  expect(h.shown()).toBe("");
  h.grid.echo("bPassword:");
  h.predictor.outputParsed(h.grid);
  h.type("x");
  expect(h.shown()).toBe("");
  expect(h.caret()).toBeNull();
});
test("revealing hidden prompt text by recolouring it revokes trust", () => {
  const grid = new Grid(30);
  // A prompt already on screen but invisible: foreground equals background (0).
  grid.cursorLine = 1;
  grid.echo("Password: ");
  grid.paint(0, 10, 0);
  grid.cursorLine = 0;
  grid.cursorX = 0;
  const h = trustedRaw("always", grid);
  // Save cursor, recolour the same characters, restore cursor: only style changes.
  h.predictor.outputFence(1, undefined, "");
  grid.cursorLine = 1;
  grid.paint(0, 10, 7);
  grid.cursorLine = 0;
  h.predictor.outputParsed(grid);
  expect(grid.cursorX).toBe(1);
  h.type("s");
  expect(h.shown()).toBe("");
  expect(h.caret()).toBeNull();
});

test("read -s with no prompt never shows the secret", () => {
  const h = earned();
  h.type("b");
  h.output("b");
  // Enter starts `read -s`: no output, and termios not yet reported as no-echo.
  h.type("\r");
  h.type("secret");
  expect(h.shown()).toBe("");
  expect(h.caret()).toBeNull();
});

test("trust does not carry across rows", () => {
  const h = earned();
  // Output moves the cursor to the next row; no Enter was typed.
  h.predictor.outputFence(1, undefined, "");
  h.grid.cursorLine = 1;
  h.grid.cursorX = 0;
  h.predictor.outputParsed(h.grid);
  h.type("c");
  expect(h.shown()).toBe("");
  h.output("c");
  h.type("d");
  expect(h.shown()).toBe("1:d");
});

test("kernel echo predicts the rest of a line once it is earned", () => {
  const h = setup();
  h.type("a");
  expect(h.shown()).toBe("");
  h.output("a");
  h.type("bc");
  expect(h.shown()).toBe("1:b 2:c");
  expect(h.caret()).toEqual({ line: 0, col: 3 });
});

test("enter inside one onData string binds each keystroke to its own row", () => {
  const h = earned();
  const end = h.type("\rb");
  // The kernel echoes the newline and "b" on row 1; that trusts row 1 only.
  h.predictor.outputFence(end, undefined, "");
  h.grid.cursorLine = 1;
  h.grid.cursorX = 0;
  h.grid.echo("b");
  h.predictor.outputParsed(h.grid);
  h.state({ settled: end });
  // Output moves the cursor to row 2; no Enter was typed and nothing echoed there.
  h.predictor.outputFence(end, undefined, "");
  h.grid.cursorLine = 2;
  h.grid.cursorX = 0;
  h.predictor.outputParsed(h.grid);
  h.type("c");
  expect(h.shown()).toBe("");
  expect(h.caret()).toBeNull();
});

test("a later row's confirmation does not trust an earlier row", () => {
  const h = setup();
  h.type("a");
  h.type("\r");
  const end = h.type("b");
  // Only b's echo arrives, on row 1; "a" on row 0 is still unechoed.
  h.predictor.outputFence(end, undefined, "");
  h.grid.cursorLine = 1;
  h.grid.cursorX = 0;
  h.grid.echo("b");
  h.predictor.outputParsed(h.grid);
  expect(h.predictor.overlay(h.grid).cells).toEqual([]);
});

/** Output fenced at `fence` that `draw` applies to the grid, as the renderer would parse it. */
function redraw(h: { predictor: EchoPredictor; grid: Grid }, fence: number, draw: () => void) {
  h.predictor.outputFence(fence, undefined, "");
  draw();
  h.predictor.outputParsed(h.grid);
}

test("a line editor's highlighting and suggestions keep trust in raw mode with echo off", () => {
  // zsh's line editor keeps the PTY raw with ECHO off. On every key it
  // recolours the typed word and draws a suggestion after the cursor.
  const grid = new Grid(30);
  grid.echo("> ");
  const h = setup("adaptive", RAW, grid);
  h.predictor.writeRtt(150);
  h.type("l");
  expect(h.shown()).toBe("");
  redraw(h, 1, () => { grid.echo("l"); grid.paint(2, 3, 9); });
  // The suggestion arrives on its own, after the echo.
  redraw(h, 1, () => grid.suggest("s -la", 8));
  // Typed over the suggestion of the same characters: shown at once, in the typed text's style.
  h.type("s");
  expect(h.shown()).toBe("3:s");
  expect(h.predictor.overlay(grid).cells[0]!.like.fg).toBe(9);
  h.type(" ");
  const end = h.type("-");
  expect(h.shown()).toBe("3:s 4:  5:-");
  expect(h.caret()).toEqual({ line: 0, col: 6 });
  // The echo of "s" recolours "l" as well: the word is now a known command.
  redraw(h, 2, () => { grid.cursorX = 2; grid.echo("ls"); grid.paint(2, 4, 10); });
  expect(h.shown()).toBe("4:  5:-");
  redraw(h, end, () => { grid.echo(" -"); grid.paint(5, 6, 11); });
  h.state({ settled: end });
  expect(h.caret()).toBeNull();
  h.type("l");
  expect(h.shown()).toBe("6:l");
});

test("typing over a line editor's suggestion of the same characters earns trust from the recoloured echo", () => {
  // zsh-autosuggestions draws the rest of a history line in grey after the
  // cursor; each typed character's echo only recolours the grey character
  // already there. A row that has to earn trust again (a new prompt, after a
  // withdrawal) earns it from that recolour.
  const grid = new Grid(30);
  grid.echo("> ");
  const h = setup("always", RAW, grid);
  redraw(h, 0, () => grid.suggest("echo hi", 8));
  const e = h.type("e");
  expect(h.shown()).toBe("");
  redraw(h, e, () => { grid.echo("e"); grid.paint(2, 3, 9); });
  h.state({ settled: e });
  h.type("c");
  expect(h.shown()).toBe("3:c");
  expect(h.caret()).toEqual({ line: 0, col: 4 });
});

test("an echo that leaves the cell exactly as it was earns no trust", () => {
  // The same character in the same style: nothing shows it was drawn.
  const grid = new Grid(30);
  grid.echo("> ");
  const h = setup("always", RAW, grid);
  redraw(h, 0, () => grid.suggest("echo hi", 9));
  const e = h.type("e");
  redraw(h, e, () => { grid.cursorX = 3; });
  h.state({ settled: e });
  h.type("c");
  expect(h.shown()).toBe("");
  expect(h.caret()).toBeNull();
});

test("a recolour of another character confirms nothing, and the wrong guess rolls back", () => {
  // The cell under the guess is recoloured, but its character is not the one typed.
  const grid = new Grid(30);
  grid.echo("> ");
  const h = trustedRaw("always", grid);
  redraw(h, 1, () => grid.suggest("xyz", 8));
  const b = h.type("b");
  expect(h.shown()).toBe("3:b");
  // Output inside the fence redraws "x" where "b" was guessed: the guess is
  // already wrong on screen, so every guess and the row's trust go at once.
  redraw(h, b, () => grid.paint(3, 4, 9));
  expect(h.predictor.overlay(grid)).toEqual({ cells: [], caret: null });
  h.state({ settled: b });
  h.type("c");
  expect(h.shown()).toBe("");
  expect(h.caret()).toBeNull();
});

test("a raw-mode field without echo on a new row never shows what is typed", () => {
  const grid = new Grid(30);
  const h = trustedRaw("always", grid);
  h.type("b");
  expect(h.shown()).toBe("1:b");
  h.output("b");
  const enter = h.type("\r");
  // The app asks for a secret on the next row and stays raw with ECHO off: no termios change.
  redraw(h, enter, () => { grid.cursorLine = 1; grid.cursorX = 0; grid.echo("Key: "); });
  let end = enter;
  for (const ch of "secret") {
    end = h.type(ch);
    expect(h.shown()).toBe("");
    expect(h.caret()).toBeNull();
  }
  h.advance(1000);
  h.predictor.tick(grid);
  expect(h.shown()).toBe("");
  h.state({ settled: end });
  h.type("x");
  expect(h.predictor.overlay(grid)).toEqual({ cells: [], caret: null });
});

test("concealing typed text or revealing text on the cursor row revokes trust", () => {
  const concealed = trustedRaw("always", new Grid(30));
  concealed.type("b");
  concealed.output("b");
  redraw(concealed, 2, () => concealed.grid.conceal(0, 2));
  concealed.type("c");
  expect(concealed.shown()).toBe("");

  // Text already on the row but drawn in the background colour.
  const grid = new Grid(30);
  grid.echo("pin");
  grid.paint(0, 3, 0);
  const revealed = trustedRaw("always", grid);
  revealed.type("b");
  expect(revealed.shown()).toBe("4:b");
  redraw(revealed, 1, () => grid.paint(0, 3, 7));
  expect(revealed.shown()).toBe("");
  revealed.type("c");
  expect(revealed.shown()).toBe("");
});

test("a wrong guess about the rest of the row that is never drawn over costs no trust", () => {
  const grid = new Grid(12);
  grid.echo("xyz");
  grid.cursorX = 0;
  const h = setup("always", RAW, grid);
  h.type("a");
  redraw(h, 1, () => { grid.echo("axyz"); grid.cursorX = 1; });
  const end = h.type("b");
  expect(h.shown()).toBe("1:b 2:x 3:y 4:z 11:?");
  // The app overwrites instead of inserting: "b" replaces "x" and nothing shifts.
  redraw(h, end, () => grid.echo("b"));
  h.state({ settled: end });
  h.type("c");
  expect(h.shown()).toBe("2:c 3:y 4:z 11:?");
});

test("guesses about the rest of the row that output draws over are withdrawn at once", () => {
  const grid = new Grid(12);
  grid.echo("xyz");
  grid.cursorX = 0;
  const h = setup("always", RAW, grid);
  h.type("a");
  redraw(h, 1, () => { grid.echo("axyz"); grid.cursorX = 1; });
  const end = h.type("b");
  redraw(h, end, () => { grid.echo("bXYZ"); grid.cursorX = 2; });
  // The typed "b" confirmed; the guesses of the shifted row were drawn over and are gone.
  expect(h.shown()).toBe("11:?");
  h.type("c");
  expect(h.shown()).toBe("2:c 3:X 4:Y 5:Z 11:?");
});

test("raw mode is never predicted without the line editor's input mark", () => {
  const h = setup("always", null);
  h.state({ discipline: RAW });
  h.type("a");
  h.output("a");
  h.type("b");
  expect(h.predictor.overlay(h.grid)).toEqual({ cells: [], caret: null });
  // Kernel echo needs no mark.
  const kernel = earned();
  kernel.type("b");
  expect(kernel.shown()).toBe("1:b");
});

test("Enter or a control key ends the line editor's turn until the next input mark", () => {
  for (const key of ["\r", "\x12", "\x1bx"]) {
    const h = trustedRaw("always", new Grid(30));
    h.type("b");
    expect(h.shown()).toBe("1:b");
    h.output("b");
    const end = h.type(key);
    h.state({ settled: end });
    // Still on the same, trusted row: nothing is predicted, as another program may be reading.
    h.type("s");
    h.output("s");
    h.type("e");
    expect(h.shown()).toBe("");
    expect(h.caret()).toBeNull();
  }
});

test("a new input mark resumes prediction once input typed before it settles", () => {
  const h = trustedRaw("always", new Grid(30));
  h.predictor.inputEnded();
  const ahead = h.type("x");
  h.grid.cursorLine = 1;
  h.grid.cursorX = 0;
  h.predictor.inputStarted(h.grid);
  // "x" was typed before the prompt: where the shell draws it is unknown until it settles.
  h.type("y");
  expect(h.shown()).toBe("");
  h.output("xy");
  h.state({ settled: ahead + 1 });
  h.type("z");
  h.output("z");
  h.type("w");
  expect(h.shown()).toBe("3:w");
});

test("rows above the input mark are never predicted", () => {
  const grid = new Grid(30);
  grid.cursorLine = 1;
  const h = setup("always", RAW, grid);
  const end = h.type("a");
  h.output("a");
  h.state({ settled: end });
  // The line editor moved the cursor up, above where it started reading.
  h.predictor.outputFence(1, undefined, "");
  grid.cursorLine = 0;
  h.predictor.outputParsed(grid);
  h.type("b");
  expect(h.predictor.overlay(grid)).toEqual({ cells: [], caret: null });
});

test("output drawn hidden anywhere, or a terminal concealing what it draws, revokes trust in every mode", () => {
  for (const discipline of [KERNEL, RAW]) {
    // Text drawn concealed on another row, not where anything was guessed.
    const drawn = earned("always", discipline, new Grid(30));
    redraw(drawn, 1, () => { drawn.grid.cursorLine = 1; drawn.grid.cursorX = 0; drawn.grid.echo("Password "); drawn.grid.conceal(0, 9); drawn.grid.cursorLine = 0; drawn.grid.cursorX = 1; });
    drawn.type("s");
    expect(drawn.shown()).toBe("");

    // Concealing is switched on (SGR 8) and nothing is drawn yet.
    const concealing = earned("always", discipline);
    concealing.type("b");
    expect(concealing.shown()).toBe("1:b");
    concealing.grid.concealing = true;
    expect(concealing.shown()).toBe("");
    concealing.type("c");
    expect(concealing.shown()).toBe("");
    concealing.grid.concealing = false;
    concealing.type("d");
    expect(concealing.shown()).toBe("");
  }
});
