// Predictive local echo for remote terminals.
//
// The engine never touches the renderer's buffer. It reads the authoritative
// screen through `Screen`, keeps its own guesses about what typed input will
// draw, and produces an `Overlay` for the renderer to paint on top.
//
// Input positions are cumulative input byte offsets (`inputEnd`), so the
// session may coalesce keystrokes into frames freely. The server reports:
// - the output fence: input through this byte was in the PTY before the output
//   about to be parsed was read, so its echo may be in it (fast confirmation);
// - `settledBytes`: input through this byte has been fully answered, so a
//   guess that still does not match is wrong (mismatch);
// - `mutedBytes`: input through this byte reached a PTY that echoed nothing;
// - `discipline`: the PTY's line discipline, with input state and, when the
//   server samples it at read time, with each output item.
//
// Raw mode is predicted only while the shell's own line editor reads a
// command line: between the shell-integration marks that it started (`B`,
// see `inputStarted`) and that it accepted the line (`C`, `inputEnded`),
// only on the row where it started. Nothing else in raw mode is ever
// predicted: not sudo, ssh, `read -s`, a full-screen program or any program
// the shell runs, and not a shell without integration. Input other than
// printable characters and erase (Enter, a control key, any escape, a paste)
// ends the line editor's turn here at once, so nothing typed after it is
// predicted until the next input-start mark.
// Kernel echo (canonical with ECHO) is predicted wherever it is on.
//
// Trust is per row and per generation, in every line discipline: nothing is
// shown on a row until the typed character of one guess there is confirmed by
// a visible echo, and Enter, control input, a row change, an echo-mode change
// or a mark open a new generation. Output that contradicts a typed character
// (draws another one where it was guessed) withdraws every guess at once, and
// so does any output drawn hidden (concealed, or in its own background
// colour), text revealed from hidden, or the terminal concealing what it draws
// next: a hidden echo never confirms anything. Typed characters are evidence;
// guesses about the rest of the row (a shift, an erased cell) only illustrate
// a likely redraw, so a wrong one that is never drawn over is withdrawn at
// settlement without costing trust.
//
// Known limitation, accepted: on a row that has already earned trust inside
// the line editor, a printable key bound to a widget that silently reads a
// secret, without any output or mark, can't be told from ordinary typing. Guesses typed into it
// stay visible until the server reports their input settled, which includes
// the time to reach the PTY and the report's return trip, and are then
// withdrawn as mismatches.

export interface ScreenCell { chars: string; width: number; fg: number; bg: number; flags: number }

/** `ScreenCell.flags` bits shared with the renderer adapter: faint (SGR 2) and concealed (SGR 8). The engine reads only `CONCEALED`. */
export const DIM = 16;
export const CONCEALED = 32;
/** `ScreenCell.fg`/`bg` for the terminal's default colour. */
export const DEFAULT_COLOR = -1;
/** Tag on `ScreenCell.fg`/`bg` for a 24-bit colour (`RGB_COLOR | 0xRRGGBB`); untagged values 0-255 are palette indexes. */
export const RGB_COLOR = 0x1000000;

export interface Screen {
  cols: number;
  rows: number;
  cursorX: number;
  /** Absolute buffer line of the cursor: baseY + cursorY. */
  cursorLine: number;
  /**
   * Absolute buffer line of the active screen's top row (xterm: `buffer.active.baseY`),
   * independent of where the user has scrolled the viewport. It grows when output scrolls.
   */
  screenTop: number;
  alternate: boolean;
  /**
   * Text drawn next may be hidden: the terminal's current attributes conceal
   * it (SGR 8), draw it in its own background colour, or are unknown.
   */
  concealing: boolean;
  /**
   * Whether output parsed since the last call could have drawn hidden text
   * (as `concealing`) or restored a saved cursor, even if later bytes undid
   * it. Clears it.
   */
  takeHazard(): boolean;
  /** `undefined` outside the buffer, including the line below the bottom row. */
  cell(line: number, col: number): ScreenCell | undefined;
}

export interface Discipline { canonical: boolean; echo: boolean; echoErase: boolean; erase: number | null }

export type Mode = "adaptive" | "always" | "never";

export interface OverlayCell {
  line: number;
  col: number;
  /** `null`: the cell will change but its content is unknown. */
  chars: string | null;
  like: ScreenCell;
  overdue: boolean;
}

export interface Overlay { cells: OverlayCell[]; caret: { line: number; col: number } | null }

export interface InputState { settledBytes: number; mutedBytes: number; discipline: Discipline }

/** One typed `onData` string larger than this is a paste and is never predicted. */
const PASTE_BYTES = 64;
const PASTE_START = "\x1b[200~";
const EWMA_ALPHA = 1 / 4;
const RTT_SEED_PAD_MS = 5;
// Thresholds come from frame timing at 60 Hz (one frame ≈ 16.7 ms). An echo
// later than ~1.5 frames lands at least one paint after the keystroke, which
// is when local display starts to pay off; below ~0.75 frame the echo nearly
// always arrives in the same paint, so guesses would only flicker. The gap
// between the two is hysteresis.
const FRAME_MS = 1000 / 60;
const SHOW_ABOVE_MS = 25;
const HIDE_BELOW_MS = 12;
/** A guess pending for two frames on a fast link is a stall worth showing. */
const STALL_MIN_MS = 2 * FRAME_MS;
const STALL_FACTOR = 2;
/** Underline once a guess is late enough to be noticed (~100 ms, the usual perceptibility bound), or 3× the usual echo time. */
const OVERDUE_MIN_MS = 100;
const OVERDUE_FACTOR = 3;
const DEL = 0x7f;
const CR = 0x0d;
/** Cell keys are `line * COL_SPAN + col`. */
const COL_SPAN = 0x10000;

/** A guess about one cell: what the input ending at `inputEnd` will draw there. */
interface Guess {
  generation: number;
  inputEnd: number;
  typedAt: number;
  line: number;
  col: number;
  /** `null`: the cell will change but its content is unknown. */
  chars: string | null;
  like: ScreenCell;
  /** Normalised contents the cell had before: authoritative, then earlier guesses. */
  before: string[];
  /** The authoritative cell when the guess was made: its style tells an echo that recolours it. */
  was: ScreenCell;
  /**
   * The typed character itself. Other guesses (the rest of a row shifting, an
   * erased cell) illustrate the app's likely redraw: they never earn trust,
   * and a wrong one is withdrawn rather than judged.
   */
  echo: boolean;
}

/** Where the cursor will be once `inputEnd` is processed. Never grants trust. */
interface CaretGuess { generation: number; inputEnd: number; typedAt: number; line: number; col: number }

type Content = { chars: string | null; like: ScreenCell };

/** The whole active screen, captured before an output item is written. */
interface Snapshot { screenTop: number; rows: number; cols: number; cells: (ScreenCell | undefined)[] }

/**
 * Measured keystroke → echo-parsed latency, smoothed (EWMA, α = 1/4) and seeded
 * from the write round trip plus 5 ms until the first confirmed echo.
 */
export class EchoClock {
  private echo: number | null = null;
  private rtt: number | null = null;

  writeRtt(ms: number) { this.rtt = this.rtt === null ? ms : this.rtt + (ms - this.rtt) * EWMA_ALPHA; }

  confirmed(ms: number) {
    const base = this.latency();
    this.echo = base === null ? ms : base + (ms - base) * EWMA_ALPHA;
  }

  /** Current estimate in ms, or `null` before any measurement. */
  latency(): number | null { return this.echo ?? (this.rtt === null ? null : this.rtt + RTT_SEED_PAD_MS); }
}

/** A character printed at a cell while an output item was parsed. */
interface Print { line: number; col: number; chars: string }

/** What an output item did, as far as prediction is concerned (see `scanOutput`). */
export interface OutputScan {
  /** Where each printable character landed, while the cursor could be followed. */
  prints: Print[];
  /** A character was printed after the cursor could no longer be followed. */
  lost: boolean;
  /** It inserted or deleted characters or lines, scrolled, or set a scroll region. */
  edits: boolean;
  /** It moved the cursor to another row, or may have (a movement not followed exactly). */
  rows: boolean;
  /**
   * An escape sequence cut off at the end, to prepend to the next item: a
   * control sequence of at most `CARRY_LIMIT` characters, or only the opener
   * of an unfinished string (OSC, DCS, APC, PM, SOS), never its payload.
   */
  partial: string;
}

/** A longer unfinished control sequence is malformed: it is dropped, not carried. */
const CARRY_LIMIT = 64;
const CSI_SEQUENCE = /\[([0-?]*)([ -/]*)([@-~])/y;
const CSI_PREFIX = /\[[0-?]*[ -/]*$/y;

/**
 * Follows the cursor through `data` from (`line`, `col`) on a screen `cols`
 * wide and lists where each printable character lands. Only movement that
 * can be followed exactly is: printing single-cell characters, BS, CR, LF,
 * and CSI C, D and G; sequences that move the cursor otherwise (or a wide or
 * unknown character, a tab, wrapping) lose the position. Sequences that
 * don't move the cursor (SGR, erase, modes, OSC, DCS) are skipped. Linear in
 * `data`: a test seam for bounded carrying.
 */
export function scanOutput(data: string, line: number, col: number, cols: number): OutputScan {
  const scan: OutputScan = { prints: [], lost: false, edits: false, rows: false, partial: "" };
  const startLine = line;
  let known = true;
  let at = 0;
  const move = (to: number) => { col = Math.max(0, Math.min(cols - 1, to)); };
  const unfollowed = () => { known = false; scan.rows = true; };
  while (at < data.length) {
    const cp = data.codePointAt(at)!;
    const start = at;
    at += cp > 0xffff ? 2 : 1;
    if (cp === 0x1b) {
      const next = data[at];
      if (next === undefined) { scan.partial = "\x1b"; break; }
      if (next === "[") {
        CSI_SEQUENCE.lastIndex = at;
        const match = CSI_SEQUENCE.exec(data);
        if (!match) {
          CSI_PREFIX.lastIndex = at;
          // Unfinished: carry it if short; malformed or too long: stop following.
          if (CSI_PREFIX.test(data) && data.length - start <= CARRY_LIMIT) { scan.partial = data.slice(start); break; }
          unfollowed();
          continue;
        }
        at = CSI_SEQUENCE.lastIndex;
        const [, params, intermediates, final] = match;
        const privateMode = /^[<=>?]/.test(params!);
        const n = Math.max(1, Number.parseInt(params!, 10) || 1);
        if (intermediates || privateMode) {
          if (!"hlmnqcpt".includes(final!)) unfollowed();
        } else if (final === "C") move(col + n);
        else if (final === "D") move(col - n);
        else if (final === "G") move(n - 1);
        else if ("@PLMSTr".includes(final!)) {
          scan.edits = true;
          // Lines and regions also move or home the cursor.
          if ("LMr".includes(final!)) unfollowed();
        } else if (!"mKJXnchlt".includes(final!)) unfollowed();
        continue;
      }
      if (next === "]" || next === "P" || next === "_" || next === "^" || next === "X") {
        // A string, up to BEL or ST (ESC \).
        let end = at + 1;
        for (;;) {
          const bel = data.indexOf("\x07", end);
          const esc = data.indexOf("\x1b", end);
          const stop = bel < 0 ? esc : esc < 0 ? bel : Math.min(bel, esc);
          if (stop < 0) { end = -1; break; }
          if (stop === bel) { end = stop + 1; break; }
          if (data[stop + 1] === "\\") { end = stop + 2; break; }
          if (stop + 1 >= data.length) { end = -2; break; }
          end = stop + 1;
        }
        // Unfinished: carry its opener, and a final ESC that may start ST.
        if (end < 0) { scan.partial = `\x1b${next}${end === -2 ? "\x1b" : ""}`; break; }
        at = end;
        continue;
      }
      if (next === "(" || next === ")" || next === "*" || next === "+" || next === "#") {
        if (data[at + 1] === undefined) { scan.partial = data.slice(start); break; }
        at += 2;
        if (next === "#") unfollowed();
        continue;
      }
      at += 1;
      // IND, RI and NEL may scroll.
      if (next === "D" || next === "M" || next === "E") scan.edits = true;
      // DECSC (7), keypad modes (=, >) don't move; anything else may.
      if (next !== "7" && next !== "=" && next !== ">") unfollowed();
      continue;
    }
    if (cp === 0x08) { if (col > 0) col -= 1; continue; }
    if (cp === 0x0d) { col = 0; continue; }
    if (cp === 0x0a || cp === 0x0b || cp === 0x0c) { line += 1; scan.rows = true; continue; }
    if (cp < 0x20 || cp === 0x7f || (cp >= 0x80 && cp < 0xa0)) {
      if (cp === 0x09) known = false;
      continue;
    }
    if (!known) { scan.lost = true; continue; }
    scan.prints.push({ line, col, chars: String.fromCodePoint(cp) });
    // Only characters known to take one cell keep the position; the last column defers a wrap.
    if (!printable(cp) || col >= cols - 1) known = false;
    else col += 1;
  }
  if (line !== startLine) scan.rows = true;
  return scan;
}

const blank = (chars: string) => chars === "" || chars === " ";
const norm = (chars: string) => (blank(chars) ? "" : chars);
/** Everything that makes a cell look the way it does, as one comparable key; "" off screen. */
const cellState = (cell: ScreenCell | undefined) => (cell ? `${norm(cell.chars)}\u0000${cell.width}\u0000${cell.fg}\u0000${cell.bg}\u0000${cell.flags}` : "");
const sameStyle = (a: ScreenCell, b: ScreenCell) => a.fg === b.fg && a.bg === b.bg && a.flags === b.flags;
/** Text drawn so it can't be seen: concealed, or in its own background colour. */
const hidden = (cell: ScreenCell) => (cell.flags & CONCEALED) !== 0 || (cell.fg === cell.bg && cell.fg !== DEFAULT_COLOR);
/**
 * Raw mode: whether the cell at the cursor (`at`) continues text the app is
 * editing, so typing there shifts it. A blank, or text in another style than
 * the edited text (`edited`, the cell before; a line editor's suggestion or
 * right prompt), is redrawn by the app itself and is not predicted to move.
 */
const continues = (at: Content | undefined, edited: ScreenCell | undefined) =>
  at !== undefined && (at.chars === null || (!blank(at.chars) && (edited === undefined || sameStyle(at.like, edited))));
const utf8Size = (cp: number) => (cp < 0x80 ? 1 : cp < 0x800 ? 2 : cp < 0x10000 ? 3 : 4);
/** Code points known to render in exactly one cell: ASCII, Latin, IPA and modifiers, Greek, Cyrillic. */
const printable = (cp: number) => (cp >= 0x20 && cp <= 0x7e) || (cp >= 0xa0 && cp <= 0x2ff) || (cp >= 0x370 && cp <= 0x52f);

export class EchoPredictor {
  private readonly clock = new EchoClock();
  /** Guesses per cell key, oldest first; the last one is what the cell will show. */
  private readonly cells = new Map<number, Guess[]>();
  /** Where the cursor will be after all pending input; `null` when unknown. */
  private caret: CaretGuess | null = null;
  private discipline: Discipline | null = null;
  /** New guesses join this generation. */
  private generation = 1;
  /** Generations confirmed by an echo of one of their own guesses. Each covers a single row. */
  private readonly trustedGenerations = new Set<number>();
  /** The row the current generation predicts on; a guess on another row opens a new generation. */
  private generationLine: number | null = null;
  /**
   * How the app drew the latest echoed character in this generation. Typed
   * characters are predicted in it, so one typed over a suggestion of itself
   * (drawn in the suggestion's style) still shows.
   */
  private typedStyle: ScreenCell | null = null;
  /** The shell's line editor reads input from this row on (an input-start mark); `null` outside its turn. */
  private editing: { line: number } | null = null;
  /** Printable characters typed on this canonical line, the most the kernel will erase. */
  private lineTyped = 0;
  /** Fence of the latest output item. */
  private fence = 0;
  /** Where the cursor was before the output item being written, and where its printable characters land. */
  private written: (OutputScan & { line: number }) | null = null;
  /** The start of an escape sequence the previous output item ended inside. */
  private partial = "";
  /** The screen before the output item being written, while there is anything to protect. */
  private snapshot: Snapshot | null = null;
  /** The live screen from the latest call, so `outputFence` can snapshot it. */
  private screen: Screen | null = null;
  private settled = 0;
  /** Cursor position unknown: no guesses until input through this byte settles. */
  private hold = 0;
  /** Adaptive display gate. */
  private shown = false;
  private size: { cols: number; rows: number } | null = null;

  constructor(private mode: Mode, private readonly now: () => number) {}

  setMode(mode: Mode) {
    this.mode = mode;
    if (mode === "never") this.reset();
    if (mode !== "adaptive") this.shown = false;
    this.updateGate();
  }

  /** `text` is one `onData` string; `inputEnd` is the cumulative input byte position after it. */
  typed(text: string, inputEnd: number, screen: Screen) {
    let end = inputEnd;
    for (const ch of text) end -= utf8Size(ch.codePointAt(0)!);
    const paste = inputEnd - end > PASTE_BYTES || text.includes(PASTE_START);
    // Anything but printable characters and erase ends the line editor's
    // turn, whatever is shown: Enter accepts the line, and a paste, an escape
    // (even an arrow, which may be bound to anything) or a control key may
    // run a program. Only the next input-start mark resumes raw mode.
    if (paste || [...text].some(ch => !printable(ch.codePointAt(0)!) && ch.codePointAt(0) !== DEL)) this.editing = null;
    if (!this.observe(screen)) return;
    if (paste) {
      this.reset();
      this.hold = inputEnd;
      this.updateGate();
      return;
    }
    if (this.hold > this.settled) {
      this.hold = inputEnd;
      return;
    }
    const typedAt = this.now();
    let index = 0;
    while (index < text.length) {
      // Trust is per row: every modelled keystroke binds the current generation
      // to the row it predicts on, and a different row opens a new generation.
      const { line } = this.position(screen);
      // Raw mode: only the shell's line editor, on its rows.
      const kernel = this.kernelEcho();
      if (!kernel && (this.editing === null || line !== this.editing.line)) { this.unpredictable(inputEnd); break; }
      this.bindRow(line);
      const cp = text.codePointAt(index)!;
      index += cp > 0xffff ? 2 : 1;
      end += utf8Size(cp);
      let predicted = false;
      if (printable(cp)) predicted = this.insert(screen, String.fromCodePoint(cp), end, typedAt);
      else if (cp === (this.discipline?.canonical ? this.discipline.erase : DEL)) predicted = this.erase(screen, end, typedAt);
      else if (cp === CR && kernel) predicted = this.enter(screen, end, typedAt);
      if (!predicted) { this.unpredictable(inputEnd); break; }
    }
    this.updateGate();
  }

  /**
   * The output item `data` is about to be written: input through `fenceBytes`
   * was in the PTY before it was read, and `discipline` (when the server sent
   * it) was the line discipline at that moment. Applying it first means a
   * no-echo prompt suppresses prediction before the prompt is even parsed.
   * `data` is scanned for every character it prints, so a contradicting
   * character drawn and then overwritten within the item still counts.
   */
  outputFence(fenceBytes: number, discipline: Discipline | undefined, data: string) {
    this.fence = Math.max(this.fence, fenceBytes);
    this.snapshot = null;
    this.written = null;
    const screen = this.screen;
    const text = this.partial + data;
    this.partial = "";
    if (discipline) this.setDiscipline(discipline);
    if (screen) {
      const scan = scanOutput(text, screen.cursorLine, screen.cursorX, screen.cols);
      this.partial = scan.partial;
      this.written = { ...scan, line: screen.cursorLine };
    }
    if (!screen || !this.observe(screen)) return;
    if (this.cells.size === 0 && !this.caret && !this.trusted(this.generation)) return;
    const cells: (ScreenCell | undefined)[] = [];
    for (let row = 0; row < screen.rows; row++) {
      for (let col = 0; col < screen.cols; col++) cells.push(screen.cell(screen.screenTop + row, col));
    }
    this.snapshot = { screenTop: screen.screenTop, rows: screen.rows, cols: screen.cols, cells };
  }

  /**
   * The renderer parsed the output fenced by the latest `outputFence`.
   *
   * Withdraws every guess and trust when the output, at any point while it
   * was parsed, concealed text, restored a saved cursor or printed another
   * character where a typed one was guessed; when it drew or revealed hidden
   * text (see `unsafe`); or when it moved the cursor to another row than the
   * pending caret's or the line editor's. In kernel echo, where any program
   * prints, also when it inserted or deleted characters or lines, scrolled,
   * or moved the cursor to another row at any point, while anything is
   * pending or trusted. Otherwise confirms the guesses its echo matches.
   */
  outputParsed(screen: Screen) {
    const snapshot = this.snapshot;
    const written = this.written;
    this.snapshot = null;
    this.written = null;
    const hazard = screen.takeHazard();
    if (!this.observe(screen)) return;
    const moved = written !== null && screen.cursorLine !== written.line;
    const offRow = moved && ((this.caret !== null && screen.cursorLine !== this.caret.line)
      || (!this.kernelEcho() && this.editing !== null && screen.cursorLine !== this.editing.line));
    const reshaped = written !== null && (written.edits || written.rows) && this.kernelEcho()
      && (this.cells.size > 0 || this.caret !== null || this.trusted(this.generation));
    if (hazard || offRow || reshaped || (written && this.contradicted(written)) || (snapshot && this.unsafe(screen, snapshot))) {
      this.reset();
      this.updateGate();
      return;
    }
    const now = this.now();
    const measured = new Set<number>();
    for (const guess of this.all()) {
      if (guess.inputEnd > this.fence || guess.chars === null) continue;
      const cell = screen.cell(guess.line, guess.col);
      if (!cell || norm(cell.chars) !== norm(guess.chars)) continue;
      // An echo drawn hidden never confirms: whatever it hides must not be shown.
      if (!blank(cell.chars) && hidden(cell)) {
        this.reset();
        this.updateGate();
        return;
      }
      this.remove(guess);
      if (this.confirms(guess, cell) && !measured.has(guess.inputEnd)) {
        measured.add(guess.inputEnd);
        this.clock.confirmed(now - guess.typedAt);
      }
    }
    this.updateGate();
  }

  /**
   * A shell-integration mark parsed at the current cursor: the shell's line
   * editor started reading a command line. Raw mode is predicted from here
   * on this row only, until `inputEnded` or a key that ends its turn.
   * Guesses from before are withdrawn and the row must earn trust again.
   */
  inputStarted(screen: Screen) {
    this.withdrawAll();
    this.editing = { line: screen.cursorLine };
    this.updateGate();
  }

  /**
   * The line editor's turn ended: a shell-integration mark that it accepted a
   * command line, an interrupt, or a terminal reset. Raw mode is not predicted
   * again until the next `inputStarted`.
   */
  inputEnded() {
    this.editing = null;
    this.withdrawAll();
    this.updateGate();
  }

  inputState(state: InputState, screen: Screen) {
    this.setDiscipline(state.discipline);
    this.settled = state.settledBytes;
    if (!this.observe(screen)) { this.updateGate(); return; }

    // Delivered while nothing echoed: never a mismatch, but nothing after it is known.
    let muted = false;
    for (const guess of this.all()) {
      if (guess.inputEnd <= state.mutedBytes) { this.remove(guess); muted = true; }
    }
    if (this.caret && this.caret.inputEnd <= state.mutedBytes) { this.caret = null; muted = true; }
    if (muted) this.distrust();

    if (this.judge(screen) && this.caret && this.caret.inputEnd <= this.settled) {
      if (this.caret.line !== screen.cursorLine || this.caret.col !== screen.cursorX) this.reset();
      else this.caret = null;
    }
    this.updateGate();
  }

  writeRtt(ms: number) {
    this.clock.writeRtt(ms);
    this.updateGate();
  }

  /** Re-evaluate timing gates; call when `nextTick` elapses. */
  tick(screen: Screen) {
    this.observe(screen);
    this.updateGate();
  }

  /** Drop every guess and open a new generation. */
  reset() {
    this.withdrawAll();
    this.hold = 0;
  }

  /** Open a new generation; it must earn trust with a confirmed echo before its guesses show. */
  distrust() {
    this.generation += 1;
    this.generationLine = null;
    this.typedStyle = null;
    this.lineTyped = 0;
    // Trust only matters for generations that still have a guess or caret.
    const live = new Set<number>();
    for (const guess of this.all()) live.add(guess.generation);
    if (this.caret) live.add(this.caret.generation);
    for (const generation of this.trustedGenerations) if (!live.has(generation)) this.trustedGenerations.delete(generation);
  }

  overlay(screen: Screen): Overlay {
    const overlay: Overlay = { cells: [], caret: null };
    if (!this.observe(screen)) return overlay;
    const now = this.now();
    const overdueAfter = this.overdueAfter();
    for (const list of this.cells.values()) {
      const guess = list[list.length - 1]!;
      if (!this.visible(guess, now)) continue;
      overlay.cells.push({ line: guess.line, col: guess.col, chars: guess.chars, like: guess.like, overdue: now - guess.typedAt >= overdueAfter });
    }
    if (this.caret && this.visible(this.caret, now)) overlay.caret = { line: this.caret.line, col: this.caret.col };
    return overlay;
  }

  /** Milliseconds until a stall or overdue gate changes the overlay, or `null`. */
  nextTick(): number | null {
    if (this.mode === "never") return null;
    const now = this.now();
    const stallAfter = this.mode === "adaptive" && !this.shown ? this.stallAfter() : null;
    const overdueAfter = this.overdueAfter();
    let soonest = Infinity;
    const consider = (at: number) => { if (at > now && at < soonest) soonest = at; };
    for (const list of this.cells.values()) {
      const guess = list[list.length - 1]!;
      if (!this.trusted(guess.generation)) continue;
      if (stallAfter !== null) consider(guess.typedAt + stallAfter);
      consider(guess.typedAt + overdueAfter);
    }
    if (this.caret && stallAfter !== null && this.trusted(this.caret.generation)) consider(this.caret.typedAt + stallAfter);
    return soonest === Infinity ? null : soonest - now;
  }

  // Input classification. Each returns false when the input can't be modelled.

  private insert(screen: Screen, chars: string, end: number, typedAt: number): boolean {
    const { line, col } = this.position(screen);
    const last = screen.cols - 1;
    if (col >= last) return false; // no wrap prediction
    const row = this.row(screen, line, col);
    if (!row) return false;
    const before = col > 0 ? this.content(screen, line, col - 1)!.like : undefined;
    this.guess(screen, line, col, chars, this.typedStyle ?? before ?? row[0]!.like, end, typedAt, true);
    if (this.discipline?.canonical) {
      // The kernel echoes over the cell; it never shifts the row.
      this.lineTyped += 1;
    } else if (continues(row[0], before)) {
      for (let x = col + 1; x < last; x++) this.guess(screen, line, x, row[x - 1 - col]!.chars, row[x - 1 - col]!.like, end, typedAt);
      this.guess(screen, line, last, null, row[last - col]!.like, end, typedAt);
    }
    this.place({ generation: this.generation, inputEnd: end, typedAt, line, col: col + 1 });
    return true;
  }

  private erase(screen: Screen, end: number, typedAt: number): boolean {
    const { line, col } = this.position(screen);
    if (this.discipline?.canonical) {
      // ECHOE erases with "\b \b", and only characters typed on this line.
      if (!this.discipline.echoErase || this.lineTyped === 0 || col === 0) return false;
      const cell = this.content(screen, line, col - 1);
      if (!cell) return false;
      this.guess(screen, line, col - 1, " ", cell.like, end, typedAt);
      this.lineTyped -= 1;
    } else {
      if (col === 0) return true;
      const row = this.row(screen, line, col - 1);
      if (!row) return false;
      const last = screen.cols - 1;
      if (!continues(row[1], row[0]!.like)) {
        this.guess(screen, line, col - 1, " ", row[0]!.like, end, typedAt);
      } else {
        for (let x = col - 1; x <= last - 2; x++) this.guess(screen, line, x, row[x + 2 - col]!.chars, row[x + 2 - col]!.like, end, typedAt);
        for (let x = Math.max(col - 1, last - 1); x <= last; x++) this.guess(screen, line, x, null, row[x + 1 - col]!.like, end, typedAt);
      }
    }
    this.place({ generation: this.generation, inputEnd: end, typedAt, line, col: col - 1 });
    return true;
  }

  private enter(screen: Screen, end: number, typedAt: number): boolean {
    this.distrust();
    const { line } = this.position(screen);
    // At most one line ahead of the real cursor, and no scroll prediction.
    if (line > screen.cursorLine || !screen.cell(line + 1, 0)) return false;
    this.place({ generation: this.generation, inputEnd: end, typedAt, line: line + 1, col: 0 });
    return true;
  }

  /** The cursor is unknown until this input settles: new generation, no guesses meanwhile. */
  private unpredictable(inputEnd: number) {
    this.distrust();
    this.caret = null;
    this.hold = Math.max(this.hold, inputEnd);
  }

  // Judging.

  /** Settled-path mismatch check. Returns false when everything was reset. */
  private judge(screen: Screen): boolean {
    const due = this.all().filter(guess => guess.inputEnd <= this.settled).sort((a, b) => a.inputEnd - b.inputEnd);
    for (const guess of due) {
      const list = this.cells.get(guess.line * COL_SPAN + guess.col);
      const at = list ? list.indexOf(guess) : -1;
      if (at < 0) continue; // withdrawn meanwhile
      const superseded = at < list!.length - 1;
      this.remove(guess);
      // A later guess for the cell decides it; its echo may already be on screen.
      if (superseded || guess.chars === null) continue;
      const cell = screen.cell(guess.line, guess.col);
      // An echo drawn hidden never confirms: whatever it hides must not be shown.
      if (cell && !blank(cell.chars) && hidden(cell)) { this.reset(); return false; }
      if (cell && norm(cell.chars) === norm(guess.chars)) { this.confirms(guess, cell); continue; }
      // Only a typed character is evidence; the app redrew the rest of its row differently.
      if (!guess.echo) continue;
      if (this.trusted(guess.generation)) { this.reset(); return false; }
      this.withdraw(guess.generation);
      this.distrust();
    }
    return true;
  }

  /**
   * A typed character's echo matched, visibly. It records the app's style for
   * typed text, and earns trust only when it is non-blank and changed the
   * cell: another character, or the same one redrawn in another style (a line
   * editor's suggestion of it, now typed text). A cell left as it was may be
   * no echo at all.
   */
  private confirms(guess: Guess, cell: ScreenCell): boolean {
    if (!guess.echo || blank(cell.chars) || hidden(cell)) return false;
    if (guess.generation === this.generation) this.typedStyle = cell;
    if (guess.before.includes(cell.chars) && sameStyle(guess.was, cell)) return false;
    this.trustedGenerations.add(guess.generation);
    return true;
  }

  /** Bind the current generation to `line`, opening a new one if it already predicts on another row. */
  private bindRow(line: number) {
    if (this.generationLine !== null && this.generationLine !== line) this.distrust();
    this.generationLine = line;
  }

  /** Drop `generation` and every later one. */
  private withdraw(generation: number) {
    for (const guess of this.all()) if (guess.generation >= generation) this.remove(guess);
    if (this.caret && this.caret.generation >= generation) this.caret = null;
  }

  /** Drop every guess and the caret, and open a new generation; a pending hold stays. */
  private withdrawAll() {
    this.cells.clear();
    this.caret = null;
    this.distrust();
  }

  /**
   * Whether the output written since `snapshot` must withdraw every guess:
   * - it drew hidden text (concealed, or in its own background colour)
   *   anywhere on the screen, including rows it scrolled in, or revealed
   *   text that was hidden: a hidden field may be reading input;
   * - it drew another visible character where a typed character was guessed
   *   for input inside the fence, so the guess is already wrong on screen.
   * A guess about the rest of the row that output drew over with something
   * else is withdrawn here without costing trust.
   */
  private unsafe(screen: Screen, snapshot: Snapshot): boolean {
    if (screen.rows !== snapshot.rows || screen.cols !== snapshot.cols) return true;
    const last = Math.max(snapshot.screenTop, screen.screenTop) + screen.rows;
    for (let line = snapshot.screenTop; line < last; line++) {
      const row = line - snapshot.screenTop;
      for (let col = 0; col < screen.cols; col++) {
        const cell = screen.cell(line, col);
        const was = row < snapshot.rows ? snapshot.cells[row * snapshot.cols + col] : undefined;
        if (cellState(cell) === cellState(was)) continue;
        if ((cell && !blank(cell.chars) && hidden(cell)) || (was && !blank(was.chars) && hidden(was))) return true;
        if (!cell || blank(cell.chars)) continue;
        for (const guess of this.cells.get(line * COL_SPAN + col)?.slice() ?? []) {
          if (guess.inputEnd > this.fence || guess.chars === null || norm(guess.chars) === norm(cell.chars)) continue;
          if (guess.echo) return true;
          this.remove(guess);
        }
      }
    }
    return false;
  }

  /**
   * Whether the output item printed, at any moment, another character over a
   * typed character guessed for input inside the fence, or printed where its
   * position could not be followed while such a guess was pending.
   */
  private contradicted(written: OutputScan): boolean {
    const typed = (guess: Guess) => guess.echo && guess.chars !== null && guess.inputEnd <= this.fence;
    if (written.lost && this.all().some(typed)) return true;
    return written.prints.some(print => this.cells.get(print.line * COL_SPAN + print.col)?.some(guess => typed(guess) && norm(guess.chars!) !== norm(print.chars)));
  }

  /** Adopt a new line discipline; a change into or out of kernel echo opens a new generation. */
  private setDiscipline(discipline: Discipline) {
    const wasKernelEcho = this.kernelEcho();
    this.discipline = discipline;
    if (this.kernelEcho() !== wasKernelEcho) this.distrust();
  }

  // State.

  /** Applies size resets and hard suppression. Returns whether prediction is active. */
  private observe(screen: Screen): boolean {
    this.screen = screen;
    if (this.size && (this.size.cols !== screen.cols || this.size.rows !== screen.rows)) this.reset();
    this.size = { cols: screen.cols, rows: screen.rows };
    const d = this.discipline;
    const suppressed = this.mode === "never" || screen.alternate || screen.concealing || (d !== null && d.canonical && !d.echo);
    // Concealing also revokes earned trust: what is typed next may be a secret.
    if (suppressed && (this.cells.size > 0 || this.caret || (screen.concealing && this.trusted(this.generation)))) this.reset();
    return !suppressed;
  }

  private kernelEcho(): boolean { return this.discipline !== null && this.discipline.canonical && this.discipline.echo; }

  private trusted(generation: number): boolean { return this.trustedGenerations.has(generation); }

  private visible(guess: { generation: number; typedAt: number }, now: number): boolean {
    if (this.mode === "never" || !this.trusted(guess.generation)) return false;
    return this.mode === "always" || this.shown || now - guess.typedAt >= this.stallAfter();
  }

  private stallAfter(): number { return Math.max(STALL_MIN_MS, STALL_FACTOR * (this.clock.latency() ?? 0)); }

  private overdueAfter(): number { return Math.max(OVERDUE_MIN_MS, OVERDUE_FACTOR * (this.clock.latency() ?? 0)); }

  /** Adaptive display gate with hysteresis. */
  private updateGate() {
    if (this.mode !== "adaptive") return;
    const latency = this.clock.latency() ?? 0;
    if (latency > SHOW_ABOVE_MS) this.shown = true;
    else if (latency < HIDE_BELOW_MS && this.cells.size === 0 && !this.caret) this.shown = false;
  }

  private place(caret: CaretGuess) {
    this.caret = caret;
  }

  private position(screen: Screen): { line: number; col: number } {
    return this.caret ?? { line: screen.cursorLine, col: screen.cursorX };
  }

  /** Guess-or-authoritative content of a cell; `undefined` off screen. */
  private content(screen: Screen, line: number, col: number): Content | undefined {
    const cell = screen.cell(line, col);
    if (!cell) return undefined;
    const list = this.cells.get(line * COL_SPAN + col);
    const top = list?.[list.length - 1];
    return top ? { chars: top.chars, like: top.like } : { chars: cell.chars, like: cell };
  }

  /** Displayed contents from `from` to the last column, or `undefined` if off screen. */
  private row(screen: Screen, line: number, from: number): Content[] | undefined {
    const row: Content[] = [];
    for (let col = from; col < screen.cols; col++) {
      const content = this.content(screen, line, col);
      if (!content) return undefined;
      row.push(content);
    }
    return row;
  }

  private guess(screen: Screen, line: number, col: number, chars: string | null, like: ScreenCell, inputEnd: number, typedAt: number, echo = false) {
    const shown = this.content(screen, line, col)!;
    const same = chars === null ? shown.chars === null : shown.chars !== null && norm(shown.chars) === norm(chars);
    // A typed character over the same one in another style (a line editor's
    // suggestion of it) is still drawn, in the style of the text it extends.
    if (same && !(echo && !sameStyle(shown.like, like))) return;
    const key = line * COL_SPAN + col;
    const list = this.cells.get(key) ?? [];
    const was = screen.cell(line, col)!;
    const before = [norm(was.chars)];
    for (const earlier of list) if (earlier.chars !== null) before.push(norm(earlier.chars));
    list.push({ generation: this.generation, inputEnd, typedAt, line, col, chars, like, before, was, echo });
    this.cells.set(key, list);
  }

  private all(): Guess[] {
    const all: Guess[] = [];
    for (const list of this.cells.values()) all.push(...list);
    return all;
  }

  private remove(guess: Guess) {
    const key = guess.line * COL_SPAN + guess.col;
    const list = this.cells.get(key);
    const at = list ? list.indexOf(guess) : -1;
    if (at < 0) return;
    list!.splice(at, 1);
    if (list!.length === 0) this.cells.delete(key);
  }
}
