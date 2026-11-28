// xterm adapter for predictive echo. Predictions are drawn as
// decorations above an untouched xterm buffer: nothing speculative is ever
// written to the terminal, so withdrawing a guess is disposing a decoration and
// cannot corrupt the parser, screen or scrollback state.
import type { IBufferCell, IDecoration, IMarker, ITheme, Terminal } from "@xterm/xterm";
import { CONCEALED, DEFAULT_COLOR, DIM, RGB_COLOR, type Overlay, type OverlayCell, type Screen, type ScreenCell } from "../terminal/terminal-prediction";

/** `ScreenCell.flags`: every visual attribute, so any SGR change on a cell is a visible change. */
const BOLD = 1, ITALIC = 2, UNDERLINE = 4, INVERSE = 8, INVISIBLE = CONCEALED, STRIKETHROUGH = 64, OVERLINE = 128, BLINK = 256;
/** xterm's built-in ANSI colours, used where the theme doesn't set one. */
const ANSI = ["#2e3436", "#cc0000", "#4e9a06", "#c4a000", "#3465a4", "#75507b", "#06989a", "#d3d7cf",
  "#555753", "#ef2929", "#8ae234", "#fce94f", "#729fcf", "#ad7fa8", "#34e2e2", "#eeeeec"];
const THEME_KEYS = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white", "brightBlack", "brightRed",
  "brightGreen", "brightYellow", "brightBlue", "brightMagenta", "brightCyan", "brightWhite"] as const satisfies readonly (keyof ITheme)[];
const CUBE = [0, 95, 135, 175, 215, 255];
const hex = (rgb: number) => `#${rgb.toString(16).padStart(6, "0")}`;

/**
 * CSS colour of xterm palette index `index` (0-255): the theme's colour for
 * 0-15 when set (else xterm's default), the 6×6×6 cube for 16-231 and the
 * grayscale ramp for 232-255.
 */
export function paletteColor(index: number, theme: ITheme = {}): string {
  if (index < 16) return theme[THEME_KEYS[index]!] || ANSI[index]!;
  if (index < 232) {
    const cube = index - 16;
    return hex((CUBE[Math.floor(cube / 36)]! << 16) | (CUBE[Math.floor(cube / 6) % 6]! << 8) | CUBE[cube % 6]!);
  }
  const level = 8 + 10 * (index - 232);
  return hex(level * 0x010101);
}

function color(cell: IBufferCell, fg: boolean): number {
  if (fg ? cell.isFgDefault() : cell.isBgDefault()) return DEFAULT_COLOR;
  const value = fg ? cell.getFgColor() : cell.getBgColor();
  return (fg ? cell.isFgRGB() : cell.isBgRGB()) ? value | RGB_COLOR : value;
}

/**
 * The attributes that decide whether text drawn next can be seen: SGR 8
 * conceal and the foreground and background colours (`d` default, `p<n>`
 * palette, `r<r>,<g>,<b>` RGB). `conceal: null` is unknown (after a cursor
 * restore), which counts as hidden.
 */
interface Attributes { conceal: boolean | null; fg: string; bg: string }

const PLAIN: Attributes = { conceal: false, fg: "d", bg: "d" };

/** The colour an extended SGR colour (`38`/`48` and its arguments) selects, and how many parameters it used. */
function extendedColour(params: (number | number[])[], at: number): [string, number] {
  const next = params[at + 1];
  // Colon form: `38:5:8` or `38:2:<space>:r:g:b`, one sub-parameter list.
  if (Array.isArray(next)) {
    if (next[0] === 5) return [`p${next[1]}`, 1];
    if (next[0] === 2) return [`r${next.slice(-3).join(",")}`, 1];
    return ["?", 1];
  }
  if (next === 5) return [`p${params[at + 2]}`, 2];
  if (next === 2) return [`r${params.slice(at + 2, at + 5).join(",")}`, 4];
  return ["?", 1];
}

/**
 * The attributes after SGR `params`. Underline colour (58) arguments are
 * skipped, so a palette index 8 never reads as conceal.
 */
function applySgr(params: (number | number[])[], before: Attributes): Attributes {
  if (params.length === 0) return { ...PLAIN };
  const after = { ...before };
  for (let at = 0; at < params.length; at++) {
    const param = params[at];
    if (param === undefined || Array.isArray(param)) continue;
    if (param === 0) Object.assign(after, PLAIN);
    else if (param === 8) after.conceal = true;
    else if (param === 28) after.conceal = false;
    else if (param >= 30 && param <= 37) after.fg = `p${param - 30}`;
    else if (param >= 90 && param <= 97) after.fg = `p${param - 82}`;
    else if (param === 39) after.fg = "d";
    else if (param >= 40 && param <= 47) after.bg = `p${param - 40}`;
    else if (param >= 100 && param <= 107) after.bg = `p${param - 92}`;
    else if (param === 49) after.bg = "d";
    else if (param === 38 || param === 48 || param === 58) {
      const [colour, used] = extendedColour(params, at);
      if (param === 38) after.fg = colour;
      else if (param === 48) after.bg = colour;
      at += used;
    }
  }
  return after;
}

/** Text drawn with these attributes may be unseen: concealed, unknown, or in its own background colour. */
const hides = (attributes: Attributes) => attributes.conceal !== false || (attributes.fg === attributes.bg && attributes.fg !== "d");

/** A live `Screen` view of the terminal's active buffer; `dispose` stops tracking concealment. */
export interface XtermScreen extends Screen {
  /** The terminal was reset outside its parser (`Terminal.reset`): attributes are plain again. */
  reset(): void;
  dispose(): void;
}

/**
 * xterm terminals that ever parsed a dynamic colour sequence (OSC 4, 10, 11,
 * 12 or their resets 104, 110, 111, 112). Such a terminal can draw
 * default-colour echo invisibly while predictions stay readable, and xterm
 * keeps colour overrides across resets, so it never predicts again: no
 * reset, restart or mark clears this. Only a new xterm instance starts clean.
 */
const recoloured = new WeakSet<Terminal>();

/** Tracks concealment through the terminal's parser; dispose with the view. */
export function xtermScreen(term: Terminal): XtermScreen {
  const scratch = term.buffer.active.getNullCell();
  let attributes: Attributes = { ...PLAIN };
  // Sticky until taken: text could have been drawn hidden, or a saved cursor
  // was restored, at any point in the output since.
  let hazard = false;
  const unknown = () => { attributes = { conceal: null, fg: "?", bg: "?" }; hazard = true; return false; };
  const recolour = () => { recoloured.add(term); hazard = true; return false; };
  // Observers only (`false`): xterm still applies each sequence itself.
  const handlers = [
    term.parser.registerCsiHandler({ final: "m" }, params => {
      attributes = applySgr(params, attributes);
      if (hides(attributes) || params.some(param => param === 8)) hazard = true;
      return false;
    }),
    // RIS (ESC c) and DECSTR (CSI ! p) reset attributes.
    term.parser.registerEscHandler({ final: "c" }, () => { attributes = { ...PLAIN }; return false; }),
    ...[4, 10, 11, 12, 104, 110, 111, 112].map(id => term.parser.registerOscHandler(id, recolour)),
    term.parser.registerCsiHandler({ intermediates: "!", final: "p" }, () => { attributes = { ...PLAIN }; return false; }),
    // Restoring a saved cursor also restores its attributes, which may conceal:
    // DECRC (ESC 8), SCORC (CSI u), and the mode resets that restore it
    // (CSI ? 1048 l, CSI ? 1049 l). Unknown until an SGR settles it.
    term.parser.registerEscHandler({ final: "8" }, unknown),
    term.parser.registerCsiHandler({ final: "u" }, unknown),
    term.parser.registerCsiHandler({ prefix: "?", final: "l" }, params => (params.some(param => param === 1048 || param === 1049) ? unknown() : false)),
  ];
  return {
    get cols() { return term.cols; },
    get rows() { return term.rows; },
    get cursorX() { return term.buffer.active.cursorX; },
    get cursorLine() { return term.buffer.active.baseY + term.buffer.active.cursorY; },
    // The active screen's top row, not the viewport: scrolling back through history is not a screen scroll.
    get screenTop() { return term.buffer.active.baseY; },
    get alternate() { return term.buffer.active.type === "alternate"; },
    get concealing() { return hides(attributes) || recoloured.has(term); },
    cell(line: number, col: number): ScreenCell | undefined {
      if (col < 0 || col >= term.cols) return undefined;
      const cell = term.buffer.active.getLine(line)?.getCell(col, scratch);
      if (!cell) return undefined;
      const flags = (cell.isBold() ? BOLD : 0) | (cell.isItalic() ? ITALIC : 0) | (cell.isUnderline() ? UNDERLINE : 0)
        | (cell.isInverse() ? INVERSE : 0) | (cell.isDim() ? DIM : 0) | (cell.isInvisible() ? INVISIBLE : 0)
        | (cell.isStrikethrough() ? STRIKETHROUGH : 0) | (cell.isOverline() ? OVERLINE : 0) | (cell.isBlink() ? BLINK : 0);
      return { chars: cell.getChars(), width: cell.getWidth(), fg: color(cell, true), bg: color(cell, false), flags };
    },
    takeHazard() { const taken = hazard; hazard = false; return taken; },
    reset() { attributes = { ...PLAIN }; hazard = false; },
    dispose() { for (const handler of handlers) handler.dispose(); },
  };
}

/** A shell-integration mark: the line editor started reading input, or accepted a command line. */
export type ShellMark = "input" | "command";

/**
 * Calls `mark` for each shell-integration mark the terminal parses (`OSC 133
 * ; B|C ; noli=<secret> BEL`, see `TerminalOpened.shell_mark`), while the
 * renderer's cursor is where the shell emitted it. Marks without the
 * terminal's secret (`secret()`, `null` before it is known or without
 * integration) are ignored: a program can't forge one by printing it.
 */
export function shellMarks(term: Terminal, secret: () => string | null, mark: (kind: ShellMark) => void): { dispose(): void } {
  return term.parser.registerOscHandler(133, data => {
    const [kind, ...params] = data.split(";");
    const expected = secret();
    if (expected === null || !params.includes(`noli=${expected}`)) return false;
    if (kind === "B") mark("input");
    else if (kind === "C") mark("command");
    return true;
  });
}

interface Painted { signature: string; marker: IMarker; decoration: IDecoration }

type PaintedStyle = "display" | "fontFamily" | "fontSize" | "lineHeight" | "alignItems" | "justifyContent" | "overflow" | "pointerEvents"
  | "whiteSpace" | "color" | "background" | "boxShadow" | "fontWeight" | "fontStyle" | "textDecoration";
/** The part of a decoration's element (an `HTMLElement` in xterm's DOM) that a prediction paints. */
interface PaintTarget { textContent: string | null; style: Record<PaintedStyle, string> }

/** Renders an `Overlay` as one decoration per predicted cell plus a caret decoration. */
export class PredictionOverlay {
  private painted = new Map<string, Painted>();

  constructor(private term: Terminal) {}

  render(overlay: Overlay) {
    const wanted = new Map<string, OverlayCell | null>();
    for (const cell of overlay.cells) wanted.set(`${cell.line}:${cell.col}`, cell);
    // The caret is drawn over a predicted cell when they share one.
    if (overlay.caret) {
      const at = `${overlay.caret.line}:${overlay.caret.col}`;
      if (!wanted.has(at)) wanted.set(at, null);
    }
    const caretKey = overlay.caret ? `${overlay.caret.line}:${overlay.caret.col}` : null;
    for (const [key, painted] of this.painted) {
      if (!wanted.has(key)) { this.drop(painted); this.painted.delete(key); }
    }
    const cursorLine = this.term.buffer.active.baseY + this.term.buffer.active.cursorY;
    for (const [key, cell] of wanted) {
      const caret = key === caretKey;
      const existing = this.painted.get(key);
      const signature = JSON.stringify([cell, caret]);
      if (existing?.signature === signature) continue;
      if (existing) { this.drop(existing); this.painted.delete(key); }
      const [line, col] = key.split(":").map(Number) as [number, number];
      const marker = this.term.registerMarker(line - cursorLine);
      const decoration = this.term.registerDecoration({ marker, x: col, width: 1, layer: "top" });
      // `undefined` in the alternate buffer, where prediction is off anyway.
      if (!decoration) { marker.dispose(); continue; }
      decoration.onRender(element => this.paint(element, cell, caret));
      this.painted.set(key, { signature, marker, decoration });
    }
  }

  clear() {
    for (const painted of this.painted.values()) this.drop(painted);
    this.painted.clear();
  }

  private drop(painted: Painted) {
    painted.decoration.dispose();
    painted.marker.dispose();
  }

  private paint(element: PaintTarget, cell: OverlayCell | null, caret: boolean) {
    const style = element.style;
    // xterm hides a decoration whose line has scrolled out of the viewport, then fires `onRender`.
    if (style.display === "none") return;
    const options = this.term.options;
    const theme = options.theme ?? {};
    const background = theme.background || "#000000";
    const foreground = theme.foreground || "#ffffff";
    const like = cell?.like;
    const flags = like?.flags ?? 0;
    let fg = this.resolve(like?.fg ?? DEFAULT_COLOR, foreground, (flags & BOLD) !== 0);
    let bg = this.resolve(like?.bg ?? DEFAULT_COLOR, background, false);
    if (flags & INVERSE) [fg, bg] = [bg, fg];
    // Dimmed by colour, not opacity: the background must stay opaque.
    if (flags & DIM) fg = `color-mix(in srgb, ${fg} 50%, ${bg})`;
    // Concealed (SGR 8): the glyph is drawn in the background colour, as xterm does.
    if (flags & INVISIBLE) fg = bg;
    if (caret) [fg, bg] = [theme.cursorAccent || background, theme.cursor || foreground];
    element.textContent = cell?.chars ?? "";
    style.fontFamily = options.fontFamily ?? "monospace";
    style.fontSize = `${options.fontSize ?? 15}px`;
    style.lineHeight = String(options.lineHeight ?? 1);
    style.display = "flex";
    style.alignItems = "center";
    style.justifyContent = "center";
    style.overflow = "hidden";
    style.pointerEvents = "none";
    style.whiteSpace = "pre";
    style.color = fg;
    // Opaque, so it masks the authoritative glyph and the real cursor beneath.
    // The cell box lands on fractional pixels; the 1 px same-colour spread
    // covers the anti-aliased seam where the real cursor would show through.
    style.background = bg;
    style.boxShadow = caret ? "none" : `0 0 0 1px ${bg}`;
    style.fontWeight = flags & BOLD ? String(options.fontWeightBold ?? "bold") : String(options.fontWeight ?? "normal");
    style.fontStyle = flags & ITALIC ? "italic" : "normal";
    const lines = [cell?.overdue || flags & UNDERLINE ? "underline" : "", flags & STRIKETHROUGH ? "line-through" : "", flags & OVERLINE ? "overline" : ""].filter(Boolean);
    style.textDecoration = lines.length ? lines.join(" ") : "none";
  }

  private resolve(value: number, fallback: string, bold: boolean): string {
    if (value === DEFAULT_COLOR) return fallback;
    if (value & RGB_COLOR) return hex(value & 0xffffff);
    // As xterm's default `drawBoldTextInBrightColors`.
    const index = bold && value < 8 && this.term.options.drawBoldTextInBrightColors !== false ? value + 8 : value;
    return paletteColor(index, this.term.options.theme);
  }
}
