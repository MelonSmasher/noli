import {
  type AccountRecord,
  type AccountSignInKind,
  type ManagedToolKey,
  type ManagedToolOperation,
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
  /** The release this machine offers now; null when it offers none. */
  readonly offerId: string | null;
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
        checkError: status.checkError,
      },
    ];
  });
}

/** Selected clients that still need an install this machine can start now. */
export const clientsToInstall = (rows: ReadonlyArray<FirstRunClientRow>) =>
  rows.filter((row) => row.selected && row.version === null && row.running === null);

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
 * Accounts another machine shared whose sealed sign-in has not reached this one yet. A fleet
 * account received without a local record arrives as `needs_sign_in` with generation 0; one with
 * a later generation had a credential that stopped working, so it needs a fresh sign-in instead.
 */
export function waitingFleetAccounts(
  accounts: ReadonlyArray<AccountRecord>,
  inFleet: boolean,
  addedHere: ReadonlySet<string>,
): ReadonlyArray<AccountRecord> {
  if (!inFleet) return [];
  return accounts.filter(
    (account) =>
      account.scope === "fleet" &&
      account.state === "needs_sign_in" &&
      account.credentialGeneration === 0 &&
      FIRST_RUN_HARNESSES.some((harness) => harness.kind === account.kind) &&
      !addedHere.has(account.id),
  );
}

/** How long a shared sign-in may take to arrive before the first run suggests signing in here. */
export const FLEET_SIGN_IN_PATIENCE_MS = 120_000;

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
