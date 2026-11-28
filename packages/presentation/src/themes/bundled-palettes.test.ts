import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { evergruvTheme } from "./bundled";
import { EVERGRUV_SOURCES } from "./evergruv/sources";
import { paletteFor, terminalColorsFor } from "./palette";

// Byte-identity guard for the CSS custom properties every bundled theme
// variant produces. The fixture was generated from the code before it moved
// into the shared package; it must never be regenerated to make this pass.

const fixture = join(import.meta.dir, "__fixtures__", "bundled-palettes.json");

test("the bundled extension texts are the upstream Evergruv 0.6.0 files byte for byte", () => {
  // SHA-256 of the files as they shipped in app/src/lib/themes/evergruv before they became string constants.
  expect(Object.fromEntries(Object.entries(EVERGRUV_SOURCES).map(([path, text]) => [path, createHash("sha256").update(text).digest("hex")]))).toEqual({
    "package.json": "457881dfc304526efa1370e2325e03c700cf60887a1719960e3405cfab9ffbf1",
    "themes/vs_code.dark.json": "6b17a4efb4feeff8082b7553b63967e59f31a1456adfd6e49927c5a27a65f919",
    "themes/vs_code.light.json": "432e8b449fd9b9fd6cd497d82c977a4987638c47f735e51e4d70ec9c90b53ef5",
  });
});

test("paletteFor output for every bundled theme variant matches the recorded fixture byte for byte", () => {
  const { variants } = evergruvTheme();
  expect(variants.map((v) => v.appearance).sort()).toEqual(["dark", "light"]);
  const palettes = Object.fromEntries(variants.map((v) => [v.label, paletteFor(v)]));
  expect(`${JSON.stringify(palettes, null, 2)}\n`).toBe(readFileSync(fixture, "utf8"));
});

test("the bundled dark style, re-read from its files, supplies the terminal's ANSI, background, foreground and cursor colors", () => {
  const dark = evergruvTheme().variants.find((v) => v.appearance === "dark")!;
  const colors = terminalColorsFor(dark);
  const ansi = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"];
  expect(Object.keys(colors).sort()).toEqual(expect.arrayContaining([...ansi, ...ansi.map((n) => `bright${n[0]!.toUpperCase()}${n.slice(1)}`)]));
  expect(colors).toMatchObject({ black: "#141617", brightWhite: "#FFE6BA", background: "#1D2021", foreground: "#DDC7A1", cursor: "#D8A657" });
});
