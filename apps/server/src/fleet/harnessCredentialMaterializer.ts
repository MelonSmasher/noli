/**
 * Writes a harness's launch material from a sign-in received over `fleet.secrets`, and removes it
 * on withdraw (plan §6.2): Codex's shadow `auth.json` and Antigravity's launch token, both without
 * a refresh token. Claude reads the vault at each launch, so it needs nothing here.
 */
import { type AccountId, type AccountKind, accountInstanceId } from "@noli/contracts";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import * as Digest from "effect/crypto/Digest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";

import { syncCodexAccountAuth } from "../provider/accountApiKey.ts";
import { resolveAntigravityInstanceDirectories } from "../provider/antigravityAuthSupport.ts";
import { antigravityUnreadableHere } from "../provider/antigravityUsageLimits.ts";
import {
  antigravityLaunchTokenPath,
  decodeAntigravityCredential,
  writeAntigravityAccessToken,
} from "../provider/antigravitySignIn.ts";
import { codexManagedShadowHome } from "../provider/managedHomes.ts";
import { ANTIGRAVITY_CREDENTIAL_NAMESPACE } from "../provider/ProviderCredentialStore.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import { FleetSecretSync } from "./FleetSecretSync.ts";

/** An account's Antigravity launch token file, in the profile its driver instance uses. */
export const accountAntigravityLaunchTokenPath = Effect.fn("accountAntigravityLaunchTokenPath")(
  function* (stateDir: string, accountId: AccountId) {
    const directories = yield* resolveAntigravityInstanceDirectories(
      stateDir,
      accountInstanceId(accountId),
    );
    return antigravityLaunchTokenPath(yield* Path.Path, directories.profile);
  },
);

const make = Effect.gen(function* () {
  const secretSync = yield* FleetSecretSync;
  const host = yield* ProviderHost.ProviderHost;
  const registry = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
  const scope = yield* Effect.scope;
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const digest = yield* Digest.Digest;
  const stateDir = host.paths.stateDir;
  const services = Effect.provide(
    Layer.mergeAll(
      Layer.succeed(ProviderHost.ProviderHost, host),
      Layer.succeed(FileSystem.FileSystem, fileSystem),
      Layer.succeed(Path.Path, path),
      Layer.succeed(Digest.Digest, digest),
    ),
  );
  const codexHome = (accountId: AccountId) =>
    codexManagedShadowHome(path, stateDir, accountInstanceId(accountId));

  const install = Effect.fn("HarnessCredentialMaterializer.install")(function* (
    accountId: AccountId,
    kind: AccountKind,
  ) {
    switch (kind) {
      case "codex": {
        const home = codexHome(accountId);
        yield* fileSystem.makeDirectory(home, { recursive: true, mode: 0o700 });
        yield* syncCodexAccountAuth(accountInstanceId(accountId), home);
        return;
      }
      case "antigravity": {
        const vault = yield* host.credentials(
          ANTIGRAVITY_CREDENTIAL_NAMESPACE,
          accountInstanceId(accountId),
        );
        const stored = yield* vault.get;
        const token = Option.isSome(stored) ? decodeAntigravityCredential(stored.value) : undefined;
        if (token === undefined) return;
        yield* writeAntigravityAccessToken(
          yield* accountAntigravityLaunchTokenPath(stateDir, accountId),
          token,
        );
        // Built before its sign-in arrived, the driver says "sign in" until it runs once. Look
        // again as the Providers refresh does; it starts the client, so later installs go on.
        const instance = yield* registry.getInstance(accountInstanceId(accountId));
        if (instance === undefined) return;
        const snapshot = yield* instance.snapshot.getSnapshot;
        if (instance.refreshModels !== undefined && snapshot.auth.status === "unauthenticated") {
          yield* instance.refreshModels().pipe(
            Effect.catch((cause) =>
              Effect.logWarning("Could not check an Antigravity sign-in that arrived", cause),
            ),
            Effect.forkIn(scope),
          );
          return;
        }
        // Limits read while this machine had no usable sign-in still say "sign in"; read again
        // now. A renewal of a sign-in that already reads fine changes nothing, so it reads nothing.
        if (
          snapshot.usageLimits !== undefined &&
          antigravityUnreadableHere(snapshot.usageLimits) === "needs_sign_in" &&
          instance.snapshot.refreshUsage !== undefined
        ) {
          yield* instance.snapshot.refreshUsage({ fresh: true }).pipe(
            Effect.catch((cause) =>
              Effect.logWarning("Could not read Antigravity limits after a sign-in arrived", cause),
            ),
            Effect.forkIn(scope),
          );
        }
        return;
      }
      default:
        return;
    }
  }, services);

  // The kind may be gone with the account, and both files are named by the account alone.
  const remove = Effect.fn("HarnessCredentialMaterializer.remove")(function* (
    accountId: AccountId,
  ) {
    yield* fileSystem.remove(path.join(codexHome(accountId), "auth.json"), { force: true });
    yield* fileSystem.remove(yield* accountAntigravityLaunchTokenPath(stateDir, accountId), {
      force: true,
    });
  }, services);

  yield* secretSync.changes.pipe(
    Stream.runForEach((change) =>
      (change._tag === "Installed"
        ? install(change.accountId, change.kind)
        : change._tag === "Removed"
          ? remove(change.accountId)
          : Effect.void
      ).pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("Could not follow a fleet sign-in with its launch material", cause),
        ),
      ),
    ),
    Effect.forkScoped,
  );
});

/** Follows `fleet.secrets` installs and withdrawals with each harness's launch material. */
export const layer = Layer.effectDiscard(make);
