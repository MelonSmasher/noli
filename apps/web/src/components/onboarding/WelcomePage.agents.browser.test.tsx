import { RegistryContext } from "@effect/atom-react";
import {
  AuthOrchestrationOperateScope,
  AuthOrchestrationReadScope,
  AuthProvidersManageScope,
  AuthTerminalOperateScope,
  EnvironmentId,
  ProviderDriverKind,
  ProviderInstanceId,
  type AuthSessionState,
  type ManagedToolKey,
  type ManagedToolOperation,
  type ManagedToolStatus,
  type ManagedToolsState,
  type ProviderAuthState,
  type ServerProvider,
} from "@noli/contracts";
import * as Cause from "effect/Cause";
import { AsyncResult, Atom } from "effect/reactivity";
import { userEvent } from "vite-plus/test/browser";
import { expect, it, vi } from "vite-plus/test";

import "~/index.css";
import { act, render } from "../../../test/render";

type SessionResult = AsyncResult.AsyncResult<AuthSessionState, Error>;
type Live<A> = Atom.Writable<AsyncResult.AsyncResult<A | null, never>>;
const state = vi.hoisted(() => ({
  session: null as unknown,
  providers: null as unknown,
  config: null as unknown,
  tools: null as unknown,
  auths: new Map<string, unknown>(),
  refreshProviders: vi.fn(),
  mutateProviderInstance: vi.fn(),
  installManagedTool: vi.fn(),
  cancelManagedTool: vi.fn(),
  startProviderAuth: vi.fn(),
  respondProviderAuth: vi.fn(),
  completeProviderAuth: vi.fn(),
  cancelProviderAuth: vi.fn(),
  openTerminal: vi.fn(),
  writeTerminal: vi.fn(),
  closeTerminal: vi.fn(),
  openExternal: vi.fn(),
}));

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
vi.mock(import("../../state/environments"), async (original) => ({
  ...(await original()),
  useEnvironments: (() => ({
    environments: [{ environmentId: "primary", label: "primary" }],
  })) as never,
  usePrimaryEnvironmentId: (() => "primary") as never,
}));
vi.mock(import("../../localApi"), async (original) => ({
  ...(await original()),
  ensureLocalApi: (() => ({ shell: { openExternal: state.openExternal } })) as never,
}));
// Each instance's sign-in stream, which a test drives by setting its atom.
function liveAtom(map: Map<string, unknown>, instanceId: string) {
  let atom = map.get(instanceId);
  if (atom === undefined) {
    atom = Atom.make(AsyncResult.success(null)).pipe(Atom.keepAlive);
    map.set(instanceId, atom);
  }
  return atom;
}
vi.mock(import("../../state/server"), async (original) => {
  const actual = await original();
  type Target = { input: { instanceId: string } };
  return {
    ...actual,
    serverEnvironment: {
      ...actual.serverEnvironment,
      providersValueAtom: (() => state.providers) as never,
      configValueAtom: (() => state.config) as never,
      managedToolsState: (() => state.tools) as never,
      providerAuthState: ((target: Target) =>
        liveAtom(state.auths, target.input.instanceId)) as never,
      refreshProviders: "refreshProviders" as never,
      mutateProviderInstance: "mutateProviderInstance" as never,
      installManagedTool: "installManagedTool" as never,
      cancelManagedTool: "cancelManagedTool" as never,
      startProviderAuth: "startProviderAuth" as never,
      respondProviderAuth: "respondProviderAuth" as never,
      completeProviderAuth: "completeProviderAuth" as never,
      cancelProviderAuth: "cancelProviderAuth" as never,
    },
  };
});
vi.mock(import("../../state/terminal"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    terminalEnvironment: {
      ...actual.terminalEnvironment,
      open: "openTerminal",
      write: "writeTerminal",
      close: "closeTerminal",
    } as never,
  };
});
vi.mock(import("../ThreadTerminalDrawer"), async (original) => ({
  ...(await original()),
  TerminalViewport: () => <div />,
}));
vi.mock(import("../../state/use-atom-command"), async (original) => ({
  ...(await original()),
  useAtomCommand: ((command: string) =>
    typeof command === "string"
      ? state[command as keyof typeof state]
      : vi.fn().mockResolvedValue(AsyncResult.success(undefined))) as never,
}));

import { createLocalApi } from "../../localApi";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { WelcomePage } from "./WelcomePage";

const primaryId = EnvironmentId.make("primary");
const CAN_SET_UP = { canInstall: true, canAuthenticate: true } as const;
const NO_CHATGPT_CONNECTION = /Sign in with ChatGPT|Continue with ChatGPT|ChatGPT account|sharing/i;

function agent(
  id: "claudeAgent" | "codex" | "antigravity",
  displayName: string,
  overrides: Partial<ServerProvider> = {},
): ServerProvider {
  return {
    instanceId: ProviderInstanceId.make(id),
    driver: ProviderDriverKind.make(id),
    displayName,
    enabled: true,
    installed: true,
    version: "1.0.0",
    status: "ready",
    auth: { status: "authenticated" },
    checkedAt: "2026-12-01T00:00:00.000Z",
    models: [],
    slashCommands: [],
    skills: [],
    setup: CAN_SET_UP,
    ...overrides,
  };
}
const notInstalled = { installed: false, status: "error", auth: { status: "unknown" } } as const;
const signedOut = { status: "error", auth: { status: "unauthenticated" } } as const;

// The release each tool offers now; Set up installs exactly that one.
const OFFERS: Record<ManagedToolKey, string> = {
  "claude-code": "c".repeat(32),
  codex: "d".repeat(32),
  antigravity: "e".repeat(32),
  gh: "f".repeat(32),
  glab: "0".repeat(32),
};

function toolStatus(tool: ManagedToolKey): ManagedToolStatus {
  return {
    tool,
    label: tool,
    supported: true,
    installation: "missing",
    active: null,
    previous: null,
    offer: { id: OFFERS[tool], version: "1.0.0" },
    checking: false,
    checkedAt: null,
    checkError: null,
    operation: null,
  };
}

function operation(id: string, overrides: Partial<ManagedToolOperation> = {}) {
  return {
    id,
    kind: "install",
    offerId: null,
    state: "running",
    phase: "preparing",
    version: null,
    message: null,
    startedAt: 1,
    finishedAt: null,
    ...overrides,
  } satisfies ManagedToolOperation;
}

function signIn(instanceId: string, overrides: Partial<ProviderAuthState>): ProviderAuthState {
  return {
    instanceId: ProviderInstanceId.make(instanceId),
    phase: "waiting",
    flowId: `${instanceId}-flow`,
    authorizationUrl: null,
    expiresAt: null,
    message: null,
    methods: [],
    ...overrides,
  };
}

const setProviders = (providers: ReadonlyArray<ServerProvider>) =>
  appAtomRegistry.set(state.providers as Atom.Writable<ReadonlyArray<ServerProvider>>, providers);
const toolsAtom = () => state.tools as Atom.Writable<AsyncResult.AsyncResult<ManagedToolsState>>;
// Replaces one tool's status in the machine's managed-tools state.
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
const setAuth = (instanceId: string, value: ProviderAuthState) =>
  appAtomRegistry.set(
    liveAtom(state.auths, instanceId) as Live<ProviderAuthState>,
    AsyncResult.success(value),
  );

function pageText() {
  return document.body.textContent ?? "";
}

function button(label: string) {
  const found = [...document.querySelectorAll("button")].find(
    (element) =>
      element.textContent?.trim() === label || element.getAttribute("aria-label") === label,
  );
  if (!found) throw new Error(`Missing button: ${label}`);
  return found;
}

function screenInput(label: string) {
  const found = document.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`);
  if (!found) throw new Error(`Missing input: ${label}`);
  return found;
}

async function click(label: string) {
  const target = button(label);
  expect(target.disabled).toBe(false);
  await act(async () => target.click());
}

// The mocked modules read `state`, so every test starts by replacing all of it.
// Antigravity is off until turned on; these computers have it on unless a test says otherwise.
const ANTIGRAVITY_ON = {
  [ProviderInstanceId.make("antigravity")]: {
    driver: ProviderDriverKind.make("antigravity"),
    enabled: true,
  },
};

function setup(
  providers: ReadonlyArray<ServerProvider>,
  providerInstances: object = ANTIGRAVITY_ON,
) {
  const session: AuthSessionState = {
    authenticated: true,
    scopes: [
      AuthOrchestrationReadScope,
      AuthOrchestrationOperateScope,
      AuthProvidersManageScope,
      AuthTerminalOperateScope,
    ],
    auth: {
      policy: "remote-reachable",
      bootstrapMethods: ["one-time-token"],
      sessionMethods: ["bearer-access-token"],
      sessionCookieName: "noli_session",
    },
  };
  state.session = Atom.make<SessionResult>(AsyncResult.success(session)).pipe(Atom.keepAlive);
  state.providers = Atom.make<ReadonlyArray<ServerProvider>>(providers).pipe(Atom.keepAlive);
  state.config = Atom.make({
    cwd: "/Users/dev",
    environment: { platform: { os: "darwin" } },
    keybindings: [],
    settings: { providerInstances, projectSettingsOverrides: {} },
  }).pipe(Atom.keepAlive);
  state.tools = Atom.make(
    AsyncResult.success<ManagedToolsState>({
      automaticChecks: true,
      tools: (["claude-code", "codex", "antigravity"] as const).map(toolStatus),
    }),
  ).pipe(Atom.keepAlive);
  state.auths.clear();
  const ok = AsyncResult.success(undefined);
  for (const command of [
    state.refreshProviders,
    state.mutateProviderInstance,
    state.cancelManagedTool,
    state.respondProviderAuth,
    state.completeProviderAuth,
    state.cancelProviderAuth,
    state.openTerminal,
    state.writeTerminal,
    state.closeTerminal,
  ]) {
    command.mockReset().mockResolvedValue(ok);
  }
  state.installManagedTool
    .mockReset()
    .mockImplementation(async ({ input }: { input: { tool: ManagedToolKey } }) => {
      const started = operation(`${input.tool}-install`);
      setTool(input.tool, { operation: started });
      return AsyncResult.success(started);
    });
  state.startProviderAuth.mockReset();
  state.openExternal.mockReset().mockResolvedValue(undefined);
}

// Each sign-in starts with the interaction the test gives that agent.
function signInsStartWith(interactions: Record<string, Partial<ProviderAuthState>>) {
  state.startProviderAuth.mockImplementation(
    async ({ input }: { input: { instanceId: string } }) => {
      const started = signIn(input.instanceId, interactions[input.instanceId] ?? {});
      setAuth(input.instanceId, started);
      return AsyncResult.success(started);
    },
  );
}

async function mountWelcome() {
  return render(
    <RegistryContext.Provider value={appAtomRegistry}>
      <WelcomePage environmentId={primaryId} onDone={() => {}} />
    </RegistryContext.Provider>,
  );
}

const claudeBrowser = (acceptsCallback: boolean): Partial<ProviderAuthState> => ({
  methods: [
    { id: "claudeai", name: "Claude subscription", description: null, type: "agent" },
    { id: "console", name: "Anthropic Console", description: null, type: "agent" },
    { id: "sso", name: "Single sign-on", description: null, type: "agent" },
  ],
  interaction: {
    type: "browser",
    id: "browser",
    url: "https://claude.ai/oauth/authorize?code=true",
    requiresConsent: false,
    acceptsCallback,
  },
});
const codexDeviceCode: Partial<ProviderAuthState> = {
  interaction: {
    type: "deviceCode",
    id: "device",
    url: "https://auth.openai.com/codex/device",
    userCode: "K7QF-2MXD",
  },
};

it("starts with three closed rows, then installs every agent at once and opens the first", async () => {
  setup([
    agent("antigravity", "Antigravity", notInstalled),
    agent("codex", "Codex", notInstalled),
    agent("claudeAgent", "Claude Code", notInstalled),
  ]);
  await using _screen = await mountWelcome();

  expect(pageText()).toContain("Set up your agents. Install, sign in, paste a code.");
  const names = [...document.querySelectorAll("span.font-medium")].map((node) => node.textContent);
  expect(names.slice(0, 3)).toEqual(["Claude Code", "Codex", "Antigravity"]);
  // Projects wait for an agent.
  expect(pageText()).toContain("Projects · after your first agent is ready");
  expect(pageText()).not.toContain("Bring in your projects");
  expect(state.installManagedTool).not.toHaveBeenCalled();

  await click("Set up all");
  await vi.waitFor(() => expect(state.installManagedTool).toHaveBeenCalledTimes(3));
  expect(pageText()).toContain("Install Claude Code");
  expect(pageText()).toContain("Step 1 of 2");
  await act(async () => {
    setTool("codex", { operation: operation("codex-install", { phase: "downloading" }) });
  });
  // Codex waits its turn, and its row still shows its install.
  expect(pageText()).toContain("Downloading…");
  expect(pageText()).not.toMatch(NO_CHATGPT_CONNECTION);
});

it("installs the release each agent's machine offers now", async () => {
  setup([agent("claudeAgent", "Claude Code", notInstalled), agent("codex", "Codex")]);
  await using _screen = await mountWelcome();

  await click("Set up Claude Code");
  await vi.waitFor(() =>
    expect(state.installManagedTool).toHaveBeenCalledWith({
      environmentId: primaryId,
      input: {
        tool: "claude-code",
        offerId: OFFERS["claude-code"],
        operationId: expect.any(String),
      },
    }),
  );
  expect(pageText()).toContain("Preparing…");
});

it("installs nothing while the machine offers no release, and says where to check", async () => {
  setup([agent("claudeAgent", "Claude Code", notInstalled), agent("codex", "Codex")]);
  setTool("claude-code", { offer: null });
  await using _screen = await mountWelcome();

  await click("Set up Claude Code");
  await vi.waitFor(() => expect(pageText()).toContain("Settings → About → Tools"));
  expect(state.installManagedTool).not.toHaveBeenCalled();
});

it("signs in to Claude Code with a pasted code, opening claude.ai only when asked", async () => {
  setup([
    agent("claudeAgent", "Claude Code", signedOut),
    agent("codex", "Codex", notInstalled),
    agent("antigravity", "Antigravity", notInstalled),
  ]);
  signInsStartWith({ claudeAgent: claudeBrowser(true) });
  await using _screen = await mountWelcome();

  await click("Set up Claude Code");
  await vi.waitFor(() => expect(state.startProviderAuth).toHaveBeenCalledOnce());
  expect(state.startProviderAuth.mock.calls[0]![0].input).toEqual({
    instanceId: "claudeAgent",
    callbackMode: "client",
  });
  await vi.waitFor(() => expect(pageText()).toContain("Step 2 of 3"));
  expect(pageText()).toContain("Installed · 1.0.0");
  expect(pageText()).toContain("This opens claude.ai in a new tab.");
  expect(state.openExternal).not.toHaveBeenCalled();
  expect(state.installManagedTool).not.toHaveBeenCalled();

  await click("Open claude.ai");
  expect(state.openExternal).toHaveBeenCalledWith("https://claude.ai/oauth/authorize?code=true");
  expect(pageText()).toContain("claude.ai opened");
  expect(pageText()).toContain("Step 3 of 3");
  await userEvent.type(screenInput("Code from claude.ai"), "pasted-code#state");
  await click("Finish");
  expect(state.completeProviderAuth).toHaveBeenCalledWith({
    environmentId: primaryId,
    input: {
      instanceId: "claudeAgent",
      flowId: "claudeAgent-flow",
      callbackUrl: "pasted-code#state",
    },
  });

  await act(async () => {
    setAuth("claudeAgent", signIn("claudeAgent", { phase: "succeeded" }));
    setProviders([
      agent("claudeAgent", "Claude Code", { auth: { status: "authenticated", label: "Max plan" } }),
      agent("codex", "Codex", notInstalled),
      agent("antigravity", "Antigravity", notInstalled),
    ]);
  });
  expect(pageText()).toContain("You're set. 1 agent ready.");
  expect(pageText()).toContain("Max plan");
  // Projects open once an agent is ready.
  expect(pageText()).toContain("Bring in your projects");
  expect(state.openExternal).toHaveBeenCalledOnce();
});

it("offers a copyable sign-in link when the browser blocks the pop-up", async () => {
  setup([agent("claudeAgent", "Claude Code", signedOut), agent("codex", "Codex")]);
  signInsStartWith({ claudeAgent: claudeBrowser(true) });
  state.openExternal.mockImplementation(createLocalApi().shell.openExternal);
  await using _screen = await mountWelcome();
  using _blockedPopup = vi.spyOn(window, "open").mockReturnValue(null);
  using writeText = vi
    .spyOn(navigator.clipboard, "writeText")
    .mockRejectedValueOnce(new Error("Denied."));
  using copyFailed = vi.spyOn(console, "error").mockImplementation(() => {});

  await click("Set up Claude Code");
  await vi.waitFor(() => expect(pageText()).toContain("This opens claude.ai in a new tab."));
  await click("Open claude.ai");
  await vi.waitFor(() => expect(pageText()).toContain("Could not open the sign-in page."));
  await click("Copy link");
  await vi.waitFor(() => expect(copyFailed).toHaveBeenCalled());
  expect(document.querySelector('input[aria-label="Code from claude.ai"]')).toBeNull();

  writeText.mockResolvedValue(undefined);
  await click("Copy link");
  await vi.waitFor(() => screenInput("Code from claude.ai"));
  expect(writeText).toHaveBeenLastCalledWith("https://claude.ai/oauth/authorize?code=true");
  // The row still says what to do with the copied link.
  expect(pageText()).toContain("Copy the link and open it in your browser.");
  expect(pageText()).not.toContain("claude.ai opened");
});

it("opens the next agent once one is ready: a device code for Codex", async () => {
  setup([
    agent("claudeAgent", "Claude Code", signedOut),
    agent("codex", "Codex", signedOut),
    agent("antigravity", "Antigravity"),
  ]);
  signInsStartWith({ claudeAgent: claudeBrowser(true), codex: codexDeviceCode });
  await using _screen = await mountWelcome();

  await click("Set up all");
  await vi.waitFor(() => expect(pageText()).toContain("Sign in at claude.ai"));
  expect(pageText()).toContain("Installed · up next");
  expect(state.startProviderAuth).toHaveBeenCalledOnce();

  await act(async () => {
    setAuth("claudeAgent", signIn("claudeAgent", { phase: "succeeded" }));
    setProviders([
      agent("claudeAgent", "Claude Code"),
      agent("codex", "Codex", signedOut),
      agent("antigravity", "Antigravity"),
    ]);
  });
  await vi.waitFor(() => expect(state.startProviderAuth).toHaveBeenCalledTimes(2));
  await vi.waitFor(() => expect(pageText()).toContain("K7QF-2MXD"));
  expect(pageText()).toContain("Copy your code");
  await click("Copy code");
  expect(pageText()).toContain("Enter it at auth.openai.com");
  expect(pageText()).toContain(
    "First time? Turn on device code sign-in in ChatGPT security settings.",
  );
  expect(state.openExternal).not.toHaveBeenCalled();
  await click("Open auth.openai.com");
  expect(state.openExternal).toHaveBeenCalledWith("https://auth.openai.com/codex/device");
  expect(pageText()).toContain("This page updates when you are done.");
  expect(pageText()).not.toMatch(NO_CHATGPT_CONNECTION);
});

it("has two steps when the sign-in page finishes the sign-in on this machine", async () => {
  setup([agent("claudeAgent", "Claude Code", signedOut), agent("codex", "Codex")]);
  signInsStartWith({ claudeAgent: claudeBrowser(false) });
  await using _screen = await mountWelcome();

  await click("Set up Claude Code");
  await vi.waitFor(() => expect(pageText()).toContain("Step 2 of 2"));
  expect(pageText()).not.toContain("Paste the code");
  await click("Open claude.ai");
  expect(pageText()).toContain("Finish signing in at claude.ai.");
});

it("shows why an install failed and tries again on Retry", async () => {
  setup([agent("claudeAgent", "Claude Code", notInstalled), agent("codex", "Codex")]);
  await using _screen = await mountWelcome();

  await click("Set up Claude Code");
  await vi.waitFor(() => expect(state.installManagedTool).toHaveBeenCalledOnce());
  await act(async () =>
    setTool("claude-code", {
      operation: operation("claude-code-install", { state: "failed", message: "No network." }),
    }),
  );
  await vi.waitFor(() => expect(pageText()).toContain("No network."));
  await click("Retry");
  await vi.waitFor(() => expect(state.installManagedTool).toHaveBeenCalledTimes(2));
});

it("offers the server's other sign-in methods and a terminal, and restarts with the one picked", async () => {
  setup([agent("claudeAgent", "Claude Code", signedOut), agent("codex", "Codex")]);
  signInsStartWith({ claudeAgent: claudeBrowser(true) });
  await using _screen = await mountWelcome();

  await click("Set up Claude Code");
  await vi.waitFor(() => expect(pageText()).toContain("Sign in at claude.ai"));
  expect(pageText()).not.toContain("Anthropic Console");
  await click("Other ways to sign in");
  button("Single sign-on");
  button("Use a terminal");
  await click("Anthropic Console");
  await vi.waitFor(() => expect(state.startProviderAuth).toHaveBeenCalledTimes(2));
  expect(state.cancelProviderAuth).toHaveBeenCalledOnce();
  expect(state.startProviderAuth.mock.calls[1]![0].input.methodId).toBe("console");
});

it("stops a sign-in that was still starting when setup is cancelled", async () => {
  setup([agent("claudeAgent", "Claude Code", signedOut), agent("codex", "Codex")]);
  const started = Promise.withResolvers<unknown>();
  state.startProviderAuth.mockReturnValue(started.promise);
  await using _screen = await mountWelcome();

  await click("Set up Claude Code");
  await vi.waitFor(() => expect(state.startProviderAuth).toHaveBeenCalledOnce());
  await click("Cancel setup: Claude Code");
  expect(state.cancelProviderAuth).not.toHaveBeenCalled();
  await act(async () => started.resolve(AsyncResult.success(signIn("claudeAgent", {}))));
  await vi.waitFor(() =>
    expect(state.cancelProviderAuth).toHaveBeenCalledWith({
      environmentId: primaryId,
      input: { instanceId: "claudeAgent", flowId: "claudeAgent-flow" },
    }),
  );
});

it("keeps the sign-in a second Set up was given when the cancelled start answers late", async () => {
  setup([agent("claudeAgent", "Claude Code", signedOut), agent("codex", "Codex")]);
  const first = Promise.withResolvers<unknown>();
  const second = Promise.withResolvers<unknown>();
  state.startProviderAuth.mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
  await using _screen = await mountWelcome();

  await click("Set up Claude Code");
  await vi.waitFor(() => expect(state.startProviderAuth).toHaveBeenCalledOnce());
  await click("Cancel setup: Claude Code");
  await click("Set up Claude Code");
  await vi.waitFor(() => expect(state.startProviderAuth).toHaveBeenCalledTimes(2));
  // The server gives the running flow to both starts.
  const flow = AsyncResult.success(signIn("claudeAgent", {}));
  await act(async () => first.resolve(flow));
  await act(async () => second.resolve(flow));
  expect(state.cancelProviderAuth).not.toHaveBeenCalled();
});

it("stops an install that was still starting when setup is cancelled", async () => {
  setup([agent("claudeAgent", "Claude Code", notInstalled), agent("codex", "Codex")]);
  const started = Promise.withResolvers<unknown>();
  state.installManagedTool.mockReturnValueOnce(started.promise);
  await using _screen = await mountWelcome();

  await click("Set up Claude Code");
  await vi.waitFor(() => expect(state.installManagedTool).toHaveBeenCalledOnce());
  await click("Cancel setup: Claude Code");
  expect(state.cancelManagedTool).not.toHaveBeenCalled();
  await act(async () => started.resolve(AsyncResult.success(operation("claude-code-install"))));
  await vi.waitFor(() =>
    expect(state.cancelManagedTool).toHaveBeenCalledWith({
      environmentId: primaryId,
      input: { tool: "claude-code" },
    }),
  );
});

it("shows why an install could not start, and never treats or stops another instance's install as its own", async () => {
  setup([agent("codex", "Codex", notInstalled), agent("claudeAgent", "Claude Code")]);
  const busy = "Another Codex install is running on this computer. Try again when it finishes.";
  state.installManagedTool.mockResolvedValueOnce(AsyncResult.failure(Cause.fail(new Error(busy))));
  await using _screen = await mountWelcome();

  // The tool's state shows an install another Codex instance started.
  await act(async () => setTool("codex", { operation: operation("codex-work-install") }));
  expect(pageText()).not.toContain("Preparing…");
  await click("Set up Codex");
  await vi.waitFor(() => expect(pageText()).toContain(busy));
  expect(pageText()).not.toContain("Preparing…");
  button("Retry");
  await click("Cancel setup: Codex");
  await act(async () => {});
  expect(state.cancelManagedTool).not.toHaveBeenCalled();
});

it("moves on to the sign-in once the install finishes", async () => {
  setup([agent("antigravity", "Antigravity", notInstalled), agent("claudeAgent", "Claude Code")]);
  signInsStartWith({});
  await using _screen = await mountWelcome();

  await click("Set up Antigravity");
  await vi.waitFor(() => expect(state.installManagedTool).toHaveBeenCalled());
  state.refreshProviders.mockClear();
  await act(async () =>
    setTool("antigravity", {
      installation: "ready",
      active: { version: "1.0.0", source: "google" },
      operation: operation("antigravity-install", { state: "succeeded", phase: null }),
    }),
  );
  await vi.waitFor(() => expect(state.refreshProviders).toHaveBeenCalled());
  expect(pageText()).not.toContain("Preparing…");
  expect(state.startProviderAuth).not.toHaveBeenCalled();
  await act(async () =>
    setProviders([
      agent("antigravity", "Antigravity", signedOut),
      agent("claudeAgent", "Claude Code"),
    ]),
  );
  // The sign-in step is current: it starts by itself.
  await vi.waitFor(() =>
    expect(state.startProviderAuth.mock.calls[0]?.[0].input.instanceId).toBe("antigravity"),
  );
});

it("keeps a sign-in handed to a terminal from starting again by itself", async () => {
  setup([agent("claudeAgent", "Claude Code", signedOut), agent("codex", "Codex", signedOut)]);
  // Welcome reopens while a sign-in it started earlier still runs.
  setAuth("claudeAgent", signIn("claudeAgent", claudeBrowser(true)));
  await using _screen = await mountWelcome();

  await click("Set up Claude Code");
  await vi.waitFor(() => expect(pageText()).toContain("Sign in at claude.ai"));
  await click("Other ways to sign in");
  await click("Use a terminal");
  expect(state.cancelProviderAuth).toHaveBeenCalledWith({
    environmentId: primaryId,
    input: { instanceId: "claudeAgent", flowId: "claudeAgent-flow" },
  });
  await act(async () => setAuth("claudeAgent", signIn("claudeAgent", { phase: "cancelled" })));
  await vi.waitFor(() => expect(pageText()).toContain("Sign-in stopped."));
  expect(state.startProviderAuth).not.toHaveBeenCalled();
  button("Start again");
  // Set up all queues Codex behind it; Claude Code's sign-in still waits for a click.
  await click("Set up all");
  expect(pageText()).toContain("Sign-in stopped.");
  expect(state.startProviderAuth).not.toHaveBeenCalled();
});

it("offers Set up again for a finished agent whose status changes, keeping the open one", async () => {
  setup([
    agent("claudeAgent", "Claude Code", signedOut),
    agent("codex", "Codex", signedOut),
    agent("antigravity", "Antigravity"),
  ]);
  signInsStartWith({ claudeAgent: claudeBrowser(true), codex: codexDeviceCode });
  await using _screen = await mountWelcome();

  await click("Set up all");
  await vi.waitFor(() => expect(pageText()).toContain("Sign in at claude.ai"));
  await act(async () =>
    setProviders([
      agent("claudeAgent", "Claude Code"),
      agent("codex", "Codex", signedOut),
      agent("antigravity", "Antigravity"),
    ]),
  );
  await vi.waitFor(() => expect(pageText()).toContain("K7QF-2MXD"));
  await act(async () =>
    setProviders([
      agent("claudeAgent", "Claude Code", signedOut),
      agent("codex", "Codex", signedOut),
      agent("antigravity", "Antigravity"),
    ]),
  );
  expect(pageText()).toContain("K7QF-2MXD");
  button("Set up Claude Code");
});

it("does not restart a sign-in with another method once setup is cancelled", async () => {
  setup([agent("claudeAgent", "Claude Code", signedOut), agent("codex", "Codex")]);
  signInsStartWith({ claudeAgent: claudeBrowser(true) });
  await using _screen = await mountWelcome();

  await click("Set up Claude Code");
  await vi.waitFor(() => expect(pageText()).toContain("Sign in at claude.ai"));
  const stopped = Promise.withResolvers<unknown>();
  state.cancelProviderAuth.mockReturnValue(stopped.promise);
  await click("Other ways to sign in");
  await click("Anthropic Console");
  await click("Cancel setup: Claude Code");
  await act(async () => stopped.resolve(AsyncResult.success(undefined)));
  expect(state.startProviderAuth).toHaveBeenCalledOnce();
});

it("signs in through the terminal on a server that cannot sign in for the user", async () => {
  setup([
    agent("claudeAgent", "Claude Code", { ...signedOut, setup: undefined }),
    agent("codex", "Codex"),
  ]);
  await using _screen = await mountWelcome();

  await click("Set up Claude Code");
  await click("Open terminal");
  await vi.waitFor(() => expect(state.writeTerminal).toHaveBeenCalledOnce());
  expect(state.writeTerminal.mock.calls[0]![0].input.data).toBe("claude auth login");
  expect(state.startProviderAuth).not.toHaveBeenCalled();
});

it("keeps a signed-in ChatGPT account ready, and moves a signed-out one to Codex's own sign-in", async () => {
  const codexWork = ProviderInstanceId.make("codex-work");
  const managed = {
    [ProviderInstanceId.make("codex")]: {
      driver: ProviderDriverKind.make("codex"),
      config: { setupMode: "managed" },
    },
    [codexWork]: {
      driver: ProviderDriverKind.make("codex"),
      enabled: false,
      config: { setupMode: "managed" },
    },
  };
  setup(
    [agent("codex", "Codex", { auth: { status: "authenticated", label: "Pro plan" } })],
    managed,
  );
  {
    await using _screen = await mountWelcome();
    expect(pageText()).toContain("Pro plan");
    expect(pageText()).not.toMatch(NO_CHATGPT_CONNECTION);
  }

  setup(
    [
      agent("codex", "Codex", signedOut),
      agent("codex", "Codex Work", { ...signedOut, instanceId: codexWork }),
    ],
    managed,
  );
  await using _screen = await mountWelcome();
  await click("Set up Codex");
  await vi.waitFor(() => expect(state.mutateProviderInstance).toHaveBeenCalledOnce());
  const saved = () =>
    state.mutateProviderInstance.mock.lastCall![0].input.providerInstanceMutation.instance;
  expect(saved().config).toEqual({});

  // Turn on only enables a second account; it keeps its ChatGPT account mode.
  await click("Add more agents");
  await click("Turn on: Codex Work");
  await vi.waitFor(() => expect(state.mutateProviderInstance).toHaveBeenCalledTimes(2));
  expect(saved()).toMatchObject({ enabled: true, config: { setupMode: "managed" } });
});

it("installs the Codex CLI after Set up moves a signed-out ChatGPT account to Codex's own sign-in", async () => {
  type Instances = Record<string, { readonly config?: { readonly setupMode?: string } }>;
  type Config = { readonly settings: { readonly providerInstances: Instances } };
  type Mutation = { readonly instanceId: string; readonly instance: Instances[string] };
  setup([agent("codex", "Codex", notInstalled), agent("claudeAgent", "Claude Code")], {
    [ProviderInstanceId.make("codex")]: {
      driver: ProviderDriverKind.make("codex"),
      config: { setupMode: "managed" },
    },
  });
  const config = state.config as Atom.Writable<Config>;
  state.mutateProviderInstance.mockImplementation(
    async ({ input }: { input: { providerInstanceMutation: Mutation } }) => {
      const { instanceId, instance } = input.providerInstanceMutation;
      const current = appAtomRegistry.get(config);
      appAtomRegistry.set(config, {
        ...current,
        settings: {
          ...current.settings,
          providerInstances: { ...current.settings.providerInstances, [instanceId]: instance },
        },
      });
      return AsyncResult.success(undefined);
    },
  );
  await using _screen = await mountWelcome();

  await click("Set up Codex");
  await vi.waitFor(() => expect(state.installManagedTool).toHaveBeenCalledOnce());
  expect(appAtomRegistry.get(config).settings.providerInstances.codex?.config).toEqual({});
  state.refreshProviders.mockClear();
  await act(async () =>
    setTool("codex", {
      operation: operation("codex-install", { state: "succeeded", phase: null }),
    }),
  );
  await vi.waitFor(() =>
    expect(state.refreshProviders).toHaveBeenCalledWith({
      environmentId: primaryId,
      input: { instanceId: "codex" },
    }),
  );
  expect(pageText()).not.toContain("Preparing…");
});
