/// <reference types="bun" />
import { describe, expect, test } from "bun:test";
import { fuzzyFilter } from "./fuzzy";

const MODELS = [
  ["Claude Sonnet 4.5", "anthropic/claude-sonnet-4-5", "anthropic"],
  ["Claude Opus 4.1", "anthropic/claude-opus-4-1", "anthropic"],
  ["GPT-5", "openai/gpt-5", "openai"],
  ["GPT-4o", "openai/gpt-4o", "openai"],
  ["GPT-4o mini", "openai/gpt-4o-mini", "openai"],
  ["Gemini 2.5 Pro", "google/gemini-2.5-pro", "google"],
  ["Gemini 2.5 Flash", "google/gemini-2.5-flash", "google"],
] as const;
const search = (query: string) => fuzzyFilter(MODELS, query, (m) => m).map((m) => m[0]);

describe("fuzzy model search", () => {
  test("matches abbreviations across word and digit boundaries", () => {
    expect(search("son45")).toEqual(["Claude Sonnet 4.5"]);
    expect(search("g25p")).toEqual(["Gemini 2.5 Pro"]);
    expect(search("gpt4o")).toEqual(["GPT-4o", "GPT-4o mini"]);
  });

  test("tolerates a dropped letter but not letters scattered across words", () => {
    expect(search("sonet")).toEqual(["Claude Sonnet 4.5"]);
    expect(search("zzz")).toEqual([]);
    // "c", "l", "o" exist in "Gemini 2.5 Flash" only as unrelated fragments.
    expect(search("clo")).not.toContain("Gemini 2.5 Flash");
  });

  test("requires every term, each in any field", () => {
    expect(search("anthropic opus")).toEqual(["Claude Opus 4.1"]);
    expect(search("gem pro")).toEqual(["Gemini 2.5 Pro"]);
  });

  test("a word in the name outranks a provider prefix", () => {
    expect(search("op")[0]).toBe("Claude Opus 4.1");
  });

  test("an empty query keeps every item in input order", () => {
    expect(search("  ")).toEqual(MODELS.map((m) => m[0]));
  });
});
