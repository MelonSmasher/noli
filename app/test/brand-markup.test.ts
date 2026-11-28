import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { brandMarkup } from "./brand-markup";

// Captured from the components before the brand geometry moved into the shared package.
const fixture: Record<string, string> = JSON.parse(await readFile(new URL("fixtures/brand-markup.json", import.meta.url), "utf8"));
const markup = await brandMarkup();

test("covers every icon, logo state, effort rank, spinner frame, task glyph state and provider mark", () => {
  expect(Object.keys(markup)).toEqual(Object.keys(fixture));
  const count = (prefix: string) => Object.keys(markup).filter(key => key.startsWith(prefix)).length;
  expect(count("icon/")).toBe(65);
  expect(count("logo/")).toBe(4);
  expect(count("effort/")).toBe(7);
  expect(count("spinner/")).toBe(11);
  expect(count("task-glyph/")).toBe(5);
});

for (const [name, expected] of Object.entries(fixture)) {
  test(`${name} draws the pre-move markup`, () => {
    expect(markup[name]).toBe(expected);
  });
}
