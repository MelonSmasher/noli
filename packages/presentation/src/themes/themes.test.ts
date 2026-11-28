import { describe, expect, test } from "bun:test";
import { readVariants } from "./openvsx";
import { paletteFor, pickColors, terminalColorsFor, terminalColorsForTheme, terminalVariantFor, type Theme, type ThemeVariant } from "./palette";

const bytes = (value: object) => new TextEncoder().encode(JSON.stringify(value));

describe("VS Code theme import", () => {
  test("inherits colors relative to the theme file and lets child colors override", () => {
    const variants = readVariants({ contributes: { themes: [{ label: "Family Light", uiTheme: "vs", path: "./themes/light.json" }] } }, {
      "extension/themes/base.json": bytes({ colors: { "editor.background": "#fff", "editor.foreground": "#222", "focusBorder": "#123456", "terminal.ansiGreen": "#008800" } }),
      "extension/themes/light.json": bytes({ include: "base.json", colors: { "focusBorder": "#abcdef", "unused.color": "#ffffff" } }),
    }, "Family");
    expect(variants[0]?.appearance).toBe("light");
    expect(variants[0]?.colors).toEqual({ "editor.background": "#fff", "editor.foreground": "#222", "focusBorder": "#abcdef", "terminal.ansiGreen": "#008800" });
    expect(paletteFor(variants[0]!)["--bg"]).toBe("#ffffff");
  });

  test("rejects paths outside the package and cyclic includes rather than partially installing", () => {
    expect(() => readVariants({ contributes: { themes: [{ path: "../outside.json" }] } }, {}, "Bad")).toThrow("escapes");
    expect(() => readVariants({ contributes: { themes: [{ path: "./a.json" }] } }, {
      "extension/a.json": bytes({ include: "b.json" }),
      "extension/b.json": bytes({ include: "a.json" }),
    }, "Bad")).toThrow("nested too deeply");
  });

  test("transparent focus borders do not turn accents black and unreadable editor text is corrected", () => {
    const palette = paletteFor({ label: "Dark", appearance: "dark", colors: pickColors({
      "editor.background": "#123", "editor.foreground": "#123", "focusBorder": "#0000", "button.background": "#468ace", "button.foreground": "#fff",
    }) });
    expect(palette["--bg"]).toBe("#112233");
    expect(palette["--accent"]).toBe("#468ace");
    expect(palette["--accent-text"]).toBe("#ffffff");
    expect(palette["--text"]).not.toBe("#112233");
  });

  test("logo preserves raw foreground and progress colors in the kit's fallback order", () => {
    const colors = { "editor.foreground": "#222222", foreground: "#333333", "progressBar.background": "#ffffaa", focusBorder: "#123456", "textLink.foreground": "#654321" };
    const logo = () => paletteFor({ label: "Logo", appearance: "light", colors });
    expect(logo()["--noli-logo-body"]).toBe("#333333");
    expect(logo()["--noli-logo-accent"]).toBe("#ffffaa");
    delete (colors as Record<string, string>)["progressBar.background"];
    expect(logo()["--noli-logo-accent"]).toBe("#123456");
    delete (colors as Record<string, string>).focusBorder;
    expect(logo()["--noli-logo-accent"]).toBe("#654321");
    delete (colors as Record<string, string>)["textLink.foreground"];
    expect(logo()["--noli-logo-accent"]).toBe("#333333");
    delete (colors as Record<string, string>).foreground;
    expect(logo()["--noli-logo-body"]).toBe("#222222");
    expect(logo()["--noli-logo-accent"]).toBe("#222222");
  });
});

describe("terminal style", () => {
  const variant = (label: string, appearance: "light" | "dark"): ThemeVariant => ({ label, appearance, colors: {} });
  const bundled: Theme = { id: "bundled", name: "Bundled", publisher: "p", version: "1", variants: [variant("Bundled Light", "light"), variant("Bundled Dark", "dark")] };

  test("uses the chosen theme's dark style, and the bundled dark style when the theme has none", () => {
    expect(terminalVariantFor(variant("Chosen Dark", "dark"), bundled).label).toBe("Chosen Dark");
    expect(terminalVariantFor(variant("Only Light", "light"), bundled).label).toBe("Bundled Dark");
  });
});

describe("terminal colors", () => {
  const names = ["Black", "Red", "Green", "Yellow", "Blue", "Magenta", "Cyan", "White"];
  /** Every terminal key VS Code themes define, each with a distinct color. */
  const full = {
    ...Object.fromEntries(names.flatMap((name, i) => [[`terminal.ansi${name}`, `#00000${i}`], [`terminal.ansiBright${name}`, `#00001${i}`]])),
    "terminal.background": "#101010", "terminal.foreground": "#f0f0f0",
    "terminalCursor.foreground": "#ff8800", "terminalCursor.background": "#002244", "terminal.selectionBackground": "#ffffff40",
  };

  test("a theme defining them yields all 16 ANSI colors plus background, foreground, cursor and selection", () => {
    const colors = pickColors({ ...full, "editor.background": "#000000", "terminal.border": "#123456" });
    expect(colors["terminal.border"]).toBeUndefined();
    expect(terminalColorsFor({ label: "Full", appearance: "dark", colors })).toEqual({
      black: "#000000", red: "#000001", green: "#000002", yellow: "#000003", blue: "#000004", magenta: "#000005", cyan: "#000006", white: "#000007",
      brightBlack: "#000010", brightRed: "#000011", brightGreen: "#000012", brightYellow: "#000013",
      brightBlue: "#000014", brightMagenta: "#000015", brightCyan: "#000016", brightWhite: "#000017",
      background: "#101010", foreground: "#f0f0f0", cursor: "#ff8800", cursorAccent: "#002244", selectionBackground: "#ffffff40",
    });
  });

  test("keys a theme leaves out stay undefined so the renderer keeps its defaults", () => {
    const colors = terminalColorsFor({ label: "Partial", appearance: "dark", colors: pickColors({ "terminal.ansiRed": "#cc0000", "terminal.background": "#111", "terminal.ansiGreen": "not a color" }) });
    expect(colors).toEqual({ red: "#cc0000", background: "#111" });
    expect(colors.green).toBeUndefined();
    expect(colors.cursor).toBeUndefined();
    expect(colors.selectionBackground).toBeUndefined();
  });

  test("come from the variant the terminal uses", () => {
    const bundled: Theme = { id: "bundled", name: "Bundled", publisher: "p", version: "1", variants: [
      { label: "Bundled Light", appearance: "light", colors: { "terminal.ansiRed": "#aa0000" } },
      { label: "Bundled Dark", appearance: "dark", colors: { "terminal.ansiRed": "#bb0000" } },
    ] };
    expect(terminalColorsForTheme({ label: "Chosen Dark", appearance: "dark", colors: { "terminal.ansiRed": "#cc0000" } }, bundled)).toEqual({ red: "#cc0000" });
    expect(terminalColorsForTheme({ label: "Only Light", appearance: "light", colors: { "terminal.ansiRed": "#dd0000" } }, bundled)).toEqual({ red: "#bb0000" });
  });
});
