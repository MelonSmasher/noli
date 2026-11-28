import { parse, type ParseError } from "jsonc-parser";
import { isRecord } from "./type-guard";

// VS Code color themes, reduced to the workbench and terminal colors Noli
// reads, the mapping from those colors onto the app's CSS custom properties,
// and the terminal renderer's colors.

export type Appearance = "light" | "dark";
export type ThemeVariant = { label: string; appearance: Appearance; colors: Record<string, string> };
export type Theme = {
  /** `publisher.name`, as on Open VSX. */
  id: string;
  name: string;
  publisher: string;
  version: string;
  variants: ThemeVariant[];
};

/** Terminal renderer colors (xterm `ITheme` names) and the theme keys they come from. */
const TERMINAL_KEYS = {
  background: "terminal.background",
  foreground: "terminal.foreground",
  cursor: "terminalCursor.foreground",
  cursorAccent: "terminalCursor.background",
  selectionBackground: "terminal.selectionBackground",
  black: "terminal.ansiBlack",
  red: "terminal.ansiRed",
  green: "terminal.ansiGreen",
  yellow: "terminal.ansiYellow",
  blue: "terminal.ansiBlue",
  magenta: "terminal.ansiMagenta",
  cyan: "terminal.ansiCyan",
  white: "terminal.ansiWhite",
  brightBlack: "terminal.ansiBrightBlack",
  brightRed: "terminal.ansiBrightRed",
  brightGreen: "terminal.ansiBrightGreen",
  brightYellow: "terminal.ansiBrightYellow",
  brightBlue: "terminal.ansiBrightBlue",
  brightMagenta: "terminal.ansiBrightMagenta",
  brightCyan: "terminal.ansiBrightCyan",
  brightWhite: "terminal.ansiBrightWhite",
} as const;

/** A theme's terminal colors; a key the theme leaves out stays undefined so the renderer uses its default. */
export type TerminalColors = { -readonly [K in keyof typeof TERMINAL_KEYS]?: string };

/** Colors the palette and the terminal read; everything else in a theme file is dropped. */
const USED: Record<string, true> = Object.fromEntries([
  "editor.background", "editorPane.background", "editor.foreground", "foreground",
  "sideBar.background", "panel.background", "activityBar.background",
  "focusBorder", "button.background", "button.foreground", "textLink.foreground", "badge.background", "progressBar.background",
  "editorError.foreground", "errorForeground", "editorWarning.foreground", "editorInfo.foreground",
  "gitDecoration.addedResourceForeground", "gitDecoration.deletedResourceForeground",
  ...Object.values(TERMINAL_KEYS),
].map((key) => [key, true]));

type Rgba = { r: number; g: number; b: number; a: number };


export function parseJsonc(source: string, what: string): Record<string, unknown> {
  const errors: ParseError[] = [];
  const value: unknown = parse(source, errors, { allowTrailingComma: true });
  if (errors.length || !isRecord(value)) throw new Error(`${what} is not valid JSON.`);
  return value;
}

/** Keeps only the workbench colors the palette uses. */
export function pickColors(colors: unknown): Record<string, string> {
  const picked: Record<string, string> = {};
  if (!isRecord(colors)) return picked;
  for (const [key, value] of Object.entries(colors)) {
    if (USED[key] && typeof value === "string" && parseColor(value)) picked[key] = value;
  }
  return picked;
}

/** VS Code accepts #RGB, #RGBA, #RRGGBB and #RRGGBBAA. */
function parseColor(value: string): Rgba | null {
  const hex = /^#([\da-f]{3,4}|[\da-f]{6}|[\da-f]{8})$/i.exec(value.trim())?.[1];
  if (!hex) return null;
  const full = hex.length <= 4 ? [...hex].map((c) => c + c).join("") : hex;
  const n = (i: number) => parseInt(full.slice(i, i + 2), 16);
  return { r: n(0), g: n(2), b: n(4), a: full.length === 8 ? n(6) / 255 : 1 };
}

const mix = (a: Rgba, b: Rgba, t: number): Rgba =>
  ({ r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: 1 });
/** Composites a translucent color onto the surface it sits on. */
const over = (color: Rgba, base: Rgba): Rgba => ({ ...mix(base, color, color.a), a: 1 });
const hex = (c: Rgba) => `#${[c.r, c.g, c.b].map((v) => Math.round(v).toString(16).padStart(2, "0")).join("")}`;
const alpha = (c: Rgba, a: number) => `rgba(${Math.round(c.r)}, ${Math.round(c.g)}, ${Math.round(c.b)}, ${a})`;

function luminance(c: Rgba): number {
  const channel = (v: number) => { const s = v / 255; return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4; };
  return 0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b);
}
function contrast(a: Rgba, b: Rgba): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi! + 0.05) / (lo! + 0.05);
}

/** Dark or light, judged from the editor surface when the contribution doesn't say. */
export function appearanceOf(colors: Record<string, string>, declared: unknown): Appearance {
  if (declared === "vs" || declared === "light" || declared === "hc-light") return "light";
  if (declared === "vs-dark" || declared === "dark" || declared === "hc-black") return "dark";
  const bg = parseColor(colors["editor.background"] ?? colors["editorPane.background"] ?? "");
  return bg && luminance(bg) > 0.179 ? "light" : "dark";
}

const WHITE: Rgba = { r: 255, g: 255, b: 255, a: 1 };
const BLACK: Rgba = { r: 0, g: 0, b: 0, a: 1 };
// VS Code's Default Dark Modern / Light Modern values fill whatever a theme leaves out.
const DEFAULTS: Record<Appearance, Record<string, string>> = {
  dark: { bg: "#1f1f1f", fg: "#cccccc", accent: "#0078d4", ok: "#89d185", warn: "#cca700", bad: "#f85149", info: "#3794ff", merged: "#bc89bd" },
  light: { bg: "#ffffff", fg: "#3b3b3b", accent: "#005fb8", ok: "#388a34", warn: "#bf8803", bad: "#e51400", info: "#1a85ff", merged: "#a1309c" },
};

/** Derives every color custom property the app uses from one theme variant. */
export function paletteFor(variant: ThemeVariant): Record<string, string> {
  const dark = variant.appearance === "dark";
  const defaults = DEFAULTS[variant.appearance];
  const raw = (key: string) => parseColor(variant.colors[key] ?? "");
  const def = (key: string) => parseColor(defaults[key]!)!;
  const solid = (base: Rgba, ...keys: string[]) => {
    for (const key of keys) { const c = raw(key); if (c) return over(c, base); }
    return null;
  };
  // Accents and status colors must be mostly opaque: a transparent focusBorder
  // ("#00000000") is the theme opting out, not a color to build on.
  const strong = (base: Rgba, ...keys: string[]) => {
    for (const key of keys) { const c = raw(key); if (c && c.a >= 0.5) return over(c, base); }
    return null;
  };
  const readable = (color: Rgba | null, surface: Rgba, fallback: Rgba) =>
    color && contrast(color, surface) >= 4.5 ? color : contrast(fallback, surface) >= 4.5 ? fallback : luminance(surface) < 0.179 ? WHITE : BLACK;

  const bg = solid(BLACK, "editor.background", "editorPane.background") ?? def("bg");
  const fg = readable(solid(bg, "editor.foreground", "foreground"), bg, def("fg"));
  const panel = solid(bg, "sideBar.background", "panel.background", "activityBar.background") ?? (dark ? mix(bg, BLACK, 0.25) : mix(bg, fg, 0.04));
  // Light themes keep raised surfaces on the canvas and let shadows lift them.
  const raised = dark ? mix(bg, fg, 0.07) : bg;
  const accent = strong(bg, "focusBorder", "button.background", "textLink.foreground", "badge.background", "progressBar.background") ?? def("accent");
  const tone = (fallback: string, ...keys: string[]) => strong(bg, ...keys) ?? def(fallback);
  const ok = tone("ok", "terminal.ansiGreen", "gitDecoration.addedResourceForeground");
  const warn = tone("warn", "editorWarning.foreground", "terminal.ansiYellow");
  const bad = tone("bad", "editorError.foreground", "errorForeground", "terminal.ansiRed", "gitDecoration.deletedResourceForeground");
  const info = tone("info", "editorInfo.foreground", "textLink.foreground", "terminal.ansiBlue");
  const merged = tone("merged", "terminal.ansiMagenta");
  const soft = dark ? 0.14 : 0.12;
  // Light themes' bright status colors read as text better pulled toward the foreground.
  const ink = (c: Rgba) => hex(dark ? c : mix(c, fg, 0.25));
  const shade = dark ? "0, 0, 0" : `${Math.round(fg.r)}, ${Math.round(fg.g)}, ${Math.round(fg.b)}`;
  // Pale canvases need stronger tints for hover and borders to register.
  const tint = dark ? 1 : 1.35;

  return {
    "--bg": hex(bg),
    "--panel": hex(panel),
    "--panel-raised": hex(raised),
    "--panel-hover": hex(mix(bg, fg, 0.08 * tint)),
    "--panel-active": hex(mix(bg, fg, 0.13 * tint)),
    "--border": hex(mix(bg, fg, 0.12 * tint)),
    "--border-strong": hex(mix(bg, fg, 0.24 * tint)),
    "--text": hex(fg),
    "--noli-logo-body": variant.colors["foreground"] ?? variant.colors["editor.foreground"] ?? hex(fg),
    "--noli-logo-accent": variant.colors["progressBar.background"] ?? variant.colors["focusBorder"] ?? variant.colors["textLink.foreground"] ?? variant.colors["foreground"] ?? variant.colors["editor.foreground"] ?? hex(fg),
    "--text-2": hex(mix(fg, bg, 0.18)),
    "--muted": hex(mix(fg, bg, 0.27)),
    "--faint": hex(mix(fg, bg, 0.4)),
    "--accent": hex(accent),
    "--accent-strong": hex(mix(accent, fg, 0.2)),
    "--accent-soft": alpha(accent, soft),
    // The theme's own button label wins, as in VS Code; only a missing one is derived.
    "--accent-text": hex(solid(accent, "button.foreground") ?? readable(null, accent, bg)),
    "--ok": hex(ok), "--ok-soft": alpha(ok, soft),
    "--warn": hex(warn), "--warn-soft": alpha(warn, soft),
    "--bad": hex(bad), "--bad-soft": alpha(bad, soft),
    "--info": hex(info), "--info-soft": alpha(info, soft),
    "--merged": hex(merged), "--merged-soft": alpha(merged, soft),
    "--user-bubble": hex(dark ? raised : mix(bg, fg, 0.08)),
    "--user-bubble-text": hex(fg),
    "--diff-add": alpha(ok, 0.12), "--diff-add-text": ink(ok),
    "--diff-del": alpha(bad, 0.12), "--diff-del-text": ink(bad),
    "--diff-hunk": alpha(info, 0.1),
    "--shadow": dark ? "0 8px 28px rgba(0, 0, 0, 0.45), 0 1px 2px rgba(0, 0, 0, 0.5)" : `0 8px 28px rgba(${shade}, 0.14), 0 1px 2px rgba(${shade}, 0.1)`,
    "--shadow-sm": dark ? "0 1px 2px rgba(0, 0, 0, 0.4)" : `0 1px 2px rgba(${shade}, 0.08)`,
    "--composer-bg": hex(dark ? mix(bg, fg, 0.1) : mix(bg, WHITE, 0.6)),
    "--composer-border": hex(mix(bg, fg, 0.12 * tint)),
    "--composer-border-focus": hex(mix(bg, fg, 0.24 * tint)),
    "--composer-shadow": dark ? "0 8px 24px rgba(0, 0, 0, 0.18), 0 1px 2px rgba(0, 0, 0, 0.2)" : `0 6px 22px rgba(${shade}, 0.09), 0 1px 2px rgba(${shade}, 0.06)`,
  };
}

/**
 * The variant the terminal uses: always dark. `dark` is the chosen theme's dark
 * style (a single-appearance light theme supplies its light one there), so a
 * theme with no dark variant falls back to the bundled theme's dark style.
 */
export function terminalVariantFor(dark: ThemeVariant, fallback: Theme): ThemeVariant {
  return dark.appearance === "dark" ? dark : fallback.variants.find((v) => v.appearance === "dark") ?? dark;
}

/**
 * The terminal colors a variant defines, keyed for the renderer. Pass the
 * variant `terminalVariantFor` chooses. Themes installed before terminal
 * colors were kept have none until reinstalled; bundled themes are re-read.
 */
export function terminalColorsFor(variant: ThemeVariant): TerminalColors {
  const colors: TerminalColors = {};
  for (const [name, key] of Object.entries(TERMINAL_KEYS) as [keyof TerminalColors, string][]) {
    const value = variant.colors[key];
    if (value !== undefined) colors[name] = value;
  }
  return colors;
}

/** The terminal colors for a chosen dark style, falling back as `terminalVariantFor` does. */
export function terminalColorsForTheme(dark: ThemeVariant, fallback: Theme): TerminalColors {
  return terminalColorsFor(terminalVariantFor(dark, fallback));
}
