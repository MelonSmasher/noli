import { afterEach, expect, test } from "bun:test";
import { escapeLayerOpen, openEscapeLayer } from "./escape-layers";

/** Bun has no DOM KeyboardEvent; the layer reads only these fields. */
class Key extends Event {
  constructor(readonly key: string, readonly isComposing = false) { super("keydown", { cancelable: true }); }
}

const originals = new Map(["window", "document"].map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)]));
afterEach(() => {
  for (const [key, descriptor] of originals) {
    if (descriptor) Object.defineProperty(globalThis, key, descriptor);
    else Reflect.deleteProperty(globalThis, key);
  }
});
/** A window whose document reports an open (modal) dialog while `dialogOpen` is set. */
function page() {
  const window = new EventTarget();
  const state = { dialogOpen: false };
  Object.defineProperty(globalThis, "window", { value: window, configurable: true, writable: true });
  Object.defineProperty(globalThis, "document", { value: { querySelector: (selector: string) => selector === "dialog[open]" && state.dialogOpen ? {} : null }, configurable: true, writable: true });
  const press = (key = "Escape", composing = false) => {
    const event = new Key(key, composing);
    window.dispatchEvent(event);
    return event;
  };
  return { window, press, state };
}

test("an open modal dialog outranks the layers: Escape is its native cancel and the layer stays open", () => {
  const { window, press, state } = page();
  const closed: string[] = [];
  const release = openEscapeLayer(() => closed.push("picker"));
  const later: string[] = [];
  window.addEventListener("keydown", event => later.push((event as Key).key), true);
  state.dialogOpen = true;
  expect(escapeLayerOpen()).toBe(false);
  expect(press().defaultPrevented).toBe(false);
  expect(closed).toEqual([]);
  expect(later).toEqual(["Escape"]);
  state.dialogOpen = false;
  expect(escapeLayerOpen()).toBe(true);
  expect(press().defaultPrevented).toBe(true);
  expect(closed).toEqual(["picker"]);
  release();
});

test("Escape closes only the newest layer, ahead of window listeners registered earlier", () => {
  const { window, press } = page();
  const closed: string[] = [];
  // Registered first, like the composer's dictation handler: it must yield to an open layer.
  const dictation: string[] = [];
  window.addEventListener("keydown", event => { if (!escapeLayerOpen() && !event.defaultPrevented) dictation.push("cancelled"); }, true);
  const releasePicker = openEscapeLayer(() => closed.push("picker"));
  const releaseMenu = openEscapeLayer(() => closed.push("menu"));
  expect(press().defaultPrevented).toBe(true);
  expect(closed).toEqual(["menu"]);
  releaseMenu();
  press();
  expect(closed).toEqual(["menu", "picker"]);
  expect(dictation).toEqual([]);
  releasePicker();
  releasePicker();
  expect(escapeLayerOpen()).toBe(false);
  expect(press().defaultPrevented).toBe(false);
  expect(dictation).toEqual(["cancelled"]);
});

test("a layer stops later window listeners and ignores other keys, IME composition and handled events", () => {
  const { window, press } = page();
  const closed: string[] = [];
  const release = openEscapeLayer(() => closed.push("picker"));
  const later: string[] = [];
  window.addEventListener("keydown", event => later.push((event as Key).key), true);
  press();
  expect(later).toEqual([]);
  press("Enter");
  press("Escape", true);
  const handled = new Key("Escape");
  handled.preventDefault();
  window.dispatchEvent(handled);
  expect(closed).toEqual(["picker"]);
  expect(later).toEqual(["Enter", "Escape", "Escape"]);
  release();
});
