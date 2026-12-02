import { expect, test } from "bun:test";
import { Glob } from "bun";
import { isSearchShortcut, SETTINGS_SEARCH_ITEMS, searchKey, searchSettings } from "./settings-search";
import { SETTINGS_SECTIONS } from "./settings-sections";

test("search matches every word across title, section and terms, best title match first", () => {
  expect(searchSettings("")).toEqual([]);
  expect(searchSettings("   ")).toEqual([]);
  expect(searchSettings("chat width").map(item => item.id)).toEqual(["chat-width-row"]);
  // Exact title, then prefix, then phrase in the title, then every word in the title, then terms;
  // equal ranks keep index order.
  const items = [
    { id: "terms", title: "Other", section: "general", terms: "dark theme" },
    { id: "words", title: "Theme for dark mode", section: "general" },
    { id: "phrase", title: "Find dark theme", section: "general" },
    { id: "prefix", title: "Dark theme style", section: "general" },
    { id: "exact", title: "Dark theme", section: "general" },
  ] as const;
  expect(searchSettings("dark theme", items).map(item => item.id)).toEqual(["exact", "prefix", "phrase", "words", "terms"]);
  // The section label counts: "dictation microphone" finds the Dictation row.
  expect(searchSettings("dictation microphone").map(item => item.id)).toEqual(["dictation-microphone-row"]);
  expect(searchSettings("TERMINAL font").map(item => item.id)).toEqual(["terminal-font-row"]);
  expect(searchSettings("no such setting anywhere")).toEqual([]);
});

test("search finds control labels and descriptions beyond their section titles", () => {
  for (const [query, id] of [
    ["Settle when a pull merge request merges", "pull-requests"],
    ["Refresh interval", "status-refresh"],
    ["Default approval mode", "models-routing"],
    ["Account selection", "models-routing"],
    ["Background usage polling", "claude-usage-checks"],
    ["Planning model", "prewalk"],
    ["Enable Auto Inference", "auto-inference"],
    ["Delete old rotated logs", "artifacts-and-logs"],
    ["Days without activity", "settle-inactive-threads"],
    ["uses extra model requests", "advisor-auto-respond"],
  ] as const) expect(searchSettings(query)[0]?.id).toBe(id);
});

test("every search result points at an element id the settings components render", async () => {
  const sources: string[] = [];
  for await (const file of new Glob("components/{settings,gateway}/**/*.svelte").scan(import.meta.dir)) sources.push(await Bun.file(`${import.meta.dir}/${file}`).text());
  const source = sources.join("\n");
  const sections = new Set(SETTINGS_SECTIONS.map(section => section.id as string));
  const templates = [...source.matchAll(/id=\{`([a-z-]+)\$\{/g)].map(match => match[1]!);
  for (const item of SETTINGS_SEARCH_ITEMS) {
    expect(sections.has(item.section)).toBe(true);
    // Whole-page results reveal the page itself.
    if (item.id === item.section) continue;
    // Literal ids, or a templated id such as `omp-tab-${item.id}` for generated rows and tabs.
    const templated = templates.some(prefix => item.id.startsWith(prefix) && source.includes(`"${item.id.slice(prefix.length)}"`));
    expect(source.includes(`id="${item.id}"`) || source.includes(`"${item.id}"`) || templated).toBe(true);
  }
  expect(new Set(SETTINGS_SEARCH_ITEMS.map(item => item.id)).size).toBe(SETTINGS_SEARCH_ITEMS.length);
});

test("arrows wrap through results, Enter chooses, Escape clears and then leaves", () => {
  expect(searchKey("ArrowDown", "a", 0, 3)).toEqual({ active: 1, action: "move" });
  expect(searchKey("ArrowDown", "a", 2, 3)).toEqual({ active: 0, action: "move" });
  expect(searchKey("ArrowUp", "a", 0, 3)).toEqual({ active: 2, action: "move" });
  expect(searchKey("Home", "a", 2, 3)).toEqual({ active: 0, action: "move" });
  expect(searchKey("End", "a", 0, 3)).toEqual({ active: 2, action: "move" });
  expect(searchKey("Enter", "a", 1, 3)).toEqual({ active: 1, action: "choose" });
  expect(searchKey("Escape", "a", 1, 3)).toEqual({ active: 0, action: "clear" });
  expect(searchKey("Escape", "", 0, 0)).toEqual({ active: 0, action: "leave" });
  expect(searchKey("ArrowDown", "zzz", 0, 0)).toEqual({ active: 0, action: "none" });
  expect(searchKey("a", "a", 1, 3)).toEqual({ active: 1, action: "none" });
});

test("slash and ⌘F or Ctrl+F open search, except in text fields, dialogs, menus and shortcut recorders", () => {
  const element = (tagName: string, inside: string | null = null) => ({ tagName, isContentEditable: false, closest: (selector: string) => inside && selector.includes(inside) ? {} : null });
  const key = (key: string, target: unknown, modifiers: Partial<KeyboardEvent> = {}) => ({
    key, metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, defaultPrevented: false, isComposing: false, target: target as EventTarget, ...modifiers,
  });
  const body = element("BODY");
  expect(isSearchShortcut(key("/", body))).toBe(true);
  expect(isSearchShortcut(key("f", body, { metaKey: true }))).toBe(true);
  expect(isSearchShortcut(key("F", body, { ctrlKey: true }))).toBe(true);
  // ⌘F still works from a text field; slash types a slash there.
  expect(isSearchShortcut(key("k", body, { metaKey: true }))).toBe(false);
  expect(isSearchShortcut(key("k", body, { ctrlKey: true }))).toBe(false);
  expect(isSearchShortcut(key("f", element("INPUT"), { metaKey: true }))).toBe(true);
  expect(isSearchShortcut(key("/", element("INPUT")))).toBe(false);
  expect(isSearchShortcut(key("/", element("TEXTAREA")))).toBe(false);
  expect(isSearchShortcut(key("/", { ...body, isContentEditable: true }))).toBe(false);
  expect(isSearchShortcut(key("/", element("BUTTON", "dialog")))).toBe(false);
  expect(isSearchShortcut(key("f", element("BUTTON", "menu"), { metaKey: true }))).toBe(false);
  // An active shortcut recorder takes / and ⌘F as the chord it is recording.
  expect(isSearchShortcut(key("/", element("BUTTON", "data-keybinding-capture")))).toBe(false);
  expect(isSearchShortcut(key("f", element("BUTTON", "data-keybinding-capture"), { metaKey: true }))).toBe(false);
  expect(isSearchShortcut(key("f", body))).toBe(false);
  expect(isSearchShortcut(key("f", body, { metaKey: true, shiftKey: true }))).toBe(false);
  expect(isSearchShortcut(key("/", body, { altKey: true }))).toBe(false);
  expect(isSearchShortcut(key("/", body, { defaultPrevented: true }))).toBe(false);
  expect(isSearchShortcut(key("/", body, { isComposing: true }))).toBe(false);
});

test("Dictation's shortcut recorder marks itself while capturing, so search yields the keys to it", async () => {
  const source = await Bun.file(new URL("./components/settings/DictationSettings.svelte", import.meta.url)).text();
  const start = source.indexOf('<button class="btn shortcut"');
  const recorder = source.slice(start, source.indexOf("</button>", start));
  expect(recorder).toContain('data-keybinding-capture={capturingShortcut ? "" : undefined}');
  expect(recorder).toContain("onkeydown={captureShortcut}");
});
