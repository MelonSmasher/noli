import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile, compileModule } from "svelte/compiler";
import { render } from "svelte/server";
import type { AccountView, KeyCheck, LoginOption, LoginProvider, LoginView, ProviderKind } from "@melonsmasher/noli-contracts";

const settingsFile = new URL("./GatewaySettings.svelte", import.meta.url);
const dialogFile = new URL("../gateway/AddAccountDialog.svelte", import.meta.url);
const moduleUrl = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
const nativeOptions: LoginOption[] = [
  { provider: "claude", label: "Claude", method: { method: "browser" } },
  { provider: "codex", label: "OpenAI", method: { method: "code" } },
];
const retiredLogins = ["codex_device", "gemini_cli", "antigravity", "cursor", "kimi", "kimi_ai", "xai", "meta", "devin"] as LoginProvider[];
const options = [...nativeOptions, ...retiredLogins.map(provider => ({ provider, label: provider, method: { method: "browser" as const } }))];
const started = (phase: LoginView["phase"] = { phase: "starting" }): LoginView => ({ login_id: "native-login", provider_label: "Codex", phase, started_ms: 1, updated_ms: 2 });
const account = (id: string, provider: ProviderKind, kind: AccountView["kind"] = "subscription"): AccountView => ({
  id, provider, provider_label: provider, label: id, kind, plan: `Plan for ${id}`, enabled: true, order: 0,
  weight: 1, models: [], synced: { kind: "everywhere" }, status: { status: "needs_sign_in", message: "Expired" }, quota: [],
} as unknown as AccountView);

/** Exercise the actual component's rune state and actions, without a DOM or native calls. */
async function dialogHarness(result: LoginView = started(), controls: { start?: () => Promise<LoginView>; cancel?: () => Promise<null>; input?: () => Promise<null>; reconnect?: AccountView } = {}) {
  const source = await readFile(dialogFile, "utf8");
  const script = source.match(/<script lang="ts">([\s\S]*?)<\/script>/)![1]!
    .replace(/^\s*import .*;\s*$/gm, "")
    .replace(/^\s*let \{ machineId, onclose[^\n]*\$props\(\);\s*$/m, "");
  const code = `
    import { untrack } from "svelte";
    export function mount(seed, call, openLink) {
      let api;
      const dispose = $effect.root(() => {
        const state = $state(seed);
        const machineId = $derived(state.machineId);
        const reconnectAccount = state.reconnectAccount;
        const onclose = value => { state.closed = value; state.closeCount++; };
        const chooseMachine = false, onruntime = () => {};
        const store = { settingsSection: 'models', machines: [] };
        const toasts = { push(value) { state.toasts.push(value); } };
        const validEndpoint = value => value.startsWith('http://') || value.startsWith('https://');
        const gateways = new Map();
        const gatewayFor = id => {
          if (!gateways.has(id)) gateways.set(id, {
            get logins() { return state.logins[id] ?? {}; }, watch() { return () => {}; },
            call: request => call(request, id),
          });
          return gateways.get(id);
        };
        ${script}
        api = {
          signIn, cancelSignIn, close, save, runCheck, submitAuthorizationCode,
          snapshot() { return { login, phase, handoff, signIns, works, error, authorizationCode, submittingCode, toasts: state.toasts, closed: state.closed, closeCount: state.closeCount }; },
          teardownState() { return { hasAttempt: attempt !== null, loginId, startedLogin, authorizationCode, toasts: state.toasts }; },
          code(value) { authorizationCode = value; },
          progress(value, origin = state.machineId) { state.logins = { ...state.logins, [origin]: { ...state.logins[origin], [value.login_id]: value } }; },
          machine(value) { state.machineId = value; },
          key(value) { key = value; }, label(value) { accountLabel = value; }, workspace(value) { workspace = value; },
          sharing(value) { sync = value; },
          open() { return handoff ? launchBrowser(handoff.url) : Promise.resolve(); },
        };
      });
      return { api: () => api, dispose };
    }
  `;
  const javascript = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const internal = new URL("../../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const compiled = compileModule(javascript, { filename: "gateway-native.svelte.js", generate: "client", dev: false }).js.code;
  const { flush } = await import(internal);
  const component = await import(moduleUrl(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))));
  const calls: Record<string, unknown>[] = [], originCalls: { machine: string; request: Record<string, unknown> }[] = [], opened: string[] = [];
  let keyResult: KeyCheck | null = null;
  const mounted = component.mount({ machineId: 'one', reconnectAccount: controls.reconnect ?? null, logins: {}, closed: null, closeCount: 0, toasts: [] }, async (request: Record<string, unknown>, machine: string) => {
    calls.push(request); originCalls.push({ machine, request });
    if (request.op === "login.providers") return options;
    if (request.op === "fleet.grants") return [];
    if (request.op === "login.start") return controls.start ? controls.start() : result;
    if (request.op === "login.cancel") return controls.cancel ? controls.cancel() : null;
    if (request.op === "login.input") return controls.input ? controls.input() : null;
    if (request.op === "keys.check") return keyResult;
    if (request.op === "keys.add") return account("new-metered", request.provider as ProviderKind, "api_key");
    return null;
  }, async (url: string) => { opened.push(url); });
  const settle = async () => { for (let step = 0; step < 8; step++) { await Promise.resolve(); flush(); } };
  flush(); await settle();
  return { api: mounted.api(), dispose: mounted.dispose, calls, originCalls, opened, settle, check(value: KeyCheck) { keyResult = value; } };
}

test("adversarial sign-in acknowledges the click before start resolves and fences double submission", async () => {
  const pending = Promise.withResolvers<LoginView>();
  const mounted = await dialogHarness(started(), { start: () => pending.promise });
  try {
    const first = mounted.api.signIn("codex"), duplicate = mounted.api.signIn("codex");
    await mounted.settle();
    expect(mounted.api.snapshot().phase).toBe("starting");
    expect(mounted.calls.filter(call => call.op === "login.start")).toHaveLength(1);
    pending.resolve(started()); await Promise.all([first, duplicate]);
  } finally { pending.resolve(started()); mounted.dispose(); }
});

for (const teardown of ["close", "unmount", "machine switch"] as const) {
  test(`adversarial ${teardown} before start acknowledgement cancels the late login on its original machine`, async () => {
    const pending = Promise.withResolvers<LoginView>();
    const mounted = await dialogHarness(started(), { start: () => pending.promise });
    try {
      const start = mounted.api.signIn("claude");
      if (teardown === "close") mounted.api.close();
      else if (teardown === "unmount") mounted.dispose();
      else mounted.api.machine("two");
      await mounted.settle();
      pending.resolve(started()); await start; await mounted.settle();
      expect(mounted.originCalls.filter(call => call.request.op === "login.cancel")).toEqual([
        { machine: "one", request: { op: "login.cancel", login_id: "native-login" } },
      ]);
      expect(mounted.api.teardownState()).toMatchObject({ hasAttempt: false, loginId: null, startedLogin: null });
    } finally { pending.resolve(started()); if (teardown !== "unmount") mounted.dispose(); }
  });
}

test("adversarial cancellation after machine switch never targets the selected replacement server", async () => {
  const mounted = await dialogHarness();
  try {
    await mounted.api.signIn("codex"); mounted.api.machine("two"); await mounted.settle();
    await mounted.api.cancelSignIn(); await mounted.settle();
    expect(mounted.originCalls.filter(call => call.request.op === "login.cancel")).toEqual([
      { machine: "one", request: { op: "login.cancel", login_id: "native-login" } },
    ]);
  } finally { mounted.dispose(); }
});

test("adversarial failed cancellation stays visible and retains a retryable attempt", async () => {
  let attempts = 0;
  const mounted = await dialogHarness(started(), { cancel: async () => { if (++attempts === 1) throw new Error("Synthetic machine unavailable"); return null; } });
  try {
    await mounted.api.signIn("codex"); await mounted.api.cancelSignIn(); await mounted.settle();
    expect(mounted.api.snapshot().error).toContain("Synthetic machine unavailable");
    expect(mounted.api.snapshot().login?.login_id).toBe("native-login");
    await mounted.api.cancelSignIn(); await mounted.settle();
    expect(attempts).toBe(2);
    expect(mounted.api.snapshot().login).toBeNull();
  } finally { mounted.dispose(); }
});

test("adversarial reconnect preserves the saved account identity instead of adding another account", async () => {
  const saved = account("existing-work-account", "anthropic");
  const mounted = await dialogHarness(started(), { reconnect: saved });
  try {
    await mounted.api.signIn("claude");
    expect(mounted.calls.find(call => call.op === "login.start")?.reconnect_account).toBe(saved.id);
  } finally { mounted.dispose(); }
});

test("only official native methods can start sign-in, without overwriting existing accounts", async () => {
  const mounted = await dialogHarness();
  try {
    expect(mounted.api.snapshot().signIns.map((option: LoginOption) => option.provider)).toEqual(["claude", "codex"]);
    for (const provider of retiredLogins) await mounted.api.signIn(provider);
    expect(mounted.calls.filter(call => call.op === "login.start")).toEqual([]);
    mounted.api.sharing("fleet");
    await mounted.api.signIn("codex"); await mounted.settle();
    expect(mounted.calls.filter(call => call.op === "login.start")).toEqual([
      { op: "login.start", provider: "codex", reconnect_account: null, sync: "fleet" },
    ]);
    expect(mounted.api.snapshot().phase).toBe("starting");
    expect(mounted.opened).toEqual([]);
  } finally { mounted.dispose(); }
});

test("asynchronous device progress retains the challenge and never opens a browser silently", async () => {
  const mounted = await dialogHarness();
  try {
    await mounted.api.signIn("codex");
    mounted.api.progress(started({ phase: "open_browser", url: "https://example.invalid/device", code: "TEST-CODE" }));
    await mounted.settle();
    expect(mounted.api.snapshot().handoff).toMatchObject({ url: "https://example.invalid/device", code: "TEST-CODE" });
    expect(mounted.opened).toEqual([]);
    mounted.api.progress(started({ phase: "waiting_for_approval" })); await mounted.settle();
    expect(mounted.api.snapshot().handoff.code).toBe("TEST-CODE");
    await mounted.api.open();
    expect(mounted.opened).toEqual(["https://example.invalid/device"]);
    await mounted.api.cancelSignIn(); await mounted.settle();
    expect(mounted.calls.at(-1)).toEqual({ op: "login.cancel", login_id: "native-login" });
    expect(mounted.api.snapshot().handoff).toBeNull();
    expect(mounted.api.snapshot().login).toBeNull();
  } finally { mounted.dispose(); }
});

test("an immediate native browser challenge also waits for a user action", async () => {
  const mounted = await dialogHarness(started({ phase: "open_browser", url: "https://example.invalid/authorize", code: null }));
  try {
    await mounted.api.signIn("claude"); await mounted.settle();
    expect(mounted.api.snapshot().handoff.url).toBe("https://example.invalid/authorize");
    expect(mounted.opened).toEqual([]);
    await mounted.api.open();
    expect(mounted.opened).toEqual(["https://example.invalid/authorize"]);
  } finally { mounted.dispose(); }
});

const works = (provider: ProviderKind): KeyCheck => ({ provider, provider_label: provider, detected: "checked", result: { result: "works", models: 2, examples: [], suggested_label: "Metered account" } });
test("metered API keys retain labels and sharing while retired plan-key accounts cannot be added", async () => {
  const mounted = await dialogHarness();
  try {
    mounted.api.key("synthetic-metered-key"); mounted.api.label("Independent work account"); mounted.api.sharing("this_machine");
    for (const provider of ["cursor", "meta", "devin", "opencode_go"] as ProviderKind[]) {
      mounted.check(works(provider)); await mounted.api.runCheck(provider); await mounted.settle();
      expect(mounted.api.snapshot().works).toBeNull();
      await mounted.api.save();
    }
    expect(mounted.calls.some(call => call.op === "keys.add")).toBe(false);
    mounted.check(works("kimi")); await mounted.api.runCheck("kimi"); await mounted.settle();
    await mounted.api.save();
    expect(mounted.calls.find(call => call.op === "keys.add")).toEqual({ op: "keys.add", secret: "synthetic-metered-key", provider: "kimi", label: "Independent work account", base_url: null, workspace_id: null, sync: "this_machine" });
  } finally { mounted.dispose(); }
});

test("an organization-scoped Anthropic key saves only the workspace its check proved", async () => {
  const mounted = await dialogHarness();
  try {
    mounted.api.key("sk-ant-api03-synthetic"); mounted.api.workspace(" wrkspc_01Checked "); mounted.api.sharing("this_machine");
    mounted.check(works("anthropic")); await mounted.api.runCheck(null); await mounted.settle();
    expect(mounted.calls.find(call => call.op === "keys.check")).toMatchObject({ secret: "sk-ant-api03-synthetic", workspace_id: "wrkspc_01Checked" });
    expect(mounted.api.snapshot().works).not.toBeNull();
    // A different workspace is unproven until it is checked again.
    mounted.api.workspace("wrkspc_01Other"); await mounted.settle();
    expect(mounted.api.snapshot().works).toBeNull();
    await mounted.api.save();
    expect(mounted.calls.some(call => call.op === "keys.add")).toBe(false);
    await mounted.api.runCheck(null); await mounted.settle();
    await mounted.api.save();
    expect(mounted.calls.find(call => call.op === "keys.add")).toMatchObject({ provider: "anthropic", workspace_id: "wrkspc_01Other", base_url: null });
  } finally { mounted.dispose(); }
});

/** Render production markup; only unrelated subpanels and host boundaries are replaced. */
async function settingsRenderer() {
  const fixtureUrl = moduleUrl(`
    export const fixture = {};
    export const THIS_DEVICE = 'one';
    export const gatewayFor = () => fixture.gateway;
    export const store = { isConnected: () => true, machineLabel: () => 'Work Mac', settingsSection: 'models',
      machines: [{ machine: { id: 'one' }, state: { state: 'connected' } }], settings: {},
      get servers() { return { one: { settingsReady: true, infoReady: true, info: { model_catalogs: { default: { models: fixture.pickerCatalog } } } } }; }
    };
    export const settingsScope = { machineId: 'one', fleet: true, connectedIds: ['one'], label: 'Work Mac', settings: null };
  `);
  const fixtureModule = await import(fixtureUrl);
  const empty = moduleUrl(compile("", { generate: "server" }).js.code.replace(/from ['"]svelte\/internal\/server['"]/g, `from ${JSON.stringify(import.meta.resolve("svelte/internal/server"))}`));
  const stubs: Record<string, string> = {
    "svelte": import.meta.resolve("svelte"), "svelte/internal/server": import.meta.resolve("svelte/internal/server"),
    "$lib/gateway.svelte": fixtureUrl, "$lib/store.svelte": fixtureUrl, "$lib/settings-scope.svelte": fixtureUrl,
    "$lib/settings-navigation.svelte": moduleUrl("export const openSetting = () => {}; export const providerRulesRequest = { target: null };"),
    "$lib/api": moduleUrl("export class UiError extends Error {} export const openLink = () => { throw new Error('Unexpected native call'); };"),
    "$lib/toasts.svelte": moduleUrl("export const toasts = { push() { throw new Error('Unexpected render side effect'); } };"),
    "$lib/styled-select": moduleUrl("export const styledSelect = () => {};"),
    "$lib/modelPreferences.svelte": new URL("../../modelPreferences.svelte.ts", import.meta.url).href,
    "$lib/model-roles": moduleUrl("export const MODEL_ROLES = [];"), "$lib/roving": moduleUrl("export const roving = () => {};"),
    "$lib/rate-limit": new URL("../../rate-limit.ts", import.meta.url).href,
    "$lib/format": new URL("../../format.ts", import.meta.url).href,
    "$lib/endpoint": new URL("../../endpoint.ts", import.meta.url).href,
    "@melonsmasher/noli-presentation/metrics": import.meta.resolve("@melonsmasher/noli-presentation/metrics"),
    "@melonsmasher/noli-presentation/brand": import.meta.resolve("@melonsmasher/noli-presentation/brand"),
    "../gateway/policy-form": new URL("../gateway/policy-form.ts", import.meta.url).href,
  };
  const cache = new Map<string, string>();
  async function component(file: URL, source?: string): Promise<string> {
    if (source == null && cache.has(file.href)) return cache.get(file.href)!;
    const compiled = compile(source ?? await readFile(file, "utf8"), { filename: file.pathname, generate: "server", dev: false }).js.code;
    const imports = new Map<string, string>();
    for (const [, specifier] of compiled.matchAll(/\bfrom\s*["']([^"']+)["']/g)) {
      if (imports.has(specifier!)) continue;
      if (stubs[specifier!]) imports.set(specifier!, stubs[specifier!]!);
      else if (specifier!.endsWith(".svelte")) {
        const primitive = /(?:Settings(?:Section|Group|Row|Empty|Loading|Notice)|StatusChip)\.svelte$/.test(specifier!);
        if (specifier!.endsWith("ProviderMark.svelte")) imports.set(specifier!, await component(new URL(specifier!, file), `<script module>export const accountPlanLabel = plan => plan;</script><script>let { label } = $props();</script><span>{label ?? ''}</span>`));
        else imports.set(specifier!, primitive ? await component(new URL(specifier!, file)) : empty);
      } else throw new Error(`Unresolved native settings test import: ${specifier}`);
    }
    const url = moduleUrl(compiled.replace(/\bfrom\s*(["'])([^"']+)\1/g, (_match, _quote, specifier) => `from ${JSON.stringify(imports.get(specifier))}`));
    if (source == null) cache.set(file.href, url);
    return url;
  }
  let source = await readFile(settingsFile, "utf8");
  source = source.replace("{ gatewayFor }", "{ gatewayFor, fixture }")
    .replace('let selectedProvider = $state<ProviderKind | null>(null);', 'let selectedProvider = $state<ProviderKind | null>(fixture.provider ?? null);')
    .replace('let document = $state<PolicyView | null>(null);', 'let document = $state<PolicyView | null>(fixture.document ?? null);')
    .replace('let documentKey = $state("");', 'let documentKey = $state(targetKey);')
    .replace('let catalog = $state<ModelView[]>([]);', 'let catalog = $state<ModelView[]>(fixture.catalog ?? []);')
    .replace('let catalogKey = $state("");', 'let catalogKey = $state(targetKey);')
    .replace('let providerPage = $state<"accounts" | "models">("accounts");', 'let providerPage = $state<"accounts" | "models">(fixture.providerPage ?? "accounts");')
    .replace('let expandedModel = $state<string | null>(null);', 'let expandedModel = $state<string | null>(fixture.expandedModel ?? null);')
    .replace('let filter = $state("all");', 'let filter = $state(fixture.filter ?? "all");');
  const settings = (await import(await component(settingsFile, source))).default;
  let dialogSource = await readFile(dialogFile, "utf8");
  dialogSource = dialogSource.replace("{ gatewayFor, type MachineGateway }", "{ gatewayFor, fixture, type MachineGateway }")
    .replace('let options = $state<LoginOption[] | null>(null);', 'let options = $state<LoginOption[] | null>(fixture.options);')
    .replace('let grants = $state<FleetGrantView[] | null>(null);', 'let grants = $state<FleetGrantView[] | null>([]);')
    .replace('let grantsTarget = $state.raw<MachineGateway | null>(null);', 'let grantsTarget = $state.raw<MachineGateway | null>(gateway);')
    .replace('let check = $state<KeyCheck | null>(null);', 'let check = $state<KeyCheck | null>(fixture.check ?? null);')
    .replace('let loginId = $state<string | null>(null);', 'let loginId = $state<string | null>(fixture.login?.login_id ?? null);')
    .replace('let startedLogin = $state<LoginView | null>(null);', 'let startedLogin = $state<LoginView | null>(fixture.login ?? null);');
  const dialog = (await import(await component(dialogFile, dialogSource))).default;
  return (kind: "settings" | "dialog", accounts: AccountView[], extra: Record<string, unknown> = {}) => {
    Object.assign(fixtureModule.fixture, { gateway: { accounts, logins: {}, policy: null }, provider: null, options, check: null, login: null, document: null, catalog: [], pickerCatalog: [], filter: "all", providerPage: "accounts" }, extra);
    return render(kind === "settings" ? settings : dialog, { props: { machineId: "one", mode: "providers", onclose() {}, onruntime() {} } }).body;
  };
}
const renderer = settingsRenderer();
const buttons = (html: string) => [...html.matchAll(/<button\b[^>]*>([\s\S]*?)<\/button>/g)].map(([, body]) => body!.replace(/<[^>]*>/g, "").trim());

test("rendered account setup offers only native actions and metered provider choices", async () => {
  const html = (await renderer)("dialog", [], { check: { provider: null, provider_label: null, detected: "checked", result: { result: "needs_provider", choices: ["anthropic", "open_ai", "gemini", "xai", "kimi", "meta", "devin", "cursor", "opencode_go", "opencode", "open_ai_compatible"] } } });
  expect(buttons(html)).toEqual(expect.arrayContaining([expect.stringMatching(/^Claude CodeReady on /), expect.stringMatching(/^CodexReady on /), "Anthropic", "OpenAI", "Google Gemini / Vertex", "xAI", "Moonshot", "OpenCode Zen", "Other (OpenAI-compatible)"]));
  for (const label of ["Meta", "Devin", "Cursor", "OpenCode Go", "Use a code instead", "Use kimi.ai instead"]) expect(buttons(html)).not.toContain(label);
});

test("missing native runtime explains recovery through explicit machine update controls", async () => {
  const html = (await renderer)("dialog", [], { options: [{ ...nativeOptions[0], method: { method: "unsupported", why: "Claude Code is not installed" } }, nativeOptions[1]] });
  expect(buttons(html).some(label => label.startsWith("CodexReady on"))).toBe(true);
  expect(buttons(html)).toContain("Open Claude Code runtime");
  expect(html).toContain("Claude Code is not installed");
});

test("three Claude and two OpenAI accounts preserve independent identities and controls", async () => {
  const accounts = [account("Claude personal", "anthropic"), account("Claude work", "anthropic"), account("Claude spare", "anthropic"), account("OpenAI personal", "open_ai"), account("OpenAI work", "open_ai")];
  const renderSettings = await renderer;
  for (const provider of ["anthropic", "open_ai"]) {
    const html = renderSettings("settings", accounts, { provider });
    for (const item of accounts.filter(item => item.provider === provider)) {
      expect(html).toContain(`aria-label="Use account ${item.label}"`);
      expect(html).toContain(`aria-label="Monthly plan cost (USD) for ${item.label}"`);
    }
  }
});

test("Settings excludes native shortcuts from provider, favorite and ordering controls", async () => {
  const source = { account_id: "claude", provider: "anthropic", label: "Claude", enabled: true, available: true };
  const exact = { id: "claude-opus-5-5", name: "Claude Opus 5.5", provider_label: "Claude", context: 200000, reasoning_levels: [], modalities: ["text"], sources: [source] };
  const shortcut = { ...exact, id: "opus", name: "Opus shortcut", metadata: { visibility: "shortcut" } };
  const policy = { accounts: {}, models: {}, roles: { default: { primary: "anthropic/opus" } }, favorite_models: { opus: true, [exact.id]: true }, switch_models_when: {}, schedule: "balanced" };
  const document = { policy, fleet_policy: policy, revision: "fixture", overrides: [], conflicts: [] };
  for (const filter of ["all", "favorites"]) {
    const html = (await renderer)("settings", [account("claude", "anthropic")], { document, catalog: [shortcut, exact], pickerCatalog: [{ id: `anthropic/${exact.id}` }, { id: `anthropic/${shortcut.id}` }], filter, providerPage: "models", expandedModel: exact.id });
    expect([...html.matchAll(/data-testid="provider-model" data-model="([^"]+)"/g)].map(match => match[1])).toEqual([exact.id]);
    expect([...html.matchAll(/aria-label="Favorite ([^"]+)"/g)].map(match => match[1])).toEqual([exact.name]);
    expect([...html.matchAll(/aria-label="Move ([^"]+) (?:up|down) in device picker"/g)].map(match => match[1])).toEqual([exact.name, exact.name]);
    expect(html).toContain("1 discovered");
  }
});

test("retired subscription records remain readable without actionable account or reconnect controls", async () => {
  const renderSettings = await renderer;
  for (const provider of ["gemini", "xai", "kimi", "meta", "devin", "cursor", "opencode_go"] as ProviderKind[]) {
    const item = account(`Historical ${provider}`, provider);
    const html = renderSettings("settings", [item]);
    expect(html).toContain(item.label);
    expect(html).toContain("No longer supported");
    expect(html).not.toContain("Sign in again");
    expect(html).not.toContain(`aria-label="Use account ${item.label}"`);
    expect(html).not.toContain(`aria-label="Share ${item.label} credentials with all machines"`);
    expect(buttons(html)).not.toContain("Reconnect");
  }
});

test("adversarial saved account discovery failure remains connected with a warning and no duplicate retry", async () => {
  const saved = account("saved-native-account", "anthropic");
  const html = (await renderer)("dialog", [saved], { login: started({ phase: "done", account: saved, models: 0, warning: "Saved account. Model discovery is unavailable; refresh models to retry." } as LoginView["phase"]) });
  expect(html).toContain("Model discovery is unavailable");
  expect(buttons(html)).toContain("Done");
  expect(buttons(html)).not.toContain("Try again");
});

test("native subscription accounts offer reconnect even while renewal ambiguity leaves them ready", async () => {
  for (const status of [{ status: "ready" }, { status: "needs_sign_in", message: "Provider rejected credentials" }, { status: "problem", message: "credential_replacement_required" }] as AccountView["status"][]) {
    const saved = { ...account("retained-account", "anthropic"), status };
    const html = (await renderer)("settings", [saved]);
    expect(buttons(html)).toContain("Reconnect");
    expect(html).toContain(saved.label);
  }
});

test("adversarial only native browser progress accepting manual input offers authorization code submission", async () => {
  const renderDialog = await renderer;
  for (const accepts_input of [false, true]) {
    const html = renderDialog("dialog", [], { login: started({ phase: "open_browser", url: "https://example.invalid/native-login", code: null, accepts_input } as LoginView["phase"]) });
    expect(buttons(html).includes("Submit authorization code")).toBe(accepts_input);
    expect(html.includes('aria-label="Authorization code"')).toBe(accepts_input);
  }
});

test("adversarial failed teardown cancellation retains an original-machine retry in a visible notice", async () => {
  let failures = true;
  const mounted = await dialogHarness(started(), { cancel: async () => { if (failures) throw new Error("Synthetic disconnect"); return null; } });
  let disposed = false;
  try {
    await mounted.api.signIn("codex"); mounted.dispose(); disposed = true; await mounted.settle();
    const notices = mounted.api.teardownState().toasts;
    expect(notices).toHaveLength(1);
    expect(notices[0].message).toContain("Couldn't cancel sign-in");
    expect(notices[0].message).toContain("Synthetic disconnect");
    failures = false;
    await notices[0].action.run(); await mounted.settle();
    expect(mounted.originCalls.filter(call => call.request.op === "login.cancel")).toEqual([
      { machine: "one", request: { op: "login.cancel", login_id: "native-login" } },
      { machine: "one", request: { op: "login.cancel", login_id: "native-login" } },
    ]);
  } finally { if (!disposed) mounted.dispose(); }
});

test("adversarial manual native authorization input is opaque bounded and cleared before acknowledgement", async () => {
  const reply = Promise.withResolvers<null>();
  const challenge = started({ phase: "open_browser", url: "https://example.invalid/auth", code: null, accepts_input: true } as LoginView["phase"]);
  const mounted = await dialogHarness(challenge, { input: () => reply.promise });
  try {
    await mounted.api.signIn("claude");
    for (const invalid of ["", "   ", "x".repeat(4097), "code#state\n", "code\r#state"]) {
      mounted.api.code(invalid); await mounted.api.submitAuthorizationCode();
      expect(mounted.api.snapshot().authorizationCode).toBe("");
    }
    expect(mounted.calls.filter(call => call.op === "login.input")).toHaveLength(0);
    mounted.api.code("opaque-authorization#native-state");
    const first = mounted.api.submitAuthorizationCode();
    expect(mounted.api.snapshot().authorizationCode).toBe("");
    mounted.api.code("second-code#state"); await mounted.api.submitAuthorizationCode();
    expect(mounted.calls.filter(call => call.op === "login.input")).toEqual([{ op: "login.input", login_id: "native-login", code: "opaque-authorization#native-state" }]);
    mounted.api.machine("two"); await mounted.settle();
    expect(mounted.api.snapshot().authorizationCode).toBe("");
    reply.resolve(null); await first;
    expect(mounted.originCalls.find(call => call.request.op === "login.input")?.machine).toBe("one");
  } finally { reply.resolve(null); mounted.dispose(); }
});

test("adversarial unsupported native progress cannot submit manual authorization input", async () => {
  const mounted = await dialogHarness(started({ phase: "open_browser", url: "https://example.invalid/device", code: "DEVICE-CODE" }));
  let disposed = false;
  try {
    await mounted.api.signIn("codex"); mounted.api.code("opaque#state");
    await mounted.api.submitAuthorizationCode();
    expect(mounted.calls.filter(call => call.op === "login.input")).toHaveLength(0);
    mounted.dispose(); disposed = true;
    expect(mounted.api.teardownState().authorizationCode).toBe("");
  } finally { if (!disposed) mounted.dispose(); }
});

test("adversarial a late previous-machine acknowledgement cannot replace the new machine's attempt", async () => {
  const oldStart = Promise.withResolvers<LoginView>(), newStart = Promise.withResolvers<LoginView>();
  let starts = 0;
  const mounted = await dialogHarness(started(), { start: () => ++starts === 1 ? oldStart.promise : newStart.promise });
  try {
    const oldFlow = mounted.api.signIn("claude");
    mounted.api.machine("two");
    // A user cannot start on the replacement machine until its provider tile exists.
    for (let step = 0; step < 20 && !mounted.api.snapshot().signIns.some((option: LoginOption) => option.provider === "codex"); step++) await mounted.settle();
    await mounted.settle();
    expect(mounted.api.snapshot().signIns.map((option: LoginOption) => option.provider)).toContain("codex");
    const newFlow = mounted.api.signIn("codex");
    expect(mounted.originCalls.filter(call => call.request.op === "login.start")).toEqual([
      { machine: "one", request: { op: "login.start", provider: "claude", reconnect_account: null, sync: "fleet" } },
      { machine: "two", request: { op: "login.start", provider: "codex", reconnect_account: null, sync: "fleet" } },
    ]);
    newStart.resolve({ ...started({ phase: "open_browser", url: "https://example.invalid/new-machine", code: "NEW" }), login_id: "new-login" });
    await newFlow; await mounted.settle();
    expect(mounted.api.snapshot().login?.login_id).toBe("new-login");
    oldStart.resolve({ ...started({ phase: "open_browser", url: "https://example.invalid/old-machine", code: "OLD" }), login_id: "old-login" });
    await oldFlow; await mounted.settle();
    expect(mounted.api.snapshot().login.login_id).toBe("new-login");
    expect(mounted.api.snapshot().handoff.code).toBe("NEW");
    expect(mounted.originCalls.filter(call => call.request.op === "login.cancel")).toEqual([
      { machine: "one", request: { op: "login.cancel", login_id: "old-login" } },
    ]);
  } finally { oldStart.resolve(started()); newStart.resolve(started()); mounted.dispose(); }
});

test("adversarial native input failure stays in the dialog without restoring secret text", async () => {
  const challenge = started({ phase: "open_browser", url: "https://example.invalid/auth", code: null, accepts_input: true } as LoginView["phase"]);
  const mounted = await dialogHarness(challenge, { input: async () => { throw new Error("Synthetic native input rejected"); } });
  try {
    await mounted.api.signIn("claude"); mounted.api.code("opaque#state");
    await mounted.api.submitAuthorizationCode(); await mounted.settle();
    expect(mounted.api.snapshot().error).toContain("Synthetic native input rejected");
    expect(mounted.api.snapshot().authorizationCode).toBe("");
    expect(mounted.api.snapshot().login.login_id).toBe("native-login");
    expect(mounted.api.snapshot().toasts).toHaveLength(0);
  } finally { mounted.dispose(); }
});
