import { type AccountId, ClaudeSettings } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Clock from "effect/Clock";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { AccountRefreshError, type HarnessRefresh } from "../accounts/harnessRefresh.ts";
import * as ServerConfig from "../config.ts";
import {
  CLAUDE_MANAGED_ENVIRONMENT,
  type ClaudeRuntimeSettings,
  currentExecutablePath,
} from "../managedTools/managedExecutable.ts";
import * as ManagedToolStore from "../managedTools/ManagedToolStore.ts";
import {
  claudeSignInEnvironment,
  prepareClaudeScratch,
  readClaudeSavedOauth,
  readClaudeScratchAccount,
  removeClaudeKeychainItem,
} from "./ClaudeAuth.ts";
import { probeClaudeCapabilities } from "./ClaudeProvider.ts";
import { CLAUDE_CREDENTIAL_NAMESPACE } from "./ProviderCredentialStore.ts";
import {
  claudeCredentialFromOauth,
  decodeClaudeCredential,
  encodeClaudeCredential,
} from "./Drivers/ClaudeHome.ts";

/** Claude access tokens live about 8 hours; renewing an hour early leaves room for retries. */
export const CLAUDE_REFRESH_MARGIN = Duration.minutes(60);
// A renewed token must outlive the refresh by at least this, or it did not really renew.
const MIN_RENEWED_LIFETIME_MS = 60_000;

/**
 * Starts the client in the refresh profile without a prompt. Whether it still reports a sign-in,
 * or undefined when it could not start, which says nothing about the sign-in.
 */
export type ClaudeDiscovery = (input: {
  readonly settings: ClaudeRuntimeSettings;
  readonly environment: NodeJS.ProcessEnv;
  readonly cwd: string;
}) => Effect.Effect<{ readonly signedIn: boolean } | undefined>;

const decodeDefaultSettings = Schema.decodeSync(ClaudeSettings);
const encodeNativeCredentials = Schema.encodeEffect(Schema.fromJsonString(Schema.Unknown));

/** When a renewable Claude sign-in's access token expires; null without a refresh token. */
export const claudeExpiresAt = (bytes: Uint8Array): number | null => {
  const credential = decodeClaudeCredential(bytes);
  return credential?.oauth.refreshToken && credential.oauth.expiresAt !== undefined
    ? credential.oauth.expiresAt
    : null;
};

/** `<stateDir>/providers/claude/refresh/<accountId>`, used only while a refresh runs. */
export const claudeRefreshProfile = (path: Path.Path, stateDir: string, accountId: AccountId) =>
  path.join(stateDir, "providers", "claude", "refresh", accountId);

/**
 * Claude Code has no refresh command: it renews a token it believes expired during its own
 * promptless start (Noli's `claude.mjs` `refresh`). So the full record goes into a private
 * profile marked expired, the client starts there, and the record it saved back must differ.
 */
export const makeClaudeRefreshWith = Effect.fn("makeClaudeRefreshWith")(function* (
  discover: ClaudeDiscovery,
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const platform = yield* HostProcess.Platform;
  const hostEnvironment = yield* HostProcess.Environment;
  const homeDirectory = yield* HostProcess.HomeDirectory;
  const { stateDir } = yield* ServerConfig.ServerConfig;
  const store = yield* ManagedToolStore.ManagedToolStore;
  const provide = <A, E>(
    effect: Effect.Effect<
      A,
      E,
      ChildProcessSpawner.ChildProcessSpawner | FileSystem.FileSystem | Path.Path
    >,
  ) =>
    effect.pipe(
      Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(Path.Path, path),
      Effect.provideService(HostProcess.Platform, platform),
    );
  const transient = (detail: string) => (cause: unknown) =>
    new AccountRefreshError({ reason: "transient", detail, cause });

  const refresh: HarnessRefresh["refresh"] = Effect.fn("ClaudeRefresh.refresh")(function* ({
    accountId,
    credential,
  }) {
    const before = decodeClaudeCredential(credential);
    if (before === undefined || !before.oauth.refreshToken) {
      return yield* new AccountRefreshError({
        reason: "rejected",
        detail: "This Claude sign-in cannot be renewed. Sign in again.",
      });
    }
    const root = claudeRefreshProfile(path, stateDir, accountId);
    // Nothing but the locale is inherited, and no provider variable. On Windows also `PATH`:
    // Claude Code looks for Git's shell there when it starts.
    const base: NodeJS.ProcessEnv = {
      HOME: homeDirectory,
      PATH: platform === "win32" ? hostEnvironment.PATH : "/usr/bin:/bin",
      LANG: hostEnvironment.LANG || "C.UTF-8",
      TERM: "dumb",
      NO_COLOR: "1",
      ...(hostEnvironment.USER
        ? { USER: hostEnvironment.USER, LOGNAME: hostEnvironment.USER }
        : {}),
      ...CLAUDE_MANAGED_ENVIRONMENT,
    };
    // The client counts its account and usage reads as nonessential traffic; discovery needs them.
    delete base.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC;
    const run = Effect.gen(function* () {
      // A profile left by a crash may hold an older record; start clean.
      yield* fileSystem.remove(root, { recursive: true, force: true });
      const scratch = yield* provide(prepareClaudeScratch(root));
      const environment = claudeSignInEnvironment({ base, scratch, platform, path });
      const startedAt = yield* Clock.currentTimeMillis;
      // The client renews only a token it believes expired: mark this private copy due.
      yield* fileSystem.writeFileString(
        path.join(scratch.storageDir, ".credentials.json"),
        yield* encodeNativeCredentials({
          claudeAiOauth: { ...before.claudeAiOauth, expiresAt: startedAt - 3_600_000 },
        }),
        { mode: 0o600 },
      );
      return { scratch, environment, startedAt };
    }).pipe(Effect.mapError(transient("Could not prepare Claude's refresh profile.")));
    return yield* Effect.gen(function* () {
      const { scratch, environment, startedAt } = yield* run;
      const discovered = yield* discover({
        settings: {
          ...decodeDefaultSettings({}),
          enabled: true,
          binaryPath: currentExecutablePath(store, "claude-code", platform),
          homePath: scratch.configDir,
        },
        environment,
        cwd: scratch.home,
      });
      // A sign-in kept before Noli stored its email gains it once Claude records the same account.
      const recorded =
        before.account?.emailAddress === undefined
          ? yield* provide(readClaudeScratchAccount(scratch))
          : undefined;
      const account =
        recorded?.emailAddress !== undefined &&
        recorded.accountUuid !== undefined &&
        recorded.accountUuid === before.account?.accountUuid
          ? { ...before.account, emailAddress: recorded.emailAddress }
          : before.account;
      // A rotation can land even when discovery fails later on, so the profile is read either way.
      const after = claudeCredentialFromOauth(
        yield* provide(readClaudeSavedOauth(scratch, environment)),
        account,
      );
      yield* provide(removeClaudeKeychainItem(scratch, environment));
      if (
        after !== undefined &&
        after.oauth.accessToken !== before.oauth.accessToken &&
        (after.oauth.expiresAt ?? 0) > startedAt + MIN_RENEWED_LIFETIME_MS
      ) {
        return encodeClaudeCredential(
          after.oauth.refreshToken
            ? after
            : {
                ...after,
                claudeAiOauth: { ...after.claudeAiOauth, refreshToken: before.oauth.refreshToken },
              },
        );
      }
      if (discovered !== undefined && !discovered.signedIn) {
        return yield* new AccountRefreshError({
          reason: "rejected",
          detail: "Claude refused this account's sign-in. Sign in again in Settings → Providers.",
        });
      }
      return yield* new AccountRefreshError({
        reason: "transient",
        detail:
          discovered === undefined
            ? "Claude could not start to renew this account's sign-in."
            : "Claude did not renew this account's sign-in.",
      });
    }).pipe(
      Effect.ensuring(
        fileSystem.remove(root, { recursive: true, force: true }).pipe(Effect.ignore),
      ),
    );
  });

  return {
    kind: "claude",
    namespace: CLAUDE_CREDENTIAL_NAMESPACE,
    margin: CLAUDE_REFRESH_MARGIN,
    expiresAt: claudeExpiresAt,
    refresh,
  } satisfies HarnessRefresh;
});

/** The real client's discovery: the same promptless start a usage probe runs. */
export const makeClaudeRefresh = Effect.gen(function* () {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  return yield* makeClaudeRefreshWith(({ settings, environment, cwd }) =>
    probeClaudeCapabilities(settings, environment, cwd, "usageOnly").pipe(
      Effect.map((capabilities) => ({
        signedIn:
          capabilities.subscriptionType !== undefined ||
          capabilities.email !== undefined ||
          (capabilities.tokenSource !== undefined && capabilities.tokenSource !== "none"),
      })),
      Effect.catch((error) =>
        Effect.logWarning("Claude could not start in its refresh profile", {
          errorTag: error._tag,
        }).pipe(Effect.as(undefined)),
      ),
      Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(Path.Path, path),
    ),
  );
});
