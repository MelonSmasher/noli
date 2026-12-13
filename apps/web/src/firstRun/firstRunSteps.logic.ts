import {
  type AccountRecord,
  type AccountSignInKind,
  type ManagedToolKey,
  type ManagedToolOperation,
  type ManagedToolStatus,
  type ManagedToolsState,
  type MeshStatus,
  ProviderDriverKind,
  type ServerProvider,
} from "@noli/contracts";

/** The harnesses the first run adds an account for, in the Welcome page's order. */
export const FIRST_RUN_HARNESSES = [
  { driver: "claudeAgent", kind: "claude", tool: "claude-code", name: "Claude Code" },
  { driver: "codex", kind: "codex", tool: "codex", name: "Codex" },
  { driver: "antigravity", kind: "antigravity", tool: "antigravity", name: "Antigravity" },
] as const satisfies ReadonlyArray<{
  readonly driver: string;
  readonly kind: AccountSignInKind;
  readonly tool: ManagedToolKey;
  readonly name: string;
}>;
export type FirstRunHarness = (typeof FIRST_RUN_HARNESSES)[number];

const CLIENT_TOOL_ORDER: ReadonlyArray<ManagedToolKey> = [
  "claude-code",
  "codex",
  "antigravity",
  "opencode",
  "gh",
  "glab",
];

// Antigravity's first health check unpacks about 1 GB and can take 90 s.
const SETTLE_BUDGET_MS: Partial<Record<ManagedToolKey, number>> = { antigravity: 120_000 };
const DEFAULT_SETTLE_BUDGET_MS = 45_000;

/** How long the first run waits on the providers stream after a tool's install or account add. */
export const clientSettleBudgetMs = (tool: ManagedToolKey) =>
  SETTLE_BUDGET_MS[tool] ?? DEFAULT_SETTLE_BUDGET_MS;

/** A machine's first-run choices the server cannot see, stored per client. */
export interface FirstRunChoices {
  readonly meshSkipped: boolean;
  /** Tools the user checked or unchecked; others keep their default. */
  readonly tools: Readonly<Partial<Record<ManagedToolKey, boolean>>>;
}

export const NO_FIRST_RUN_CHOICES: FirstRunChoices = { meshSkipped: false, tools: {} };

export type MeshStepPhase = "off" | "starting" | "needsLogin" | "online" | "error";

/**
 * The Mesh step, or null where it does not apply: only this machine's own server runs the Mesh
 * helper, so another environment, or a machine whose helper is missing, shows no step.
 */
export function meshStep(
  status: MeshStatus | null,
  isPrimary: boolean,
  choices: FirstRunChoices,
): { readonly phase: MeshStepPhase; readonly skipped: boolean; readonly done: boolean } | null {
  if (!isPrimary || status === null || !status.available) return null;
  const phase: MeshStepPhase =
    status.state === "online"
      ? "online"
      : status.state === "needs_login"
        ? "needsLogin"
        : status.state === "starting"
          ? "starting"
          : status.state === "disabled" || !status.enabled
            ? "off"
            : "error";
  const skipped = choices.meshSkipped && phase !== "online";
  return { phase, skipped, done: phase === "online" || skipped };
}

export interface FirstRunClientRow {
  readonly tool: ManagedToolKey;
  readonly label: string;
  readonly selected: boolean;
  /** The active release's version; null until one is installed. */
  readonly version: string | null;
  readonly running: ManagedToolOperation | null;
  /** The latest install that failed or went stale, which keeps its message. */
  readonly failed: ManagedToolOperation | null;
  /** The release this machine offers now; null when it offers none or no check has found one yet. */
  readonly offerId: string | null;
  /** When the latest release check finished; null until one has. */
  readonly checkedAt: number | null;
  /** Whether a release check is running now. */
  readonly checking: boolean;
  readonly checkError: string | null;
}

/**
 * The clients step's rows. The three sign-in harnesses' clients start selected; `gh` and `glab`
 * start selected only once a forge account of their kind exists, since only those accounts need
 * them. OpenCode (about 274 MB) installs only on request: its custom endpoints are added in Settings.
 */
export function clientRows(
  state: ManagedToolsState | null,
  accounts: ReadonlyArray<AccountRecord>,
  choices: FirstRunChoices,
): ReadonlyArray<FirstRunClientRow> {
  if (state === null) return [];
  const forgeKinds = new Set(accounts.map((account) => account.kind));
  const preselected = (tool: ManagedToolKey) =>
    tool === "gh"
      ? forgeKinds.has("github")
      : tool === "glab"
        ? forgeKinds.has("gitlab")
        : tool !== "opencode";
  return CLIENT_TOOL_ORDER.flatMap((tool) => {
    const status = state.tools.find((entry) => entry.tool === tool);
    if (status === undefined || !status.supported) return [];
    const operation = status.operation;
    return [
      {
        tool,
        label: status.label,
        selected: choices.tools[tool] ?? preselected(tool),
        version: status.active?.version ?? null,
        running: operation?.state === "running" ? operation : null,
        failed:
          operation?.kind === "install" &&
          (operation.state === "failed" || operation.state === "stale")
            ? operation
            : null,
        offerId: status.offer?.id ?? null,
        checkedAt: status.checkedAt,
        checking: status.checking,
        checkError: status.checkError,
      },
    ];
  });
}

/** Selected clients that still need an install this machine can start now. */
export const clientsToInstall = (rows: ReadonlyArray<FirstRunClientRow>) =>
  rows.filter((row) => row.selected && row.version === null && row.running === null);

/**
 * Whether a tool that offers no release has yet to answer a release check: none has finished,
 * or one is running. The first automatic check runs up to a minute after the server starts, and
 * never while automatic checks are off.
 */
export const awaitsReleaseCheck = (tool: {
  readonly checkedAt: number | null;
  readonly checking: boolean;
}) => tool.checkedAt === null || tool.checking;

/**
 * Whether the release check a tool awaited has answered: it found a release, or a check that had
 * not finished at `since` (the tool's `checkedAt` then) has finished with an error or none. A tool
 * the state no longer lists has nothing left to wait for.
 */
export const releaseCheckAnswered = (status: ManagedToolStatus | undefined, since: number | null) =>
  status === undefined ||
  status.offer !== null ||
  (!status.checking && status.checkedAt !== null && status.checkedAt !== since);

/**
 * Harnesses with no provider instance yet, which the first run adds an account for. Harness
 * instances exist only for accounts, so a fresh machine lists all three.
 */
export function harnessesToAdd(
  providers: ReadonlyArray<ServerProvider> | null,
  isAllowed: (driver: ProviderDriverKind) => boolean,
): ReadonlyArray<FirstRunHarness> {
  if (providers === null) return [];
  return FIRST_RUN_HARNESSES.filter(
    (harness) =>
      isAllowed(ProviderDriverKind.make(harness.driver)) &&
      !providers.some((provider) => provider.driver === harness.driver),
  );
}

/**
 * Accounts another machine shared whose sealed sign-in has not reached this one yet: the server
 * marks a fleet account it has no record of until its credential arrives.
 */
export function waitingFleetAccounts(
  accounts: ReadonlyArray<AccountRecord>,
  inFleet: boolean,
): ReadonlyArray<AccountRecord> {
  if (!inFleet) return [];
  return accounts.filter(
    (account) =>
      account.awaitingFleetCredential === true &&
      FIRST_RUN_HARNESSES.some((harness) => harness.kind === account.kind),
  );
}

/**
 * What `/welcome?setup=` asks the first run to do: add an account for a harness that has no
 * instance. An existing instance is the agents section's to set up.
 */
export function harnessToAddFor(
  setup: string | undefined,
  toAdd: ReadonlyArray<FirstRunHarness>,
): FirstRunHarness | null {
  if (setup === undefined) return null;
  return toAdd.find((harness) => harness.driver === setup) ?? null;
}
