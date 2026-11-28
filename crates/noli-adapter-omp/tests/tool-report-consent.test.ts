import { expect, test } from "bun:test";
import { nativeConsentPrompts } from "../src/tool-report-consent";

test("reads changed upstream prompt wording and JSONC without executing source", () => {
  const source = `static #AUTOQA_CONSENT_PROMPTS: ReadonlyArray<readonly [string, string]> = [
    // upstream can add variants
    ["New headline", "New reassurance"],
    ["Escaped \\"quote\\"", "Second line"],
  ];`;
  expect(nativeConsentPrompts(source)).toEqual([["New headline", "New reassurance"], ['Escaped "quote"', "Second line"]]);
});

test("rejects executable and invalid prompt data instead of granting consent", () => {
  for (const body of ['[]', '[ ["only one"] ]', '[ ["headline", 3] ]', '[ ["headline", (() => true)()] ]']) {
    expect(() => nativeConsentPrompts(`static #AUTOQA_CONSENT_PROMPTS: string[] = ${body.slice(0, -1)}\n];`)).toThrow();
  }
  expect(() => nativeConsentPrompts("static #CHANGED_PROMPTS = [];" )).toThrow();
});
