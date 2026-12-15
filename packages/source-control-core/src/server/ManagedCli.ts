import {
  type SourceControlProviderDiscoveryItem,
  VcsProcessSpawnError,
  type VcsProcessExitError,
} from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as PlatformError from "effect/PlatformError";
import type * as Redacted from "effect/Redacted";
import type * as Scope from "effect/Scope";

import {
  probeSourceControlProvider,
  providerAuth,
  type SourceControlCliDiscoverySpec,
} from "./discovery.ts";
import type * as SourceControlHost from "./SourceControlHost.ts";

/** Host CLIs the server installs itself (port plan 5.4). */
export type ManagedCliTool = "gh" | "glab";

/**
 * Whose credential a forge call on a host carries: the bound account's token, this machine's own
 * login (only when the user allows it), or none, when no account is bound and it is not allowed.
 */
export type ManagedCliLogin =
  | {
      readonly kind: "account";
      readonly login: string;
      readonly token: Redacted.Redacted<string>;
    }
  | { readonly kind: "own" }
  | { readonly kind: "blocked"; readonly detail?: string }
  | { readonly kind: "none" };

/**
 * Where a host CLI's executable comes from, and the environment each run of it gets. The server
 * answers both: the executable from its managed releases, the environment from the forge profile
 * the run is bound to, if any.
 */
export class ManagedCli extends Context.Service<
  ManagedCli,
  {
    /**
     * The active managed release's executable, kept on disk until the scope closes. Null when no
     * intact release is installed; the server's `PATH` is never asked.
     */
    readonly resolve: (tool: ManagedCliTool) => Effect.Effect<string | null, never, Scope.Scope>;
    /**
     * The `env` a run of `tool` is spawned with in place of the run's own: its forge profile's,
     * this machine's own login with the client's update checks and telemetry off, or, when neither
     * applies, an empty profile with no login.
     */
    readonly environment: (
      tool: ManagedCliTool,
      input: SourceControlHost.SourceControlProcessInput,
    ) => Effect.Effect<NodeJS.ProcessEnv, VcsProcessExitError>;
    /**
     * The credential a forge call to `host` carries: for `checkout`, its project's bound account;
     * with none, the host's.
     */
    readonly login: (
      tool: ManagedCliTool,
      host: string,
      checkout?: string,
    ) => Effect.Effect<ManagedCliLogin>;
    /**
     * Hosts bound to a signed-in account that signs in through `tool`, for `checkout`'s project or
     * else the environment.
     */
    readonly boundHosts: (
      tool: ManagedCliTool,
      checkout?: string,
    ) => Effect.Effect<ReadonlyArray<string>>;
  }
>()("@noli/source-control-core/server/ManagedCli") {}

export const blockedMessages: Readonly<Record<string, string>> = {
  paused: "Host access is paused. Turn it on in Settings → Source control.",
  project:
    "Could not identify the checkout’s project. Check the repository and whether multiple projects track the same folder.",
  settings: "Could not read source control settings. Check the settings file and retry.",
  waiting:
    "Waiting for the assigned account’s sign-in from another machine. Check Settings → Source control.",
  signin: "The assigned account needs to sign in again. Open Settings → Source control.",
  disabled:
    "The assigned account is disabled. Enable it or change the assignment in Settings → Source control.",
  unavailable:
    "The assigned account is unavailable. Change or clear the assignment in Settings → Source control.",
};
export const blockedHostDetail =
  "Host access is paused or the assigned account is unavailable. Check Settings → Source control.";
/** The text a host shows for a tool with no managed release. */
export const notInstalledDetail = (tool: ManagedCliTool) =>
  `\`${tool}\` is not installed. Install it in Settings → About → Tools.`;

/**
 * `process` with each run of `tool` sent to its managed release, in the environment `cli` builds
 * for it. With none installed the run fails as a missing executable, the way a spawn of an absent
 * program does.
 */
export const managedProcess = (
  cli: ManagedCli["Service"],
  tool: ManagedCliTool,
  process: SourceControlHost.SourceControlHost["Service"]["process"],
): SourceControlHost.SourceControlHost["Service"]["process"] => ({
  run: (input) =>
    input.command !== tool
      ? process.run(input)
      : cli.resolve(tool).pipe(
          Effect.flatMap((executable) =>
            executable === null
              ? Effect.fail(
                  new VcsProcessSpawnError({
                    operation: input.operation,
                    command: tool,
                    cwd: input.cwd,
                    argumentCount: input.args.length,
                    cause: PlatformError.systemError({
                      _tag: "NotFound",
                      module: "ChildProcess",
                      method: "spawn",
                      description: notInstalledDetail(tool),
                    }),
                  }),
                )
              : cli
                  .environment(tool, input)
                  .pipe(
                    Effect.flatMap((env) => process.run({ ...input, command: executable, env })),
                  ),
          ),
          Effect.scoped,
        ),
});

/**
 * Probes `spec` against the tool's managed release, kept on disk for the probe. With none, the
 * host is missing and nothing is spawned. A signed-out answer is asked again for each host bound
 * to a forge account, by name, so that host's account is the one consulted.
 */
export const probeManagedCli = Effect.fn("ManagedCli.probe")(function* (input: {
  readonly cli: ManagedCli["Service"];
  readonly tool: ManagedCliTool;
  readonly spec: SourceControlCliDiscoverySpec;
  readonly process: SourceControlHost.SourceControlHost["Service"]["process"];
  readonly cwd: string;
}) {
  const executable = yield* input.cli.resolve(input.tool);
  if (executable === null) {
    return {
      kind: input.spec.kind,
      label: input.spec.label,
      executable: input.spec.executable,
      status: "missing",
      version: Option.none(),
      installHint: input.spec.installHint,
      detail: Option.none(),
      auth: providerAuth({ status: "unknown", detail: input.spec.installHint }),
    } satisfies SourceControlProviderDiscoveryItem;
  }
  const boundHosts = yield* input.cli.boundHosts(input.tool, input.cwd);
  const item = yield* probeSourceControlProvider({
    cwd: input.cwd,
    process: {
      run: (run) =>
        run.command === executable
          ? input.cli
              .environment(input.tool, run)
              .pipe(Effect.flatMap((env) => input.process.run({ ...run, env })))
          : input.process.run(run),
    },
    spec: {
      ...input.spec,
      executable,
      authRetryArgs: (environment) => [
        ...boundHosts.map((host) => [...input.spec.authArgs, "--hostname", host]),
        ...(input.spec.authRetryArgs?.(environment) ?? []),
      ],
    },
  });
  return {
    ...item,
    executable: input.spec.executable,
  } satisfies SourceControlProviderDiscoveryItem;
}, Effect.scoped);
