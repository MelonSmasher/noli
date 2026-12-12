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

/** A not-installed status line that names the release Settings → Tools would install. */
export const notInstalledMessage = Effect.fn("ManagedExecutable.notInstalledMessage")(function* (
  error: ManagedToolNotInstalledError,
) {
  const version = yield* offeredVersion(error.tool);
  return version === null ? error.message : `${error.message} Version ${version} is available.`;
});

/** Each provider tool's executable inside its release's `files/`, as its source installs it. */
export const MANAGED_PROVIDER_EXECUTABLES = {
  codex: "bin/codex",
  "claude-code": "package/claude",
  antigravity: "antigravity",
} as const;
export type ManagedProviderTool = keyof typeof MANAGED_PROVIDER_EXECUTABLES;

const LABELS: Record<ManagedProviderTool, string> = {
  codex: "Codex",
  "claude-code": "Claude Code",
  antigravity: "Antigravity",
};

/** A driver's settings with the executable it runs, which the user never sets. */
export type CodexRuntimeSettings = CodexSettings & { readonly binaryPath: string };
export type ClaudeRuntimeSettings = ClaudeSettings & { readonly binaryPath: string };

/** Codex's own updater stays off: `ManagedTools` installs every release (`config.toml` key). */
export const CODEX_UPDATER_OFF_ARGS = '-c "check_for_update_on_startup=false"';

/** Claude Code's own updater and its retries stay off; Noli moves a turn on instead. */
export const CLAUDE_MANAGED_ENVIRONMENT = {
  DISABLE_AUTOUPDATER: "1",
  CLAUDE_CODE_MAX_RETRIES: "0",
} as const;

/** Antigravity's own updater stays off. */
export const ANTIGRAVITY_MANAGED_ENVIRONMENT = { AGY_CLI_DISABLE_AUTO_UPDATE: "true" } as const;

export class ManagedToolNotInstalledError extends Schema.TaggedError<ManagedToolNotInstalledError>()(
  "ManagedToolNotInstalledError",
  {
    tool: Schema.Literals(["codex", "claude-code", "antigravity"]),
    state: Schema.Literals(["missing", "damaged", "unreadable"]),
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    const label = LABELS[this.tool];
    switch (this.state) {
      case "missing":
        return `${label} is not installed. Install it in Settings → Tools.`;
      case "damaged":
        return `The installed ${label} is damaged. Reinstall it in Settings → Tools.`;
      case "unreadable":
        return `${label}'s installation could not be read. Reinstall it in Settings → Tools.`;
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
) => `${store.currentDirectory(tool)}/${MANAGED_PROVIDER_EXECUTABLES[tool]}`;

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
    executablePath: currentExecutablePath(store, tool),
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
