import { expect, test } from "bun:test";
import { compile, compileModule } from "svelte/compiler";
import { render } from "svelte/server";
import { readFile } from "node:fs/promises";
import type { ForgeOrigin, ForgePublicRegistration, PreferenceEdit, PreferenceScope, PreferencesSnapshot } from "@melonsmasher/noli-contracts";

/** Fleet with an authorized settings-sync group, Fleet without one, and one machine. */
type Scope = "fleet" | "fleet-without-group" | "machine";
interface Provider { name: string; origin: ForgeOrigin; builtIn: ForgePublicRegistration | null; clientId: string }
const origin = (provider: "github" | "gitlab", web_base: string): ForgeOrigin => ({ id: web_base, web_base, provider, rest_base: `${web_base}/api`, graphql_base: null, revision: 1, ca_policy: null });
const providers: Provider[] = [
  { name: "GitHub.com", origin: origin("github", "https://github.com"), builtIn: { provider: "github", client_id: "Iv23-noli" }, clientId: "Iv23-replacement.app" },
  { name: "GitLab.com", origin: origin("gitlab", "https://gitlab.com"), builtIn: { provider: "gitlab", client_id: "noli-gitlab", redirect_uri: "http://127.0.0.1:48901/oauth/gitlab/callback" }, clientId: "gitlab-replacement-app" },
  { name: "GitHub Enterprise", origin: origin("github", "https://github.example.com"), builtIn: null, clientId: "Iv23-enterprise.app" },
  { name: "self-managed GitLab", origin: origin("gitlab", "https://git.example.com"), builtIn: null, clientId: "self-managed-app" },
];

function fixture(provider: Provider, scope: Scope) {
  const value = { field: "forge_registration" as const, value: provider.builtIn };
  const preferences: PreferencesSnapshot = {
    revision: "4", pending: false,
    // Built-in origins always publish an entry; a new deployment has none until saved.
    entries: provider.builtIn ? [{ key: { field: "forge_registration", origin: provider.origin.id }, candidates: [], conflict: false, default_value: value, effective: value, source: "default" }] : [],
    sync: { group_id: scope === "fleet" ? "fleet" : null, peers: [], conflicts: [] },
  };
  return { preferences, scope: { target: scope === "machine" ? "local" : "all", fleet: scope !== "machine", busy: false, preferenceScope: scope === "machine" ? "this_machine" : "fleet" } };
}

/** The component's real rune script; only the store, scope and DOM boundary are replaced. */
async function harness(provider: Provider, scope: Scope) {
  const source = await readFile(new URL("../ForgeRegistrationSettings.svelte", import.meta.url), "utf8");
  const props = source.indexOf("  let { origin, machineId, setup");
  expect(props).toBeGreaterThan(0);
  const script = source.slice(source.indexOf("\n", props) + 1, source.indexOf("</script>"));
  const code = `
    import { untrack } from "svelte";
    export function mount(fixture, origin, setup, apply) {
      let api;
      const dispose = $effect.root(() => {
        const machineId = "local", onsaved = undefined, onbusy = undefined;
        const scope = $state(fixture.scope);
        const store = $state({
          preferences: { local: fixture.preferences }, servers: { local: { generation: 1, info: { server_id: "server" } } },
          isConnected() { return true; }, preferencesCurrent() { return true; }, watchPreferences() { return () => {}; }, machineLabel() { return "This Mac"; }, openLink() {},
          applyPreferences(machine, scope, edits, context, current) { return apply(machine, scope, edits, current); },
        });
        ${script}
        api = { type(value) { clientId = value; }, save, state() { return { unavailable, clientId, notice, error }; } };
      });
      return { api: () => api, dispose };
    }
  `;
  const javascript = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const compiled = compileModule(javascript, { filename: "forge-registration.svelte.js", generate: "client", dev: false }).js.code;
  const internal = new URL("../../../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  // The compiled rune module must share the client runtime; Bun's default Svelte entry is server-only.
  const { flush } = await import(internal);
  // The tested script is compiled at runtime; its data URL cannot be a static import.
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const saves: { machine: string; scope: PreferenceScope; edits: PreferenceEdit[] }[] = [];
  const mounted = module.mount(fixture(provider, scope), provider.origin, !provider.builtIn, async (machine: string, scope: PreferenceScope, edits: PreferenceEdit[], current: () => boolean) => {
    saves.push({ machine, scope, edits });
    return current() ? "ok" : null;
  });
  const settle = async () => { for (let step = 0; step < 16; step++) { await Promise.resolve(); flush(); } };
  flush(); await settle();
  return { api: mounted.api(), dispose: mounted.dispose, saves, settle };
}

/** Server-renders the real component markup, so the Client ID input's disabled state is the template's. */
async function markup(provider: Provider, scope: Scope): Promise<string> {
  const source = await readFile(new URL("../ForgeRegistrationSettings.svelte", import.meta.url), "utf8");
  const component = source
    .replace(/^\s*import \{ store \} from .*;$/m, "  const { store, settingsScope: scope } = globalThis.__registrationFixture;")
    .replace(/^\s*import \{ settingsScope as scope \} from .*;$/m, "");
  const compiled = compile(component, { filename: "ForgeRegistrationSettings.svelte", generate: "server", dev: false }).js.code;
  const runtime = (path: string) => new URL(`../../../../../node_modules/svelte/src/${path}`, import.meta.url).href;
  // The component is compiled at runtime; its data URL cannot be a static import.
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte\/internal\/server['"]/g, JSON.stringify(runtime("internal/server/index.js"))).replace(/['"]svelte['"]/g, JSON.stringify(runtime("index-server.js")))).toString("base64")}`);
  const { preferences, scope: settingsScope } = fixture(provider, scope);
  Reflect.set(globalThis, "__registrationFixture", {
    settingsScope,
    store: { preferences: { local: preferences }, servers: { local: { generation: 1, info: { server_id: "server" } } }, isConnected: () => true, preferencesCurrent: () => true, watchPreferences: () => () => {}, machineLabel: () => "This Mac", openLink() {} },
  });
  try { return render(module.default, { props: { origin: provider.origin, machineId: "local", setup: !provider.builtIn } }).body; }
  finally { Reflect.deleteProperty(globalThis, "__registrationFixture"); }
}

for (const provider of providers) {
  for (const scope of ["fleet-without-group", "fleet", "machine"] as const) {
    test(`${provider.name} sign-in app Client ID accepts typing and saves in ${scope} scope`, async () => {
      const html = await markup(provider, scope);
      const input = html.match(/<label[^>]*>Client ID<input[^>]*>/)?.[0];
      expect(input).toBeDefined();
      expect(input).not.toContain("disabled");
      expect(html.includes('role="note"')).toBe(scope === "fleet-without-group");

      const h = await harness(provider, scope);
      try {
        expect(h.api.state().unavailable).toBe(false);
        h.api.type(provider.clientId);
        expect(h.api.state().clientId).toBe(provider.clientId);
        h.api.save(); await h.settle();
        const registration: ForgePublicRegistration = provider.origin.provider === "github"
          ? { provider: "github", client_id: provider.clientId }
          : { provider: "gitlab", client_id: provider.clientId, redirect_uri: provider.builtIn?.provider === "gitlab" ? provider.builtIn.redirect_uri : "http://127.0.0.1:48901/callback" };
        // Fleet preferences need a settings-sync group; without one the signing machine keeps the app.
        expect(h.saves).toEqual([{ machine: "local", scope: scope === "fleet" ? "fleet" : "this_machine", edits: [{ key: { field: "forge_registration", origin: provider.origin.id }, change: { mode: "set", value: { field: "forge_registration", value: registration } } }] }]);
        expect(h.api.state().error).toBe("");
        expect(h.api.state().notice).toBe(scope === "fleet-without-group" ? "Sign-in app saved on This Mac." : "Sign-in app saved.");
      } finally { h.dispose(); }
    });
  }
}
