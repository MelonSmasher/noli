/// <reference types="bun" />
import { expect, test } from "bun:test";
import type { IBufferCell, Terminal } from "@xterm/xterm";
import { PredictionOverlay, paletteColor, xtermScreen } from "./terminal-overlay";
import { EchoPredictor } from "../terminal/terminal-prediction";

test("palette indexes map to xterm's 256-colour table, with theme overrides for the first 16", () => {
  expect(paletteColor(1)).toBe("#cc0000");
  expect(paletteColor(1, { red: "#ff5555" })).toBe("#ff5555");
  expect(paletteColor(15, { red: "#ff5555" })).toBe("#eeeeec");
  expect(paletteColor(16)).toBe("#000000");
  expect(paletteColor(196)).toBe("#ff0000");
  expect(paletteColor(67)).toBe("#5f87af");
  expect(paletteColor(231)).toBe("#ffffff");
  expect(paletteColor(232)).toBe("#080808");
  expect(paletteColor(255)).toBe("#eeeeee");
});

type Attribute = "bold" | "italic" | "dim" | "underline" | "blink" | "inverse" | "invisible" | "strikethrough" | "overline";

/** A buffer cell with default colours and the given SGR attributes. */
function cell(chars: string, attributes: Attribute[] = []): IBufferCell {
  const has = (name: Attribute) => (attributes.includes(name) ? 1 : 0);
  return {
    getChars: () => chars, getWidth: () => 1, getCode: () => chars.codePointAt(0) ?? 0,
    getFgColorMode: () => 0, getBgColorMode: () => 0, getFgColor: () => 0, getBgColor: () => 0,
    isBold: () => has("bold"), isItalic: () => has("italic"), isDim: () => has("dim"), isUnderline: () => has("underline"),
    isBlink: () => has("blink"), isInverse: () => has("inverse"), isInvisible: () => has("invisible"),
    isStrikethrough: () => has("strikethrough"), isOverline: () => has("overline"),
    isFgRGB: () => false, isBgRGB: () => false, isFgPalette: () => false, isBgPalette: () => false,
    isFgDefault: () => true, isBgDefault: () => true, isAttributeDefault: () => attributes.length === 0,
  };
}

interface FakeDecoration { x: number; line: number; disposed: boolean; element: { style: Record<string, string>; textContent: string }; render(): void }

/** A terminal whose decorations can be rendered by hand, as xterm's renderer would. */
function fakeTerminal(rows: IBufferCell[][]) {
  const decorations: FakeDecoration[] = [];
  const active = {
    type: "normal", cursorX: 0, cursorY: 0, baseY: 0, viewportY: 0, length: rows.length,
    getNullCell: () => cell(""),
    getLine: (line: number) => (rows[line] ? { getCell: (col: number) => rows[line]![col] } : undefined),
  };
  const term = {
    cols: rows[0]!.length, rows: rows.length,
    buffer: { active },
    parser: { registerCsiHandler: () => ({ dispose() {} }), registerEscHandler: () => ({ dispose() {} }), registerOscHandler: () => ({ dispose() {} }) },
    options: { theme: { background: "#101010", foreground: "#e0e0e0" }, fontFamily: "mono", fontSize: 13 },
    registerMarker: (offset: number) => ({ line: active.baseY + active.cursorY + offset, dispose() {} }),
    registerDecoration: ({ marker, x }: { marker: { line: number }; x: number }) => {
      let listener: ((element: FakeDecoration["element"]) => void) | undefined;
      const decoration: FakeDecoration = {
        x, line: marker.line, disposed: false, element: { style: {}, textContent: "" },
        render: () => listener?.(decoration.element),
      };
      decorations.push(decoration);
      return { onRender: (fn: typeof listener) => { listener = fn; }, dispose: () => { decoration.disposed = true; } };
    },
  };
  return { term: term as unknown as Terminal, active, decorations, live: () => decorations.filter(d => !d.disposed) };
}

test("the screen view reports every visual attribute, including concealed text", () => {
  const attributes: Attribute[] = ["bold", "italic", "dim", "underline", "blink", "inverse", "invisible", "strikethrough", "overline"];
  const { term } = fakeTerminal([[cell("a"), ...attributes.map(name => cell("a", [name]))]]);
  const screen = xtermScreen(term);
  expect(screen.cell(0, 0)!.flags).toBe(0);
  const bits = attributes.map((_, at) => screen.cell(0, at + 1)!.flags);
  // One distinct bit each, so revealing concealed text (SGR 28) or any other change alters the cell.
  for (const bit of bits) expect(bit > 0 && (bit & (bit - 1)) === 0).toBe(true);
  expect(new Set(bits).size).toBe(attributes.length);
});

test("a decoration hidden by xterm stays hidden when it is rendered", () => {
  const { term, decorations } = fakeTerminal([[cell(""), cell(""), cell("")]]);
  const overlay = new PredictionOverlay(term);
  const like = xtermScreen(term).cell(0, 0)!;
  overlay.render({ cells: [{ line: 0, col: 0, chars: "a", like, overdue: false }], caret: null });
  const decoration = decorations[0]!;
  decoration.render();
  expect(decoration.element.style.display).toBe("flex");
  expect(decoration.element.textContent).toBe("a");
  // Its line scrolled out of the viewport: xterm sets display:none, then fires onRender.
  decoration.element.style.display = "none";
  decoration.render();
  expect(decoration.element.style.display).toBe("none");
});

test("switching prediction to Never removes painted decorations", () => {
  const rows = [[cell(""), cell(""), cell(""), cell("")], [cell(""), cell(""), cell(""), cell("")]];
  const { term, active, live } = fakeTerminal(rows);
  const screen = xtermScreen(term);
  const overlay = new PredictionOverlay(term);
  const echo = new EchoPredictor("always", () => 0);
  const raw = { canonical: false, echo: false, echoErase: false, erase: 0x7f };
  echo.inputState({ settledBytes: 0, mutedBytes: 0, discipline: raw }, screen);
  // A shell's line editor is reading input: raw mode may be predicted.
  echo.inputStarted(screen);
  // The first keystroke on a row is shown only after its echo confirms it.
  echo.typed("a", 1, screen);
  echo.outputFence(1, undefined, "a");
  rows[0]![0] = cell("a");
  active.cursorX = 1;
  echo.outputParsed(screen);
  echo.typed("b", 2, screen);
  overlay.render(echo.overlay(screen));
  expect(live().length).toBeGreaterThan(0);
  echo.setMode("never");
  overlay.render(echo.overlay(screen));
  expect(live()).toEqual([]);
});
