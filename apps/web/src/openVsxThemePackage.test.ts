import JSZip from "jszip";
import { describe, expect, it } from "vite-plus/test";

import { readThemePackage, THEME_PACKAGE_LIMITS } from "./openVsxThemePackage";

const EXPECTED = { namespace: "Demo", name: "theme", version: "1.0.0", license: "MIT" };

async function vsix(
  files: Record<string, string>,
  themes: ReadonlyArray<Record<string, unknown>> = [
    { label: "Demo Dark", uiTheme: "vs-dark", path: "./themes/dark.json" },
  ],
  manifest: Record<string, unknown> = {},
): Promise<Uint8Array<ArrayBuffer>> {
  const zip = new JSZip();
  zip.file("extension.vsixmanifest", "<PackageManifest/>");
  zip.file(
    "extension/package.json",
    JSON.stringify({
      publisher: "demo",
      name: "theme",
      version: "1.0.0",
      license: "MIT",
      contributes: { themes },
      ...manifest,
    }),
  );
  for (const [path, contents] of Object.entries(files)) zip.file(`extension/${path}`, contents);
  return new Uint8Array(await zip.generateAsync({ type: "arraybuffer", compression: "DEFLATE" }));
}

/** Rewrites every occurrence of a name in the archive's headers, for archives JSZip will not write. */
function renameEntry(bytes: Uint8Array<ArrayBuffer>, from: string, to: string) {
  const source = new TextEncoder().encode(from);
  const target = new TextEncoder().encode(to);
  expect(target.byteLength).toBe(source.byteLength);
  for (let offset = 0; offset <= bytes.byteLength - source.byteLength; offset++) {
    if (source.every((byte, index) => bytes[offset + index] === byte)) bytes.set(target, offset);
  }
  return bytes;
}

const tmTheme = (settings: string) => `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>name</key><string>Demo</string><key>settings</key><array>${settings}</array></dict></plist>`;

describe("readThemePackage", () => {
  it("resolves JSONC includes, TextMate files and localized labels the way VS Code does", async () => {
    const bytes = await vsix(
      {
        "package.nls.json": JSON.stringify({ hcLabel: "Demo High Contrast" }),
        // Comments and trailing commas are JSONC.
        "themes/base.json": `{ "colors": { "editor.background": "#101010", "editor.foreground": "#eeeeee", }, // base
          "tokenColors": [{ "scope": "comment", "settings": { "foreground": "#777777" } }] }`,
        "themes/dark.json": JSON.stringify({
          include: "./base.json",
          colors: { "editor.background": "#202020" },
          tokenColors: [
            { scope: ["keyword", 1, "meta.unused"], settings: { foreground: "#ff0000", x: "y" } },
            { scope: "source.js meta.block", settings: { foreground: "#00ffff" } },
          ],
        }),
        "themes/hc.json": JSON.stringify({
          include: "base.json",
          tokenColors: "../syntax/hc.tmTheme",
        }),
        "syntax/hc.tmTheme": tmTheme(
          `<dict><key>settings</key><dict><key>background</key><string>#000000</string><key>caret</key><string>#ffff00</string></dict></dict>
           <dict><key>scope</key><string>string</string><key>settings</key><dict><key>foreground</key><string>#00ff00</string></dict></dict>`,
        ),
      },
      [
        { label: "Demo Dark", uiTheme: "vs-dark", path: "./themes/dark.json" },
        { label: "%hcLabel%", uiTheme: "hc-black", path: "themes\\hc.json" },
      ],
    );

    const themes = await readThemePackage(bytes, EXPECTED);

    expect(themes).toEqual([
      {
        label: "Demo Dark",
        uiTheme: "vs-dark",
        sourcePath: "extension/themes/dark.json",
        colors: { "editor.background": "#202020", "editor.foreground": "#eeeeee" },
        // Only selectors the converter can match survive, in their original order.
        tokenColors: [
          { scope: ["comment"], settings: { foreground: "#777777" } },
          { scope: ["keyword"], settings: { foreground: "#ff0000" } },
        ],
      },
      {
        label: "Demo High Contrast",
        uiTheme: "hc-black",
        sourcePath: "extension/themes/hc.json",
        // A token file's unscoped rule sets workbench colors after the theme's own.
        colors: {
          "editor.background": "#000000",
          "editor.foreground": "#eeeeee",
          "editorCursor.foreground": "#ffff00",
        },
        tokenColors: [
          { scope: ["comment"], settings: { foreground: "#777777" } },
          { scope: ["string"], settings: { foreground: "#00ff00" } },
        ],
      },
    ]);
  });

  it("collapses rules to one per selector, keeping each setting's last value", async () => {
    const rule = (scope: unknown, settings: Record<string, string>) => ({ scope, settings });
    const bytes = await vsix({
      "themes/dark.json": JSON.stringify({
        colors: { "editor.background": "#101010" },
        tokenColors: [
          rule("keyword, comment", { foreground: "#111111", fontStyle: "italic" }),
          ...Array.from({ length: 50 }, () =>
            rule(["keyword", "keyword"], { foreground: "#222222" }),
          ),
          rule("comment", { fontStyle: "" }),
          // A matchable selector late in a long scope still counts, as it does for a file import.
          rule([...Array.from({ length: 200 }, (_, index) => `meta.unused${index}`), "string"], {
            foreground: "#333333",
          }),
        ],
      }),
    });

    const [theme] = await readThemePackage(bytes, EXPECTED);

    expect(theme?.tokenColors).toEqual([
      { scope: ["keyword"], settings: { foreground: "#222222", fontStyle: "italic" } },
      { scope: ["comment"], settings: { foreground: "#111111", fontStyle: "" } },
      { scope: ["string"], settings: { foreground: "#333333" } },
    ]);
  });

  it("reads a theme contributed as a .tmTheme file", async () => {
    const bytes = await vsix(
      {
        "themes/light.tmTheme": tmTheme(
          `<dict><key>settings</key><dict><key>background</key><string>#FFFFFF</string><key>foreground</key><string>#4D4D4C</string></dict></dict>`,
        ),
      },
      [{ label: "Demo Light", uiTheme: "vs", path: "./themes/light.tmTheme" }],
    );

    const [theme] = await readThemePackage(bytes, EXPECTED);

    expect(theme?.colors).toEqual({
      "editor.background": "#FFFFFF",
      "editor.foreground": "#4D4D4C",
    });
  });

  it("refuses a package that is not the release or license that was picked", async () => {
    const files = { "themes/dark.json": JSON.stringify({ colors: {} }) };
    await expect(
      readThemePackage(await vsix(files, undefined, { version: "1.0.1" }), EXPECTED),
    ).rejects.toMatchObject({ code: "manifest-mismatch" });
    await expect(
      readThemePackage(await vsix(files, undefined, { publisher: "other" }), EXPECTED),
    ).rejects.toMatchObject({ code: "manifest-mismatch" });
    await expect(
      readThemePackage(await vsix(files, undefined, { license: "GPL-3.0" }), EXPECTED),
    ).rejects.toMatchObject({ code: "license-mismatch" });
    await expect(readThemePackage(await vsix(files, []), EXPECTED)).rejects.toMatchObject({
      code: "no-themes",
    });
  });

  it("refuses traversing, duplicate and escaping paths", async () => {
    const files = { "themes/dark.json": JSON.stringify({ colors: {} }) };
    await expect(
      readThemePackage(
        renameEntry(await vsix({ ...files, "xx/evil.json": "{}" }), "xx/evil", "../evil"),
        EXPECTED,
      ),
    ).rejects.toMatchObject({ code: "archive-unsafe" });
    await expect(
      readThemePackage(
        renameEntry(await vsix({ ...files, "themes/DARK.json": "{}" }), "DARK", "dark"),
        EXPECTED,
      ),
    ).rejects.toMatchObject({ code: "archive-unsafe" });
    await expect(
      readThemePackage(
        await vsix(files, [{ uiTheme: "vs-dark", path: "../../etc/theme.json" }]),
        EXPECTED,
      ),
    ).rejects.toMatchObject({ code: "archive-unsafe" });
  });

  it("refuses a central directory other than the one just before the end record", async () => {
    const bytes = await vsix({ "themes/dark.json": JSON.stringify({ colors: {} }) });
    const view = new DataView(bytes.buffer);
    let end = bytes.byteLength - 22;
    while (view.getUint32(end, true) !== 0x06054b50) end -= 1;
    // Point the end record at an earlier offset that the shared check never walked.
    view.setUint32(end + 16, view.getUint32(end + 16, true) - 1, true);

    await expect(readThemePackage(bytes, EXPECTED)).rejects.toMatchObject({
      code: expect.stringMatching(/^archive-/),
    });
  });

  it("holds include depth whichever contribution reads a shared chain first", async () => {
    const chain = Object.fromEntries(
      Array.from({ length: THEME_PACKAGE_LIMITS.includeDepth }, (_, index) => [
        `themes/${index}.json`,
        JSON.stringify(
          index === THEME_PACKAGE_LIMITS.includeDepth - 1
            ? { colors: { "editor.background": "#000000" } }
            : { include: `./${index + 1}.json` },
        ),
      ]),
    );
    const files = { ...chain, "themes/top.json": JSON.stringify({ include: "./0.json" }) };
    const deep = { uiTheme: "vs-dark", path: "./themes/top.json" };
    const shallow = { uiTheme: "vs-dark", path: "./themes/0.json" };

    await expect(readThemePackage(await vsix(files, [deep]), EXPECTED)).rejects.toMatchObject({
      code: "include-too-deep",
    });
    await expect(
      readThemePackage(await vsix(files, [shallow, deep]), EXPECTED),
    ).rejects.toMatchObject({ code: "include-too-deep" });
  });

  it("refuses include cycles and files that inflate past the limits", async () => {
    await expect(
      readThemePackage(
        await vsix({
          "themes/dark.json": JSON.stringify({ include: "./other.json" }),
          "themes/other.json": JSON.stringify({ include: "./dark.json" }),
        }),
        EXPECTED,
      ),
    ).rejects.toMatchObject({ code: "include-cycle" });
    await expect(
      readThemePackage(
        await vsix({
          "themes/dark.json": `{"colors":{}}${" ".repeat(THEME_PACKAGE_LIMITS.fileBytes)}`,
        }),
        EXPECTED,
      ),
    ).rejects.toMatchObject({ code: "archive-too-large" });
  });
});
