import type { EnvironmentTheme } from "@noli/contracts";
import * as Equal from "effect/Equal";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import { Atom } from "effect/reactivity";
import { msg } from "gt-react";

import type { MessageResolver } from "./i18n/messages";
import {
  canonicalizeThemeDefinition as canonicalizeSharedThemeDefinition,
  createVividThemeColors,
  formatThemeColorNumber,
  getDefaultThemeColors,
  getStandardThemeColors,
  isThemeColor,
  mixThemeRgbColors,
  parseThemeColor,
  parseThemeSignal,
  solveOklchLightness,
  themeContrastRatio,
  themeOklchToRgb,
  themeRelativeLuminance,
  themeRgbToHexColor,
  toCanonicalThemeColor,
  THEME_BLACK_FOREGROUND,
  THEME_WHITE_FOREGROUND,
  type ThemeRgbColor,
} from "@noli/shared/themeColors";
import {
  getThemeColorsForMode,
  getThemeModes,
  isRecord,
  isReservedThemeId,
  isThemeAppearance,
  isThemeCss,
  isThemeId,
  isThemeLabel,
  parseThemeCollection,
  parseThemeFile as parseSharedThemeFile,
  parseThemeSyntax,
  renameTheme as renameSharedTheme,
  THEME_FILE_VERSION,
  type ThemeFile,
} from "@noli/shared/themeFile";
import {
  BUILT_IN_THEMES,
  EVERGRUV_THEME,
  EMBER_THEME,
  GROVE_THEME,
  IRIS_THEME,
  OCEAN_THEME,
  NOLI_CHAT_THEME,
  RESERVED_THEME_IDS,
  APP_THEME_VARIABLES,
  THEME_COLOR_ROLES,
  type ThemeAppearance,
  type ThemeCollection,
  type ThemeCollectionSource,
  type ThemeColorRole,
  type ThemeColors,
  type ThemeDefinition,
  type ThemeSignal,
  type ThemeSyntax,
  type ThemeVariants,
} from "@noli/shared/themePalettes";
import {
  CONTEXT_CHIP_ACCENTS,
  contextChipColorVariable,
  type ContextChipAccentKind,
} from "./lib/contextChipAccents";

import { markedTextEnglish, translatableError, type MarkedText } from "@noli/client-runtime/errors";
import { appAtomRegistry, subscribeAtomChanges } from "./rpc/atomRegistry";
import { applyThemeBackground } from "./themeBackground";
import { applyThemeCss } from "./themeCss";
import { themeServerEnvironmentThemesAtom } from "./state/server";

export {
  EMBER_THEME,
  EVERGRUV_THEME,
  GROVE_THEME,
  IRIS_THEME,
  OCEAN_THEME,
  NOLI_CHAT_THEME,
  THEME_COLOR_ROLES,
};
export type {
  ThemeAppearance,
  ThemeColorRole,
  ThemeColors,
  ThemeDefinition,
  ThemeSignal,
  ThemeVariants,
};
export {
  createVividThemeColors,
  getStandardThemeColors,
  isThemeColor,
  themeColorToHex,
  toCanonicalThemeColor,
  updateThemeColorFamily,
} from "@noli/shared/themeColors";
export {
  getThemeColorsForMode,
  getThemeModes,
  themeIdFromName,
  THEME_FILE_VERSION,
  withInstalledThemeId,
} from "@noli/shared/themeFile";
export type {
  ThemeCollection,
  ThemeColorOverrides,
  ThemeFile,
  ThemeVariantOverrides,
} from "@noli/shared/themeFile";

const NOLI_CHAT_THEME_ID = "noli-chat" as const;
const GROVE_THEME_ID = "grove" as const;
const OCEAN_THEME_ID = "ocean" as const;
const EMBER_THEME_ID = "ember" as const;
const IRIS_THEME_ID = "iris" as const;
export const CUSTOM_THEMES_STORAGE_KEY = "noli:themes:v1";
export const THEME_FOLLOW_SYSTEM_STORAGE_KEY = "noli:theme-follow-system";
export const THEME_APPEARANCE_MODE_STORAGE_KEY = "noli:theme-appearance-mode";
export const THEME_HALVES_STORAGE_KEY = "noli:theme-halves:v1";
const ENVIRONMENT_THEMES_STORAGE_KEY = "noli:environment-themes:v1";

const LEGACY_NOLI_CHAT_DARK_THEME_ID = "noli-chat-dark";

export const ThemePreference = Schema.String;
export type ThemePreference = typeof ThemePreference.Type;

const THEME_COLOR_ROLE_SET: ReadonlySet<string> = new Set(THEME_COLOR_ROLES);
export type ThemePreferenceMode = ThemeAppearance | "system" | "day-night";

const customThemeListeners = new Set<() => void>();
type CustomThemeLibrarySnapshot =
  | Readonly<{
      status: "ready";
      storedThemes: ReadonlyArray<unknown>;
      themes: ReadonlyArray<ThemeDefinition>;
    }>
  | Readonly<{ status: "unavailable"; reason: "malformed" }>
  | Readonly<{ status: "unavailable"; reason: "storage-unavailable"; cause: unknown }>;

let customThemeLibrarySnapshot: CustomThemeLibrarySnapshot | null = null;
const themePreviewListeners = new Set<() => void>();
let themePreviewAppearance: ThemeAppearance | null = null;

const themeSyntaxListeners = new Set<() => void>();
let appliedThemeSyntax: ThemeDefinition["syntax"];

export function getAppliedThemeSyntax(appearance: ThemeAppearance): ThemeSyntax | undefined {
  return appliedThemeSyntax?.[appearance];
}

export function subscribeToThemeSyntax(listener: () => void): () => void {
  themeSyntaxListeners.add(listener);
  return () => themeSyntaxListeners.delete(listener);
}

export function notifyThemeSyntaxListeners(): void {
  for (const listener of themeSyntaxListeners) listener();
}

function setAppliedThemeSyntax(syntax: ThemeDefinition["syntax"]): void {
  if (appliedThemeSyntax === syntax) return;
  appliedThemeSyntax = syntax;
  notifyThemeSyntaxListeners();
}

export function getThemePreviewAppearance(): ThemeAppearance | null {
  return themePreviewAppearance;
}

export function getThemePreviewSidebarArtwork(): boolean | null {
  return themePreviewAppearance === null ? null : false;
}

export function subscribeToThemePreview(listener: () => void): () => void {
  themePreviewListeners.add(listener);
  return () => themePreviewListeners.delete(listener);
}

function setThemePreviewAppearance(appearance: ThemeAppearance | null): void {
  if (themePreviewAppearance === appearance) return;
  themePreviewAppearance = appearance;
  for (const listener of themePreviewListeners) listener();
}

function parseThemeCollectionSource(value: unknown): ThemeCollectionSource | undefined {
  return isRecord(value) &&
    value.registry === "open-vsx" &&
    typeof value.extension === "string" &&
    /^[\w.-]{1,257}$/.test(value.extension) &&
    typeof value.version === "string" &&
    /^[\w.+-]{1,128}$/.test(value.version)
    ? { registry: "open-vsx", extension: value.extension, version: value.version }
    : undefined;
}

/** The device library keeps registry provenance; theme files never carry it. */
function parseStoredThemeCollection(value: unknown): ThemeCollection | undefined {
  const collection = parseThemeCollection(value);
  const source = isRecord(value) ? parseThemeCollectionSource(value.source) : undefined;
  return collection && source ? { ...collection, source } : collection;
}

function lenientThemeColorOverrides(
  value: Readonly<Record<string, unknown>>,
): Partial<Record<ThemeColorRole, string>> {
  const overrides: Partial<Record<ThemeColorRole, string>> = {};
  for (const [role, color] of Object.entries(value)) {
    const normalized = toCanonicalThemeColor(color);
    if (THEME_COLOR_ROLE_SET.has(role) && normalized) {
      overrides[role as ThemeColorRole] = normalized;
    }
  }
  return overrides;
}

function parseStoredThemeColors(value: unknown, appearance: ThemeAppearance): ThemeColors | null {
  if (!isRecord(value)) return null;
  return { ...getDefaultThemeColors(appearance), ...lenientThemeColorOverrides(value) };
}

function parseStoredThemeVariants(
  value: unknown,
  baseAppearance: ThemeAppearance,
): ThemeVariants | null | undefined {
  if (value === undefined) return undefined;
  if (!isRecord(value)) return null;

  const variants: Partial<Record<ThemeAppearance, ThemeColors>> = {};
  for (const [appearance, colors] of Object.entries(value)) {
    if (!isThemeAppearance(appearance)) return null;
    // Base colors shadow a matching variant; drop it for parseThemeFile round-trips.
    if (appearance === baseAppearance) continue;
    const parsedColors = parseStoredThemeColors(colors, appearance);
    if (!parsedColors) return null;
    variants[appearance] = parsedColors;
  }
  return Object.keys(variants).length > 0 ? variants : undefined;
}

function parseStoredTheme(value: unknown): ThemeDefinition | null {
  if (!isRecord(value)) return null;
  if (!isThemeId(value.id) || RESERVED_THEME_IDS.has(value.id)) return null;
  if (!isThemeLabel(value.label) || !isThemeAppearance(value.appearance)) return null;
  const colors = parseStoredThemeColors(value.colors, value.appearance);
  if (!colors) return null;
  const variants = parseStoredThemeVariants(value.variants, value.appearance);
  if (value.variants !== undefined && variants === null) return null;
  const collection = parseStoredThemeCollection(value.collection);
  const syntax = parseThemeSyntax(value.syntax);
  const signal = parseThemeSignal(value.signal);

  return {
    id: value.id,
    label: value.label.trim(),
    appearance: value.appearance,
    colors,
    ...(variants ? { variants } : {}),
    ...(syntax ? { syntax } : {}),
    ...(signal ? { signal } : {}),
    ...(collection ? { collection } : {}),
    ...(value.managed === true ? { managed: true } : {}),
    ...(isThemeCss(value.css) && value.css.length > 0 ? { css: value.css } : {}),
  };
}

function parseStoredThemes(storedThemes: ReadonlyArray<unknown>): ReadonlyArray<ThemeDefinition> {
  const themes: ThemeDefinition[] = [];
  for (const value of storedThemes) {
    const theme = parseStoredTheme(value);
    if (theme && !themes.some((existing) => existing.id === theme.id)) {
      themes.push(theme);
    }
  }
  return themes;
}

function readCustomThemeLibrarySnapshot(): CustomThemeLibrarySnapshot {
  if (typeof window === "undefined") {
    return { status: "ready", storedThemes: [], themes: [] };
  }

  let raw: string | null;
  try {
    raw = window.localStorage.getItem(CUSTOM_THEMES_STORAGE_KEY);
  } catch (cause) {
    return { status: "unavailable", reason: "storage-unavailable", cause };
  }
  if (!raw) return { status: "ready", storedThemes: [], themes: [] };

  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return { status: "unavailable", reason: "malformed" };
  }
  if (!Array.isArray(parsed)) return { status: "unavailable", reason: "malformed" };

  return { status: "ready", storedThemes: parsed, themes: parseStoredThemes(parsed) };
}

function getCustomThemeLibrarySnapshot(): CustomThemeLibrarySnapshot {
  if (customThemeLibrarySnapshot === null) {
    customThemeLibrarySnapshot = readCustomThemeLibrarySnapshot();
  }
  return customThemeLibrarySnapshot;
}

function notifyCustomThemeListeners() {
  for (const listener of customThemeListeners) listener();
}

export function invalidateCustomThemes() {
  customThemeLibrarySnapshot = null;
  notifyCustomThemeListeners();
}

const EMPTY_CUSTOM_THEMES: ReadonlyArray<ThemeDefinition> = [];

export function getCustomThemes(): ReadonlyArray<ThemeDefinition> {
  const snapshot = getCustomThemeLibrarySnapshot();
  return snapshot.status === "ready" ? snapshot.themes : EMPTY_CUSTOM_THEMES;
}

function publishedThemeColors(
  theme: EnvironmentTheme,
  appearance: ThemeAppearance,
  colors: Readonly<Record<string, string>> | undefined,
): ThemeColors {
  // A variant builds on that appearance's stock defaults: the generator follows
  // the seed canvas's luminance, so dark seeds would give a light variant
  // unreadable colors.
  const base =
    appearance === theme.appearance && theme.canvas !== undefined && theme.accent !== undefined
      ? createVividThemeColors(appearance, theme.canvas, theme.accent)
      : getDefaultThemeColors(appearance);
  return { ...base, ...lenientThemeColorOverrides(colors ?? {}) };
}

function environmentThemeDefinition(theme: EnvironmentTheme): ThemeDefinition {
  const variants: Partial<Record<ThemeAppearance, ThemeColors>> = {};
  for (const [variantAppearance, variantColors] of Object.entries(theme.variants ?? {})) {
    if (variantAppearance === theme.appearance) continue;
    variants[variantAppearance as ThemeAppearance] = publishedThemeColors(
      theme,
      variantAppearance as ThemeAppearance,
      variantColors,
    );
  }
  const signal = parseThemeSignal(theme.signal);

  return {
    id: theme.id,
    label: theme.name,
    appearance: theme.appearance,
    colors: publishedThemeColors(theme, theme.appearance, theme.colors),
    ...(Object.keys(variants).length > 0 ? { variants } : {}),
    ...(signal ? { signal } : {}),
    // Only the pure seeded form is guided-generator output. An exported file,
    // or seeds carrying explicit role overrides, must open Duplicate in the
    // advanced editor -- the guided one regenerates from canvas and accent and
    // would discard whatever the machine hand-tuned.
    ...(theme.canvas !== undefined &&
    theme.accent !== undefined &&
    theme.colors === undefined &&
    theme.variants === undefined
      ? { managed: true }
      : {}),
    ...(theme.css ? { css: theme.css } : {}),
  };
}

/**
 * Published palettes this client can render. Reserved ids are dropped here rather
 * than rendered: a published `noli-iris.json` would show this palette on its
 * card while "Use" resolved the built-in, and a published `dark.json` would
 * capture everyone whose stored preference is the stock `"dark"`.
 */
export function publishedThemeDefinitions(
  themes: ReadonlyArray<EnvironmentTheme>,
): ReadonlyArray<ThemeDefinition> {
  return themes
    .filter((theme) => {
      if (isReservedThemeId(theme.id)) return false;
      if (theme.canvas !== undefined && theme.accent !== undefined) return true;
      const otherAppearance = theme.appearance === "dark" ? "light" : "dark";
      return [theme.colors, theme.variants?.[otherAppearance]].some(
        (colors) =>
          colors !== undefined && Object.keys(lenientThemeColorOverrides(colors)).length > 0,
      );
    })
    .map(environmentThemeDefinition);
}

// Every reconnect snapshot delivers a fresh but usually identical array; keeping the
// previous one skips regenerating palettes and repainting the document for it.
const publishedThemesAtom = Atom.make((get): ReadonlyArray<EnvironmentTheme> | null => {
  const next = get(themeServerEnvironmentThemesAtom);
  const previous = Option.getOrNull(get.self<ReadonlyArray<EnvironmentTheme> | null>());
  return previous !== null && Equal.equals(previous, next) ? previous : next;
}).pipe(Atom.withLabel("web-published-environment-themes"));

function readStoredEnvironmentThemes(): ReadonlyArray<ThemeDefinition> {
  try {
    const parsed: unknown = JSON.parse(
      window.localStorage.getItem(ENVIRONMENT_THEMES_STORAGE_KEY) ?? "null",
    );
    return Array.isArray(parsed) ? parseStoredThemes(parsed) : [];
  } catch {
    return [];
  }
}

/**
 * Falls back to the last published set while the server connects, so boot and the
 * first render paint the selected palette. Kept alive because theme lookups read it
 * outside React on every repaint.
 */
export const environmentThemeDefinitionsAtom = Atom.make((get) => {
  const published = get(publishedThemesAtom);
  const definitions =
    published === null ? readStoredEnvironmentThemes() : publishedThemeDefinitions(published);
  const previous = Option.getOrNull(get.self<ReadonlyArray<ThemeDefinition>>());
  return previous !== null && Equal.equals(previous, definitions) ? previous : definitions;
}).pipe(Atom.keepAlive, Atom.withLabel("web-environment-theme-definitions"));

export function storePublishedEnvironmentThemes(definitions: ReadonlyArray<ThemeDefinition>) {
  if (appAtomRegistry.get(publishedThemesAtom) === null) return;
  try {
    window.localStorage.setItem(ENVIRONMENT_THEMES_STORAGE_KEY, JSON.stringify(definitions));
  } catch {
    // Without the stored copy the next launch paints stock colors until connect.
  }
}

function getEnvironmentThemes(): ReadonlyArray<ThemeDefinition> {
  return appAtomRegistry.get(environmentThemeDefinitionsAtom);
}

export function getStoredCustomThemeCollection(
  collectionId: string,
): ReadonlyArray<ThemeDefinition> {
  return readWritableCustomThemeLibrary().themes.filter(
    (theme) => theme.collection?.id === collectionId,
  );
}

export function subscribeToCustomThemes(listener: () => void): () => void {
  customThemeListeners.add(listener);
  const unsubscribeEnvironment = subscribeAtomChanges(environmentThemeDefinitionsAtom, () =>
    listener(),
  );
  if (typeof window === "undefined") {
    return () => {
      customThemeListeners.delete(listener);
      unsubscribeEnvironment();
    };
  }
  const handleStorage = (event: StorageEvent) => {
    if (event.key === CUSTOM_THEMES_STORAGE_KEY || event.key === null) {
      invalidateCustomThemes();
    }
  };
  window.addEventListener("storage", handleStorage);

  return () => {
    customThemeListeners.delete(listener);
    unsubscribeEnvironment();
    window.removeEventListener("storage", handleStorage);
  };
}

const LEGACY_THEME_ID_ALIASES: Readonly<Record<string, string>> = {
  [LEGACY_NOLI_CHAT_DARK_THEME_ID]: NOLI_CHAT_THEME_ID,
  "noli-grove": GROVE_THEME_ID,
  "noli-ocean": OCEAN_THEME_ID,
  "noli-ember": EMBER_THEME_ID,
  "noli-iris": IRIS_THEME_ID,
};

function normalizeThemeId(themeId: string): string {
  return Object.hasOwn(LEGACY_THEME_ID_ALIASES, themeId)
    ? (LEGACY_THEME_ID_ALIASES[themeId] ?? themeId)
    : themeId;
}

export function canonicalThemePreference(theme: string): string {
  return theme === LEGACY_NOLI_CHAT_DARK_THEME_ID ? theme : normalizeThemeId(theme);
}

function themeIdFromPreference(theme: ThemePreference): string {
  return normalizeThemeId(theme);
}

function legacyThemeMode(theme: ThemePreference): ThemeAppearance | null {
  return theme === LEGACY_NOLI_CHAT_DARK_THEME_ID ? "dark" : null;
}

// index.css paints the light bubble a step darker than the shared palette mobile uses.
const STANDARD_WEB_PAINTED_COLORS: Record<ThemeAppearance, Partial<ThemeColors>> = {
  light: { messageSurface: "#ebebed" },
  dark: { canvas: "#000000", messageSurface: "#1e1e1e" },
};

/** The standard theme as index.css paints it, for solves that measure the page. */
function getStandardPaintedThemeColors(appearance: ThemeAppearance): ThemeColors {
  return { ...getStandardThemeColors(appearance), ...STANDARD_WEB_PAINTED_COLORS[appearance] };
}

/** A chip kind's per-theme contrast-solved lightness with `color`'s hue and chroma. */
export function contextChipAccentWithHueOf(
  kind: ContextChipAccentKind,
  color: string,
): string | null {
  const parsed = parseThemeColor(color);
  if (!parsed) return null;
  const { C, h } = parsed.color;
  return `oklch(from var(${contextChipColorVariable(kind)}) l ${formatThemeColorNumber(C, 4)} ${formatThemeColorNumber(h, 2)})`;
}

const CONTEXT_CHIP_CONTRAST = 5;
const CONTEXT_CHIP_MESSAGE_VARIABLE = "--context-chip-message";
const CONTEXT_CHIP_INVALID_VARIABLE = "--context-chip-invalid";

/** CSS paints surfaces from their unrounded OKLCH, so measure them unrounded. */
function paintedThemeSurfaces(colors: ThemeColors): {
  canvas: ThemeRgbColor;
  onCanvas: (value: string) => ThemeRgbColor;
} {
  const parsedCanvas = parseThemeColor(colors.canvas);
  const canvas = parsedCanvas ? themeOklchToRgb(parsedCanvas.color, false) : THEME_WHITE_FOREGROUND;
  const onCanvas = (value: string) => {
    const parsed = parseThemeColor(value);
    return parsed
      ? mixThemeRgbColors(canvas, themeOklchToRgb(parsed.color, false), parsed.alpha)
      : canvas;
  };
  return { canvas, onCanvas };
}

/** `color` with only its lightness moved until it reaches `minContrast` on every surface. */
function themeInkOn(
  color: string,
  surfaces: ReadonlyArray<ThemeRgbColor>,
  minContrast: number,
): string | null {
  const parsed = parseThemeColor(color);
  if (!parsed) return null;
  const contrastOnSurfaces = (candidate: ThemeRgbColor) =>
    Math.min(...surfaces.map((surface) => themeContrastRatio(candidate, surface)));
  const blackContrast = contrastOnSurfaces(THEME_BLACK_FOREGROUND);
  const whiteContrast = contrastOnSurfaces(THEME_WHITE_FOREGROUND);
  const solved = solveOklchLightness(
    parsed.color,
    surfaces,
    Math.min(minContrast, Math.max(blackContrast, whiteContrast)),
    blackContrast >= whiteContrast ? "darker" : "lighter",
  );
  return themeRgbToHexColor(themeOklchToRgb(solved));
}

const THEME_SIGNAL_VARIABLES = {
  ok: "--app-theme-signal-ok",
  okForeground: "--app-theme-signal-ok-foreground",
  info: "--app-theme-signal-info",
  infoForeground: "--app-theme-signal-info-foreground",
  glow: "--app-theme-signal-glow",
  focus: "--app-theme-instrument-focus",
  litInk: "--app-theme-instrument-lit-ink",
  litForeground: "--app-theme-instrument-lit-foreground",
  actionForeground: "--app-theme-message-action-readable-foreground",
} as const;

/** The candidate with the most contrast on `fill`: the accent's own foreground when it reads. */
function readableOnFill(fill: string, candidates: readonly string[]): string | null {
  const parsedFill = parseThemeColor(fill);
  if (!parsedFill) return null;
  let best: { color: string; contrast: number } | null = null;
  for (const candidate of candidates) {
    const parsed = parseThemeColor(candidate);
    if (!parsed) continue;
    const contrast = themeContrastRatio(
      themeOklchToRgb(parsed.color),
      themeOklchToRgb(parsedFill.color),
    );
    if (contrast >= 4.5) return candidate;
    if (!best || contrast > best.contrast) best = { color: candidate, contrast };
  }
  return best?.color ?? null;
}

/**
 * Signal inks and the instrument focus ring for one appearance. Unset signal values are
 * omitted so the stylesheet's fallbacks apply; foregrounds are text inks (4.5:1) and the
 * focus ring is a non-text indicator (3:1, WCAG 1.4.11), both against canvas and surface.
 */
export function themeSignalVariables(
  colors: ThemeColors,
  signal: ThemeSignal | undefined,
): Readonly<Record<string, string>> {
  const { canvas, onCanvas } = paintedThemeSurfaces(colors);
  const surfaces = [canvas, onCanvas(colors.surface)];
  const variables: Record<string, string> = {};
  const focus = themeInkOn(colors.focus, surfaces, 3);
  if (focus) variables[THEME_SIGNAL_VARIABLES.focus] = focus;
  // Lit text (status labels, clocks) is the accent raised to 4.5:1; inverse video (menus,
  // selection) is the accent fill with whichever ink reads on it.
  // Lit labels also sit on the sidebar; include it when it has the canvas's polarity.
  const isDark = (color: ThemeRgbColor) => themeRelativeLuminance(color) < 0.179;
  const sidebar = onCanvas(colors.sidebar);
  const litSurfaces = isDark(sidebar) === isDark(canvas) ? [...surfaces, sidebar] : surfaces;
  const litInk = themeInkOn(colors.accent, litSurfaces, 4.5);
  if (litInk) variables[THEME_SIGNAL_VARIABLES.litInk] = litInk;
  const litForeground = readableOnFill(colors.accent, [
    colors.accentForeground,
    colors.canvas,
    colors.text,
    "#000000",
    "#ffffff",
  ]);
  if (litForeground) variables[THEME_SIGNAL_VARIABLES.litForeground] = litForeground;
  // Solid action buttons (send, approve, primary) keep their label readable on the fill.
  const actionForeground = readableOnFill(colors.messageAction, [
    colors.messageActionForeground,
    colors.canvas,
    colors.text,
    "#000000",
    "#ffffff",
  ]);
  if (actionForeground) variables[THEME_SIGNAL_VARIABLES.actionForeground] = actionForeground;
  for (const [key, variable, foregroundVariable] of [
    ["ok", THEME_SIGNAL_VARIABLES.ok, THEME_SIGNAL_VARIABLES.okForeground],
    ["info", THEME_SIGNAL_VARIABLES.info, THEME_SIGNAL_VARIABLES.infoForeground],
  ] as const) {
    const value = signal?.[key];
    const foreground = value ? themeInkOn(value, surfaces, 4.5) : null;
    if (!value || !foreground) continue;
    variables[variable] = value;
    variables[foregroundVariable] = foreground;
  }
  if (signal?.glow !== undefined) variables[THEME_SIGNAL_VARIABLES.glow] = String(signal.glow);
  return variables;
}

function applyThemeSignalVariables(
  root: HTMLElement,
  colors: ThemeColors | null,
  signal: ThemeSignal | undefined,
): void {
  for (const variable of Object.values(THEME_SIGNAL_VARIABLES)) root.style.removeProperty(variable);
  if (!colors) return;
  for (const [variable, value] of Object.entries(themeSignalVariables(colors, signal))) {
    root.style.setProperty(variable, value);
  }
}

function contextChipVariables(colors: ThemeColors): Readonly<Record<string, string>> {
  const { canvas, onCanvas } = paintedThemeSurfaces(colors);
  const isDark = (color: ThemeRgbColor) => themeRelativeLuminance(color) < 0.179;
  const messageMatchesCanvas = isDark(onCanvas(colors.messageSurface)) === isDark(canvas);
  const surfaces = [canvas, onCanvas(colors.surface), onCanvas(colors.surfaceRaised)];
  if (messageMatchesCanvas) surfaces.push(onCanvas(colors.messageSurface));
  const contrastOnSurfaces = (color: ThemeRgbColor) =>
    Math.min(...surfaces.map((surface) => themeContrastRatio(color, surface)));
  const blackContrast = contrastOnSurfaces(THEME_BLACK_FOREGROUND);
  const whiteContrast = contrastOnSurfaces(THEME_WHITE_FOREGROUND);
  const direction = blackContrast >= whiteContrast ? "darker" : "lighter";
  const minContrast = Math.min(CONTEXT_CHIP_CONTRAST, Math.max(blackContrast, whiteContrast));
  const accents: Array<[string, string]> = [
    ...(Object.entries(CONTEXT_CHIP_ACCENTS) as Array<[ContextChipAccentKind, string]>).map(
      ([kind, accent]): [string, string] => [contextChipColorVariable(kind), accent],
    ),
    [CONTEXT_CHIP_INVALID_VARIABLE, colors.errorForeground],
  ];
  const variables: Record<string, string> = Object.fromEntries(
    accents.flatMap(([variable, accent]) => {
      const parsed = parseThemeColor(accent);
      if (!parsed) return [];
      const solved = solveOklchLightness(parsed.color, surfaces, minContrast, direction);
      return [[variable, themeRgbToHexColor(themeOklchToRgb(solved))]];
    }),
  );
  if (!messageMatchesCanvas) variables[CONTEXT_CHIP_MESSAGE_VARIABLE] = colors.messageForeground;
  return variables;
}

function applyContextChipVariables(root: HTMLElement, colors: ThemeColors): void {
  const variables = contextChipVariables(colors);
  root.style.removeProperty(CONTEXT_CHIP_MESSAGE_VARIABLE);
  root.style.removeProperty(CONTEXT_CHIP_INVALID_VARIABLE);
  for (const [variable, value] of Object.entries(variables)) {
    root.style.setProperty(variable, value);
  }
}

const BUILT_IN_THEME_DEFINITIONS: ReadonlyArray<ThemeDefinition> = BUILT_IN_THEMES;

export function getThemeDefinition(theme: ThemePreference): ThemeDefinition | null {
  const themeId = themeIdFromPreference(theme);
  return (
    BUILT_IN_THEME_DEFINITIONS.find((definition) => definition.id === themeId) ??
    getCustomThemes().find((definition) => definition.id === themeId) ??
    getEnvironmentThemes().find((definition) => definition.id === themeId) ??
    null
  );
}

export function themeAllowsSidebarArtwork(theme: ThemePreference): boolean {
  const themeId = themeIdFromPreference(theme);
  return (
    BUILT_IN_THEME_DEFINITIONS.find((definition) => definition.id === themeId)?.sidebarArtwork ===
    true
  );
}

/** Every selection path must check single-appearance themes to keep mix and appearance tiles in sync. */
export function singleAppearanceOf(theme: ThemeDefinition): ThemeAppearance | null {
  const modes = getThemeModes(theme);
  return modes.length === 1 ? modes[0]! : null;
}

export function getThemePreferenceMode(theme: ThemePreference): ThemeAppearance | null {
  if (theme === "system") return null;
  if (theme === "light" || theme === "dark") return theme;
  const legacyMode = legacyThemeMode(theme);
  if (legacyMode) return legacyMode;
  return getThemeDefinition(theme)?.appearance ?? null;
}

export class ThemeLibraryStorageError extends Schema.TaggedError<ThemeLibraryStorageError>()(
  "ThemeLibraryStorageError",
  {
    storageKey: Schema.String,
    operation: Schema.Literals(["read", "write"]),
    reason: Schema.Literals(["malformed", "storage-unavailable"]),
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    return markedTextEnglish(this.i18nMessage);
  }

  get i18nMessage(): MarkedText {
    return [
      this.operation === "read"
        ? msg`Failed to read the theme library from ${{ storageKey: this.storageKey }}.`
        : msg`Failed to write the theme library to ${{ storageKey: this.storageKey }}.`,
    ];
  }
}

function saveCustomThemes(
  storedThemes: ReadonlyArray<unknown>,
  themes: ReadonlyArray<ThemeDefinition>,
): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(CUSTOM_THEMES_STORAGE_KEY, JSON.stringify(storedThemes));
    customThemeLibrarySnapshot = { status: "ready", storedThemes, themes };
  } catch (cause) {
    throw new ThemeLibraryStorageError({
      storageKey: CUSTOM_THEMES_STORAGE_KEY,
      operation: "write",
      reason: "storage-unavailable",
      cause,
    });
  }
  notifyCustomThemeListeners();
}

function requireWritableCustomThemeLibrary(
  snapshot: CustomThemeLibrarySnapshot,
): Extract<CustomThemeLibrarySnapshot, { status: "ready" }> {
  if (snapshot.status === "unavailable") {
    throw new ThemeLibraryStorageError({
      storageKey: CUSTOM_THEMES_STORAGE_KEY,
      operation: "read",
      reason: snapshot.reason,
      ...("cause" in snapshot ? { cause: snapshot.cause } : {}),
    });
  }
  return snapshot;
}

function getWritableCustomThemeLibrary(): Extract<CustomThemeLibrarySnapshot, { status: "ready" }> {
  return requireWritableCustomThemeLibrary(getCustomThemeLibrarySnapshot());
}

function readWritableCustomThemeLibrary(): Extract<
  CustomThemeLibrarySnapshot,
  { status: "ready" }
> {
  return requireWritableCustomThemeLibrary(readCustomThemeLibrarySnapshot());
}

function storedThemeHasId(storedTheme: unknown, themeId: string): boolean {
  return isRecord(storedTheme) && storedTheme.id === themeId;
}

function storedThemeHasCollectionId(storedTheme: unknown, collectionId: string): boolean {
  return (
    isRecord(storedTheme) &&
    isRecord(storedTheme.collection) &&
    storedTheme.collection.id === collectionId
  );
}

export function installCustomTheme(theme: ThemeDefinition): ThemeDefinition {
  if (RESERVED_THEME_IDS.has(theme.id)) {
    throw translatableError(msg`The theme id "${{ id: theme.id }}" is reserved.`);
  }
  const library = getWritableCustomThemeLibrary();
  if (
    BUILT_IN_THEME_DEFINITIONS.some((existing) => existing.id === theme.id) ||
    library.storedThemes.some((storedTheme) => storedThemeHasId(storedTheme, theme.id))
  ) {
    throw translatableError(msg`A theme named "${{ label: theme.label }}" is already installed.`);
  }
  const canonicalTheme = canonicalizeThemeDefinition(theme);
  const themes = [...library.themes, canonicalTheme];
  saveCustomThemes([...library.storedThemes, canonicalTheme], themes);
  return canonicalTheme;
}

export function updateCustomTheme(theme: ThemeDefinition): ThemeDefinition {
  if (RESERVED_THEME_IDS.has(theme.id)) {
    throw translatableError(msg`The theme id "${{ id: theme.id }}" is reserved.`);
  }

  const library = getWritableCustomThemeLibrary();
  const themes = library.themes;
  const themeIndex = themes.findIndex((existing) => existing.id === theme.id);
  if (themeIndex === -1) {
    throw translatableError(msg`The theme "${{ label: theme.label }}" is not installed.`);
  }

  const canonicalTheme = canonicalizeThemeDefinition(theme);
  const nextThemes = [...themes];
  nextThemes[themeIndex] = canonicalTheme;

  const nextStoredThemes: unknown[] = [];
  let replaced = false;
  for (const storedTheme of library.storedThemes) {
    if (!storedThemeHasId(storedTheme, theme.id)) {
      nextStoredThemes.push(storedTheme);
    } else if (!replaced) {
      nextStoredThemes.push(canonicalTheme);
      replaced = true;
    }
  }
  saveCustomThemes(nextStoredThemes, nextThemes);
  return canonicalTheme;
}

export function replaceCustomThemeCollection(
  collectionId: string,
  themes: ReadonlyArray<ThemeDefinition>,
  options?: { expectedCollection?: ReadonlyArray<ThemeDefinition> },
): ReadonlyArray<ThemeDefinition> {
  if (themes.length === 0) throw translatableError(msg("A theme collection cannot be empty."));

  const validated = themes.map((theme) => parseStoredTheme(theme));
  if (
    validated.some((theme) => theme === null || theme.collection?.id !== collectionId) ||
    new Set(validated.map((theme) => theme?.id)).size !== validated.length
  ) {
    throw translatableError(msg("That theme collection is invalid."));
  }
  const replacement = validated as ThemeDefinition[];
  const library = readWritableCustomThemeLibrary();
  const current = library.themes;
  const currentCollection = current.filter((theme) => theme.collection?.id === collectionId);
  if (
    options?.expectedCollection &&
    JSON.stringify(currentCollection) !== JSON.stringify(options.expectedCollection)
  ) {
    throw translatableError(
      msg("Your installed themes changed while this package was downloading. Try again."),
    );
  }
  const occupiedIds = new Set(BUILT_IN_THEME_DEFINITIONS.map((theme) => theme.id));
  for (const storedTheme of library.storedThemes) {
    if (
      !storedThemeHasCollectionId(storedTheme, collectionId) &&
      isRecord(storedTheme) &&
      typeof storedTheme.id === "string"
    ) {
      occupiedIds.add(storedTheme.id);
    }
  }
  const conflictingTheme = replacement.find(
    (theme) => RESERVED_THEME_IDS.has(theme.id) || occupiedIds.has(theme.id),
  );
  if (conflictingTheme) {
    throw translatableError(
      msg`A theme named "${{ label: conflictingTheme.label }}" is already installed.`,
    );
  }

  const nextStoredThemes: unknown[] = [];
  let insertedReplacement = false;
  for (const storedTheme of library.storedThemes) {
    if (!storedThemeHasCollectionId(storedTheme, collectionId)) {
      nextStoredThemes.push(storedTheme);
    } else if (!insertedReplacement) {
      nextStoredThemes.push(...replacement);
      insertedReplacement = true;
    }
  }
  if (!insertedReplacement) nextStoredThemes.push(...replacement);

  saveCustomThemes(nextStoredThemes, parseStoredThemes(nextStoredThemes));
  return replacement;
}

export function removeCustomTheme(themeId: string): void {
  removeCustomThemes([themeId]);
}

export function removeCustomThemes(themeIds: ReadonlyArray<string>): void {
  const removedIds = new Set(themeIds);
  if (removedIds.size === 0) return;
  const library = getWritableCustomThemeLibrary();
  const nextThemes = library.themes.filter((theme) => !removedIds.has(theme.id));
  if (nextThemes.length === library.themes.length) return;
  saveCustomThemes(
    library.storedThemes.filter(
      (storedTheme) =>
        !isRecord(storedTheme) ||
        typeof storedTheme.id !== "string" ||
        !removedIds.has(storedTheme.id),
    ),
    nextThemes,
  );
}

export function parseThemeFile(value: unknown, resolve?: MessageResolver): ThemeDefinition {
  return parseSharedThemeFile(value, resolve);
}

/** A copy of `theme` under `name` and the id it derives. The collection stays behind. */
export function renameTheme(theme: ThemeDefinition, name: string): ThemeDefinition {
  return renameSharedTheme(theme, name);
}

function canonicalizeThemeDefinition(theme: ThemeDefinition): ThemeDefinition {
  return canonicalizeSharedThemeDefinition(theme);
}

export function serializeThemeFile(theme: ThemeDefinition): string {
  const canonicalTheme = canonicalizeThemeDefinition(theme);
  const file: ThemeFile = {
    version: THEME_FILE_VERSION,
    id: canonicalTheme.id,
    name: canonicalTheme.label,
    appearance: canonicalTheme.appearance,
    colors: canonicalTheme.colors,
    ...(canonicalTheme.variants ? { variants: canonicalTheme.variants } : {}),
    ...(canonicalTheme.collection
      ? { collection: { id: canonicalTheme.collection.id, label: canonicalTheme.collection.label } }
      : {}),
    ...(canonicalTheme.managed ? { managed: true } : {}),
    ...(canonicalTheme.css ? { css: canonicalTheme.css } : {}),
    ...(canonicalTheme.syntax ? { syntax: canonicalTheme.syntax } : {}),
    ...(canonicalTheme.signal ? { signal: canonicalTheme.signal } : {}),
  };
  return `${JSON.stringify(file, null, 2)}\n`;
}

export function getThemeColorVariable(role: ThemeColorRole): string {
  return APP_THEME_VARIABLES[role];
}

export const THEME_PREVIEW_ID = "__preview";

/** Callers must restore the stored theme with refreshTheme when the draft closes. */
export function applyThemeColorPreview(
  colors: ThemeColors,
  appearance: ThemeAppearance,
  syntax: ThemeDefinition["syntax"],
  css?: string,
  signal?: ThemeSignal,
): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  if (!root?.style) return;

  root.dataset.themeId = THEME_PREVIEW_ID;
  root.classList.toggle("dark", appearance === "dark");
  for (const [role, value] of Object.entries(colors) as Array<[ThemeColorRole, string]>) {
    if (isThemeColor(value)) root.style.setProperty(APP_THEME_VARIABLES[role], value);
  }
  applyContextChipVariables(root, colors);
  applyThemeSignalVariables(root, colors, signal);
  applyThemeCss(css);
  // A draft has no published wallpaper, so the stored theme's must not show under it.
  applyThemeBackground(undefined);
  setAppliedThemeSyntax(syntax);
  setThemePreviewAppearance(appearance);
}

export function applyThemePalette(theme: ThemePreference, appearance?: ThemeAppearance): void {
  if (typeof document === "undefined") return;

  const root = document.documentElement;
  if (!root?.style) return;

  setThemePreviewAppearance(null);
  const palette = getThemeDefinition(theme);
  setAppliedThemeSyntax(palette?.syntax);
  applyThemeCss(palette?.css);
  applyThemeBackground(palette?.id);

  if (palette) {
    root.dataset.themeId = palette.id;
    const requestedMode = appearance ?? legacyThemeMode(theme) ?? palette.appearance;
    const modeColors = getThemeColorsForMode(palette, requestedMode);
    const mode = modeColors ? requestedMode : palette.appearance;
    const colors = modeColors ?? palette.colors;
    for (const [role, value] of Object.entries(colors) as Array<[ThemeColorRole, string]>) {
      root.style.setProperty(APP_THEME_VARIABLES[role], value);
    }
    applyContextChipVariables(root, colors);
    applyThemeSignalVariables(root, colors, palette.signal?.[mode]);
    return;
  }

  delete root.dataset.themeId;
  for (const variable of Object.values(APP_THEME_VARIABLES)) {
    root.style.removeProperty(variable);
  }
  applyThemeSignalVariables(root, null, undefined);
  applyContextChipVariables(root, getStandardPaintedThemeColors(appearance ?? "light"));
}

/** In day-night mode, `systemDark` carries the daylight estimate instead of the OS setting. */
export function resolveThemeAppearance(
  theme: ThemePreference,
  systemDark: boolean,
  followSystem?: boolean,
  appearanceMode?: ThemePreferenceMode,
  halves?: ThemeHalves | null,
): "light" | "dark" {
  const systemAppearance = systemDark ? "dark" : "light";
  const mode = appearanceMode ?? ((followSystem ?? theme === "system") ? "system" : null);
  if (mode === "system" || mode === "day-night") {
    if (halves?.[systemAppearance]) return systemAppearance;
    const definition = getThemeDefinition(theme);
    return definition && getThemeColorsForMode(definition, systemAppearance) === null
      ? definition.appearance
      : systemAppearance;
  }
  if (mode === "light" || mode === "dark") {
    if (halves?.[mode]) return mode;
    const definition = getThemeDefinition(theme);
    return definition && getThemeColorsForMode(definition, mode) === null
      ? definition.appearance
      : mode;
  }
  return getThemePreferenceMode(theme) ?? "light";
}

export function resolveDesktopTheme(
  theme: ThemePreference,
  followSystem?: boolean,
  appearanceMode?: ThemePreferenceMode,
  halves?: ThemeHalves | null,
  daylightDark = false,
): "light" | "dark" | "system" {
  const mode = appearanceMode ?? ((followSystem ?? theme === "system") ? "system" : null);
  // Electron only knows light, dark and system, so the web resolves the daylight estimate.
  if (mode === "day-night") return resolveThemeAppearance(theme, daylightDark, false, mode, halves);
  if (mode === "system") {
    const definition = getThemeDefinition(theme);
    const hasLightMode =
      halves?.light !== undefined ||
      (definition !== null && getThemeColorsForMode(definition, "light") !== null);
    const hasDarkMode =
      halves?.dark !== undefined ||
      (definition !== null && getThemeColorsForMode(definition, "dark") !== null);
    return definition && (!hasLightMode || !hasDarkMode) ? definition.appearance : "system";
  }
  if (mode === "light" || mode === "dark") {
    if (halves?.[mode]) return mode;
    const definition = getThemeDefinition(theme);
    return definition && getThemeColorsForMode(definition, mode) === null
      ? definition.appearance
      : mode;
  }
  return getThemePreferenceMode(theme) ?? "system";
}

export function isKnownThemePreference(theme: string): boolean {
  if (theme === "light" || theme === "dark" || theme === "system") return true;
  return getThemeDefinition(theme) !== null;
}

export type ThemeHalves = Readonly<{ light?: string; dark?: string }>;

export function parseThemeHalves(raw: string | null): ThemeHalves | null {
  if (!raw) return null;
  try {
    const value: unknown = JSON.parse(raw);
    if (!isRecord(value)) return null;
    const halves: { light?: string; dark?: string } = {};
    for (const appearance of ["light", "dark"] as const) {
      const themeId = value[appearance];
      if (typeof themeId !== "string") continue;
      const definition = getThemeDefinition(themeId);
      if (definition && getThemeColorsForMode(definition, appearance) !== null) {
        halves[appearance] = definition.id;
      }
    }
    return halves.light !== undefined || halves.dark !== undefined ? halves : null;
  } catch {
    return null;
  }
}

export function resolveThemeHalf(
  theme: ThemePreference,
  halves: ThemeHalves | null,
  appearance: ThemeAppearance,
): ThemePreference {
  return halves?.[appearance] ?? theme;
}
