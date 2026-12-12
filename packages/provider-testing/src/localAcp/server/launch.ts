import { AcpOperationError } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import { SpawnExecutableResolution } from "@noli/shared/shell";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as AcpSessionRuntime from "@noli/provider-acp/server/AcpSessionRuntime";

import type { LocalAcpSettings } from "@noli/provider-core/localAcp/settings";

export type LocalAcpInspection =
  | { readonly status: "unconfigured" }
  | { readonly status: "missing_runner" }
  | { readonly status: "ready" };

const BATCH_WRAPPER_DETAIL =
  "Local ACP commands launch without a shell. For a Windows batch wrapper, configure the underlying executable (for example node.exe) and pass the script path as an argument.";

const findExecutable = Effect.fn("LocalAcp.findExecutable")(function* (
  command: string,
  environment: NodeJS.ProcessEnv | undefined,
) {
  const platform = yield* HostProcess.Platform;
  const resolveExecutable = yield* SpawnExecutableResolution;
  const env = environment ?? (yield* HostProcess.Environment);
  const executable = yield* Effect.promise(async () => resolveExecutable(command, platform, env));
  if (executable !== undefined && platform === "win32" && /\.(?:cmd|bat)$/iu.test(executable)) {
    return yield* new AcpOperationError({
      reason: "runner_unavailable",
      message: BATCH_WRAPPER_DETAIL,
    });
  }
  return { executable, env };
});

/** Checks the configured executable without starting it. */
export const inspectLocalAcp = Effect.fn("LocalAcp.inspect")(function* (
  settings: LocalAcpSettings,
  environment?: NodeJS.ProcessEnv,
) {
  const command = settings.commandPath.trim();
  if (!command) return { status: "unconfigured" } as LocalAcpInspection;
  const { executable } = yield* findExecutable(command, environment);
  return (
    executable === undefined ? { status: "missing_runner" } : { status: "ready" }
  ) as LocalAcpInspection;
});

/** The spawn input for the configured executable and arguments. */
export const resolveLocalAcpSpawn = Effect.fn("LocalAcp.resolveSpawn")(function* (
  settings: LocalAcpSettings,
  cwd: string,
  environment?: NodeJS.ProcessEnv,
) {
  const command = settings.commandPath.trim();
  if (!command) {
    return yield* new AcpOperationError({
      reason: "agent_not_configured",
      message: "Local ACP provider requires an executable.",
    });
  }
  const { executable, env } = yield* findExecutable(command, environment);
  if (executable === undefined) {
    return yield* new AcpOperationError({
      reason: "runner_unavailable",
      message: "Local ACP executable is not available on this environment's PATH.",
    });
  }
  const path = yield* Path.Path;
  const root = path.parse(executable).root;
  // Resolve only the base so symlink/.. segments keep filesystem semantics.
  const absoluteCommand = path.isAbsolute(executable)
    ? executable
    : `${path.resolve(root)}${path.sep}${executable.slice(root.length)}`;
  return {
    command: absoluteCommand,
    args: settings.commandArgs,
    cwd,
    env,
    shell: false,
  } satisfies AcpSessionRuntime.AcpSpawnInput;
});

/** Builds an ACP runtime that lives as long as the caller's scope. */
export const makeLocalAcpRuntime = Effect.fn("LocalAcp.makeRuntime")(function* (
  options: AcpSessionRuntime.AcpSessionRuntimeOptions,
) {
  const context = yield* Layer.build(AcpSessionRuntime.layer(options));
  return yield* Effect.service(AcpSessionRuntime.AcpSessionRuntime).pipe(Effect.provide(context));
});
