import { VcsProcessExitError } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as ManagedCli from "@noli/source-control-core/server/ManagedCli";
import type { SourceControlProcessInput } from "@noli/source-control-core/server/SourceControlHost";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Redacted from "effect/Redacted";

import { readForgeCredential } from "../forge/ForgeCredential.ts";
import * as ForgeProfiles from "../forge/ForgeProfiles.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ManagedToolStore from "../managedTools/ManagedToolStore.ts";

/**
 * Host CLIs run from the managed releases (port plan 5.4); a damaged release counts as none. Each
 * run gets its forge account's profile; with none bound, this machine's own login when the user
 * allows it, else an empty profile that has no login.
 */
export const make = Effect.gen(function* () {
  const store = yield* ManagedToolStore.ManagedToolStore;
  const profiles = yield* ForgeProfiles.ForgeProfiles;
  const secrets = yield* ServerSecretStore.ServerSecretStore;
  const path = yield* Path.Path;
  const inherited = yield* HostProcess.Environment;
  const platform = yield* HostProcess.Platform;
  return ManagedCli.ManagedCli.of({
    resolve: Effect.fn("ServerManagedCli.resolve")(function* (tool: ManagedCli.ManagedCliTool) {
      return yield* store.lease(tool).pipe(
        Effect.map((lease) => lease.executablePath),
        Effect.orElseSucceed(() => null),
      );
    }),
    environment: Effect.fn("ServerManagedCli.environment")(function* (
      tool: ManagedCli.ManagedCliTool,
      input: SourceControlProcessInput,
    ) {
      const host = input.machineLoginHost ?? ForgeProfiles.forgeRunHost(tool, input);
      const checkoutRemote = tool === "glab" && input.gitlabTarget === "checkout" && !host;
      const binding = yield* profiles.bind(tool, {
        cwd: input.machineLoginHost ? undefined : input.cwd,
        host,
        ...(checkoutRemote ? { checkoutRemote } : {}),
      });
      if (input.machineLoginHost && binding.kind !== "own")
        return yield* new VcsProcessExitError({
          command: tool,
          operation: input.operation,
          cwd: input.cwd,
          exitCode: 1,
          failureKind: "authentication",
          detail:
            "The machine login is no longer selected. Check Settings → Source control and retry.",
        });
      const versionOnly =
        input.operation === "source-control.discovery.probe" &&
        input.args.length === 1 &&
        input.args[0] === "--version";
      if (binding.kind === "none" && binding.blocked && !versionOnly)
        return yield* new VcsProcessExitError({
          command: tool,
          operation: input.operation,
          cwd: input.cwd,
          exitCode: 1,
          failureKind: "authentication",
          detail: binding.detail ?? ManagedCli.blockedHostDetail,
        });
      const env =
        tool === "glab" && input.gitlabTarget
          ? {
              ...input.env,
              GITLAB_HOST: binding.host,
              GITLAB_REPO: undefined,
              GLAB_REPO: undefined,
              GL_HOST: undefined,
              GITLAB_API_HOST: undefined,
            }
          : input.env;
      return binding.kind === "own"
        ? ForgeProfiles.ownLoginEnvironment(tool, env)
        : ForgeProfiles.profileEnvironment({
            path,
            profile: binding.profile,
            tool,
            inherited,
            platform,
            env,
          });
    }),
    login: Effect.fn("ServerManagedCli.login")(function* (
      tool: ManagedCli.ManagedCliTool,
      host: string,
      checkout?: string,
    ) {
      const binding = yield* profiles.bind(tool, { host, cwd: checkout });
      if (binding.kind === "none" && binding.blocked)
        return { kind: "blocked", ...(binding.detail ? { detail: binding.detail } : {}) };
      if (binding.kind !== "account") return { kind: binding.kind };
      if (binding.verifiedLogin) return { kind: "account", ...binding.verifiedLogin };
      const record = yield* readForgeCredential(
        binding.accountId,
        tool === "gh" ? "github" : "gitlab",
      ).pipe(
        Effect.provideService(ServerSecretStore.ServerSecretStore, secrets),
        Effect.orElseSucceed(() => Option.none()),
      );
      if (Option.isNone(record)) return { kind: "blocked" };
      return {
        kind: "account",
        login: record.value.account.login,
        token: Redacted.make(record.value.data.accessToken),
      };
    }),
    boundHosts: Effect.fn("ServerManagedCli.boundHosts")(function* (
      tool: ManagedCli.ManagedCliTool,
      checkout?: string,
    ) {
      const bound = yield* profiles.boundHosts({ cwd: checkout });
      return bound.filter((entry) => entry.tool === tool).map((entry) => entry.host);
    }),
  });
});

export const layer = Layer.effect(ManagedCli.ManagedCli, make).pipe(
  Layer.provide(Layer.merge(ForgeProfiles.layer, ServerSecretStore.layer)),
);
