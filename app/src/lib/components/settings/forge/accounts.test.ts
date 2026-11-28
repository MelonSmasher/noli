import { expect, spyOn, test } from "bun:test";
import { compile, compileModule } from "svelte/compiler";
import { readFile } from "node:fs/promises";
import type { ForgeAccountsRequest, ForgeConnection, ForgeLoginFailureReason, NativeForgeAccount } from "@melonsmasher/noli-contracts";
import { deploymentBase, deploymentHost, deploymentOrigin } from "$lib/forge-connections";

const base = "https://git.example.com";
function connection(id = "account", scope: NativeForgeAccount["scope"] = "this_machine"): ForgeConnection {
  return { origin: { id: base, web_base: base, provider: "gitlab", rest_base: `${base}/api/v4`, graphql_base: `${base}/api/graphql`, revision: 1, ca_policy: null }, probe: null, accounts: [{ id, origin: base, login: "alice", user_id: "1", state: "ready", scope, scopes: ["api"], installations: [], verified_ms: 1, authorization_generation: 1, method: "scoped_token" }] };
}
interface Calls { machine: string; request: ForgeAccountsRequest }
interface Harness {
  calls: Calls[];
  configurations: { machine: string; origin: string }[];
  api: {
    start(): Promise<void>; host(value: string): void; configureHost(): Promise<void>;
    chooseService(provider: "github" | "gitlab" | null, host: string): Promise<void>;
    state(): { step: string; login: string; cards: { machine: string; account: NativeForgeAccount }[]; open: boolean; editingRegistration: boolean; registered: boolean; error: string; artifactError: string; suggestions: { host: string; address: string; provider: "github" | "gitlab" | null }[] };
    closeDialog(): void; selectMachine(): void; login(reconnect: boolean): void; loadConfiguration(): Promise<void>; token(value: string): void; connectToken(): Promise<void>;
    editSignInApp(): void; failedLogin(reason?: ForgeLoginFailureReason): void;
    editArtifactRegistry(): Promise<void>; saveArtifactRegistry(): Promise<void>; artifactRegistry(value: string): void;
  };
  settle(): Promise<void>;
  dispose(): void;
}
async function harness(published: ForgeConnection[][] = [[], []], onCall?: (call: Calls) => Promise<unknown> | undefined, configurationGate?: () => Promise<void>): Promise<Harness> {
  const source = await readFile(new URL("../ForgeAccounts.svelte", import.meta.url), "utf8");
  const script = source.slice(source.indexOf("<script lang=\"ts\">") + 18, source.indexOf("</script>")).replace(/^\s*import .*;$/gm, "").replace("$props()", "{}");
  const code = `
    import { untrack } from "svelte";
    export function mount(published, call, helpers) {
      let api;
      const dispose = $effect.root(() => {
        const scope = $state({ machineId: "one", target: "fleet", fleet: true, connectedIds: ["one", "two"], preferenceScope: "fleet" });
        const store = $state({ servers: { one: { generation: 1, info: { server_id: "one", forges: published[0] }, projects: {} }, two: { generation: 1, info: { server_id: "two", forges: published[1] }, projects: {} } }, preferences: {} });
        store.isConnected = id => scope.connectedIds.includes(id); store.machineLabel = id => id;
        const forgeSetup = $state({ request: null, take() { const value = this.request; this.request = null; return value; } });
        const tick = async () => {};
        const clientCall = async (machine, request) => ({ result: await call(machine, request.request) });
        const forgeLoginConfiguration = async (machine, origin) => { helpers.configurations.push({ machine, origin }); await helpers.configurationGate?.(); return { origin, provider: "gitlab", revision: "one", registration: { provider: "gitlab", client_id: "id", redirect_uri: "http://127.0.0.1:48901/callback" } }; };
        const forgeLoginBegin = async () => { throw new Error("not used"); };
        const forgeLoginObserve = async () => { throw new Error("not used"); };
        const forgeLoginCancel = async () => {};
        const readProjectConnections = async machine => published[machine === "one" ? 0 : 1].filter(value => !value.accounts.length).map(value => ({ project_id: "project", host: new URL(value.origin.web_base).host, origin: value.origin.id, path: "team/repository", status: { state: "needs_account" } }));
        const { deploymentBase, deploymentOrigin, deploymentHost } = helpers;
        ${script}
        api = {
          start, configureHost, chooseService, closeDialog, connectToken, editSignInApp, saveArtifactRegistry,
          editArtifactRegistry() { return editArtifactRegistry(accountCards[0]); },
          artifactRegistry(value) { artifactRegistryBase = value; },
          host(value) { webBase = value; provider = "gitlab"; restBase = ""; graphqlBase = ""; },
          login(reconnect) { openLogin(currentConnections[0], reconnect ? "account" : ""); changeLoginMethod(true); },
          loadConfiguration() { return loadConfiguration(); },
          token(value) { token = value; }, failedLogin(reason = "invalid_configuration") { loginError = loginFailures[reason]; },
          state() { return { step, login: successAccount?.login ?? "", cards: accountCards, open: dialogOpen, editingRegistration, registered: !!configuration?.registration, error: loginError, artifactError: error, suggestions }; },
          selectMachine() { scope.target = "two"; scope.machineId = "two"; scope.fleet = false; scope.connectedIds = ["two"]; }
        };
      });
      return { api, dispose };
    }
  `;
  const transformed = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const generated = compileModule(transformed, { filename: "forge-flow.svelte.js", generate: "client", dev: false }).js.code;
  const runtime = new URL("../../../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  // The generated rune module must share its client runtime; Bun's default Svelte entry is server-only.
  const { flush } = await import(runtime);
  const module = await import(`data:text/javascript;base64,${Buffer.from(generated.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(runtime))).toString("base64")}`);
  const calls: Calls[] = [];
  const configurations: { machine: string; origin: string }[] = [];
  const byMachine: Record<string, ForgeConnection[]> = { one: published[0]!, two: published[1]! };
  const mounted = module.mount(published, async (machine: string, request: ForgeAccountsRequest) => {
    const call = { machine, request }; calls.push(call);
    const custom = onCall?.(call); if (custom) return custom;
    if (request.op === "connections") return { op: "connections", result: byMachine[machine] };
    if (request.op === "configure_origin") { const value = { origin: request.origin, probe: null, accounts: [] }; byMachine[machine] = [...byMachine[machine]!, value]; return { op: "configure_origin", result: value }; }
    throw new Error(`Unexpected ${request.op}`);
  }, { deploymentBase, deploymentOrigin, deploymentHost, configurations, configurationGate });
  const settle = async () => { for (let index = 0; index < 12; index++) { await Promise.resolve(); flush(); } };
  flush(); await settle();
  return { ...mounted, calls, configurations, settle };
}

test("Fleet account cards include both machines and deduplicate shared account ids", async () => {
  const h = await harness([ [connection("shared", "fleet")], [connection("shared", "fleet"), connection("local")] ]);
  try { expect(h.api.state().cards.map(card => card.account.id).sort()).toEqual(["local", "shared"]); }
  finally { h.dispose(); }
});

test("native callback failures distinguish an occupied port from exhausted local resources", async () => {
  const h = await harness();
  try {
    const errors = (["callback_busy", "callback_resource_exhausted", "callback_unavailable"] as const).map(reason => {
      h.api.failedLogin(reason);
      return h.api.state().error;
    });
    expect(new Set(errors).size).toBe(3);
    h.api.failedLogin("invalid_callback");
    expect(errors).not.toContain(h.api.state().error);
  } finally { h.dispose(); }
});

test("self-managed host configuration reaches every connected machine in Fleet", async () => {
  const h = await harness();
  try {
    await h.api.start(); h.api.host("git.example.com"); await h.api.configureHost(); await h.settle();
    const origins = h.calls.filter(call => call.request.op === "configure_origin");
    expect(origins.map(call => call.machine)).toEqual(["one", "two"]);
    expect(origins.every(call => call.request.op === "configure_origin" && call.request.origin.web_base === base)).toBe(true);
    expect(h.api.state().step).toBe("signin");
  } finally { h.dispose(); }
});

test("machine scope configures only the selected machine", async () => {
  const h = await harness();
  try {
    h.api.selectMachine(); await h.settle(); await h.api.start(); h.api.host(base); await h.api.configureHost();
    expect(h.calls.filter(call => call.request.op === "configure_origin").map(call => call.machine)).toEqual(["two"]);
  } finally { h.dispose(); }
});

test("late origin configuration cannot reopen a dialog on a different scope", async () => {
  const held = Promise.withResolvers<unknown>();
  const h = await harness([[], []], call => call.request.op === "configure_origin" ? held.promise : undefined);
  try {
    await h.api.start(); h.api.host(base); const pending = h.api.configureHost(); await h.settle();
    h.api.selectMachine(); await h.settle(); held.resolve({ op: "configure_origin", result: connection() }); await pending; await h.settle();
    expect(h.api.state().open).toBe(false);
    expect(h.calls.filter(call => call.request.op === "configure_origin")).toHaveLength(1);
  } finally { h.dispose(); }
});

test("Forge settings components compile without legacy sharing or repository mapping forms", async () => {
  for (const file of ["../ForgeAccounts.svelte", "../ForgeRegistrationSettings.svelte", "../ForgeSettings.svelte", "../SourceControlSettings.svelte", "./Repositories.svelte"]) {
    const source = await readFile(new URL(file, import.meta.url), "utf8");
    expect(() => compile(source, { filename: file, generate: "server" })).not.toThrow();
    expect(source).not.toContain('op: "connect_repository"');
    expect(source).not.toContain("Share credential<select");
    expect(source).not.toContain("Credential sharing for");
  }
});

test("a sign-in configuration reply after unmount never reads destroyed account state", async () => {
  const held = Promise.withResolvers<void>();
  const h = await harness([[connection()], [connection()]], undefined, () => held.promise);
  const warning = spyOn(console, "warn").mockImplementation(() => {});
  try {
    let pending: Promise<void> | undefined;
    try {
      h.api.login(false);
      pending = h.api.loadConfiguration();
      await h.settle();
      // The configuration request is in flight, holding its reply, when the component unmounts.
      expect(h.configurations.length).toBeGreaterThan(0);
    } finally { h.dispose(); }
    held.resolve();
    await pending; await h.settle();
    expect(warning).not.toHaveBeenCalled();
  } finally { warning.mockRestore(); }
});

test("closing during host setup retires the reply without reopening sign-in", async () => {
  const held = Promise.withResolvers<unknown>();
  const h = await harness([[], []], call => call.request.op === "configure_origin" ? held.promise : undefined);
  try {
    await h.api.start(); h.api.host(base); const pending = h.api.configureHost(); await h.settle();
    h.api.closeDialog(); held.resolve({ op: "configure_origin", result: connection() }); await pending; await h.settle();
    expect(h.api.state().open).toBe(false);
    expect(h.calls.filter(call => call.request.op === "configure_origin")).toHaveLength(1);
  } finally { h.dispose(); }
});

for (const reconnect of [false, true]) {
  test(`late ${reconnect ? "reconnect_token" : "connect_token"} success stays closed and refreshes accounts`, async () => {
    const held = Promise.withResolvers<unknown>();
    const h = await harness([[connection()], [connection()]], call => call.request.op === (reconnect ? "reconnect_token" : "connect_token") ? held.promise : undefined);
    try {
      h.api.login(reconnect); await h.settle(); h.api.token("secret");
      const pending = h.api.connectToken(); await h.settle();
      expect(h.calls.filter(call => call.request.op === (reconnect ? "reconnect_token" : "connect_token"))).toHaveLength(1);
      h.api.closeDialog();
      const reads = h.calls.filter(call => call.request.op === "connections").length;
      held.resolve({ op: reconnect ? "reconnect_token" : "connect_token", result: connection().accounts[0] });
      await pending; await h.settle();
      expect(h.api.state().open).toBe(false);
      expect(h.api.state().login).toBe("");
      expect(h.calls.filter(call => call.request.op === "connections").length).toBeGreaterThan(reads);
    } finally { h.dispose(); }
  });
}

test("late token success does not replace a newer dialog flow", async () => {
  const held = Promise.withResolvers<unknown>();
  const h = await harness([[connection()], [connection()]], call => call.request.op === "connect_token" ? held.promise : undefined);
  try {
    h.api.login(false); await h.settle(); h.api.token("secret"); const pending = h.api.connectToken(); await h.settle();
    h.api.closeDialog(); await h.api.start(); await h.settle();
    held.resolve({ op: "connect_token", result: connection().accounts[0] }); await pending; await h.settle();
    expect(h.api.state().open).toBe(true); expect(h.api.state().step).toBe("service"); expect(h.api.state().login).toBe("");
  } finally { h.dispose(); }
});

test("a registered sign-in app can be corrected after failure before any account exists", async () => {
  const empty = connection(); empty.accounts = [];
  const h = await harness([[empty], [empty]]);
  try {
    await h.api.start(); await h.api.chooseService("gitlab", base); await h.settle();
    expect(h.api.state().registered).toBe(true); expect(h.api.state().cards).toHaveLength(0);
    h.api.failedLogin(); expect(h.api.state().error).not.toBe(""); h.api.editSignInApp(); await h.settle();
    expect(h.api.state().editingRegistration).toBe(true); expect(h.api.state().error).toBe("");
  } finally { h.dispose(); }
});

test("prefixed deployments retain their address in configuration, matching and suggestions", async () => {
  const prefix = `${base}/gitlab`;
  const h = await harness();
  try {
    await h.api.start(); await h.api.chooseService("gitlab", `${prefix}/`); await h.api.configureHost(); await h.settle();
    const configured = h.calls.filter(call => call.request.op === "configure_origin");
    expect(configured).toHaveLength(2);
    expect(configured.every(call => call.request.op === "configure_origin" && call.request.origin.web_base === prefix && call.request.origin.rest_base === `${prefix}/api/v4`)).toBe(true);
  } finally { h.dispose(); }
  const empty = connection(); empty.origin = deploymentOrigin("gitlab", prefix); empty.accounts = [];
  const existing = await harness([[empty], [empty]]);
  try {
    expect(existing.api.state().suggestions).toEqual([{ host: "git.example.com/gitlab", address: prefix, provider: "gitlab" }]);
    await existing.api.start(); await existing.api.chooseService("gitlab", `${prefix}/`); await existing.settle();
    expect(existing.api.state().step).toBe("signin");
    expect(existing.calls.filter(call => call.request.op === "configure_origin")).toHaveLength(0);
  } finally { existing.dispose(); }
});

test("Artifact Registry settings preserve custom endpoints and CA while saving only the selected machine", async () => {
  const original = connection(); original.origin.rest_base = `${base}/custom/api/v4`; original.origin.graphql_base = `${base}/custom/graphql`; original.origin.ca_policy = "policy";
  const h = await harness([[original], [connection("other")]]);
  try {
    await h.api.editArtifactRegistry(); await h.settle();
    expect(h.api.state().step).toBe("artifact");
    h.api.artifactRegistry("https://ar.example.com/npm/"); await h.api.saveArtifactRegistry();
    const writes = h.calls.filter(call => call.request.op === "configure_origin");
    expect(writes).toHaveLength(1); expect(writes[0]!.machine).toBe("one");
    expect(writes[0]!.request).toEqual({ op: "configure_origin", origin: { ...original.origin, artifact_registry_base: "https://ar.example.com/npm", revision: 2 }, ca_pem: null });
    expect(h.api.state().open).toBe(false);
  } finally { h.dispose(); }
});

test("Artifact Registry settings reject credentials and insecure endpoints without writes", async () => {
  const h = await harness([[connection()], []]);
  try {
    await h.api.editArtifactRegistry(); await h.settle();
    for (const endpoint of ["http://ar.example.com/npm", "https://user:secret@ar.example.com/npm", "https://ar.example.com/npm?token=secret"]) {
      h.api.artifactRegistry(endpoint); await h.api.saveArtifactRegistry();
      expect(h.api.state().artifactError).toContain("credential-free HTTPS");
    }
    expect(h.calls.filter(call => call.request.op === "configure_origin")).toHaveLength(0);
  } finally { h.dispose(); }
});
