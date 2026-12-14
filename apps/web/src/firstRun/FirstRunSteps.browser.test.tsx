import { RegistryContext } from "@effect/atom-react";
import {
  type AccountRecord,
  AccountId,
  AuthAccessWriteScope,
  AuthEnvironmentMaintainScope,
  AuthOrchestrationReadScope,
  AuthProvidersManageScope,
  type AuthSessionState,
  EnvironmentId,
  type FleetView,
  type ManagedToolKey,
  type ManagedToolStatus,
  type ManagedToolsState,
  type MeshCommand,
  type MeshPresence,
  type MeshStatus,
  ProviderDriverKind,
  ProviderInstanceId,
  type ServerProvider,
} from "@noli/contracts";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import { AsyncResult, Atom } from "effect/reactivity";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { act, fakeTimers, render } from "../../test/render";

const state = vi.hoisted(() => ({
  session: null as unknown,
  providers: null as unknown,
  config: null as unknown,
  tools: null as unknown,
  accounts: null as unknown,
  mesh: null as unknown,
  presence: null as MeshPresence | null,
  fleet: null as unknown,
  meshCommands: [] as Array<unknown>,
  installManagedTool:
    vi.fn<
      (request: {
        readonly input: { tool: ManagedToolKey; offerId: string; operationId: string };
      }) => Promise<unknown>
    >(),
  checkManagedTools:
    vi.fn<(request: { readonly input: { readonly tool?: ManagedToolKey } }) => Promise<unknown>>(),
  refreshProviders: vi.fn(),
  addAccount: vi.fn(),
  startProviderAuth: vi.fn(),
  openExternal: vi.fn(),
}));

// oxlint-disable-next-line noli/no-mock-soup-in-tests -- grants the session the scopes each step checks, without a server.
vi.mock(import("@noli/client-runtime/state/session"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    createEnvironmentSessionAtoms: ((runtime: never) => ({
      ...actual.createEnvironmentSessionAtoms(runtime),
      sessionStateAtom: () => state.session,
    })) as never,
  };
});
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- one primary machine that serves managed tools.
vi.mock(import("../state/environments"), async (original) => ({
  ...(await original()),
  useEnvironments: (() => ({
    environments: [
      {
        environmentId: "primary",
        label: "studio",
        serverConfig: { environment: { capabilities: { managedTools: true } } },
      },
    ],
  })) as never,
  usePrimaryEnvironmentId: (() => "primary") as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- records the sign-in page the Mesh step opens.
vi.mock(import("../localApi"), async (original) => ({
  ...(await original()),
  ensureLocalApi: (() => ({ shell: { openExternal: state.openExternal } })) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- the machine's providers, settings and tools, driven by each case.
vi.mock(import("../state/server"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    serverEnvironment: {
      ...actual.serverEnvironment,
      providersValueAtom: (() => state.providers) as never,
      configValueAtom: (() => state.config) as never,
      managedToolsState: (() => state.tools) as never,
      installManagedTool: "installManagedTool" as never,
      checkManagedTools: "checkManagedTools" as never,
      refreshProviders: "refreshProviders" as never,
      startProviderAuth: "startProviderAuth" as never,
    },
  };
});
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- the account list each case starts from, and the add it sends.
vi.mock(import("../state/accounts"), async (original) => {
  const actual = await original();
  return {
    accounts: {
      ...actual.accounts,
      list: (() => state.accounts) as never,
      add: "addAccount" as never,
    },
  };
});
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- this machine's Mesh helper, without a helper process.
vi.mock(import("../mesh/state"), async (original) => ({
  ...(await original()),
  meshStatusAtomFor: ((environmentId: string | null) =>
    environmentId === null ? Atom.make(AsyncResult.initial()) : state.mesh) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- what this machine's server saw of its paired devices; no route is registered.
vi.mock(import("../mesh/presence"), async (original) => ({
  ...(await original()),
  useMeshPresence: (() => state.presence) as never,
  useMeshServerEnvironments: (() => new Map()) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- records the Mesh commands the step sends.
vi.mock(import("../mesh/api"), async (original) => ({
  ...(await original()),
  run: ((command: MeshCommand) => {
    state.meshCommands.push(command);
    return Effect.succeed(AsyncResult.getOrThrow(appAtomRegistry.get(meshAtom())));
  }) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- whether this machine belongs to a fleet.
vi.mock(import("../mesh/fleet"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    fleet: { ...actual.fleet, view: (() => state.fleet) as never },
  };
});
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- records each command instead of sending it.
vi.mock(import("../state/use-atom-command"), async (original) => ({
  ...(await original()),
  useAtomCommand: ((command: string) =>
    typeof command === "string"
      ? state[command as keyof typeof state]
      : vi.fn().mockResolvedValue(AsyncResult.success(undefined))) as never,
}));

import { appAtomRegistry } from "../rpc/atomRegistry";
import { FirstRunSteps } from "./FirstRunSteps";

const primaryId = EnvironmentId.make("primary");
const OFFERS: Record<ManagedToolKey, string> = {
  "claude-code": "c".repeat(32),
  codex: "d".repeat(32),
  antigravity: "e".repeat(32),
  gh: "f".repeat(32),
  glab: "0".repeat(32),
  opencode: "1".repeat(32),
};
const LABELS: Record<ManagedToolKey, string> = {
  "claude-code": "Claude Code",
  codex: "Codex",
  antigravity: "Antigravity",
  gh: "GitHub CLI",
  glab: "GitLab CLI",
  opencode: "OpenCode",
};

const toolStatus = (tool: ManagedToolKey): ManagedToolStatus => ({
  tool,
  label: LABELS[tool],
  supported: true,
  installation: "missing",
  active: null,
  previous: null,
  offer: { id: OFFERS[tool], version: "1.0.0" },
  checking: false,
  checkedAt: null,
  checkError: null,
  operation: null,
});

const meshStatus = (overrides: Partial<MeshStatus> = {}): MeshStatus => ({
  available: true,
  enabled: true,
  state: "needs_login",
  authUrl: "https://login.tailscale.com/a/abc",
  error: null,
  instanceId: "studio-id",
  name: "studio",
  peers: [],
  servers: [],
  controllers: [],
  pairings: [],
  ...overrides,
});

const SHARED = AccountId.make("00000000-0000-4000-8000-000000000001");
const unsignedCodex: AccountRecord = {
  id: SHARED,
  kind: "codex",
  label: "Work Codex",
  identity: {},
  state: "needs_sign_in",
  scope: "fleet",
  enabled: true,
  order: 0,
  weight: 1,
  credentialGeneration: 0,
};
const sharedCodex: AccountRecord = { ...unsignedCodex, awaitingFleetCredential: true };

const accountInstance = (id: string, driver: string): ServerProvider => ({
  instanceId: ProviderInstanceId.make(`account-${id}`),
  driver: ProviderDriverKind.make(driver),
  enabled: true,
  installed: false,
  version: null,
  status: "error",
  auth: { status: "unknown" },
  checkedAt: "2026-12-01T00:00:00.000Z",
  models: [],
  slashCommands: [],
  skills: [],
});

const meshAtom = () => state.mesh as Atom.Writable<AsyncResult.AsyncResult<MeshStatus>>;
const toolsAtom = () => state.tools as Atom.Writable<AsyncResult.AsyncResult<ManagedToolsState>>;
const setTool = (tool: ManagedToolKey, patch: Partial<ManagedToolStatus>) => {
  const current = AsyncResult.getOrThrow(appAtomRegistry.get(toolsAtom()));
  appAtomRegistry.set(
    toolsAtom(),
    AsyncResult.success({
      ...current,
      tools: current.tools.map((status) =>
        status.tool === tool ? { ...status, ...patch } : status,
      ),
    }),
  );
};

function setup({
  providers = [],
  accountList = [],
  mesh = meshStatus(),
  fleetGroup = null,
  presence = null,
}: {
  readonly providers?: ReadonlyArray<ServerProvider>;
  readonly accountList?: ReadonlyArray<AccountRecord>;
  readonly mesh?: MeshStatus;
  readonly fleetGroup?: string | null;
  readonly presence?: MeshPresence | null;
} = {}) {
  localStorage.clear();
  const session: AuthSessionState = {
    authenticated: true,
    scopes: [
      AuthOrchestrationReadScope,
      AuthProvidersManageScope,
      AuthAccessWriteScope,
      AuthEnvironmentMaintainScope,
    ],
    auth: {
      policy: "remote-reachable",
      bootstrapMethods: ["one-time-token"],
      sessionMethods: ["bearer-access-token"],
      sessionCookieName: "noli_session",
    },
  };
  state.session = Atom.make(AsyncResult.success(session)).pipe(Atom.keepAlive);
  state.providers = Atom.make<ReadonlyArray<ServerProvider>>(providers).pipe(Atom.keepAlive);
  state.config = Atom.make({
    settings: { providerInstances: {}, projectSettingsOverrides: {} },
  }).pipe(Atom.keepAlive);
  state.tools = Atom.make(
    AsyncResult.success<ManagedToolsState>({
      automaticChecks: true,
      tools: (["claude-code", "codex", "antigravity", "gh", "glab"] as const).map(toolStatus),
    }),
  ).pipe(Atom.keepAlive);
  state.accounts = Atom.make(AsyncResult.success({ accounts: accountList })).pipe(Atom.keepAlive);
  state.mesh = Atom.make(AsyncResult.success(mesh)).pipe(Atom.keepAlive);
  state.presence = presence;
  const view: FleetView = {
    status: { group: fleetGroup, recovering: false, peers: [] },
    grants: [],
    conflicts: [],
    machineSettings: [],
  };
  state.fleet = Atom.make(AsyncResult.success(view)).pipe(Atom.keepAlive);
  state.meshCommands.length = 0;
  state.refreshProviders.mockReset().mockResolvedValue(AsyncResult.success(undefined));
  state.startProviderAuth.mockReset();
  state.openExternal.mockReset().mockResolvedValue(undefined);
  state.installManagedTool
    .mockReset()
    .mockImplementation(
      async ({ input }: { input: { tool: ManagedToolKey; operationId: string } }) => {
        const started = {
          id: input.operationId,
          kind: "install",
          offerId: null,
          state: "running",
          phase: "downloading",
          version: null,
          message: null,
          startedAt: 1,
          finishedAt: null,
        } as const;
        setTool(input.tool, { operation: started });
        return AsyncResult.success(started);
      },
    );
  state.checkManagedTools.mockReset().mockResolvedValue(AsyncResult.success(undefined));
  state.addAccount
    .mockReset()
    .mockImplementation(async ({ input }: { input: { kind: AccountRecord["kind"] } }) =>
      AsyncResult.success({
        ...unsignedCodex,
        id: AccountId.make("00000000-0000-4000-8000-0000000000aa"),
        kind: input.kind,
        scope: "fleet",
      }),
    );
}

const steps = (setupInstanceId?: string) => (
  <RegistryContext.Provider value={appAtomRegistry}>
    <FirstRunSteps
      environmentId={primaryId}
      isPrimary
      setupInstanceId={
        setupInstanceId === undefined ? undefined : ProviderInstanceId.make(setupInstanceId)
      }
      onImportSourceEnabled={() => {}}
    />
  </RegistryContext.Provider>
);

const mount = (setupInstanceId?: string) => render(steps(setupInstanceId));

it("signs this machine in to Noli Mesh, and can leave it at this machine for now", async () => {
  setup();
  await using _screen = await mount();
  await userEvent.click(page.getByRole("button", { name: "Sign in", exact: true }));
  expect(state.openExternal).toHaveBeenCalledWith("https://login.tailscale.com/a/abc");

  await userEvent.click(page.getByRole("button", { name: "Only this machine for now" }));
  await expect.element(page.getByText("Only this machine for now")).toBeVisible();
  await expect
    .element(page.getByRole("button", { name: "Sign in", exact: true }))
    .not.toBeInTheDocument();
  expect(localStorage.getItem("noli:first-run-choices:primary")).toContain('"meshSkipped":true');

  await userEvent.click(page.getByRole("button", { name: "Set up Noli Mesh" }));
  await expect.element(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
});

it("finds machines once online, and leaves each incoming request to its prompt", async () => {
  const pairing = (instanceId: string, name: string) => ({
    requestId: `request-${instanceId}`,
    peerId: `peer-${instanceId}`,
    instanceId,
    name,
    direction: "incoming" as const,
    code: "0000-0000-0000-0000",
    state: "pending",
    expiresMs: 4_102_444_800_000,
    error: null,
  });
  setup({
    mesh: meshStatus({
      state: "online",
      authUrl: null,
      peers: [
        { peerId: "peer-box", instanceId: "box", name: "build box", online: true, paired: false },
        { peerId: "peer-old", instanceId: "old", name: "old laptop", online: false, paired: false },
      ],
      pairings: [pairing("box", "build box"), pairing("phone", "phone")],
    }),
  });
  await using _screen = await mount();
  await userEvent.click(page.getByRole("button", { name: "Find machines" }));
  expect(state.meshCommands).toContainEqual({ _tag: "discover" });
  await expect.element(page.getByText("On your tailnet, not paired.")).toBeVisible();
  // A machine seen once but never paired is not listed while it is away.
  await expect.element(page.getByText("old laptop")).not.toBeInTheDocument();

  await expect.element(page.getByText("build box wants to use this machine")).toBeVisible();
  // The prompt decides; each row only reopens it.
  expect(page.getByRole("button", { name: "Review" }).elements()).toHaveLength(2);
  await expect.element(page.getByRole("button", { name: /^They match/ })).not.toBeInTheDocument();
  await expect
    .element(page.getByRole("list", { name: "Comparison emoji" }))
    .not.toBeInTheDocument();
  await expect
    .element(page.getByRole("button", { name: "Only this machine for now" }))
    .not.toBeInTheDocument();
});

it("shows each paired machine's presence: a server's reason, a phone as controller only", async () => {
  setup({
    mesh: meshStatus({
      state: "online",
      authUrl: null,
      peers: [{ peerId: "peer-box", instanceId: "box", name: "box", online: false, paired: true }],
      servers: [
        { instanceId: "box", peerId: "peer-box", name: "build box" },
        { instanceId: "new", peerId: "peer-new", name: "new box" },
      ],
      controllers: [
        { controllerId: "phone", name: "pixel", createdMs: 1, role: "control_fleet_sync" },
        { controllerId: "laptop", name: "laptop", createdMs: 1, role: "control_fleet_sync" },
      ],
    }),
    presence: {
      controllers: [
        {
          controllerId: "phone",
          role: "client_only",
          kind: "mobile",
          app: "Noli 0.2.0",
          connected: false,
          lastSeenMs: Date.UTC(2026, 0, 1),
        },
        {
          controllerId: "laptop",
          role: "server_capable",
          kind: "desktop",
          app: null,
          connected: true,
          lastSeenMs: null,
        },
      ],
      servers: [],
    },
  });
  await using _screen = await mount();
  await expect
    .element(page.getByText("Offline. It is not answering on the tailnet."))
    .toBeVisible();
  await expect.element(page.getByText("Not in the latest discovery.")).toBeVisible();
  await expect.element(page.getByText("Controller only")).toBeVisible();
  await expect.element(page.getByText(/Last seen/)).toBeVisible();
  await expect.element(page.getByText("Connected now")).toBeVisible();
  await expect.element(page.getByText("Server", { exact: true })).toBeVisible();
});

it("installs each selected client with its own offer, and never asks for a provider refresh", async () => {
  setup();
  await using _screen = await mount();
  await expect
    .element(page.getByText("Starting Antigravity for the first time takes about a minute."))
    .toBeVisible();
  await expect
    .element(page.getByRole("checkbox", { name: "Install GitHub CLI" }))
    .not.toBeChecked();

  await userEvent.click(page.getByRole("checkbox", { name: "Install Codex" }));
  await userEvent.click(page.getByRole("button", { name: "Install selected" }));

  const calls = state.installManagedTool.mock.calls.map(([request]) => request.input);
  expect(calls.map(({ tool, offerId }) => [tool, offerId])).toEqual([
    ["claude-code", OFFERS["claude-code"]],
    ["antigravity", OFFERS.antigravity],
  ]);
  expect(new Set(calls.map((call) => call.operationId)).size).toBe(2);
  await expect.element(page.getByText("Downloading…").first()).toBeVisible();
  expect(state.refreshProviders).not.toHaveBeenCalled();
  expect(localStorage.getItem("noli:first-run-choices:primary")).toContain('"codex":false');
});

it("keeps a failed install's message on its row", async () => {
  setup();
  await using _screen = await mount();
  await act(() =>
    setTool("codex", {
      operation: {
        id: "codex-install",
        kind: "install",
        offerId: OFFERS.codex,
        state: "failed",
        phase: null,
        version: null,
        message: "The download was interrupted.",
        startedAt: 1,
        finishedAt: 2,
      },
    }),
  );
  await expect.element(page.getByText("The download was interrupted.")).toBeVisible();
});

it("checks a tool no check has answered yet, then installs the release it finds with one press", async () => {
  setup();
  setTool("claude-code", { offer: null });
  // An automatic check of Codex is already running, so nothing asks for another.
  setTool("codex", { offer: null, checking: true });
  setTool("antigravity", { offer: null });
  await using _screen = await mount();

  await userEvent.click(page.getByRole("button", { name: "Install selected" }));
  expect(state.checkManagedTools.mock.calls.map(([request]) => request)).toEqual([
    { environmentId: primaryId, input: { tool: "claude-code" } },
    { environmentId: primaryId, input: { tool: "antigravity" } },
  ]);
  await expect.element(page.getByText("Checking for updates…").first()).toBeVisible();
  expect(state.installManagedTool).not.toHaveBeenCalled();

  await act(() => {
    setTool("claude-code", {
      checkedAt: 10,
      offer: { id: OFFERS["claude-code"], version: "1.0.0" },
    });
    setTool("codex", {
      checking: false,
      checkedAt: 10,
      offer: { id: OFFERS.codex, version: "1.0.0" },
    });
  });
  await vi.waitFor(() =>
    expect(
      state.installManagedTool.mock.calls.map(([request]) => [
        request.input.tool,
        request.input.offerId,
      ]),
    ).toEqual([
      ["claude-code", OFFERS["claude-code"]],
      ["codex", OFFERS.codex],
    ]),
  );
  expect(state.checkManagedTools).toHaveBeenCalledTimes(2);
});

it("says no release is available only once a check answered with none, and asks once", async () => {
  setup();
  setTool("codex", { offer: null });
  await using _screen = await mount();
  await userEvent.click(page.getByRole("checkbox", { name: "Install Claude Code" }));
  await userEvent.click(page.getByRole("checkbox", { name: "Install Antigravity" }));

  await userEvent.click(page.getByRole("button", { name: "Install selected" }));
  await act(() => setTool("codex", { checkedAt: 10 }));
  const noRelease =
    "No release of Codex is available. Check for updates in Settings → About → Tools.";
  await expect.element(page.getByText(noRelease)).toBeVisible();

  // Pressing again reports the answered check instead of asking for another.
  await userEvent.click(page.getByRole("button", { name: "Install selected" }));
  await expect.element(page.getByText(noRelease)).toBeVisible();
  expect(state.checkManagedTools).toHaveBeenCalledOnce();
  expect(state.installManagedTool).not.toHaveBeenCalled();
});

it("shows why a release check failed, whether the server's check or the request", async () => {
  setup();
  setTool("claude-code", { offer: null });
  setTool("codex", { offer: null });
  setTool("antigravity", { offer: null });
  state.checkManagedTools.mockImplementation(async ({ input }) =>
    input.tool === "antigravity"
      ? AsyncResult.failure(Cause.fail(new Error("This connection cannot check for updates.")))
      : AsyncResult.success(undefined),
  );
  await using _screen = await mount();

  await userEvent.click(page.getByRole("button", { name: "Install selected" }));
  await expect.element(page.getByText("This connection cannot check for updates.")).toBeVisible();
  await act(() => {
    setTool("claude-code", { checkedAt: 10, checkError: "The release feed did not answer." });
    setTool("codex", { checkedAt: 10 });
  });
  await expect.element(page.getByText("The release feed did not answer.")).toBeVisible();
  await expect
    .element(
      page.getByText(
        "No release of Codex is available. Check for updates in Settings → About → Tools.",
      ),
    )
    .toBeVisible();
  expect(state.checkManagedTools).toHaveBeenCalledTimes(3);
  expect(state.installManagedTool).not.toHaveBeenCalled();
});

it("adds a Claude account on a fresh machine, then hands its sign-in to the agents below", async () => {
  setup();
  await using screen = await mount();
  await userEvent.click(page.getByRole("button", { name: "Add Claude Code account" }));
  expect(state.addAccount).toHaveBeenCalledWith({
    environmentId: primaryId,
    input: { kind: "claude" },
  });
  await expect.element(page.getByText("Adding the account…")).toBeVisible();

  await act(() =>
    appAtomRegistry.set(state.providers as Atom.Writable<ReadonlyArray<ServerProvider>>, [
      accountInstance("00000000-0000-4000-8000-0000000000aa", "claudeAgent"),
    ]),
  );
  await expect
    .element(page.getByRole("button", { name: "Add Claude Code account" }))
    .not.toBeInTheDocument();
  await expect.element(page.getByRole("button", { name: "Add Codex account" })).toBeVisible();
  expect(state.startProviderAuth).not.toHaveBeenCalled();
  // The agents below start the setup this names, so the new account's sign-in begins there.
  await vi.waitFor(() =>
    expect(screen.router?.state.location.search).toEqual({
      setup: "account-00000000-0000-4000-8000-0000000000aa",
    }),
  );
  expect(screen.router?.state.location.pathname).toBe("/welcome");
  expect(screen.router?.state.location.hash).toBe("agents:primary");
});

it("shows a fleet's shared account as waiting for its sign-in and adds none in its place", async () => {
  setup({
    accountList: [sharedCodex],
    providers: [accountInstance(SHARED, "codex")],
    fleetGroup: "fleet-1",
  });
  await using _screen = await mount();
  await expect
    .element(page.getByText("Shared from your fleet, waiting for its sign-in"))
    .toBeVisible();
  await expect.element(page.getByText("Work Codex")).toBeVisible();
  await expect
    .element(page.getByRole("button", { name: "Add Codex account" }))
    .not.toBeInTheDocument();
  expect(state.addAccount).not.toHaveBeenCalled();
  expect(state.startProviderAuth).not.toHaveBeenCalled();
});

it("keeps one clock for a shared sign-in across a remount, then offers signing in here", async () => {
  const late: AccountRecord = {
    ...sharedCodex,
    id: AccountId.make("00000000-0000-4000-8000-000000000002"),
  };
  setup({ providers: [accountInstance(late.id, "codex")], fleetGroup: "fleet-1" });
  await using screen = await mount();
  using _timers = fakeTimers();
  await act(() =>
    appAtomRegistry.set(
      state.accounts as Atom.Writable<AsyncResult.AsyncResult<{ accounts: AccountRecord[] }>>,
      AsyncResult.success({ accounts: [late] }),
    ),
  );
  expect(screen.container.textContent).toContain("Shared from your fleet, waiting for its sign-in");

  await act(() => vi.advanceTimersByTimeAsync(60_000));
  await screen.rerender(<div />);
  await screen.rerender(steps());
  expect(screen.container.textContent).toContain("Shared from your fleet, waiting for its sign-in");
  await act(() => vi.advanceTimersByTimeAsync(60_000));
  expect(screen.container.textContent).toContain(
    "Its sign-in has not arrived yet, so you can sign in here instead.",
  );
});

it("adds the account a provider setup link names, once", async () => {
  setup();
  await using screen = await mount("codex");
  await expect.element(page.getByText("Adding the account…")).toBeVisible();
  expect(state.addAccount).toHaveBeenCalledTimes(1);
  expect(state.addAccount).toHaveBeenCalledWith({
    environmentId: primaryId,
    input: { kind: "codex" },
  });
  await screen.rerender(
    <RegistryContext.Provider value={appAtomRegistry}>
      <FirstRunSteps
        environmentId={primaryId}
        isPrimary
        setupInstanceId={ProviderInstanceId.make("codex")}
        onImportSourceEnabled={() => {}}
      />
    </RegistryContext.Provider>,
  );
  expect(state.addAccount).toHaveBeenCalledTimes(1);
});
