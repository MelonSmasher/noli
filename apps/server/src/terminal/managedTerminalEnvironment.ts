import {
  type AccountId,
  type AccountRecord,
  accountIdOfInstance,
  type ProviderInstanceId,
  TerminalProviderEnvironmentError,
} from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Path from "effect/Path";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerConfig from "../config.ts";
import {
  MANAGED_PROVIDER_EXECUTABLES,
  type ManagedProviderTool,
} from "../managedTools/managedExecutable.ts";
import { currentToolDirectory } from "../managedTools/ManagedToolStore.ts";
import { resolveCodexHomeLayout } from "../provider/Drivers/CodexHomeLayout.ts";
import {
  claudeLaunchAccess,
  decodeClaudeCredential,
  withClaudeLaunchAccess,
} from "../provider/Drivers/ClaudeHome.ts";
import { claudeManagedHome } from "../provider/managedHomes.ts";
import {
  CLAUDE_CREDENTIAL_NAMESPACE,
  readAccountCredential,
} from "../provider/ProviderCredentialStore.ts";

/** What a provider terminal needs, beyond its request, to run in its instance's home, sign-in and managed CLI. */
export interface ManagedTerminalEnvironmentInput {
  readonly accounts: ReadonlyArray<AccountRecord>;
  /** The server's base directory, which holds the managed tools. */
  readonly baseDir: string;
  /** The server's state directory, which holds the homes Noli owns for each harness. */
  readonly stateDir: string;
  /** The account's Claude sign-in record from the vault, if it has one. */
  readonly readClaudeCredential: (
    accountId: AccountId,
  ) => Effect.Effect<Option.Option<Uint8Array>, ServerSecretStore.SecretStoreError>;
}

const TERMINAL_MANAGED_TOOLS: Partial<Record<string, ManagedProviderTool>> = {
  codex: "codex",
  claudeAgent: "claude-code",
  antigravity: "antigravity",
};

/** Reads the managed-environment inputs fresh for each terminal launch. */
export const makeManagedTerminalEnvironmentInput = Effect.fn(
  "terminal.makeManagedTerminalEnvironmentInput",
)(function* () {
  const { baseDir, stateDir } = yield* ServerConfig.ServerConfig;
  const accountStore = yield* AccountStore.AccountStore;
  const secrets = yield* ServerSecretStore.ServerSecretStore;
  return Effect.map(accountStore.list, (accounts): ManagedTerminalEnvironmentInput => ({
    accounts,
    baseDir,
    stateDir,
    readClaudeCredential: (accountId) =>
      readAccountCredential(accountId, CLAUDE_CREDENTIAL_NAMESPACE).pipe(
        Effect.provideService(ServerSecretStore.ServerSecretStore, secrets),
      ),
  }));
});

export const managedTerminalEnvironment = Effect.fn("terminal.managedTerminalEnvironment")(
  function* (
    input: ManagedTerminalEnvironmentInput & {
      readonly path: Path.Path;
      readonly env: Record<string, string> | undefined;
    },
    providerInstanceId: ProviderInstanceId,
    driver: string,
  ) {
    // A provider terminal runs in the home the instance runs in, which is Noli's own, with the
    // same sign-in a session gets: Codex's home holds only its access-only auth.json (a `codex login`
    // there is moved into the vault by the driver's next check), and Claude gets the access token.
    let resolved: NodeJS.ProcessEnv = { ...input.env };
    if (driver === "codex") {
      const layout = yield* resolveCodexHomeLayout(input.stateDir, providerInstanceId).pipe(
        Effect.provideService(Path.Path, input.path),
      );
      resolved = { ...resolved, CODEX_HOME: layout.effectiveHomePath };
    } else if (driver === "claudeAgent") {
      const accountId = accountIdOfInstance(providerInstanceId);
      const signsIn = input.accounts.some(
        (account) => account.id === accountId && account.kind === "claude",
      );
      const stored =
        accountId === undefined || !signsIn
          ? Option.none<Uint8Array>()
          : yield* input
              .readClaudeCredential(accountId)
              .pipe(
                Effect.mapError(
                  (cause) => new TerminalProviderEnvironmentError({ providerInstanceId, cause }),
                ),
              );
      const credential = Option.isSome(stored) ? decodeClaudeCredential(stored.value) : undefined;
      resolved = withClaudeLaunchAccess(
        { ...resolved, CLAUDE_CONFIG_DIR: claudeManagedHome(input.path, input.stateDir) },
        credential === undefined ? undefined : claudeLaunchAccess(credential),
      );
    }
    const tool = TERMINAL_MANAGED_TOOLS[driver];
    if (tool !== undefined) {
      // A sign-in terminal runs the CLI Settings → Tools installed, ahead of any other copy on PATH.
      // The terminal overlays this env on the host's, so start from the host PATH.
      const windows = (yield* HostProcess.Platform) === "win32";
      const isPath = (name: string) => (windows ? name.toUpperCase() === "PATH" : name === "PATH");
      const hostEnvironment = yield* HostProcess.Environment;
      const pathKey =
        Object.keys(resolved).findLast(isPath) ??
        Object.keys(hostEnvironment).findLast(isPath) ??
        "PATH";
      const current = resolved[pathKey] ?? hostEnvironment[pathKey];
      const directory = input.path.dirname(
        input.path.join(
          currentToolDirectory(input.baseDir, tool),
          MANAGED_PROVIDER_EXECUTABLES[tool],
        ),
      );
      resolved = {
        ...resolved,
        [pathKey]: current ? `${directory}${windows ? ";" : ":"}${current}` : directory,
      };
    }
    return resolved;
  },
);
