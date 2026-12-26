/**
 * How a provider driver runs its managed tool (port plan §5.4, §5.6: there is no user-set
 * binary). A session leases the active release for its whole life; probes and other short
 * work use the store's `current` path, which follows the active release across updates.
 */
import type {
  ClaudeSettings,
  CodexSettings,
  ManagedToolKey,
  ManagedToolsState,
} from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import * as SubscriptionRef from "effect/SubscriptionRef";

import * as ManagedToolStore from "./ManagedToolStore.ts";

/**
 * The published managed-tools state, shared with provider drivers so a missing tool's status can
 * name its offer. Separate from `ManagedTools`, which depends on the registry drivers are built in.
 */
export class ManagedToolsStateRef extends Context.Service<
  ManagedToolsStateRef,
  SubscriptionRef.SubscriptionRef<ManagedToolsState>
>()("noli/managedTools/managedExecutable/ManagedToolsStateRef") {}

/** The version a missing or damaged tool would install now, if any. */
const offeredVersion = (tool: ManagedToolKey) =>
  ManagedToolsStateRef.pipe(
    Effect.flatMap(SubscriptionRef.get),
    Effect.map(
      (current) => current.tools.find((entry) => entry.tool === tool)?.offer?.version ?? null,
    ),
  );

/** A not-installed status line that names the release Settings → About → Tools would install. */
export const notInstalledMessage = Effect.fn("ManagedExecutable.notInstalledMessage")(function* (
  error: ManagedToolNotInstalledError,
) {
  const version = yield* offeredVersion(error.tool);
  return version === null ? error.message : `${error.message} Version ${version} is available.`;
});

/** Each provider tool's executable inside its release's `files/`; `.exe` is added on Windows. */
export const MANAGED_PROVIDER_EXECUTABLES = {
  codex: "bin/codex",
  "claude-code": "package/claude",
  antigravity: "antigravity",
  opencode: "package/bin/opencode",
} as const;
export type ManagedProviderTool = keyof typeof MANAGED_PROVIDER_EXECUTABLES;

const LABELS: Record<ManagedProviderTool, string> = {
  codex: "Codex",
  "claude-code": "Claude Code",
  antigravity: "Antigravity",
  opencode: "OpenCode",
};

/** A driver's settings with the executable it runs and the home Noli owns for it; the user sets neither. */
export type CodexRuntimeSettings = CodexSettings & {
  readonly binaryPath: string;
  /** The instance's `CODEX_HOME`. */
  readonly homePath: string;
};
export type ClaudeRuntimeSettings = ClaudeSettings & {
  readonly binaryPath: string;
  /** `CLAUDE_CONFIG_DIR`, shared by every Claude instance. */
  readonly homePath: string;
};

/**
 * Codex's quiet defaults (`config.toml` keys): its own updater off (`ManagedTools` installs every
 * release), analytics and feedback uploads off, and its sign-in kept in a file, never a keyring.
 * Retries belong to a model provider entry, and Codex refuses to redefine its built-in `openai`,
 * so they stay on.
 */
export const CODEX_MANAGED_ARGS = [
  "check_for_update_on_startup=false",
  "analytics.enabled=false",
  "feedback.enabled=false",
  'cli_auth_credentials_store="file"',
]
  .map((setting) => `-c ${JSON.stringify(setting)}`)
  .join(" ");

/**
 * Claude Code's quiet defaults: its updater, telemetry, error reports and other nonessential
 * traffic off, and its retries off so Noli moves a turn on instead.
 */
export const CLAUDE_MANAGED_ENVIRONMENT = {
  DISABLE_AUTOUPDATER: "1",
  DISABLE_TELEMETRY: "1",
  DISABLE_ERROR_REPORTING: "1",
  CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
  CLAUDE_CODE_MAX_RETRIES: "0",
} as const;

/**
 * Antigravity's quiet defaults: its updater off (only the literal "true" works), its model retries
 * off, and its sign-in kept in a file, never a keyring. Telemetry is a flag on `acp`
 * (`--disable-telemetry`), not a variable.
 */
export const ANTIGRAVITY_MANAGED_ENVIRONMENT = {
  AGY_CLI_DISABLE_AUTO_UPDATE: "true",
  AGY_CLI_MODEL_API_MAX_RETRIES: "0",
  AGY_CLI_FORCE_FILE_TOKEN_STORAGE: "1",
} as const;

/**
 * OpenCode's quiet defaults (spike OC-S1): no model catalog fetch, no read of Claude Code's
 * config, no free Zen models, no project config overriding Noli's, no release channel lookup and
 * no updater. With these set a turn reaches nothing off the machine but its own endpoint.
 */
export const OPENCODE_MANAGED_ENVIRONMENT = {
  OPENCODE_DISABLE_MODELS_FETCH: "1",
  OPENCODE_DISABLE_CLAUDE_CODE: "1",
  OPENCODE_DISABLE_FREE_MODELS: "1",
  OPENCODE_DISABLE_PROJECT_CONFIG: "1",
  OPENCODE_DISABLE_CHANNEL_DB: "1",
  OPENCODE_DISABLE_AUTOUPDATE: "1",
} as const;

export class ManagedToolNotInstalledError extends Schema.TaggedError<ManagedToolNotInstalledError>()(
  "ManagedToolNotInstalledError",
  {
    tool: Schema.Literals(["codex", "claude-code", "antigravity", "opencode"]),
    state: Schema.Literals(["missing", "damaged", "unreadable"]),
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    const label = LABELS[this.tool];
    switch (this.state) {
      case "missing":
        return `${label} is not installed. Install it in Settings → About → Tools.`;
      case "damaged":
        return `The installed ${label} is damaged. Reinstall it in Settings → About → Tools.`;
      case "unreadable":
        return `${label}'s installation could not be read. Reinstall it in Settings → About → Tools.`;
    }
  }
}

export const isManagedToolNotInstalledError = Schema.is(ManagedToolNotInstalledError);

export interface ManagedExecutable {
  readonly executablePath: string;
  readonly version: string;
}

/** `current/<executable>`: valid for as long as the tool stays installed, whatever its version. */
export const currentExecutablePath = (
  store: ManagedToolStore.ManagedToolStore["Service"],
  tool: ManagedProviderTool,
  platform: NodeJS.Platform,
) =>
  `${store.currentDirectory(tool)}/${MANAGED_PROVIDER_EXECUTABLES[tool]}${platform === "win32" ? ".exe" : ""}`;

const notInstalled =
  (tool: ManagedProviderTool) => (cause: ManagedToolStore.ManagedToolStoreError) =>
    new ManagedToolNotInstalledError({ tool, state: "unreadable", cause });

/** The active release through `current`, for work that does not outlive the call. */
export const resolveManagedExecutable = Effect.fn("ManagedExecutable.resolve")(function* (
  tool: ManagedProviderTool,
) {
  const store = yield* ManagedToolStore.ManagedToolStore;
  const state = yield* store.inspect(tool).pipe(Effect.mapError(notInstalled(tool)));
  if (state._tag !== "Ready") {
    return yield* new ManagedToolNotInstalledError({
      tool,
      state: state._tag === "Missing" ? "missing" : "damaged",
    });
  }
  return {
    executablePath: currentExecutablePath(store, tool, yield* HostProcess.Platform),
    version: state.active.version,
  } satisfies ManagedExecutable;
});

/** The active release's own path, kept on disk until the caller's scope (a session) closes. */
export const acquireManagedExecutable = Effect.fn("ManagedExecutable.acquire")(function* (
  tool: ManagedProviderTool,
) {
  const store = yield* ManagedToolStore.ManagedToolStore;
  const lease = yield* store.lease(tool).pipe(
    Effect.catchTags({
      ManagedToolMissingError: () =>
        Effect.fail(new ManagedToolNotInstalledError({ tool, state: "missing" })),
      ManagedToolDamagedError: () =>
        Effect.fail(new ManagedToolNotInstalledError({ tool, state: "damaged" })),
      ManagedToolRecordError: (cause) => Effect.fail(notInstalled(tool)(cause)),
      ManagedToolPlanError: (cause) => Effect.fail(notInstalled(tool)(cause)),
      ManagedToolFileError: (cause) => Effect.fail(notInstalled(tool)(cause)),
    }),
  );
  return {
    executablePath: lease.executablePath,
    version: lease.release.version,
  } satisfies ManagedExecutable;
});
