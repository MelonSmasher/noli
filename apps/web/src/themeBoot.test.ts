import { describe, expect, it, vi } from "vite-plus/test";

import indexHtml from "../index.html?raw";
import {
  CUSTOM_THEMES_STORAGE_KEY,
  getThemeColorsForMode,
  invalidateCustomThemes,
  isKnownThemePreference,
  resolveThemeAppearance,
  NOLI_CHAT_THEME,
  EMBER_THEME,
  EVERGRUV_THEME,
  GROVE_THEME,
  IRIS_THEME,
  OCEAN_THEME,
  THEME_APPEARANCE_MODE_STORAGE_KEY,
  THEME_FOLLOW_SYSTEM_STORAGE_KEY,
  toCanonicalThemeColor,
} from "./themePalette";
import { THEME_DAYLIGHT_STORAGE_KEY } from "./themeDayNight";

const THEME_STORAGE_KEY = "noli:theme";

const bootScript = (() => {
  const match = indexHtml.match(/<script>([\s\S]*?)<\/script>/);
  if (!match?.[1]) throw new Error("Could not find the inline boot script in index.html");
  return match[1];
})();

type BootResult = {
  isDark: boolean;
  themeId: string | undefined;
  themeSelected: string | undefined;
  backgroundColor: string;
  bootVariables: Record<string, string>;
  metaContent: string | null;
};

function runBootScript(options: {
  storage?: Record<string, string>;
  storageThrows?: boolean;
  prefersDark: boolean;
}): BootResult {
  const classes = new Set<string>();
  const bootVariables: Record<string, string> = {};
  const meta = {
    content: null as string | null,
    setAttribute(_name: string, value: string) {
      this.content = value;
    },
  };
  const documentElement = {
    dataset: {} as Record<string, string | undefined>,
    classList: {
      add: (name: string) => void classes.add(name),
      remove: (name: string) => void classes.delete(name),
      toggle: (name: string, force?: boolean) => {
        const next = force ?? !classes.has(name);
        if (next) classes.add(name);
        else classes.delete(name);
        return next;
      },
    },
    style: {
      backgroundColor: "",
      setProperty: (name: string, value: string) => {
        bootVariables[name] = value;
      },
    },
  };
  const fakeDocument = {
    documentElement,
    querySelectorAll: (selector: string) => (selector === 'meta[name="theme-color"]' ? [meta] : []),
  };
  const fakeWindow = {
    localStorage: {
      getItem: (key: string): string | null => {
        if (options.storageThrows) throw new Error("storage blocked");
        return options.storage?.[key] ?? null;
      },
    },
    matchMedia: () => ({ matches: options.prefersDark }),
  };

  const fakeCss = {
    supports: (property: string, value: string) =>
      property === "color" && toCanonicalThemeColor(value) !== null,
  };

  new Function("window", "document", "CSS", bootScript)(fakeWindow, fakeDocument, fakeCss);

  return {
    isDark: classes.has("dark"),
    themeId: documentElement.dataset.themeId,
    themeSelected: documentElement.dataset.themeSelected,
    backgroundColor: documentElement.style.backgroundColor,
    bootVariables,
    metaContent: meta.content,
  };
}

function runtimeResolvedAppearance(
  storage: Record<string, string>,
  prefersDark: boolean,
  daylightDark = false,
): "light" | "dark" {
  vi.stubGlobal("window", {
    localStorage: { getItem: (key: string) => storage[key] ?? null },
    matchMedia: () => ({ matches: prefersDark }),
  });
  invalidateCustomThemes();
  try {
    const raw = storage[THEME_STORAGE_KEY] ?? null;
    const theme = raw !== null && isKnownThemePreference(raw) ? raw : EVERGRUV_THEME.id;
    const followRaw = storage[THEME_FOLLOW_SYSTEM_STORAGE_KEY] ?? null;
    const appearanceRaw = storage[THEME_APPEARANCE_MODE_STORAGE_KEY] ?? null;
    const appearanceMode =
      appearanceRaw === "light" ||
      appearanceRaw === "dark" ||
      appearanceRaw === "system" ||
      appearanceRaw === "day-night"
        ? appearanceRaw
        : followRaw === "true"
          ? "system"
          : followRaw === "false"
            ? null
            : theme === "system" || theme === EVERGRUV_THEME.id
              ? "system"
              : null;
    const followSystem = appearanceMode === "system";
    const autoDark = appearanceMode === "day-night" ? daylightDark : prefersDark;
    return resolveThemeAppearance(theme, autoDark, followSystem, appearanceMode ?? undefined);
  } finally {
    vi.unstubAllGlobals();
    invalidateCustomThemes();
  }
}

const ROSEWOOD_DUAL = {
  id: "rosewood",
  label: "Rosewood",
  appearance: "light",
  colors: { canvas: "#f8fbff", text: "#10243d", accent: "#5b6cff" },
  variants: { dark: { canvas: "#101827", text: "#eef5ff", accent: "#7c93ff" } },
};
const CHARCOAL_DARK_ONLY = {
  id: "charcoal",
  label: "Charcoal",
  appearance: "dark",
  colors: { canvas: "#1c1210", text: "#ffe8d9", accent: "#ff7a45" },
};

describe("index.html boot script", () => {
  const parityCases: ReadonlyArray<{
    name: string;
    storage: Record<string, string>;
    prefersDark: boolean;
  }> = [
    { name: "no stored preference on a dark OS", storage: {}, prefersDark: true },
    {
      name: "Noli Chat follows a dark OS",
      storage: { [THEME_STORAGE_KEY]: "noli-chat", [THEME_FOLLOW_SYSTEM_STORAGE_KEY]: "true" },
      prefersDark: true,
    },
    {
      name: "an explicit global dark mode applies to Noli Chat",
      storage: {
        [THEME_STORAGE_KEY]: "noli-chat",
        [THEME_APPEARANCE_MODE_STORAGE_KEY]: "dark",
        [THEME_FOLLOW_SYSTEM_STORAGE_KEY]: "false",
      },
      prefersDark: false,
    },
    {
      name: "a dual-mode custom theme follows the OS",
      storage: {
        [THEME_STORAGE_KEY]: "rosewood",
        [THEME_FOLLOW_SYSTEM_STORAGE_KEY]: "true",
        [CUSTOM_THEMES_STORAGE_KEY]: JSON.stringify([ROSEWOOD_DUAL]),
      },
      prefersDark: true,
    },
    {
      name: "a dark-only custom theme stays dark on a light OS",
      storage: {
        [THEME_STORAGE_KEY]: "charcoal",
        [THEME_FOLLOW_SYSTEM_STORAGE_KEY]: "true",
        [CUSTOM_THEMES_STORAGE_KEY]: JSON.stringify([CHARCOAL_DARK_ONLY]),
      },
      prefersDark: false,
    },
    {
      name: "follow-system off keeps an explicit light preference on a dark OS",
      storage: { [THEME_STORAGE_KEY]: "light", [THEME_FOLLOW_SYSTEM_STORAGE_KEY]: "false" },
      prefersDark: true,
    },
    {
      name: "a bare dark preference stays dark on a light OS",
      storage: { [THEME_STORAGE_KEY]: "dark" },
      prefersDark: false,
    },
  ];

  it.each(parityCases)("matches the runtime appearance: $name", ({ storage, prefersDark }) => {
    const boot = runBootScript({ storage, prefersDark });
    expect(boot.isDark).toBe(runtimeResolvedAppearance(storage, prefersDark) === "dark");
  });

  it("keeps every built-in boot splash in sync with the real palettes", () => {
    for (const theme of [
      EVERGRUV_THEME,
      NOLI_CHAT_THEME,
      GROVE_THEME,
      OCEAN_THEME,
      EMBER_THEME,
      IRIS_THEME,
    ]) {
      expect(theme.appearance).toBe("light");
      for (const mode of ["light", "dark"] as const) {
        const colors = getThemeColorsForMode(theme, mode);
        expect(colors).not.toBeNull();
        const boot = runBootScript({
          storage: {
            [THEME_STORAGE_KEY]: theme.id,
            [THEME_APPEARANCE_MODE_STORAGE_KEY]: mode,
          },
          prefersDark: mode === "dark",
        });
        expect(boot.themeId).toBe(theme.id);
        expect(boot.isDark).toBe(mode === "dark");
        expect(boot.bootVariables["--boot-background"]).toBe(colors!.canvas);
        expect(boot.bootVariables["--boot-foreground"]).toBe(colors!.text);
        expect(boot.bootVariables["--boot-accent"]).toBe(colors!.accent);
        expect(boot.backgroundColor).toBe(colors!.chrome);
        expect(boot.metaContent).toBe(colors!.chrome);
      }
    }
  });

  it("boots a device with no saved theme into Evergruv following the OS", () => {
    for (const prefersDark of [false, true]) {
      const boot = runBootScript({ storage: {}, prefersDark });
      const colors = getThemeColorsForMode(EVERGRUV_THEME, prefersDark ? "dark" : "light")!;
      expect(boot.themeId).toBe(EVERGRUV_THEME.id);
      expect(boot.isDark).toBe(prefersDark);
      expect(boot.backgroundColor).toBe(colors.chrome);
      expect(boot.bootVariables["--boot-background"]).toBe(colors.canvas);
    }
  });

  it("keeps a saved stock theme instead of the new default", () => {
    const boot = runBootScript({ storage: { [THEME_STORAGE_KEY]: "light" }, prefersDark: true });
    expect(boot.themeId).toBeUndefined();
    expect(boot.isDark).toBe(false);
  });

  it("falls back to Evergruv when storage cannot be read", () => {
    const boot = runBootScript({ storageThrows: true, prefersDark: true });
    expect(boot.themeId).toBe(EVERGRUV_THEME.id);
    expect(boot.isDark).toBe(true);
    expect(boot.backgroundColor).toBe(getThemeColorsForMode(EVERGRUV_THEME, "dark")!.chrome);
  });

  describe("day and night", () => {
    const timeZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
    const dayNight = (cache?: object) => ({
      [THEME_APPEARANCE_MODE_STORAGE_KEY]: "day-night",
      ...(cache ? { [THEME_DAYLIGHT_STORAGE_KEY]: JSON.stringify(cache) } : {}),
    });
    const bootAt = (hour: number, storage: Record<string, string>) => {
      vi.useFakeTimers({ toFake: ["Date"] });
      vi.setSystemTime(new Date(2026, 9, 2, hour, 0));
      try {
        return runBootScript({ storage, prefersDark: false });
      } finally {
        vi.useRealTimers();
      }
    };
    const todaysCache = {
      timeZone,
      date: "2026-10-02",
      sunriseMinute: 7 * 60 + 12,
      sunsetMinute: 16 * 60 + 31,
      basis: "timezone",
    };

    it("paints today's cached estimate before the app mounts", () => {
      expect(bootAt(7, dayNight(todaysCache)).isDark).toBe(true);
      expect(bootAt(12, dayNight(todaysCache)).isDark).toBe(false);
      expect(bootAt(17, dayNight(todaysCache)).isDark).toBe(
        runtimeResolvedAppearance(dayNight(todaysCache), false, true) === "dark",
      );
    });

    it("uses 06:00 to 18:00 when the cache is missing, stale or for another zone", () => {
      for (const storage of [
        dayNight(),
        dayNight({ ...todaysCache, date: "2026-10-01" }),
        dayNight({ ...todaysCache, timeZone: `${timeZone}-elsewhere` }),
      ]) {
        expect(bootAt(5, storage).isDark).toBe(true);
        expect(bootAt(17, storage).isDark).toBe(false);
        expect(bootAt(18, storage).isDark).toBe(true);
      }
    });

    it("stays dark all day in a cached polar night", () => {
      const polarNight = { ...todaysCache, sunriseMinute: 0, sunsetMinute: 0 };
      expect(bootAt(12, dayNight(polarNight)).isDark).toBe(true);
    });
  });
});
