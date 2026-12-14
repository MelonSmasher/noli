import {
  type AccountRecord,
  AccountId,
  type ManagedToolKey,
  type ManagedToolOperation,
  type ManagedToolStatus,
  type MeshStatus,
  ProviderDriverKind,
  ProviderInstanceId,
  type ServerProvider,
} from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  awaitsReleaseCheck,
  clientRows,
  clientSettleBudgetMs,
  clientsToInstall,
  harnessesToAdd,
  harnessToAddFor,
  meshStep,
  NO_FIRST_RUN_CHOICES,
  releaseCheckAnswered,
  waitingFleetAccounts,
} from "./firstRunSteps.logic";

const mesh = (overrides: Partial<MeshStatus> = {}): MeshStatus => ({
  available: true,
  enabled: true,
  state: "needs_login",
  authUrl: "https://login.tailscale.com/a/1",
  error: null,
  instanceId: "this",
  name: "studio",
  peers: [],
  servers: [],
  controllers: [],
  pairings: [],
  ...overrides,
});

const tool = (
  key: ManagedToolKey,
  overrides: Partial<ManagedToolStatus> = {},
): ManagedToolStatus => ({
  tool: key,
  label: key,
  supported: true,
  installation: "missing",
  active: null,
  previous: null,
  offer: { id: "a".repeat(32), version: "1.0.0" },
  checking: false,
  checkedAt: null,
  checkError: null,
  operation: null,
  ...overrides,
});
const ALL_TOOLS = (["claude-code", "codex", "antigravity", "gh", "glab", "opencode"] as const).map(
  (key) => tool(key),
);

const operation = (overrides: Partial<ManagedToolOperation>): ManagedToolOperation => ({
  id: "op",
  kind: "install",
  offerId: null,
  state: "running",
  phase: "downloading",
  version: null,
  message: null,
  startedAt: 1,
  finishedAt: null,
  ...overrides,
});

let nextAccount = 0;
const account = (overrides: Partial<AccountRecord>): AccountRecord => {
  nextAccount += 1;
  return {
    id: AccountId.make(`00000000-0000-4000-8000-${String(nextAccount).padStart(12, "0")}`),
    kind: "claude",
    label: "Claude",
    identity: {},
    state: "needs_sign_in",
    scope: "fleet",
    enabled: true,
    order: 0,
    weight: 1,
    credentialGeneration: 0,
    ...overrides,
  };
};

const provider = (driver: string, instanceId = `account-${driver}`): ServerProvider => ({
  instanceId: ProviderInstanceId.make(instanceId),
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

const allowAll = () => true;
const drivers = (harnesses: ReadonlyArray<{ readonly driver: string }>) =>
  harnesses.map((harness) => harness.driver);

describe("a fresh machine", () => {
  it("adds an account for the three sign-in harnesses and selects their clients, but not OpenCode, gh or glab", () => {
    expect(drivers(harnessesToAdd([], allowAll))).toEqual(["claudeAgent", "codex", "antigravity"]);
    const rows = clientRows({ automaticChecks: true, tools: ALL_TOOLS }, [], NO_FIRST_RUN_CHOICES);
    expect(rows.map((row) => [row.tool, row.selected])).toEqual([
      ["claude-code", true],
      ["codex", true],
      ["antigravity", true],
      ["opencode", false],
      ["gh", false],
      ["glab", false],
    ]);
    expect(clientsToInstall(rows).map((row) => row.tool)).toEqual([
      "claude-code",
      "codex",
      "antigravity",
    ]);
  });

  it("installs OpenCode only when checked, and never offers an OpenCode account", () => {
    const rows = clientRows({ automaticChecks: true, tools: ALL_TOOLS }, [], {
      meshSkipped: false,
      tools: { opencode: true },
    });
    expect(clientsToInstall(rows).map((row) => row.tool)).toContain("opencode");
    expect(harnessToAddFor("opencode", harnessesToAdd([], allowAll))).toBeNull();
  });

  it("waits for the provider list before offering any account", () => {
    expect(harnessesToAdd(null, allowAll)).toEqual([]);
  });

  it("offers no account for a harness that has an instance or that policy forbids", () => {
    const toAdd = harnessesToAdd(
      [provider("codex")],
      (driver) => driver !== ProviderDriverKind.make("antigravity"),
    );
    expect(drivers(toAdd)).toEqual(["claudeAgent"]);
  });
});

describe("a machine joining a fleet", () => {
  const shared = account({ kind: "codex", label: "Work Codex", awaitingFleetCredential: true });

  it("waits only on accounts the server marks, never an unsigned or expired one kept here", () => {
    const added = account({ kind: "claude" });
    const expired = account({ kind: "codex", credentialGeneration: 3 });
    expect(waitingFleetAccounts([shared, added, expired], true)).toEqual([shared]);
  });

  it("treats nothing as shared on a machine outside a fleet, and skips forge accounts", () => {
    expect(waitingFleetAccounts([shared], false)).toEqual([]);
    expect(
      waitingFleetAccounts([account({ kind: "github", awaitingFleetCredential: true })], true),
    ).toEqual([]);
  });

  it("preselects gh and glab once a forge account of their kind exists", () => {
    const rows = clientRows(
      { automaticChecks: true, tools: ALL_TOOLS },
      [account({ kind: "github", state: "ready" })],
      NO_FIRST_RUN_CHOICES,
    );
    expect(rows.find((row) => row.tool === "gh")?.selected).toBe(true);
    expect(rows.find((row) => row.tool === "glab")?.selected).toBe(false);
  });
});

describe("the Mesh step", () => {
  it("applies only to this machine's own server with a running helper", () => {
    expect(meshStep(mesh(), false, NO_FIRST_RUN_CHOICES)).toBeNull();
    expect(meshStep(mesh({ available: false }), true, NO_FIRST_RUN_CHOICES)).toBeNull();
    expect(meshStep(null, true, NO_FIRST_RUN_CHOICES)).toBeNull();
  });

  it("names the helper's state and is done once online", () => {
    expect(meshStep(mesh(), true, NO_FIRST_RUN_CHOICES)).toEqual({
      phase: "needsLogin",
      skipped: false,
      done: false,
    });
    expect(
      meshStep(mesh({ enabled: false, state: "disabled" }), true, NO_FIRST_RUN_CHOICES)?.phase,
    ).toBe("off");
    expect(meshStep(mesh({ state: "online" }), true, NO_FIRST_RUN_CHOICES)?.done).toBe(true);
  });

  it("stays skipped by choice until the machine comes online", () => {
    const skipped = { ...NO_FIRST_RUN_CHOICES, meshSkipped: true };
    expect(meshStep(mesh(), true, skipped)).toEqual({
      phase: "needsLogin",
      skipped: true,
      done: true,
    });
    expect(meshStep(mesh({ state: "online" }), true, skipped)?.skipped).toBe(false);
  });
});

describe("the clients step", () => {
  it("keeps a skipped tool unselected and installs neither it nor one that is running", () => {
    const rows = clientRows(
      {
        automaticChecks: true,
        tools: [
          tool("claude-code"),
          tool("codex", { operation: operation({}) }),
          tool("antigravity", { active: { version: "2.0.0", source: "google" } }),
        ],
      },
      [],
      { meshSkipped: false, tools: { "claude-code": false } },
    );
    expect(clientsToInstall(rows)).toEqual([]);
    expect(rows.find((row) => row.tool === "antigravity")?.version).toBe("2.0.0");
  });

  it("keeps a failed install's operation and leaves out unsupported tools", () => {
    const failed = operation({ state: "failed", message: "Disk full" });
    const rows = clientRows(
      {
        automaticChecks: true,
        tools: [tool("claude-code", { operation: failed }), tool("gh", { supported: false })],
      },
      [],
      NO_FIRST_RUN_CHOICES,
    );
    expect(rows).toHaveLength(1);
    expect(rows[0]?.failed).toBe(failed);
    expect(rows[0]?.running).toBeNull();
  });

  it("waits on a release check until one has answered, and only then reports no release", () => {
    const [unchecked, running, answered] = clientRows(
      {
        automaticChecks: false,
        tools: [
          tool("claude-code", { offer: null }),
          tool("codex", { offer: null, checking: true, checkedAt: 5 }),
          tool("antigravity", { offer: null, checkedAt: 5, checkError: "Feed unreachable" }),
        ],
      },
      [],
      NO_FIRST_RUN_CHOICES,
    );
    expect(unchecked).toMatchObject({ offerId: null, checkedAt: null, checking: false });
    expect(running).toMatchObject({ checkedAt: 5, checking: true });
    expect(answered).toMatchObject({ checkedAt: 5, checkError: "Feed unreachable" });
    expect([unchecked, running, answered].map((row) => row && awaitsReleaseCheck(row))).toEqual([
      true,
      true,
      false,
    ]);

    // A check that was running at 5 has answered only once it finishes again.
    const codex = (overrides: Partial<ManagedToolStatus>) =>
      tool("codex", { offer: null, checkedAt: 5, ...overrides });
    expect(releaseCheckAnswered(codex({ checking: true }), 5)).toBe(false);
    expect(releaseCheckAnswered(codex({}), 5)).toBe(false);
    expect(releaseCheckAnswered(codex({ checkedAt: 9 }), 5)).toBe(true);
    expect(releaseCheckAnswered(tool("codex", { checkedAt: null }), null)).toBe(true);
    expect(releaseCheckAnswered(tool("codex", { offer: null, checkedAt: null }), null)).toBe(false);
    expect(releaseCheckAnswered(undefined, null)).toBe(true);
  });

  it("gives Antigravity's slow first start a longer budget than the other tools", () => {
    expect(clientSettleBudgetMs("antigravity")).toBe(120_000);
    expect(clientSettleBudgetMs("codex")).toBe(45_000);
  });
});

describe("a setup link", () => {
  it("adds the harness it names only while that harness has no instance", () => {
    const toAdd = harnessesToAdd([], allowAll);
    expect(harnessToAddFor("codex", toAdd)?.kind).toBe("codex");
    expect(harnessToAddFor("codex", harnessesToAdd([provider("codex")], allowAll))).toBeNull();
    expect(harnessToAddFor("account-x", toAdd)).toBeNull();
    expect(harnessToAddFor(undefined, toAdd)).toBeNull();
  });
});
