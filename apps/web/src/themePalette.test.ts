import { describe, expect, it, vi } from "vite-plus/test";

import {
  getThemeColorsForMode,
  getThemeDefinition,
  getThemeModes,
  getCustomThemes,
  getStoredCustomThemeCollection,
  invalidateCustomThemes,
  installCustomTheme,
  isKnownThemePreference,
  parseThemeFile,
  removeCustomTheme,
  replaceCustomThemeCollection,
  resolveDesktopTheme,
  resolveThemeAppearance,
  serializeThemeFile,
  EVERGRUV_THEME,
  updateCustomTheme,
  CUSTOM_THEMES_STORAGE_KEY,
  createVividThemeColors,
  themeColorToHex,
  toCanonicalThemeColor,
  THEME_FILE_VERSION,
  themeIdFromName,
  themeSignalVariables,
  withInstalledThemeId,
} from "./themePalette";
import { BUILT_IN_THEMES } from "@noli/shared/themePalettes";

function asHex(value: string): string {
  const hex = themeColorToHex(value);
  if (!hex) throw new Error(`Expected a theme color, received ${value}`);
  return hex.slice(0, 7);
}

function canonical(value: string): string {
  const color = toCanonicalThemeColor(value);
  if (!color) throw new Error(`Expected a theme color, received ${value}`);
  return color;
}

function contrastRatio(first: string, second: string): number {
  const toRgb = (value: string) => {
    const hex = asHex(value).slice(1);
    return [0, 1, 2].map(
      (channel) => Number.parseInt(hex.slice(channel * 2, channel * 2 + 2), 16) / 255,
    );
  };
  const luminance = (value: string) =>
    toRgb(value)
      .map((channel) => (channel <= 0.03928 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4))
      .reduce((sum, channel, index) => sum + channel * [0.2126, 0.7152, 0.0722][index]!, 0);
  const lighter = Math.max(luminance(first), luminance(second));
  const darker = Math.min(luminance(first), luminance(second));
  return (lighter + 0.05) / (darker + 0.05);
}

describe("theme files", () => {
  it("gives canonically equivalent names the same id", () => {
    expect(themeIdFromName("Cafe\u0301 Noir")).toBe(themeIdFromName("Caf\u00e9 Noir"));
    expect(themeIdFromName("\u30c6\u3099\u30de")).toBe(themeIdFromName("\u30c7\u30de"));
  });

  it("keeps names that differ only outside Latin script apart", () => {
    expect(themeIdFromName("Caf\u00e9 Noir")).toBe("caf-noir");
    expect(themeIdFromName("Tokyo \u591c")).toMatch(/^theme-[a-z0-9]+-tokyo$/);
    expect(themeIdFromName("Tokyo \u591c")).not.toBe(themeIdFromName("Tokyo \u671d"));
    expect(themeIdFromName("Tokyo Modern High Contrast Midnight Blue \u591c (1)")).toMatch(
      /^[a-z0-9-]{1,48}(?<=-1)$/,
    );
  });

  it("matches a renumbered id to the installed theme only by old id and name", () => {
    const theme = (name: string, id?: string) =>
      parseThemeFile({
        version: THEME_FILE_VERSION,
        ...(id ? { id } : {}),
        name,
        appearance: "dark",
        colors: { accent: "#3366ff" },
      });
    const imported = theme("Tokyo \u591c");
    const installed = theme("Tokyo \u591c", "tokyo");

    expect(withInstalledThemeId(imported, [installed]).id).toBe("tokyo");
    expect(withInstalledThemeId(imported, [theme("Tokyo \u671d", "tokyo")])).toBe(imported);
    expect(withInstalledThemeId(imported, [theme("Tokyo \u591c", "studio")])).toBe(imported);
    expect(withInstalledThemeId(imported, [installed, imported])).toBe(imported);

    const explicit = theme("Tokyo \u591c", "nightfall");
    expect(withInstalledThemeId(explicit, [installed])).toBe(explicit);
    const latin = theme("Nightfall");
    expect(withInstalledThemeId(latin, [theme("Nightfall", "studio-night"), latin])).toBe(latin);

    const reserved = theme("Dark \u591c");
    expect(withInstalledThemeId(reserved, [theme("Dark \u591c", "dark-vscode")]).id).toBe(
      "dark-vscode",
    );
  });

  it("derives readable, distinctive vivid palettes from exact seeds", () => {
    const seeds: ReadonlyArray<["light" | "dark", string, string]> = [
      ["light", "#f4f9f2", "#1d8a4e"],
      ["dark", "#101a2c", "#4f8fe8"],
      ["dark", "#211a23", "#df5398"],
      ["light", "#fdf6ec", "#c2571b"],
      ["light", "#111827", "#8ab4f8"],
      ["dark", "#f5ecf5", "#a84370"],
    ];
    const channels = (value: string) =>
      [1, 3, 5].map((index) => Number.parseInt(asHex(value).slice(index, index + 2), 16)) as [
        number,
        number,
        number,
      ];
    for (const [appearance, canvas, accent] of seeds) {
      const colors = createVividThemeColors(appearance, canvas, accent);
      expect(colors.canvas).toMatch(/^oklch\(/);
      expect(colors.accent).toMatch(/^oklch\(/);
      expect(asHex(colors.canvas)).toBe(canvas);
      expect(asHex(colors.accent)).toBe(accent);
      expect(contrastRatio(colors.text, colors.canvas)).toBeGreaterThanOrEqual(7);
      expect(contrastRatio(colors.textMuted, colors.canvas)).toBeGreaterThanOrEqual(4.5);
      expect(contrastRatio(colors.textMuted, colors.canvas)).toBeLessThan(5.5);
      expect(contrastRatio(colors.mutedForeground, colors.muted)).toBeGreaterThanOrEqual(4.5);
      expect(contrastRatio(colors.mutedForeground, colors.muted)).toBeLessThan(
        contrastRatio(colors.text, colors.muted),
      );
      expect(contrastRatio(colors.placeholder, colors.surfaceRaised)).toBeGreaterThanOrEqual(4.5);
      expect(contrastRatio(colors.placeholder, colors.surfaceRaised)).toBeLessThan(
        contrastRatio(colors.text, colors.surfaceRaised),
      );
      expect(colors.secondaryLabel).toBe(colors.textMuted);
      expect(contrastRatio(colors.accentForeground, colors.accent)).toBeGreaterThanOrEqual(4.5);
      expect(
        contrastRatio(colors.searchMatchForeground, colors.searchMatchBackground),
      ).toBeGreaterThanOrEqual(4.5);
      expect(
        contrastRatio(colors.searchMatchActiveForeground, colors.searchMatchActiveBackground),
      ).toBeGreaterThanOrEqual(4.5);
      expect(
        contrastRatio(colors.messageActionForeground, colors.messageAction),
      ).toBeGreaterThanOrEqual(4.5);
      expect(contrastRatio(colors.messageForeground, colors.messageSurface)).toBeGreaterThanOrEqual(
        4.5,
      );
      expect(contrastRatio(colors.secondaryForeground, colors.secondary)).toBeGreaterThanOrEqual(
        4.5,
      );
      expect(contrastRatio(colors.sidebarForeground, colors.sidebar)).toBeGreaterThanOrEqual(4.5);
      expect(colors.messageAction).not.toBe(colors.accent);
      expect(asHex(colors.update)).toBe(accent);
      const [errorRed, errorGreen, errorBlue] = channels(colors.error);
      expect(errorRed).toBeGreaterThan(errorGreen * 2);
      expect(errorRed).toBeGreaterThan(errorBlue * 2);
      expect(contrastRatio(colors.error, "#ffffff")).toBeGreaterThanOrEqual(2.5);
      expect(contrastRatio(colors.errorForeground, colors.errorSurface)).toBeGreaterThanOrEqual(
        4.5,
      );
      const [warnRed, warnGreen, warnBlue] = channels(colors.warning);
      expect(warnRed).toBeGreaterThan(warnBlue);
      expect(warnGreen).toBeGreaterThan(warnBlue);
    }
  });

  it("keeps optional light and dark palettes under one theme id", () => {
    const theme = parseThemeFile({
      version: THEME_FILE_VERSION,
      id: "rosewood",
      name: "Rosewood",
      appearance: "light",
      colors: { canvas: "#f8fbff", text: "#10243d" },
      variants: {
        dark: { canvas: "#101827", text: "#eef5ff" },
      },
      css: "[data-chat-header] { border-bottom: 1px solid red; }",
    });

    expect(JSON.parse(serializeThemeFile(theme)).css).toBe(theme.css);
    expect(getThemeModes(theme)).toEqual(["light", "dark"]);
    expect(getThemeColorsForMode(theme, "dark")).toMatchObject({
      canvas: canonical("#101827"),
      text: canonical("#eef5ff"),
    });
    expect(getThemeModes(EVERGRUV_THEME)).toEqual(["light", "dark"]);
    expect(resolveThemeAppearance(EVERGRUV_THEME.id, true, true)).toBe("dark");
    expect(resolveDesktopTheme(EVERGRUV_THEME.id, true)).toBe("system");
    expect(resolveThemeAppearance(EVERGRUV_THEME.id, false, false, "dark")).toBe("dark");
    expect(resolveDesktopTheme(EVERGRUV_THEME.id, false, "dark")).toBe("dark");
    expect(JSON.parse(serializeThemeFile(theme)).variants.dark).toMatchObject({
      canvas: canonical("#101827"),
      text: canonical("#eef5ff"),
    });
  });

  it("atomically replaces an imported collection and removes stale variants", () => {
    const collection = { id: "open-vsx:demo.theme", label: "Demo Theme" };
    const personalTheme = {
      id: "personal",
      label: "Personal",
      appearance: "dark",
      colors: { canvas: "#111111", futureRole: "hsl(10 20% 30%)" },
      futureMetadata: { version: 2 },
    };
    const stored = new Map<string, string>([
      [
        CUSTOM_THEMES_STORAGE_KEY,
        JSON.stringify([
          personalTheme,
          {
            id: "old-light",
            label: "Old Light",
            appearance: "light",
            colors: { canvas: "#ffffff" },
            collection,
          },
          {
            id: "removed-dark",
            label: "Removed Dark",
            appearance: "dark",
            colors: { canvas: "#000000" },
            collection,
          },
        ]),
      ],
    ]);
    const setItem = vi.fn((key: string, value: string) => stored.set(key, value));
    vi.stubGlobal("window", {
      localStorage: {
        getItem: (key: string) => stored.get(key) ?? null,
        setItem,
      },
    });

    invalidateCustomThemes();
    const expectedCollection = getStoredCustomThemeCollection(collection.id);
    getCustomThemes();
    const concurrentlyAddedTheme = {
      id: "other-tab",
      label: "Other Tab",
      appearance: "dark",
      colors: { canvas: "#222222" },
    };
    stored.set(
      CUSTOM_THEMES_STORAGE_KEY,
      JSON.stringify([
        ...JSON.parse(stored.get(CUSTOM_THEMES_STORAGE_KEY) ?? "[]"),
        concurrentlyAddedTheme,
      ]),
    );
    const replacement = [
      {
        ...parseThemeFile({
          version: THEME_FILE_VERSION,
          id: "old-light",
          name: "New Light",
          appearance: "light",
          colors: { canvas: "#fafafa" },
        }),
        collection,
      },
      {
        ...parseThemeFile({
          version: THEME_FILE_VERSION,
          id: "new-dark",
          name: "New Dark",
          appearance: "dark",
          colors: { canvas: "#101010" },
        }),
        collection,
      },
    ];

    expect(
      replaceCustomThemeCollection(collection.id, replacement, { expectedCollection }),
    ).toEqual(replacement);
    expect(getCustomThemes().map((theme) => theme.id)).toEqual([
      "personal",
      "old-light",
      "new-dark",
      "other-tab",
    ]);
    expect(setItem).toHaveBeenCalledTimes(1);
    expect(JSON.parse(stored.get(CUSTOM_THEMES_STORAGE_KEY) ?? "[]")[0]).toEqual(personalTheme);

    vi.unstubAllGlobals();
    invalidateCustomThemes();
  });

  it("keeps registry provenance in the library but never in or from a theme file", () => {
    const source = { registry: "open-vsx", extension: "demo.theme", version: "1.2.0" };
    const collection = { id: "open-vsx:demo.theme", label: "Demo Theme", source };
    const stored = new Map<string, string>([
      [
        CUSTOM_THEMES_STORAGE_KEY,
        JSON.stringify([
          {
            id: "ovx-a",
            label: "Demo",
            appearance: "dark",
            colors: { canvas: "#111" },
            collection,
          },
        ]),
      ],
    ]);
    vi.stubGlobal("window", {
      localStorage: {
        getItem: (key: string) => stored.get(key) ?? null,
        setItem: (key: string, value: string) => stored.set(key, value),
      },
    });
    invalidateCustomThemes();

    const [theme] = getCustomThemes();
    expect(theme?.collection).toEqual(collection);
    const exported = JSON.parse(serializeThemeFile(theme!));
    expect(exported.collection).toEqual({ id: collection.id, label: collection.label });
    expect(
      parseThemeFile({ ...exported, collection: { ...exported.collection, source } }).collection,
    ).toEqual({ id: collection.id, label: collection.label });

    vi.unstubAllGlobals();
    invalidateCustomThemes();
  });

  it("canonicalizes explicit writes without migrating untouched themes", () => {
    const stored = new Map<string, string>();
    const untouchedTheme = {
      id: "legacy",
      label: "Legacy",
      appearance: "dark",
      colors: { accent: "#5b6cff", futureRole: "hsl(10 20% 30%)" },
      futureMetadata: { version: 2 },
    };
    stored.set(CUSTOM_THEMES_STORAGE_KEY, JSON.stringify([untouchedTheme]));
    vi.stubGlobal("window", {
      localStorage: {
        getItem: (key: string) => stored.get(key) ?? null,
        setItem: (key: string, value: string) => stored.set(key, value),
      },
    });

    invalidateCustomThemes();
    const createdTheme = installCustomTheme(
      parseThemeFile({
        version: THEME_FILE_VERSION,
        id: "rosewood",
        name: "Rosewood",
        appearance: "light",
        colors: { canvas: "#f8fbff", accent: "#5b6cff" },
      }),
    );
    const updatedTheme = updateCustomTheme({
      ...createdTheme,
      label: "Rosewood Night",
      colors: { ...createdTheme.colors, accent: "hsl(263 70% 58%)" },
    });

    expect(updatedTheme).toMatchObject({
      id: "rosewood",
      label: "Rosewood Night",
      colors: { accent: canonical("hsl(263 70% 58%)") },
    });
    const storedThemes = JSON.parse(stored.get(CUSTOM_THEMES_STORAGE_KEY) ?? "[]");
    expect(storedThemes[0]).toEqual(untouchedTheme);
    expect(storedThemes[1]).toMatchObject({
      id: "rosewood",
      label: "Rosewood Night",
      colors: { accent: canonical("hsl(263 70% 58%)") },
    });
    invalidateCustomThemes();
    expect(getCustomThemes().find((theme) => theme.id === "rosewood")).toMatchObject({
      id: "rosewood",
      colors: { accent: canonical("hsl(263 70% 58%)") },
    });
    removeCustomTheme("rosewood");
    expect(JSON.parse(stored.get(CUSTOM_THEMES_STORAGE_KEY) ?? "[]")).toEqual([untouchedTheme]);

    vi.unstubAllGlobals();
    invalidateCustomThemes();
  });

  it("refuses to overwrite a theme library that could not be read", () => {
    const setItem = vi.fn();
    vi.stubGlobal("window", {
      localStorage: {
        getItem: () => {
          throw new Error("storage unavailable");
        },
        setItem,
      },
    });

    invalidateCustomThemes();
    expect(getCustomThemes()).toEqual([]);
    expect(() =>
      installCustomTheme(
        parseThemeFile({
          version: THEME_FILE_VERSION,
          id: "rosewood",
          name: "Rosewood",
          appearance: "light",
          colors: { accent: "#5b6cff" },
        }),
      ),
    ).toThrow(`Failed to read the theme library from ${CUSTOM_THEMES_STORAGE_KEY}.`);
    expect(setItem).not.toHaveBeenCalled();

    vi.unstubAllGlobals();
    invalidateCustomThemes();
  });
});

describe("theme signal", () => {
  it("keeps valid per-appearance signal values and drops the rest", () => {
    const theme = parseThemeFile({
      version: THEME_FILE_VERSION,
      name: "Signal",
      appearance: "dark",
      colors: { canvas: "#1d2021" },
      signal: {
        dark: { ok: "#a9b665", info: "not a color", glow: 1.2, extra: "#ffffff" },
        light: { glow: 4 },
        dusk: { ok: "#00ff00" },
      },
    });
    expect(theme.signal).toEqual({ dark: { ok: canonical("#a9b665"), glow: 1.2 } });
    expect(parseThemeFile(JSON.parse(serializeThemeFile(theme))).signal).toEqual(theme.signal);
    expect(
      parseThemeFile({
        version: THEME_FILE_VERSION,
        name: "Plain",
        appearance: "dark",
        colors: { canvas: "#1d2021" },
      }).signal,
    ).toBeUndefined();
  });

  it("emits signal variables only when set, so the stylesheet's fallbacks apply", () => {
    const colors = getThemeColorsForMode(EVERGRUV_THEME, "dark")!;
    const variables = themeSignalVariables(colors, undefined);
    const instruments = [
      "--app-theme-instrument-focus",
      "--app-theme-instrument-lit-ink",
      "--app-theme-instrument-lit-foreground",
      "--app-theme-message-action-readable-foreground",
    ];
    expect(Object.keys(variables)).toEqual(instruments);
    expect(Object.keys(themeSignalVariables(colors, { glow: 0.5 }))).toEqual([
      ...instruments,
      "--app-theme-signal-glow",
    ]);
  });

  it("keeps lit text, inverse video and solid action labels readable in every built-in theme", () => {
    for (const theme of BUILT_IN_THEMES) {
      for (const mode of getThemeModes(theme)) {
        const colors = getThemeColorsForMode(theme, mode)!;
        const variables = themeSignalVariables(colors, theme.signal?.[mode]);
        for (const surface of [colors.canvas, colors.surface, colors.sidebar])
          expect(
            contrastRatio(variables["--app-theme-instrument-lit-ink"]!, surface),
          ).toBeGreaterThan(4.49);
        expect(
          contrastRatio(variables["--app-theme-instrument-lit-foreground"]!, colors.accent),
        ).toBeGreaterThanOrEqual(4.5);
        expect(
          contrastRatio(
            variables["--app-theme-message-action-readable-foreground"]!,
            colors.messageAction,
          ),
        ).toBeGreaterThanOrEqual(4.5);
      }
    }
  });

  it("raises signal text inks to 4.5:1 and the focus ring to 3:1 on canvas and surface", () => {
    for (const theme of BUILT_IN_THEMES) {
      for (const mode of getThemeModes(theme)) {
        const colors = getThemeColorsForMode(theme, mode)!;
        const signal = theme.signal?.[mode];
        expect(signal?.ok).toBeDefined();
        expect(signal?.info).toBeDefined();
        const variables = themeSignalVariables(colors, signal);
        expect(variables["--app-theme-signal-ok"]).toBe(signal?.ok);
        // The solver measures surfaces unrounded, as CSS paints them; this measures 8-bit hex.
        for (const surface of [colors.canvas, colors.surface]) {
          for (const ink of [
            "--app-theme-signal-ok-foreground",
            "--app-theme-signal-info-foreground",
          ]) {
            expect(contrastRatio(variables[ink]!, surface)).toBeGreaterThan(4.49);
          }
          expect(
            contrastRatio(variables["--app-theme-instrument-focus"]!, surface),
          ).toBeGreaterThan(2.99);
        }
      }
    }
    // A focus color that nearly disappears on its canvas is pushed until it shows.
    const faint = { ...EVERGRUV_THEME.colors, focus: "#e8e8e4" };
    const focus = themeSignalVariables(faint, undefined)["--app-theme-instrument-focus"]!;
    expect(contrastRatio(focus, faint.canvas)).toBeGreaterThan(2.99);
    expect(contrastRatio(focus, faint.surface)).toBeGreaterThan(2.99);
  });
});

describe("built-in themes and day and night", () => {
  it.each(
    BUILT_IN_THEMES.flatMap((theme) =>
      getThemeModes(theme).map((mode) => ({ name: `${theme.label} ${mode}`, theme, mode })),
    ),
  )(
    "keeps body text readable on the page, sidebar and message surfaces: $name",
    ({ theme, mode }) => {
      const colors = getThemeColorsForMode(theme, mode)!;
      for (const [text, surface] of [
        [colors.text, colors.canvas],
        [colors.sidebarForeground, colors.sidebar],
        [colors.messageForeground, colors.messageSurface],
        [colors.mutedForeground, colors.canvas],
      ] as const) {
        expect(contrastRatio(text, surface)).toBeGreaterThanOrEqual(4.5);
      }
    },
  );

  it("paints a mode saved by the old stock look as Evergruv in that mode", () => {
    for (const mode of ["light", "dark"] as const) {
      expect(getThemeDefinition(mode)).toBe(EVERGRUV_THEME);
      expect(resolveThemeAppearance(mode, mode === "light")).toBe(mode);
    }
    expect(getThemeDefinition("system")).toBe(EVERGRUV_THEME);
    expect(isKnownThemePreference("grove")).toBe(false);
  });

  it("follows the daylight estimate and hands the desktop a concrete appearance", () => {
    expect(resolveThemeAppearance(EVERGRUV_THEME.id, true, false, "day-night")).toBe("dark");
    expect(resolveThemeAppearance(EVERGRUV_THEME.id, false, false, "day-night")).toBe("light");
    expect(resolveDesktopTheme(EVERGRUV_THEME.id, false, "day-night", null, true)).toBe("dark");
    expect(resolveDesktopTheme("system", false, "day-night", null, false)).toBe("light");
  });
});
