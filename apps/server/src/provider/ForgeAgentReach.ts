/**
 * A session's or terminal's forge reach (port plan §7.7, §7.8): managed `gh`/`glab` first on `PATH`,
 * the bound account's access-only profile, git's HTTPS helper per bound host, no host forge tokens.
 * Profiles are rewritten on a credential change; clients read them per call, so sessions follow.
 */
import type { AccountForgeKind, AccountId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import type { ManagedCliTool } from "@noli/source-control-core/server/ManagedCli";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import { ServerConfig } from "../config.ts";
import { readForgeCredential, writeForgeProfile } from "../forge/ForgeCredential.ts";
import {
  forgeGitCredentialConfig,
  forgeGitCredentialHelper,
} from "../forge/ForgeGitCredentials.ts";
import {
  forgeAgentProfile,
  type ForgeBoundHost,
  type ForgeProfile,
  forgeProfileConfigFile,
  ForgeProfiles,
} from "../forge/ForgeProfiles.ts";
import { ensureForgeShims, forgeShimDirectory } from "../managedTools/forgeShims.ts";
import * as ManagedToolStore from "../managedTools/ManagedToolStore.ts";
import { scrubForgeTokens } from "./harnessEnvironment.ts";

export class ForgeAgentReach extends Context.Service<
  ForgeAgentReach,
  {
    /** `environment` for a session or terminal in `cwd`; returned as is when nothing is bound. */
    readonly environment: (
      cwd: string | null | undefined,
      environment: NodeJS.ProcessEnv,
    ) => Effect.Effect<NodeJS.ProcessEnv>;
  }
>()("noli/provider/ForgeAgentReach") {}

/** No forge reach: every environment stays as the harness built it. */
export const layerNone = Layer.succeed(
  ForgeAgentReach,
  ForgeAgentReach.of({
    environment: Effect.fn("ForgeAgentReach.none")((_cwd, environment) =>
      Effect.succeed(environment),
    ),
  }),
);

export interface ForgeAgentBindings {
  /** `<stateDir>/forge-bin`, which holds the `gh` and `glab` shims. */
  readonly binDirectory: string;
  /** The access-only profile directory of each client bound for the session. */
  readonly configDirectories: Partial<Record<ManagedCliTool, string>>;
  /** `credential.https://<host>.helper` entries, a reset before each helper. */
  readonly gitConfig: ReadonlyArray<readonly [key: string, value: string]>;
}

const CONFIG_VARIABLES: Record<ManagedCliTool, string> = {
  gh: "GH_CONFIG_DIR",
  glab: "GLAB_CONFIG_DIR",
};

/**
 * Lays `bindings` over `environment`. Git reads `GIT_CONFIG_KEY_<n>` after every config file, so the
 * entries go after any the host already set, and their reset drops the user's own helpers for
 * those hosts alone.
 */
export const forgeAgentEnvironment = (
  environment: NodeJS.ProcessEnv,
  bindings: ForgeAgentBindings,
): NodeJS.ProcessEnv => {
  const tools = (Object.keys(bindings.configDirectories) as Array<ManagedCliTool>).filter(
    (tool) => bindings.configDirectories[tool] !== undefined,
  );
  if (tools.length === 0 && bindings.gitConfig.length === 0) return environment;
  const next = scrubForgeTokens(tools, environment);
  const rest = (next.PATH ?? "")
    .split(":")
    .filter((entry) => entry !== "" && entry !== bindings.binDirectory);
  next.PATH = [bindings.binDirectory, ...rest].join(":");
  for (const tool of tools) next[CONFIG_VARIABLES[tool]] = bindings.configDirectories[tool];
  if (bindings.gitConfig.length > 0) {
    const inherited = Number.parseInt(next.GIT_CONFIG_COUNT ?? "", 10);
    const start = Number.isSafeInteger(inherited) && inherited > 0 ? inherited : 0;
    bindings.gitConfig.forEach(([key, value], offset) => {
      next[`GIT_CONFIG_KEY_${start + offset}`] = key;
      next[`GIT_CONFIG_VALUE_${start + offset}`] = value;
    });
    next.GIT_CONFIG_COUNT = String(start + bindings.gitConfig.length);
  }
  return next;
};

const FORGE_KINDS: Record<ManagedCliTool, AccountForgeKind> = { gh: "github", glab: "gitlab" };

export const layer = Layer.effect(
  ForgeAgentReach,
  Effect.gen(function* () {
    const profiles = yield* ForgeProfiles;
    const config = yield* ServerConfig;
    const store = yield* ManagedToolStore.ManagedToolStore;
    const secrets = yield* ServerSecretStore.ServerSecretStore;
    const fs = yield* FileSystem.FileSystem;
    const accounts = yield* AccountStore.AccountStore;
    const path = yield* Path.Path;
    const platform = yield* HostProcess.Platform;
    const binDirectory = forgeShimDirectory(path, config.stateDir);
    // Written on the first bound session, so a machine with no forge account writes nothing. A
    // failed write is retried by the next session; until then git's helper and the PATH entry
    // find nothing, which leaves the client signed out rather than on the host's login.
    let shimsWritten = false;
    const ensureShims = Effect.gen(function* () {
      if (shimsWritten) return;
      yield* ensureForgeShims(binDirectory, store.currentDirectory).pipe(
        Effect.provideService(FileSystem.FileSystem, fs),
        Effect.provideService(Path.Path, path),
      );
      shimsWritten = true;
    }).pipe(
      Effect.catch((cause) =>
        Effect.logWarning("Could not write the forge client shims", { cause }),
      ),
    );
    // The access token each agent profile was last written with, so a session start rewrites
    // only a profile whose credential changed.
    const written = new Map<string, string>();

    // The account's access-only profile, written from the vault; a session never holds the
    // refresh token (port plan §6.1). False when there is no credential to write.
    const writeAgentProfile = Effect.fnUntraced(function* (
      tool: ManagedCliTool,
      accountId: AccountId,
      profile: ForgeProfile,
    ) {
      const record = yield* readForgeCredential(accountId, FORGE_KINDS[tool]).pipe(
        Effect.provideService(ServerSecretStore.ServerSecretStore, secrets),
      );
      if (Option.isNone(record)) {
        yield* Effect.logWarning("The forge account bound to this session has no credential here", {
          accountId,
        });
        return false;
      }
      const key = `${accountId}:${tool}`;
      const current =
        written.get(key) === record.value.data.accessToken &&
        (yield* fs
          .exists(forgeProfileConfigFile(path, profile, tool))
          .pipe(Effect.orElseSucceed(() => false)));
      if (!current) {
        yield* writeForgeProfile(profile, record.value).pipe(
          Effect.provideService(FileSystem.FileSystem, fs),
          Effect.provideService(Path.Path, path),
        );
        written.set(key, record.value.data.accessToken);
      }
      return true;
    });

    // A bound client always gets the account's profile. Without a usable credential the profile
    // has no login, so the client reports it is signed out instead of acting as the host's login.
    const agentProfile = Effect.fnUntraced(function* (tool: ManagedCliTool, accountId: AccountId) {
      const profile = forgeAgentProfile(path, config.stateDir, accountId);
      const ready = yield* writeAgentProfile(tool, accountId, profile).pipe(
        Effect.catch((cause) =>
          Effect.logWarning("Could not write the forge account's session profile", {
            accountId,
            cause,
          }).pipe(Effect.as(false)),
        ),
      );
      if (!ready) {
        written.delete(`${accountId}:${tool}`);
        yield* fs
          .remove(forgeProfileConfigFile(path, profile, tool), { force: true })
          .pipe(Effect.ignore);
      }
      return profile;
    });

    // A credential change raises the account's generation: the refresher's rotation, a sign-in,
    // or a credential from the fleet. Every profile already written for the account is rewritten.
    const generations = new Map<AccountId, number>();
    yield* accounts.changes.pipe(
      Stream.runForEach((list) => {
        const changed: Array<AccountId> = [];
        const seen = new Map<AccountId, number>();
        for (const account of list) {
          seen.set(account.id, account.credentialGeneration);
          const previous = generations.get(account.id);
          if (previous !== undefined && previous !== account.credentialGeneration) {
            changed.push(account.id);
          }
        }
        generations.clear();
        for (const [id, generation] of seen) generations.set(id, generation);
        return Effect.all(
          changed.flatMap((accountId) =>
            (["gh", "glab"] as const)
              .filter((tool) => written.has(`${accountId}:${tool}`))
              .map((tool) => agentProfile(tool, accountId)),
          ),
          { discard: true },
        );
      }),
      Effect.forkScoped,
    );

    const resolve = Effect.fn("ForgeAgentReach.resolve")(function* (
      cwd: string,
      environment: NodeJS.ProcessEnv,
    ) {
      const configDirectories: Partial<Record<ManagedCliTool, string>> = {};
      for (const tool of ["gh", "glab"] as const) {
        const binding = yield* profiles.bind(tool, { cwd });
        if (binding.kind !== "account") continue;
        const profile = yield* agentProfile(tool, binding.accountId);
        configDirectories[tool] = tool === "gh" ? profile.gh : profile.glab;
      }
      const hosts: Array<Pick<ForgeBoundHost, "host" | "tool" | "profile">> = [];
      for (const bound of yield* profiles.boundHosts({ cwd })) {
        const profile = yield* agentProfile(bound.tool, bound.accountId);
        hosts.push({ host: bound.host, tool: bound.tool, profile });
      }
      if (Object.keys(configDirectories).length === 0 && hosts.length === 0) return environment;
      yield* ensureShims;
      return forgeAgentEnvironment(environment, {
        binDirectory,
        configDirectories,
        gitConfig: forgeGitCredentialConfig(
          hosts.map(({ host, tool, profile }) => ({
            host,
            helper: forgeGitCredentialHelper({
              executable: path.join(binDirectory, tool),
              profile,
              path,
              platform,
            }),
          })),
        ),
      });
    });

    return ForgeAgentReach.of({
      // Binding lookups and profile writes cannot fail here: a bound client whose profile cannot be
      // written is left signed out, never on the host's login.
      environment: Effect.fn("ForgeAgentReach.environment")(function* (cwd, environment) {
        if (cwd === undefined || cwd === null) return environment;
        return yield* resolve(cwd, environment);
      }),
    });
  }),
);
