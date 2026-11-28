import { afterEach, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { runInNewContext } from "node:vm";
import { init } from "../hooks.client";

// static/webkit-check.js runs before the bundle in the macOS WKWebView. These
// run it against a fake page whose engine has or lacks each feature it checks.
const source = readFileSync(resolve(import.meta.dir, "../../static/webkit-check.js"), "utf8");

interface FakeElement {
  tag: string;
  textContent: string;
  children: FakeElement[];
  attributes: Record<string, string>;
  style: { cssText: string };
  parentNode?: { removeChild(child: FakeElement): void };
  setAttribute(name: string, value: string): void;
  appendChild(child: FakeElement): FakeElement;
}

function element(tag: string): FakeElement {
  const node: FakeElement = {
    tag, textContent: "", children: [], attributes: {}, style: { cssText: "" },
    setAttribute(name, value) { node.attributes[name] = value; },
    appendChild(child) { node.children.push(child); return child; },
  };
  return node;
}

/** A page whose engine lacks the named globals; `oldCss` also drops color-mix() and CSS.highlights. */
function page(missing: string[] = [], { oldCss = false, readyState = "complete" } = {}) {
  const body = element("body");
  const root = element("div");
  root.parentNode = { removeChild(child) { body.children = body.children.filter(item => item !== child); } };
  body.children.push(root);
  const listeners: Record<string, () => void> = {};
  const css: { supports(property: string, value: string): boolean; highlights?: Map<string, unknown> } = {
    supports: (property, value) => !oldCss && property === "color" && value.startsWith("color-mix("),
  };
  if (!oldCss) css.highlights = new Map();
  const engine: Record<string, unknown> = {
    Highlight: class {},
    CSSScopeRule: class {},
    // A vm context has its own built-in Promise: replace it rather than omit it.
    Promise: missing.includes("Promise") ? {} : { withResolvers: () => ({}) },
    Element: { prototype: { checkVisibility: () => true } },
    HTMLElement: { prototype: { showPopover: () => {} } },
    ResizeObserver: class {},
  };
  const context: Record<string, unknown> = {
    CSS: css,
    document: {
      readyState,
      body,
      createElement: element,
      querySelector: (selector: string) => selector === ".app-root" && body.children.includes(root) ? root : null,
      addEventListener: (type: string, listener: () => void) => { listeners[type] = listener; },
    },
  };
  for (const [name, value] of Object.entries(engine)) if (name === "Promise" || !missing.includes(name)) context[name] = value;
  context.window = context;
  return { context, body, root, listeners };
}

const globals: { window?: Window } = globalThis;
afterEach(() => { delete globals.window; });

test("a WebKit with every feature the UI relies on keeps the app", () => {
  const { context, body, root } = page();
  runInNewContext(source, context);
  expect(context.__noliUnsupportedWebView).toBeUndefined();
  expect(body.children).toEqual([root]);
});

test("Safari 15's WebKit is told what to install instead of rendering a broken app", () => {
  // macOS 12.7.6 as shipped (Safari 15.6.1) has none of the Safari 16.2–17.4 features.
  const { context, body, root } = page(["Highlight", "CSSScopeRule", "Promise", "Element", "HTMLElement"], { oldCss: true });
  runInNewContext(source, context);
  expect(context.__noliUnsupportedWebView).toEqual([
    "CSS color-mix()", "CSS Custom Highlight API", "CSS @scope", "Promise.withResolvers", "Element.checkVisibility", "Popover API",
  ]);
  expect(body.children).not.toContain(root);
  const [message] = body.children;
  if (!message) throw new Error("The gate did not add its message to the body");
  expect(message.attributes.role).toBe("alert");
  const text = message.children.map(child => child.textContent).join("\n");
  expect(text).toContain("Noli needs a newer version of Safari");
  expect(text).toContain("macOS 12 Monterey");
  expect(text).toContain("Safari 17.6");
  expect(text).toContain("Missing: CSS color-mix(), CSS Custom Highlight API, CSS @scope, Promise.withResolvers, Element.checkVisibility, Popover API.");
});

test("a WebKit that withholds popovers from the app is stopped too", () => {
  // Safari 17.6's WebKit in an app linked against the macOS 13 SDK: every other feature, no popovers.
  const { context, body, root } = page(["HTMLElement"]);
  runInNewContext(source, context);
  expect(context.__noliUnsupportedWebView).toEqual(["Popover API"]);
  expect(body.children).not.toContain(root);
});

test("a refusal tells the native shell, so Quit stops services instead of waiting for drafts", () => {
  const { context } = page(["HTMLElement"]);
  const calls: [string, unknown][] = [];
  context.__TAURI_INTERNALS__ = { invoke: (command: string, args: unknown) => { calls.push([command, args]); return Promise.resolve(null); } };
  runInNewContext(source, context);
  expect(calls).toEqual([["webview_unsupported", { missing: ["Popover API"] }]]);
  // A supported engine reports nothing, and a failed report still shows the message.
  const supported = page();
  supported.context.__TAURI_INTERNALS__ = { invoke: () => { throw new Error("must not be called"); } };
  runInNewContext(source, supported.context);
  const failing = page(["HTMLElement"]);
  failing.context.__TAURI_INTERNALS__ = { invoke: () => Promise.reject(new Error("ipc")) };
  runInNewContext(source, failing.context);
  expect(failing.body.children).not.toContain(failing.root);
});

test("the message waits for the body while the page is still loading", () => {
  const { context, body, root, listeners } = page(["ResizeObserver"], { readyState: "loading" });
  runInNewContext(source, context);
  expect(context.__noliUnsupportedWebView).toEqual(["ResizeObserver"]);
  expect(body.children).toEqual([root]);
  const loaded = listeners.DOMContentLoaded;
  if (!loaded) throw new Error("The gate did not wait for DOMContentLoaded");
  loaded();
  expect(body.children).not.toContain(root);
});

test("the client starts on a supported WebKit and never underneath the message", async () => {
  globals.window = {} as Window; // only the gate's flag is read
  await init();
  globals.window = { __noliUnsupportedWebView: ["CSS @scope"] } as Window;
  // The refusal path must hold even on an engine without Promise.withResolvers.
  const withResolvers = Promise.withResolvers;
  Reflect.deleteProperty(Promise, "withResolvers");
  try {
    const held = init();
    for (let turn = 0; turn < 10; turn++) await Promise.resolve();
    expect(Bun.peek.status(held)).toBe("pending");
  } finally {
    Promise.withResolvers = withResolvers;
  }
});
