import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compileModule, parse } from "svelte/compiler";
import type { AST } from "svelte/compiler";
import { render } from "svelte/server";
import { primitiveImports, serverComponent } from "../../test/settings-render";

/** Run the component's actual derivations and event handlers without a DOM. */
async function settingsHarness(seed: object) {
  const source = await readFile(new URL("./components/gateway/ContextControls.svelte", import.meta.url), "utf8");
  const handlers: Record<string, string> = {};
  function visit(value: unknown) {
    if (!value || typeof value !== "object") return;
    const node = value as Record<string, unknown>;
    if (node.type === "Attribute" && (node.name === "onchange" || node.name === "onclick")) {
      // The compiler node discriminant identifies a Svelte attribute here.
      const attribute = node as unknown as AST.Attribute;
      const value = attribute.value;
      if (value === true || Array.isArray(value) || value.type !== "ExpressionTag") throw new Error("Expected an expression handler");
      const expression = value.expression;
      if (!("start" in expression) || typeof expression.start !== "number" || !("end" in expression) || typeof expression.end !== "number") throw new Error("Expected source positions");
      handlers[node.name] = source.slice(expression.start, expression.end);
    }
    for (const child of Object.values(node)) {
      if (Array.isArray(child)) child.forEach(visit);
      else if (child && typeof child === "object") visit(child);
    }
  }
  visit(parse(source, { modern: true }));
  expect(Object.keys(handlers).sort()).toEqual(["onchange", "onclick"]);
  const script = source.slice(source.indexOf("  let {"), source.indexOf("</script>")).replace("$props()", "seed");
  const code = `
    export function mount(seed) {
      let api;
      const dispose = $effect.root(() => {
        ${script}
        api = {
          save(key, event) { const field = fields.find(field => field.key === key); (${handlers.onchange})(event); },
          reset(key) { const field = fields.find(field => field.key === key); (${handlers.onclick})(); },
          snapshot() { return { fields, metadata, verified }; }
        };
      });
      return { api, dispose };
    }
  `;
  const javascript = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  const internal = new URL("../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const compiled = compileModule(javascript, { filename: "context-settings.svelte.js", generate: "client", dev: false }).js.code;
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte\/internal\/client['"]/g, JSON.stringify(internal))).toString("base64")}`);
  return module.mount(seed);
}

async function settingsRenderer() {
  const metrics = import.meta.resolve("@melonsmasher/noli-presentation/metrics");
  const url = await serverComponent(new URL("./components/gateway/ContextControls.svelte", import.meta.url), [
    ...await primitiveImports(),
    [/['"]@melonsmasher\/noli-presentation\/metrics['"]/g, JSON.stringify(metrics)],
  ]);
  // The compiled component is a runtime data: URL; no static import can name it.
  return (await import(url)).default;
}

function settingsSeed(fleet: boolean, enabled?: boolean, extendedContext?: boolean) {
  return {
    policy: { auto_compaction: enabled, extended_context: extendedContext }, fleetPolicy: { auto_compaction: false, extended_context: false }, fleet,
    overridden: new Set(fleet ? [] : ["auto_compaction", "extended_context"]), disabled: () => false,
    onsave: async (_field: string, _enabled: boolean) => {}, onreset: async (_field: string) => {},
  };
}

for (const fleet of [true, false]) for (const field of ["auto_compaction", "extended_context"]) {
  test(`${field} switch saves only its policy field at ${fleet ? "fleet" : "machine"} scope`, async () => {
    const saves: { field: string; enabled: boolean }[] = [], resets: string[] = [];
    const mounted = await settingsHarness({ ...settingsSeed(fleet),
      onsave: async (field: string, enabled: boolean) => { saves.push({ field, enabled }); },
      onreset: async (field: string) => { resets.push(field); },
    });
    try {
      mounted.api.save(field, { currentTarget: { checked: false } });
      mounted.api.save(field, { currentTarget: { checked: true } });
      expect(saves).toEqual([{ field, enabled: false }, { field, enabled: true }]);
      mounted.api.reset(field);
      expect(resets).toEqual([field]);
    } finally { mounted.dispose(); }
  });
}

test("context settings have independent switches, native defaults, and machine inheritance", async () => {
  const component = await settingsRenderer();
  const shared = render(component, { props: settingsSeed(true) }).body;
  expect(shared.match(/role="switch"/g)).toHaveLength(2);
  expect(shared).toMatch(/aria-label="Auto-compaction" checked/);
  expect(shared).not.toMatch(/aria-label="Extended context" checked/);
  expect(shared).toContain("All machines");
  expect(shared).toContain("Premium long-context pricing may apply.");
  const overridden = render(component, { props: settingsSeed(false, false, true) }).body;
  expect(overridden.match(/Machine override/g)).toHaveLength(2);
  expect(overridden.match(/Use All machines/g)).toHaveLength(2);
  expect(overridden).not.toMatch(/aria-label="Auto-compaction" checked/);
  expect(overridden).toMatch(/aria-label="Extended context" checked/);
  for (const field of ["auto_compaction", "extended_context"]) {
    const inherited = render(component, { props: { ...settingsSeed(false, false, true), overridden: new Set([field]) } }).body;
    expect(inherited.match(/Follows All machines/g)).toHaveLength(1);
    expect(inherited.match(/Use All machines/g)).toHaveLength(1);
    expect(inherited).toContain(`data-field="${field}"`);
  }
  const inherited = render(component, { props: { ...settingsSeed(false), overridden: new Set() } }).body;
  expect(inherited.match(/Follows All machines/g)).toHaveLength(2);
  expect(inherited).not.toContain("Use All machines");
});

for (const [pricing, above_tokens, label] of [
  ["tiered", 100000, "Standard pricing up to 100K input tokens"],
  ["flat", null, "No published context premium"],
  ["unknown", null, "Context pricing unknown"],
  ["tiered", null, "Context pricing unknown"],
] as const) {
  test(`model pricing ${pricing}/${above_tokens} is read-only`, async () => {
    const component = await settingsRenderer();
    const html = render(component, { props: { ...settingsSeed(false), model: { id: "noli-model", name: "Model", context_pricing: { pricing, above_tokens } } } }).body;
    expect(html).toContain(label);
    expect(html).not.toContain('role="switch"');
    expect(html).not.toContain("<select");
    expect(html).not.toContain("<button");
  });
}

test("native auto-compaction marker accepts decimal tokens or none", async () => {
  const source = await readFile(new URL("./components/SessionStatistics.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  const contextLimit = $derived.by(() => {");
  const end = source.indexOf("\n  });", start);
  expect(start).toBeGreaterThan(0);
  expect(end).toBeGreaterThan(start);
  const body = source.slice(start + "  const contextLimit = $derived.by(() => {".length, end);
  const parseLimit = new Function("chips", "context", "childSelected", body);
  const context = { window: 100000 };
  const chips = (text: string) => [{ key: "noli.context-limit", text }];
  expect(parseLimit(chips("83000"), context, false)).toEqual({ tokens: 83000, percent: 83 });
  for (const text of ["none", "", "0", "-1", "NaN", "Infinity", "8e4", "83000.5", "prefix:83000", " 83000 "]) {
    expect(parseLimit(chips(text), context, false)).toBeNull();
  }
  expect(parseLimit([], context, false)).toBeNull();
  expect(parseLimit(chips("83000"), context, true)).toBeNull();
  expect(parseLimit(chips("83000"), null, false)).toBeNull();
});
