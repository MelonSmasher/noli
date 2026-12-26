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
import { managedClientSwitches } from "../forge/clientSwitches.ts";
import { readForgeCredential, writeForgeProfile } from "../forge/ForgeCredential.ts";
import {
  forgeGitCredentialConfig,
  originGitCredentials,
  forgeGitCredentialHelper,
} from "../forge/ForgeGitCredentials.ts";
import {
  forgeAgentProfile,
  forgeNoLoginProfile,
  type ForgeBoundHost,
  type ForgeProfile,
  forgeProfileConfigFile,
  DEFAULT_FORGE_HOSTS,
  ForgeProfiles,
} from "../forge/ForgeProfiles.ts";
import {
  ensureForgeShims,
  forgeShimDirectory,
  windowsForgeShimDirectory,
} from "../managedTools/forgeShims.ts";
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
  readonly guardMachineClients?: boolean;
  /** Windows only, where `PATH` is composed per client (`windowsForgePath`). */
  readonly windows?: {
    /** The folder of each managed client's own executable. */
    readonly clientDirectories: Record<ManagedCliTool, string>;
    /** The folder of each client's shims. */
    readonly shimDirectories: Record<ManagedCliTool, string>;
    /** The clients whose profile is an account's, not the blocked one. */
    readonly accountTools: ReadonlyArray<ManagedCliTool>;
  };
  /** `credential.https://<host>.helper` entries, a reset before each helper. */
  readonly gitConfig: ReadonlyArray<readonly [key: string, value: string]>;
}

const CONFIG_VARIABLES: Record<ManagedCliTool, string> = {
  gh: "GH_CONFIG_DIR",
  glab: "GLAB_CONFIG_DIR",
};

/**
 * `PATH` on Windows, where a `.cmd` shim cuts an argument at a line break, such as a pull request's
 * body. An account's client is therefore run itself, its shim behind it only to say it is missing.
 * A blocked or guarded client gets the shim, and any other keeps the machine's, else the managed one.
 */
const windowsForgePath = (
  environment: NodeJS.ProcessEnv,
  binDirectory: string,
  windows: NonNullable<ForgeAgentBindings["windows"]>,
  tools: ReadonlyArray<ManagedCliTool>,
) => {
  const { clientDirectories, shimDirectories, accountTools } = windows;
  const own = [binDirectory, clientDirectories.gh, clientDirectories.glab].map((directory) =>
    directory.toLowerCase(),
  );
  const key = Object.keys(environment).findLast((name) => name.toUpperCase() === "PATH") ?? "PATH";
  const machine = (environment[key] ?? "").split(";").filter((entry) => {
    const lower = entry.toLowerCase();
    return entry && !own.some((dir) => lower === dir || lower.startsWith(`${dir}\\`));
  });
  const first: Array<string> = [];
  const last: Array<string> = [];
  for (const tool of ["gh", "glab"] as const) {
    if (accountTools.includes(tool)) first.push(clientDirectories[tool], shimDirectories[tool]);
    else if (tools.includes(tool) || environment[`NOLI_${tool.toUpperCase()}_DENIED_HOSTS`]) {
      first.push(shimDirectories[tool]);
    } else last.push(clientDirectories[tool]);
  }
  return { key, machine, value: [...first, ...machine, ...last].join(";") };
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
  if (bindings.windows !== undefined && (tools.length || bindings.guardMachineClients)) {
    const path = windowsForgePath(next, bindings.binDirectory, bindings.windows, tools);
    next[path.key] = path.value;
    for (const tool of ["gh", "glab"] as const) {
      const key = "NOLI_" + tool.toUpperCase() + "_MACHINE_PATH";
      if (tools.includes(tool)) delete next[key];
      else next[key] = path.machine.join(";");
    }
    for (const tool of bindings.windows.accountTools) {
      Object.assign(next, managedClientSwitches(tool));
    }
  } else if (tools.length || bindings.guardMachineClients) {
    const rest = (next.PATH ?? "")
      .split(":")
      .filter(
        (entry) =>
          entry &&
          entry !== bindings.binDirectory &&
          !entry.startsWith(bindings.binDirectory + "/"),
      );
    next.PATH = [bindings.binDirectory, ...rest].join(":");
    // Both clients share one shim directory. An unbound tool keeps its original
    // executable when present, with the managed binary as a fallback.
    for (const tool of ["gh", "glab"] as const) {
      const key = "NOLI_" + tool.toUpperCase() + "_MACHINE_PATH";
      if (tools.includes(tool)) delete next[key];
      else next[key] = rest.join(":");
    }
  }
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
    const clientDirectory = (tool: ManagedCliTool) =>
      path.join(store.currentDirectory(tool), "bin");
    /** What git runs for a bound host. Windows has no version in the path, so no shim is needed. */
    const helperExecutable = (tool: ManagedCliTool) =>
      platform === "win32"
        ? path.join(clientDirectory(tool), `${tool}.exe`)
        : path.join(binDirectory, tool);
    // Written on the first bound session, so a machine with no forge account writes nothing. A
    // failed write is retried by the next session; until then git's helper and the PATH entry
    // find nothing, which leaves the client signed out rather than on the host's login.
    let shimsWritten = false;
    const ensureShims = Effect.fn("ForgeAgentReach.ensureShims")(
      function* () {
        if (shimsWritten) return;
        yield* ensureForgeShims(binDirectory, store.currentDirectory).pipe(
          Effect.provideService(FileSystem.FileSystem, fs),
          Effect.provideService(Path.Path, path),
        );
        shimsWritten = true;
      },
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
      const blocked: NodeJS.ProcessEnv = {};
      const machine: Partial<Record<ManagedCliTool, string>> = {};
      const deny = new Map<ManagedCliTool, string[]>();
      const guardSecondary = (tool: ManagedCliTool, host: string) => {
        if (!machine[tool] || !host || machine[tool] === host) return false;
        const hosts = deny.get(tool) ?? [];
        hosts.push(host);
        deny.set(tool, hosts);
        return true;
      };
      const configDirectories: Partial<Record<ManagedCliTool, string>> = {};
      const accountTools: Array<ManagedCliTool> = [];
      for (const tool of ["gh", "glab"] as const) {
        const binding = yield* profiles.bind(tool, { cwd });
        if (binding.kind === "own" || (binding.kind === "none" && !binding.blocked))
          machine[tool] = binding.host;
        if (binding.kind === "none" && binding.blocked) {
          configDirectories[tool] = binding.profile[tool];
          if (binding.detail) blocked["NOLI_" + tool.toUpperCase() + "_BLOCKED"] = binding.detail;
        }
        if (binding.kind !== "account") continue;
        const profile = yield* agentProfile(tool, binding.accountId);
        configDirectories[tool] = profile[tool];
        accountTools.push(tool);
      }
      const hosts: Array<Pick<ForgeBoundHost, "host" | "tool" | "profile">> = [];
      for (const bound of yield* profiles.boundHosts({ cwd })) {
        if (bound.tool === null) {
          // A CLI can explicitly address a host other than the checkout remote.
          // Guard secondary destinations without replacing a working machine profile.
          for (const tool of ["gh", "glab"] as const) {
            const other = tool === "gh" ? "glab" : "gh";
            if (
              bound.blockedTool
                ? bound.blockedTool === tool
                : bound.host !== DEFAULT_FORGE_HOSTS[other]
            ) {
              if (guardSecondary(tool, bound.host)) continue;
              if (!configDirectories[tool] && bound.host)
                blocked["NOLI_" + tool.toUpperCase() + "_BLOCKED"] =
                  "Host access is blocked for " + bound.host + ". Check Settings → Source control.";
              configDirectories[tool] ??= bound.profile[tool];
            }
          }
          hosts.push(bound);
          continue;
        }
        // Git can select a separate helper per host. A machine CLI session cannot
        // safely switch keyrings, so refuse explicit calls to other assigned hosts.
        guardSecondary(bound.tool, bound.host);
        const profile = yield* agentProfile(bound.tool, bound.accountId);
        hosts.push({ host: bound.host, tool: bound.tool, profile });
      }
      const origin = originGitCredentials(
        path,
        yield* profiles.originHome?.(cwd) ?? Effect.undefined,
        store.currentDirectory("origin"),
      );
      if (!origin.length && Object.keys(configDirectories).length === 0 && hosts.length === 0)
        return environment;
      if (
        Object.keys(configDirectories).length ||
        deny.size ||
        hosts.some((host) => host.tool !== null)
      )
        yield* ensureShims();
      for (const [tool, denied] of deny) {
        if (configDirectories[tool]) continue;
        if (!shimsWritten) {
          configDirectories[tool] = path.join(
            forgeNoLoginProfile(path, config.stateDir).root,
            "disabled",
          );
          continue;
        }
        const key = "NOLI_" + tool.toUpperCase();
        blocked[key + "_DENIED_HOSTS"] = denied.join(" ");
        blocked[key + "_DEFAULT_HOST"] = machine[tool];
      }
      return forgeAgentEnvironment(
        { ...environment, ...blocked },
        {
          binDirectory,
          guardMachineClients: deny.size > 0,
          ...(platform === "win32"
            ? {
                windows: {
                  accountTools,
                  clientDirectories: { gh: clientDirectory("gh"), glab: clientDirectory("glab") },
                  shimDirectories: {
                    gh: windowsForgeShimDirectory(path, binDirectory, "gh"),
                    glab: windowsForgeShimDirectory(path, binDirectory, "glab"),
                  },
                },
              }
            : {}),
          configDirectories,
          gitConfig: forgeGitCredentialConfig([
            ...hosts.map(({ host, tool, profile }) => ({
              host,
              helper:
                tool === null
                  ? ""
                  : forgeGitCredentialHelper({
                      executable: helperExecutable(tool),
                      profile,
                      path,
                      platform,
                    }),
            })),
            ...origin,
          ]),
        },
      );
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
