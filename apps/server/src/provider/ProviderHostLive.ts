import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import { ProviderCredentialError } from "@noli/provider-core/server/errors";
import * as Digest from "effect/crypto/Digest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import { accountIdOfInstance } from "@noli/contracts";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as FleetUsageReadings from "../fleet/FleetUsageReadings.ts";
import { resolveAttachmentPath } from "../attachmentStore.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as BackgroundPolicy from "../background/BackgroundPolicy.ts";
import * as ServerConfig from "../config.ts";
import * as PortScanner from "../preview/PortScanner.ts";
import * as ServerLifecycleEvents from "../serverLifecycleEvents.ts";
import { isOtherServerOnBaseDir } from "../serverOwnership.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as DocumentText from "./DocumentText.ts";
import * as ModelManifest from "./ModelManifest.ts";
import * as ProviderCredentialStore from "./ProviderCredentialStore.ts";

const make = Effect.fn("ProviderHostLive.make")(function* (
  accounts: Option.Option<AccountStore.AccountStore["Service"]>,
) {
  const config = yield* ServerConfig.ServerConfig;
  const serverSettings = yield* ServerSettings.ServerSettingsService;
  const backgroundPolicy = yield* BackgroundPolicy.BackgroundPolicy;
  const secrets = yield* ServerSecretStore.ServerSecretStore;
  const digest = yield* Digest.Digest;
  const fileSystem = yield* FileSystem.FileSystem;
  // Optional so standalone provider layers in tests probe at once.
  const lifecycleEvents = yield* Effect.serviceOption(ServerLifecycleEvents.ServerLifecycleEvents);
  // Optional so hosts built without the preview layer still construct.
  const portDiscovery = yield* Effect.serviceOption(PortScanner.PortDiscovery);
  // Optional like the services above; without it the bundled policy still applies.
  const manifest = yield* Effect.serviceOption(ModelManifest.ModelManifest);
  // Optional: without the fleet every instance reads its own limits.
  const fleetUsage = yield* Effect.serviceOption(FleetUsageReadings.FleetUsageReadings);
  const currentManifest = Option.match(manifest, {
    onNone: () => Effect.succeed(ModelManifest.BUNDLED_MODEL_MANIFEST),
    onSome: (service) => service.current,
  });
  return ProviderHost.ProviderHost.of({
    compatibility: Effect.fn("ProviderHost.compatibility")(function* (driver, version) {
      return ModelManifest.providerCompatibility(yield* currentManifest, driver, version);
    }),
    paths: {
      cwd: config.cwd,
      baseDir: config.baseDir,
      stateDir: config.stateDir,
      providerStatusCacheDir: config.providerStatusCacheDir,
      attachmentsDir: config.attachmentsDir,
    },
    settings: {
      get: serverSettings.getSettings,
      withSnapshot: serverSettings.withSettingsSnapshot,
      changes: serverSettings.streamChanges,
      subscribe: serverSettings.subscribeChanges,
    },
    shouldRunBackgroundWork: backgroundPolicy.shouldRunScopeWork,
    isBaseDirShared: Effect.sync(() => isOtherServerOnBaseDir(config.baseDir, config.stateDir)),
    ...Option.match(lifecycleEvents, {
      onNone: () => ({}),
      onSome: (events) => ({ awaitServerReady: events.awaitReady }),
    }),
    ...Option.match(fleetUsage, {
      onNone: () => ({}),
      onSome: (readings) => ({ fleetUsage: readings.seam }),
    }),
    ...Option.match(portDiscovery, {
      onNone: () => ({}),
      onSome: (discovery) => ({ trackAgent: discovery.trackAgent }),
    }),
    resolveAttachmentPath: (attachment) =>
      resolveAttachmentPath({ attachmentsDir: config.attachmentsDir, attachment }),
    // DocumentText owns the path-resolution span.
    resolveExtractedTextPath: Effect.fnUntraced(
      function* (path) {
        return yield* DocumentText.resolveExtractedTextPath(path);
      },
      Effect.provideService(FileSystem.FileSystem, fileSystem),
    ),
    credentials: Effect.fn("ProviderHost.credentials")(function (namespace, bindingId) {
      return ProviderCredentialStore.make(namespace, bindingId).pipe(
        Effect.map((store) => ({
          binding: store.binding,
          get: store.get.pipe(
            Effect.mapError((cause) => new ProviderCredentialError({ operation: "get", cause })),
          ),
          // A changed credential for an account raises the account's credential generation.
          set: Effect.fn("ProviderHost.credentials.set")(
            function* (credentials: Uint8Array, options?: { readonly signIn?: boolean }) {
              const previous = yield* store.get;
              yield* store.set(credentials);
              const accountId = accountIdOfInstance(bindingId);
              if (
                accountId === undefined ||
                Option.isNone(accounts) ||
                (Option.isSome(previous) &&
                  previous.value.length === credentials.length &&
                  previous.value.every((byte, index) => byte === credentials[index]))
              ) {
                return;
              }
              yield* accounts.value
                .noteCredentialReplaced(accountId, { signedIn: options?.signIn === true })
                .pipe(
                  Effect.catch((cause) =>
                    Effect.logError("Could not record an account's new credential", cause),
                  ),
                );
            },
            Effect.mapError((cause) => new ProviderCredentialError({ operation: "set", cause })),
          ),
          remove: store.remove.pipe(
            Effect.mapError((cause) => new ProviderCredentialError({ operation: "remove", cause })),
          ),
        })),
        Effect.provideService(ServerSecretStore.ServerSecretStore, secrets),
        Effect.provideService(Digest.Digest, digest),
      );
    }),
  });
});

/**
 * A host whose credential writes raise the account's generation and reach the fleet. Account
 * writers (drivers, the refresher, the materializer) need this one: layers memoize by reference,
 * and an account-less host built first would be shared with them.
 */
export const layer = Layer.effect(
  ProviderHost.ProviderHost,
  Effect.gen(function* () {
    return yield* make(Option.some(yield* AccountStore.AccountStore));
  }),
);

/** A host whose credential writes stay in the vault, for readers built before accounts exist. */
export const layerWithoutAccounts = Layer.effect(ProviderHost.ProviderHost, make(Option.none()));
