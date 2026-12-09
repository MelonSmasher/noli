import { afterEach, beforeEach, expect, test } from "bun:test";
import type { ModelOption } from "@melonsmasher/noli-contracts";
import { modelPreferences as prefs } from "./modelPreferences.svelte";

const originalWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
const originalStorage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
let saved: string | null;
let writes: string[];
let storageListeners: Set<(event: StorageEvent) => void>;
let stop: (() => void) | undefined;

beforeEach(() => {
  saved = null;
  writes = [];
  storageListeners = new Set();
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: {
    getItem(key: string) { expect(key).toBe("noli.models"); return saved; },
    setItem(key: string, value: string) { expect(key).toBe("noli.models"); saved = value; writes.push(value); },
  } });
  Object.defineProperty(globalThis, "window", { configurable: true, value: {
    addEventListener(kind: string, listener: (event: StorageEvent) => void) { expect(kind).toBe("storage"); storageListeners.add(listener); },
    removeEventListener(kind: string, listener: (event: StorageEvent) => void) { expect(kind).toBe("storage"); storageListeners.delete(listener); },
  } });
});
afterEach(() => {
  stop?.(); stop = undefined;
  prefs.hidden = {}; prefs.order = {}; prefs.sort = "custom";
  if (originalWindow) Object.defineProperty(globalThis, "window", originalWindow); else Reflect.deleteProperty(globalThis, "window");
  if (originalStorage) Object.defineProperty(globalThis, "localStorage", originalStorage); else Reflect.deleteProperty(globalThis, "localStorage");
});

const models: ModelOption[] = [
  { id: "one", name: "One", provider: "z", context_window: 100, reasoning: false, thinking_levels: [] },
  { id: "two", name: "Two", provider: "a", context_window: 200, reasoning: false, thinking_levels: [] },
  { id: "three", name: "Three", provider: "a", context_window: 300, reasoning: false, thinking_levels: [] },
];

function receive(value: unknown, key: string | null = "noli.models") {
  for (const listener of storageListeners) listener({ key, newValue: JSON.stringify(value) } as StorageEvent);
}

test("legacy favorites have no authority and are never saved alongside retained device preferences", () => {
  saved = JSON.stringify({ favorites: ["one", "default|two"], hidden: { default: ["one"] }, order: { default: ["three", "two"] }, sort: "context" });
  stop = prefs.init();
  expect(prefs.hidden).toEqual({ default: ["one"] });
  expect(prefs.order).toEqual({ default: ["three", "two"] });
  expect(prefs.sort).toBe("context");
  expect(writes).toEqual([]);
  prefs.setHidden("default", ["two"], true);
  expect(JSON.parse(saved!)).toEqual({ hidden: { default: ["one", "two"] }, order: { default: ["three", "two"] }, sort: "context" });
});

test("storage updates ignore favorites while synchronizing hidden order and sorting", () => {
  stop = prefs.init();
  receive({ favorites: ["default|one"], hidden: { work: ["two", 4] }, order: { work: ["three", null] }, sort: "name" });
  expect(prefs.hidden).toEqual({ work: ["two"] });
  expect(prefs.order).toEqual({ work: ["three"] });
  expect(prefs.sort).toBe("name");
  receive({ hidden: { ignored: ["one"] } }, "another-key");
  expect(prefs.hidden).toEqual({ work: ["two"] });
  receive({}, null);
  expect(prefs.hidden).toEqual({});
  expect(prefs.order).toEqual({});
  expect(prefs.sort).toBe("custom");
  stop(); stop = undefined;
  expect(storageListeners.size).toBe(0);
});

test("hidden models remain profile-local and custom ordering and sorts are preserved", () => {
  stop = prefs.init();
  prefs.setHidden("work", ["two"], true);
  expect(prefs.visible("work", models).map(model => model.id)).toEqual(["one", "three"]);
  expect(prefs.visible("default", models).map(model => model.id)).toEqual(["one", "two", "three"]);
  prefs.setHidden("work", ["two"], false);
  prefs.move("work", models, "three", -1);
  expect(prefs.sorted("work", models, "custom").map(model => model.id)).toEqual(["one", "three", "two"]);
  prefs.resetOrder("work");
  expect(prefs.order).toEqual({});
  expect(prefs.sorted("work", models, "name").map(model => model.id)).toEqual(["one", "three", "two"]);
  expect(prefs.sorted("work", models, "provider").map(model => model.id)).toEqual(["three", "two", "one"]);
  expect(prefs.sorted("work", models, "context").map(model => model.id)).toEqual(["three", "two", "one"]);
  prefs.setSort("name");
  expect(JSON.parse(saved!).sort).toBe("name");
  expect(Object.keys(JSON.parse(saved!)).sort()).toEqual(["hidden", "order", "sort"]);
});

test("native quick-pick shortcuts stay out of provider lists without removing saved role targets", () => {
  const shortcut = { ...models[0]!, id: "noli-anthropic/opus", metadata: { visibility: "shortcut" } } as ModelOption;
  const exact = { ...models[0]!, id: "noli-anthropic/claude-opus-5-5", name: "Claude Opus 5.5" };
  const earlier = { ...exact, id: "noli-anthropic/claude-opus-4-8", name: "Claude Opus 4.8" };
  const catalog = [shortcut, exact, earlier];
  prefs.order = { default: [shortcut.id, earlier.id, exact.id] };
  expect(prefs.visible("default", catalog).map(model => model.id)).toEqual([earlier.id, exact.id]);
  for (const sort of ["custom", "name", "provider", "context"] as const) {
    expect(prefs.sorted("default", catalog, sort).map(model => model.id).sort()).toEqual([earlier.id, exact.id].sort());
  }
  expect(catalog.find(model => model.id === shortcut.id)).toBe(shortcut);
  expect(writes).toEqual([]);
  prefs.order = { default: [earlier.id, shortcut.id, exact.id] };
  prefs.move("default", catalog, exact.id, -1);
  expect(prefs.visible("default", catalog).map(model => model.id)).toEqual([exact.id, earlier.id]);
});

test("a managed model keeps its hidden and order preferences when another transport serves it", () => {
  const codex = { ...models[0]!, id: "noli-codex/gpt-6.2-sol", name: "GPT-6.2-Sol" };
  const api = { ...codex, id: "noli-openai-responses/gpt-6.2-sol" };
  const luna = { ...codex, id: "noli-codex/gpt-6-luna", name: "GPT-6-Luna" };
  const role = { ...codex, id: "noli-role-64656661756c74/gpt-6.2-sol" };
  prefs.setHidden("default", [codex.id], true);
  prefs.order = { default: [luna.id, codex.id], other: [] };
  // Only API keys serve the model now: the Codex selector's preferences still apply.
  expect(prefs.isHidden("default", api.id)).toBe(true);
  expect(prefs.isHidden("default", role.id)).toBe(false);
  expect(prefs.visible("default", [api, luna]).map(model => model.id)).toEqual([luna.id]);
  prefs.setHidden("default", [api.id], false);
  expect(prefs.isHidden("default", codex.id)).toBe(false);
  expect(prefs.sorted("default", [api, luna], "custom").map(model => model.id)).toEqual([luna.id, api.id]);
  prefs.order = { default: [api.id, luna.id] };
  expect(prefs.sorted("default", [luna, codex], "custom").map(model => model.id)).toEqual([codex.id, luna.id]);
});

test("malformed saved data resets retained preferences without reviving favorites", () => {
  saved = "not json";
  stop = prefs.init();
  expect(prefs.hidden).toEqual({});
  expect(prefs.order).toEqual({});
  expect(prefs.sort).toBe("custom");
  receive({ favorites: ["default|one"], hidden: [], order: { work: "not a list" }, sort: "obsolete" });
  expect(prefs.hidden).toEqual({});
  expect(prefs.order).toEqual({ work: [] });
  expect(prefs.sort).toBe("custom");
});
