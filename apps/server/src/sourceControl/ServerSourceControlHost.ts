import * as HostProcess from "@noli/shared/HostProcess";
import * as Cache from "effect/Cache";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import { makeCheckoutResolver, localProfileId } from "./accountRouting.ts";
import * as ForgeProfiles from "../forge/ForgeProfiles.ts";

import { ManagedToolStore } from "../managedTools/ManagedToolStore.ts";
import { isProfileCliTool, ServerSettingsError, VcsProcessSpawnError } from "@noli/contracts";
import * as Path from "effect/Path";
import * as ServerConfig from "../config.ts";
import {
  azureExtensionDirectory,
  profileHome,
  profileEnvironment,
  cliKind,
  profileSettings,
} from "./profileEnvironment.ts";
import * as SecretResolver from "@noli/secret-provider-core/server/SecretResolver";
import * as SourceControlHost from "@noli/source-control-core/server/SourceControlHost";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as SecretResolverLayer from "../secrets/SecretResolver.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as GitVcsDriver from "../vcs/GitVcsDriver.ts";
import * as VcsDriverRegistry from "../vcs/VcsDriverRegistry.ts";
import * as VcsProcess from "../vcs/VcsProcess.ts";
import { resolveSourceControlHostSecrets } from "./sourceControlHostSecrets.ts";

export const layer = Layer.effect(
  SourceControlHost.SourceControlHost,
  Effect.gen(function* () {
    const serverSettings = yield* ServerSettings.ServerSettingsService;
    const { credentialEpoch, profileSessions } = yield* serverSettings.credentialState;
    const credentialSettings = serverSettings.credentialSettings;
    const process = yield* VcsProcess.VcsProcess;
    const tools = yield* ManagedToolStore;
    const git = yield* GitVcsDriver.GitVcsDriver;
    const vcsRegistry = yield* VcsDriverRegistry.VcsDriverRegistry;
    const secrets = yield* SecretResolver.SecretResolver;
    const path = yield* Path.Path;
    const azureExtensions = azureExtensionDirectory(
      path,
      yield* HostProcess.Environment,
      yield* HostProcess.HomeDirectory,
    );
    const fs = yield* FileSystem.FileSystem;
    const { stateDir, settingsPath } = yield* ServerConfig.ServerConfig;
    const forge = yield* ForgeProfiles.ForgeProfiles;
    const resolveCheckout = makeCheckoutResolver(credentialSettings, forge, credentialEpoch);
    const binding = Effect.fn("ServerSourceControlHost.binding")(function* (kind: string) {
      const settings = yield* credentialSettings;
      const checkout = yield* SourceControlHost.checkoutProfile;
      const id =
        checkout?.kind === kind
          ? checkout.id
          : kind === "github" || kind === "gitlab"
            ? undefined
            : localProfileId(settings, { kind });
      const selected = profileSettings(settings, kind, id);
      if (!selected)
        return yield* new ServerSettingsError({
          settingsPath,
          operation: "read-secret",
          cause: "Source control profile unavailable",
        });
      return { settings: selected, id };
    });
    const preparedHomes = yield* Cache.makeWith(
      (home: string) =>
        fs
          .makeDirectory(home, { recursive: true, mode: 0o700 })
          .pipe(
            Effect.mapError(
              (cause) =>
                new ServerSettingsError({ settingsPath, operation: "prepare-directory", cause }),
            ),
          ),
      { capacity: 128, timeToLive: (exit) => (Exit.isSuccess(exit) ? "5 minutes" : "0 seconds") },
    );
    const homeFor = Effect.fn("ServerSourceControlHost.profileHome")(function* (
      command: string,
      operation = "",
    ) {
      const kind = cliKind(command, operation);
      if (!kind) return undefined;
      const { id, settings } = yield* binding(kind);
      if (
        id &&
        (kind === "gitcafe" || kind === "tanstack-source") &&
        !settings.sourceControlProfiles[id]?.cliLogin
      )
        return undefined;
      const home = id ? profileHome(path, stateDir, id) : undefined;
      if (!home || !id) return undefined;
      const selectedClient = settings.sourceControlProfiles[id]?.forgeClient;
      const directory =
        kind === "forgejo" && selectedClient && selectedClient !== command
          ? path.join(home, "unused-client")
          : home;
      return { id, directory };
    });

    return SourceControlHost.SourceControlHost.of({
      ...(forge.remoteProject ? { remoteProject: forge.remoteProject } : {}),
      ...(forge.projectOf ? { projectOf: forge.projectOf } : {}),
      credentialEpoch,
      resolveCheckout,
      settings: {
        get: credentialSettings,
        getWithSecrets: (kind) =>
          binding(kind).pipe(
            Effect.flatMap(({ settings }) =>
              resolveSourceControlHostSecrets(secrets, settings.sourceControlHosts, kind).pipe(
                Effect.map((sourceControlHosts) =>
                  sourceControlHosts === settings.sourceControlHosts
                    ? settings
                    : { ...settings, sourceControlHosts },
                ),
              ),
            ),
          ),
        update: serverSettings.updateSettings,
      },
      process: {
        hasManagedCli: (command) =>
          isProfileCliTool(command)
            ? tools.inspect(command).pipe(
                Effect.map((state) => state._tag !== "Missing"),
                Effect.orElseSucceed(() => false),
              )
            : Effect.succeed(false),
        profileHome: (command) =>
          homeFor(command).pipe(Effect.map((selected) => selected?.directory)),
        run: (input) => {
          const kind = cliKind(input.command, input.operation);
          if (!kind) return process.run(input);
          const unavailable = () =>
            new VcsProcessSpawnError({
              operation: input.operation,
              command: input.command,
              cwd: input.cwd,
              cause:
                "Source control credentials unavailable or changed. Check Settings → Source control and retry.",
            });
          const execute = (env = input.env ?? {}) => {
            const command = input.command;
            if (!isProfileCliTool(command)) return process.run({ ...input, env });
            return Effect.scoped(
              tools.lease(command).pipe(
                Effect.map((lease) => lease.executablePath),
                Effect.catchTags({ ManagedToolMissingError: () => Effect.succeed(command) }),
                Effect.mapError(
                  (cause) =>
                    new VcsProcessSpawnError({
                      operation: input.operation,
                      command,
                      cwd: input.cwd,
                      cause,
                    }),
                ),
                Effect.flatMap((executable) => process.run({ ...input, command: executable, env })),
              ),
            );
          };
          return homeFor(input.command, input.operation).pipe(
            Effect.mapError(unavailable),
            Effect.flatMap((selected) => {
              if (!selected) return execute();
              const { id, directory } = selected;
              const run = Effect.gen(function* () {
                // A removal can win between resolution and reservation. Recheck before creating files.
                const current = yield* credentialSettings.pipe(Effect.mapError(unavailable));
                if (current.sourceControlProfiles[id]?.kind !== kind) return yield* unavailable();
                yield* Cache.get(preparedHomes, directory).pipe(Effect.mapError(unavailable));
                return yield* execute({
                  ...input.env,
                  ...profileEnvironment(path, directory, kind, azureExtensions),
                });
              });
              return profileSessions.withOpening(id, run);
            }),
          );
        },
      },
      git: {
        execute: git.execute,
        resolveCommit: git.resolveCommit,
        remotes: (cwd) =>
          vcsRegistry.resolve({ cwd }).pipe(Effect.map((handle) => handle.driver.listRemotes(cwd))),
        readConfigValue: git.readConfigValue,
        resolvePrimaryRemoteName: git.resolvePrimaryRemoteName,
        ensureRemote: git.ensureRemote,
        listLocalBranchNames: git.listLocalBranchNames,
        fetchRemoteBranch: git.fetchRemoteBranch,
        fetchRemoteTrackingBranch: git.fetchRemoteTrackingBranch,
        setBranchUpstream: git.setBranchUpstream,
        createBranch: git.createBranch,
        writeConfigValue: git.writeConfigValue,
        switchRef: git.switchRef,
      },
    });
  }),
).pipe(Layer.provide(Layer.merge(SecretResolverLayer.layer, ForgeProfiles.layer)));
