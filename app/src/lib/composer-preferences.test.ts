import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compileModule } from "svelte/compiler";

const source = await readFile(new URL("composer-preferences.svelte.ts", import.meta.url), "utf8");
const wrapper = `export function create(localStorage, window) {
  ${source.replace(/^import type .*;\n/m, "").replace("export const composerPreferences = new ComposerPreferences();", "return new ComposerPreferences();")}
}`;
const javascript = new Bun.Transpiler({ loader: "ts" }).transformSync(wrapper);
const runtime = new URL("../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
const compiled = compileModule(javascript, { filename: "composer-preferences-test.svelte.js", generate: "client", dev: false }).js.code;
// The production rune module is compiled into a runtime URL, not a statically importable file.
const { create } = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte\/internal\/client['"]/g, JSON.stringify(runtime))).toString("base64")}`);
const key = "noli.composer.followUpBehavior";

function preferences(saved: string | null = null, unavailable = false) {
  const values = new Map<string, string>(saved === null ? [] : [[key, saved]]);
  const listeners = new Map<string, (event: { key: string | null }) => void>();
  const preference = create({
    getItem(name: string) { if (unavailable) throw new Error("Storage unavailable"); return values.get(name) ?? null; },
    setItem(name: string, value: string) { if (unavailable) throw new Error("Storage unavailable"); values.set(name, value); },
  }, {
    addEventListener(name: string, listener: (event: { key: string | null }) => void) { listeners.set(name, listener); },
    removeEventListener(name: string) { listeners.delete(name); },
  });
  return { preference, values, listeners };
}

test("busy delivery defaults to queue before initialization and without a valid stored preference", () => {
  for (const saved of [null, "queue", "invalid"]) {
    const { preference } = preferences(saved);
    expect(preference.followUpBehavior).toBe("queue");
    const dispose = preference.init();
    expect(preference.followUpBehavior).toBe("queue");
    dispose();
  }
  const { preference } = preferences(null, true);
  preference.init()();
  expect(preference.followUpBehavior).toBe("queue");
  preference.setFollowUpBehavior("steer");
  expect(preference.followUpBehavior).toBe("steer");
});

test("explicit steer preferences survive initialization and storage changes restore the queue default", () => {
  const { preference, values, listeners } = preferences("steer");
  const dispose = preference.init();
  expect(preference.followUpBehavior).toBe("steer");
  preference.setFollowUpBehavior("queue");
  expect(values.get(key)).toBe("queue");
  preference.setFollowUpBehavior("steer");
  expect(values.get(key)).toBe("steer");
  values.delete(key);
  listeners.get("storage")!({ key });
  expect(preference.followUpBehavior).toBe("queue");
  values.set(key, "steer");
  listeners.get("storage")!({ key: null });
  expect(preference.followUpBehavior).toBe("steer");
  dispose();
  expect(listeners.size).toBe(0);
});
