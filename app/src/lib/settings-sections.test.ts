import { expect, test } from "bun:test";
import { compileModule } from "svelte/compiler";
import { readFile } from "node:fs/promises";
test("native Git and task subsets retain advanced controls without duplicate general editors", async () => {
  const source = await readFile(new URL("./components/settings/native/NativeSettings.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  const controller = new NativeSettingsController();");
  const end = source.indexOf("</script>", start);
  if (start < 0 || end < start) throw new Error("Native settings script boundary missing");
  const code = `
    import { filterSettings, isModelSetting } from ${JSON.stringify(new URL("./native-settings.ts", import.meta.url).href)};
    export function mount(entries) {
      let api;
      const dispose = $effect.root(() => {
        let subset = $state(null);
        const profile = "default", page = "advanced";
        const settingsScope = { machineId: "local" };
        const store = { machine() { return { machine: { transport: { kind: "local" } } }; } };
        class NativeSettingsController {
          snapshot = { settings: entries }; machineId = "local"; profile = "default";
          load() { return Promise.resolve(); }
        }
        ${source.slice(start, end)}
        api = { select(value) { subset = value; }, keys() { return visibleSettings.map(setting => setting.key); } };
      });
      return { api: () => api, dispose };
    }
  `;
  const js = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const compiled = compileModule(js, { filename: "native-settings-subsets.svelte.js", generate: "client", dev: false }).js.code;
  // Match the generated rune runtime; the test module URL is generated from the current component.
  const internal = new URL("../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const { flush } = await import(internal);
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const keys = ["git.enabled", "bash.gitGuard", "commit.cacheEnabled", "task.isolation.commits", "task.maxConcurrency", "task.agentModelOverrides", "github.enabled", "github.cache.softTtlSec", "editor.showLineNumbers"];
  const mounted = module.mount(keys.map(key => ({ key, label: key, description: "", category: "behavior", common: false, value_type: "object", value: {} })));
  try {
    flush();
    expect(mounted.api().keys()).toEqual(["editor.showLineNumbers"]);
    mounted.api().select("git"); flush();
    expect(mounted.api().keys()).toEqual(keys.slice(0, 4));
    mounted.api().select("tasks"); flush();
    expect(mounted.api().keys()).toEqual(keys.slice(4, 6));
    mounted.api().select(null); flush();
    expect(mounted.api().keys()).toEqual(["editor.showLineNumbers"]);
  } finally { mounted.dispose(); }
});
