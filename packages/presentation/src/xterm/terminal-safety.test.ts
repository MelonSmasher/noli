/// <reference types="bun" />
// Predictive echo must never show what is typed into a field that doesn't
// echo it. These run the predictor against a real (headless) xterm parsing
// the exact sequences a shell and a program would send, with shell-integration
// marks parsed by `shellMarks`. Raw mode with ECHO off throughout unless
// stated: no termios change ever reports the silent field.
import { expect, test } from "bun:test";
import { Terminal } from "@xterm/xterm";
import { EchoPredictor, type Discipline } from "../terminal/terminal-prediction";
import { shellMarks, xtermScreen } from "./terminal-overlay";

const RAW: Discipline = { canonical: false, echo: false, echoErase: false, erase: 0x7f };
const KERNEL: Discipline = { canonical: true, echo: true, echoErase: true, erase: 0x7f };
const SECRET = "4f1c9e";
const mark = (kind: "B" | "C", secret = SECRET) => `\x1b]133;${kind};noli=${secret}\x07`;

/** A terminal whose shell's integration secret is `secret` (`null`: started without integration). */
function terminal(discipline: Discipline, secret: string | null = SECRET) {
  const term = new Terminal({ cols: 40, rows: 6, allowProposedApi: true });
  const screen = xtermScreen(term);
  const predictor = new EchoPredictor("always", () => 0);
  shellMarks(term, () => secret, kind => {
    if (kind === "input") predictor.inputStarted(screen); else predictor.inputEnded();
  });
  let typed = 0;
  predictor.inputState({ settledBytes: 0, mutedBytes: 0, discipline }, screen);
  return {
    term, screen, predictor,
    type(text: string) { typed += new TextEncoder().encode(text).length; predictor.typed(text, typed, screen); return typed; },
    /** Output `data`, fenced at everything typed so far. */
    async output(data: string) {
      predictor.outputFence(typed, discipline, data);
      await new Promise<void>(resolve => term.write(data, resolve));
      predictor.outputParsed(screen);
    },
    settle() { predictor.inputState({ settledBytes: typed, mutedBytes: 0, discipline }, screen); },
    /** Visible predicted characters, in column order. */
    shown() { return predictor.overlay(screen).cells.filter(cell => cell.chars !== null).sort((a, b) => a.col - b.col).map(cell => cell.chars).join(""); },
  };
}

/** A zsh-style prompt whose row earned trust: `a` typed and echoed, `b` predicted, then echoed. */
async function atPrompt(secret: string | null = SECRET) {
  const h = terminal(RAW, secret);
  await h.output(`> ${mark("B")}`);
  h.type("a");
  await h.output("a");
  h.type("b");
  return h;
}

/** Leaves the prompt the way a command runs: Enter, the accept mark, a newline. */
async function runCommand(h: { output(data: string): Promise<void>; type(text: string): number; settle(): void }) {
  await h.output("b");
  h.type("\r");
  await h.output(`${mark("C")}\r\n`);
  h.settle();
}

test("the shell's own prompt is predicted between its marks", async () => {
  const h = await atPrompt();
  expect(h.shown()).toBe("b");
});

test("a program's silent field after the command line is never predicted", async () => {
  const fields = [
    // Grey label at the cursor, cursor restored, then the label cleared.
    ["\x1b7\x1b[90mtoken\x1b[39m\x1b8", "\x1b[K"],
    // Grey label, then the cursor moved past it.
    ["\x1b7\x1b[90mtoken\x1b[39m\x1b8", "\x1b[5C"],
    // A prompt at the cursor with the cursor restored.
    ["\x1b7Password: \x1b8"],
    // A prompt on another row with the cursor restored.
    ["\x1b7\r\nPassword: \x1b8"],
    // A forged mark without the terminal's secret.
    [`Key: ${mark("B", "")}`, `${mark("B", "guess")}\x1b]133;B\x07`],
  ];
  for (const outputs of fields) {
    const h = await atPrompt();
    await runCommand(h);
    for (const data of outputs) await h.output(data);
    for (const ch of "secret") h.type(ch);
    h.type("\x1b[C");
    expect(h.shown()).toBe("");
    expect(h.predictor.overlay(h.screen).caret).toBeNull();
  }
});

test("typing ahead before the command's mark is never predicted", async () => {
  const h = await atPrompt();
  await h.output("b");
  h.type("\r");
  // sudo asks before the accept mark has even arrived.
  for (const ch of "secret") h.type(ch);
  expect(h.shown()).toBe("");
});

test("without shell integration, raw mode is never predicted", async () => {
  const h = await atPrompt(null);
  expect(h.shown()).toBe("");
  await h.output("b");
  h.type("c");
  expect(h.shown()).toBe("");
});

test("output contradicting a typed character withdraws the predictions immediately", async () => {
  const h = await atPrompt();
  await h.output("b");
  h.type("cd");
  expect(h.shown()).toBe("cd");
  // The app draws "X" where "c" was typed and moves back.
  await h.output("X\x1b[D");
  expect(h.predictor.overlay(h.screen)).toEqual({ cells: [], caret: null });
});

test("a concealed echo confirms nothing and withdraws every pending guess", async () => {
  for (const discipline of [RAW, KERNEL]) {
    const h = terminal(discipline);
    await h.output(`> ${mark("B")}`);
    h.type("a");
    await h.output("a");
    h.type("bc");
    expect(h.shown()).toBe("bc");
    await h.output("\x1b[8mb");
    expect(h.predictor.overlay(h.screen)).toEqual({ cells: [], caret: null });
    // Its own background colour hides text just the same.
    const same = terminal(discipline);
    await same.output(`> ${mark("B")}`);
    same.type("a");
    await same.output("a");
    same.type("bc");
    await same.output("\x1b[30;40mb\x1b[0m");
    expect(same.predictor.overlay(same.screen)).toEqual({ cells: [], caret: null });
  }
});

test("concealed output anywhere withdraws and revokes in kernel echo", async () => {
  // A concealed character where nothing was guessed.
  const other = terminal(KERNEL);
  other.type("a");
  await other.output("a");
  other.type("bc");
  expect(other.shown()).toBe("bc");
  await other.output("\x1b[8mX");
  expect(other.predictor.overlay(other.screen)).toEqual({ cells: [], caret: null });

  // A concealed prompt on a settled, trusted row; then a secret typed into it.
  for (const reset of ["", "\x1b[28m"]) {
    const h = terminal(KERNEL);
    h.type("a");
    await h.output("a");
    h.settle();
    await h.output(`\x1b[8mPassword ${reset}`);
    for (const ch of "secret") h.type(ch);
    expect(h.shown()).toBe("");
  }
});

test("colour arguments are not conceal, but text in its background colour is", async () => {
  const h = terminal(KERNEL);
  h.type("a");
  await h.output("\x1b[38;5;8ma\x1b[48;5;9m");
  expect(h.screen.concealing).toBe(false);
  // The same colour for text and background, written the same way, hides it.
  for (const same of ["\x1b[48;5;8m", "\x1b[30;40m", "\x1b[38:2::1:2:3;48;2;1;2;3m", "\x1b[97;107m"]) {
    await h.output(`\x1b[0;38;5;8m${same}`);
    expect(h.screen.concealing).toBe(true);
  }
  await h.output("\x1b[8m");
  expect(h.screen.concealing).toBe(true);
  await h.output("\x1b[0m");
  expect(h.screen.concealing).toBe(false);
});

test("attributes restored with a saved cursor may conceal: prediction stops until an SGR settles it", async () => {
  for (const [save, restore] of [["\x1b7", "\x1b8"], ["\x1b[s", "\x1b[u"], ["\x1b[?1048h", "\x1b[?1048l"]]) {
    for (const discipline of [KERNEL, RAW]) {
      const h = terminal(discipline);
      await h.output(`> ${mark("B")}`);
      h.type("a");
      await h.output("a");
      h.settle();
      // Concealed, saved, reset, restored: the next glyph is concealed again.
      await h.output(`\x1b[8m${save}\x1b[0m${restore}`);
      expect(h.screen.concealing).toBe(true);
      for (const ch of "secret") h.type(ch);
      expect(h.shown()).toBe("");
      // xterm really restored the concealed attribute.
      await h.output("s");
      expect(h.screen.cell(h.screen.cursorLine, h.screen.cursorX - 1)!.flags & 32).toBe(32);
    }
  }
  // A restore without a saved conceal still waits for an SGR to settle it.
  const h = terminal(KERNEL);
  h.type("a");
  await h.output("a\x1b7\x1b8");
  expect(h.screen.concealing).toBe(true);
  await h.output("\x1b[0m");
  expect(h.screen.concealing).toBe(false);
});

test("a long paste or a pasted newline ends the turn even when the shell sends no accept mark", async () => {
  // Bash 3.2 has no PS0: only Enter on the client ends the turn.
  for (const paste of [`${"x".repeat(65)}\r`, "x".repeat(65), "ls\r", "\x1b[200~ls\x1b[201~"]) {
    const h = await atPrompt();
    await h.output("b");
    h.type(paste);
    h.settle();
    // A program reads: it echoes an innocuous "a", then reads silently.
    h.type("a");
    await h.output("a");
    h.settle();
    for (const ch of "secret") h.type(ch);
    expect(h.shown()).toBe("");
  }
});


test("conceal, a cursor restore or a contradiction undone later in the same output still revokes", async () => {
  const chunks = [
    "\x1b[8m\x1b[0m",
    "\x1b[8mX\b \b\x1b[0m",
    "\x1b7\x1b8\x1b[0m",
    // A contradicting character drawn, then overwritten with the expected one.
    "X\bb",
    // Printed after a jump the scan can't follow, over where "b" is guessed.
    "\x1b[1;4Hb",
  ];
  for (const chunk of chunks) {
    for (const discipline of [RAW, KERNEL]) {
      const h = terminal(discipline);
      await h.output(`> ${mark("B")}`);
      h.type("a");
      await h.output("a");
      h.type("b");
      expect(h.shown()).toBe("b");
      await h.output(chunk);
      expect(h.predictor.overlay(h.screen)).toEqual({ cells: [], caret: null });
      for (const ch of "secret") h.type(ch);
      expect(h.shown()).toBe("");
    }
  }
});

test("output moving the cursor to another row revokes before the echo settles", async () => {
  for (const discipline of [RAW, KERNEL]) {
    const h = terminal(discipline);
    await h.output(`> ${mark("B")}`);
    h.type("a");
    // Echoed, but its settlement has not arrived.
    await h.output("a");
    await h.output("\r\nPassword: ");
    for (const ch of "secret") h.type(ch);
    expect(h.shown()).toBe("");
    expect(h.predictor.overlay(h.screen).caret).toBeNull();
  }
});

test("in kernel echo, where any program prints, reshaping output or hidden colours withdraw everything", async () => {
  const chunks = [
    // A contradiction shifted into the guessed cell, then overwritten.
    "\x1b[CX\x1b[4G\x1b[Pb",
    "\x1b[DX\x1b[D\x1b[@\x1b[Cb",
    // The echo drawn in its background colour, then redrawn visibly.
    "\x1b[30;40mb\x1b[0m\bb",
    // Leaving the row and coming back.
    "\x1b[B\x1b[A",
    // Scrolling or reverse index that moves the row's contents.
    "\x1b[S", "\x1b[T", "\x1b[H\x1bM\x1b[1;4H",
    // A scroll region, then a line feed inside it.
    "\x1b[1;3r\x1b[1;4H\n\x1b[A",
  ];
  for (const chunk of chunks) {
    for (const settle of [false, true]) {
      const h = terminal(KERNEL);
      await h.output("> ");
      h.type("a");
      await h.output("a");
      if (settle) h.settle();
      h.type("b");
      expect(h.shown()).toBe("b");
      await h.output(chunk);
      expect(h.predictor.overlay(h.screen)).toEqual({ cells: [], caret: null });
      for (const ch of "secret") h.type(ch);
      expect(h.shown()).toBe("");
    }
  }
  // Text colours set to the background before a canonical read: nothing is shown, even before any echo.
  const h = terminal(KERNEL);
  h.type("a");
  await h.output("a");
  h.settle();
  await h.output("\x1b[37;47m");
  for (const ch of "secret") h.type(ch);
  expect(h.shown()).toBe("");
});

test("an unterminated OSC or DCS is carried as parser state, not payload", async () => {
  const { scanOutput } = await import("../terminal/terminal-prediction");
  for (const opener of ["\x1b]0;", "\x1bP"]) {
    let partial = "";
    const chunk = "x".repeat(16 * 1024);
    let longest = 0;
    for (let i = 0; i < 768; i++) {
      const scan = scanOutput(partial + (i === 0 ? opener : "") + chunk + (i === 767 ? "\x1b" : ""), 0, 0, 80);
      partial = scan.partial;
      longest = Math.max(longest, partial.length);
      expect(scan.prints).toEqual([]);
    }
    expect(longest).toBeLessThanOrEqual(3);
    // The ST split across items still ends the string; what follows prints.
    const after = scanOutput(`${partial}\\ab`, 0, 5, 80);
    expect(after.partial).toBe("");
    expect(after.prints.map(print => print.chars).join("")).toBe("ab");
  }
  // An unfinished control sequence is carried only while short.
  expect(scanOutput("a\x1b[1;2", 0, 0, 80).partial).toBe("\x1b[1;2");
  const long = scanOutput(`\x1b[${"1;".repeat(100)}`, 0, 0, 80);
  expect(long.partial).toBe("");
  expect(long.rows).toBe(true);
});

test("prediction works again once a long unterminated OSC ends", async () => {
  const h = terminal(RAW);
  await h.output(`> ${mark("B")}`);
  await h.output(`\x1b]0;${"t".repeat(200_000)}`);
  await h.output("\x07");
  h.type("a");
  await h.output("a");
  h.type("b");
  expect(h.shown()).toBe("b");
});

test("any dynamic colour sequence disables prediction for the rest of the xterm instance's life", async () => {
  const changes = [
    "\x1b]10;#000\x07\x1b]11;#000\x07",
    "\x1b]10;?;#000\x07\x1b]110\x07",
    "\x1b]4;0;#ffffff\x07\x1b]104\x07",
    "\x1b]12;#000\x1b\\",
  ];
  const lifts = ["", "\x1b]110\x07\x1b]111\x07\x1b]104\x07\x1b]112\x07", "\x1bc", `> ${mark("B")}`];
  for (const change of changes) {
    for (const lift of lifts) {
      for (const discipline of [KERNEL, RAW]) {
        const h = terminal(discipline);
        await h.output(`> ${mark("B")}`);
        h.type("a");
        await h.output("a");
        h.type("b");
        expect(h.shown()).toBe("b");
        await h.output(change);
        expect(h.predictor.overlay(h.screen)).toEqual({ cells: [], caret: null });
        await h.output(lift);
        h.settle();
        for (const ch of "zq") { h.type(ch); await h.output(ch); }
        for (const ch of "secret") h.type(ch);
        expect(h.shown()).toBe("");
      }
    }
  }
  // Restart terminal: the pane resets the same xterm and makes a new screen view.
  const term = new Terminal({ cols: 40, rows: 6, allowProposedApi: true });
  const first = xtermScreen(term);
  await new Promise<void>(resolve => term.write("\x1b]11;#000\x07", resolve));
  first.dispose();
  term.reset();
  const restarted = xtermScreen(term);
  expect(restarted.concealing).toBe(true);
  // A brand-new xterm starts clean.
  expect(xtermScreen(new Terminal({ cols: 40, rows: 6, allowProposedApi: true })).concealing).toBe(false);
});
