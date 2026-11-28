import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

// The toggle's click is exercised in a real browser by mesh-settings.browser.ts.
const module = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
const imports: Record<string, string> = {
  "svelte/internal/server": import.meta.resolve("svelte/internal/server"),
  "@melonsmasher/noli-presentation/pairing": import.meta.resolve("@melonsmasher/noli-presentation/pairing"),
};

/** The production component, server-rendered. */
async function comparisonComponent() {
  const source = await readFile(new URL("PairingComparison.svelte", import.meta.url), "utf8");
  const code = compile(source, { filename: "PairingComparison.svelte", generate: "server", dev: false }).js.code
    .replace(/\bfrom\s*(["'])([^"']+)\1/g, (_match, _quote: string, specifier: string) => {
      if (!imports[specifier]) throw new Error(`Unresolved PairingComparison import: ${specifier}`);
      return `from ${JSON.stringify(imports[specifier])}`;
    });
  // The compiled production component is a runtime data: URL; no static import can name it.
  const component = (await import(module(code))).default;
  return (props: { code: string; showCode?: boolean }) => render(component, { props }).body.replace(/<!--[^>]*-->/g, "");
}
const comparison = comparisonComponent();

const NAMES = ["Robot", "Train", "Book", "Cactus", "Hammer", "Hat", "Scissors", "Butterfly", "Aeroplane", "Book", "Panda"];
const GLYPHS = ["🤖", "🚂", "📕", "🌵", "🔨", "🎩", "✂\uFE0F", "🦋", "✈\uFE0F", "📕", "🐼"];
const buttons = (html: string) => [...html.matchAll(/<button\b[^>]*>([\s\S]*?)<\/button>/g)].map(([, body]) => body!.trim());

test("shows the 11 emoji in a grid, each named underneath, labelled with the names in order", async () => {
  const html = (await comparison)({ code: "7f3a-91c2-0b4e-d6a8" });
  const grid = html.match(/<ol class="emoji-grid[^"]*" aria-label="([^"]*)">([\s\S]*?)<\/ol>/);
  expect(grid).not.toBeNull();
  expect(grid![1]).toBe(`Comparison emoji, in order: ${NAMES.join(", ")}`);
  const cells = [...grid![2]!.matchAll(/<li[^>]*><span class="glyph[^"]*" aria-hidden="true">([^<]*)<\/span><span class="name[^"]*">([^<]*)<\/span><\/li>/g)];
  expect(cells.map(([, glyph]) => glyph)).toEqual(GLYPHS);
  expect(cells.map(([, , name]) => name)).toEqual(NAMES);
  // The hexadecimal code waits behind the toggle, for older phones.
  expect(html).not.toContain("7f3a-91c2-0b4e-d6a8");
  expect(buttons(html)).toEqual(["Compare a code instead"]);
});

test("the toggle's other view shows the code and offers the emoji back", async () => {
  const html = (await comparison)({ code: "7f3a-91c2-0b4e-d6a8", showCode: true });
  expect(html).toMatch(/<div class="code mono[^"]*" role="group" aria-label="Comparison code">7f3a-91c2-0b4e-d6a8<\/div>/);
  expect(html).not.toContain("emoji-grid");
  expect(buttons(html)).toEqual(["Compare emoji instead"]);
});

test("a malformed code shows neither emoji nor code and offers nothing to compare", async () => {
  for (const code of ["7F3A-91C2-0B4E-D6A8", "7f3a91c20b4ed6a8", "not a code"]) {
    const html = (await comparison)({ code });
    expect(html).toContain('role="alert"');
    expect(html).toContain("malformed");
    expect(html).not.toContain("emoji-grid");
    expect(html).not.toContain(code);
    expect(buttons(html)).toEqual([]);
  }
});
