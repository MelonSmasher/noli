/**
 * Antigravity's executable: the active release of the managed tool `antigravity` (port plan
 * §5.4). Installing and updating belong to `ManagedTools`; there is no PATH lookup and no
 * user-set binary.
 */
import { ProviderDriverKind, type ServerProviderCompatibilityAdvisory } from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";

import {
  acquireManagedExecutable,
  type ManagedExecutable,
  type ManagedToolNotInstalledError,
  resolveManagedExecutable,
} from "../managedTools/managedExecutable.ts";
import * as ManagedToolStore from "../managedTools/ManagedToolStore.ts";
import * as ModelManifest from "./ModelManifest.ts";

const DRIVER = ProviderDriverKind.make("antigravity");

export class AntigravityInstallationError extends Schema.TaggedError<AntigravityInstallationError>()(
  "AntigravityInstallationError",
  {
    operation: Schema.String,
    detail: Schema.String,
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message() {
    return this.detail;
  }
}

export type AntigravityExecutable = ManagedExecutable;

const toInstallationError =
  (operation: string) =>
  (cause: ManagedToolNotInstalledError): AntigravityInstallationError =>
    new AntigravityInstallationError({ operation, detail: cause.message, cause });

export class AntigravityInstallation extends Context.Service<
  AntigravityInstallation,
  {
    /** The active release through the store's `current` path, for checks. */
    readonly resolve: () => Effect.Effect<AntigravityExecutable, AntigravityInstallationError>;
    /** The active release, kept on disk until the scope (a session) closes. */
    readonly acquire: () => Effect.Effect<
      AntigravityExecutable,
      AntigravityInstallationError,
      Scope.Scope
    >;
    readonly compatibility: (
      version: string,
    ) => Effect.Effect<ServerProviderCompatibilityAdvisory | undefined>;
  }
>()("noli/provider/AntigravityInstallation") {
  static readonly layer = Layer.effect(
    AntigravityInstallation,
    Effect.gen(function* () {
      const store = yield* ManagedToolStore.ManagedToolStore;
      const manifest = yield* ModelManifest.ModelManifest;
      return AntigravityInstallation.of({
        resolve: Effect.fn("AntigravityInstallation.resolve")(
          function* () {
            return yield* resolveManagedExecutable("antigravity");
          },
          Effect.mapError(toInstallationError("resolve")),
          Effect.provideService(ManagedToolStore.ManagedToolStore, store),
        ),
        acquire: Effect.fn("AntigravityInstallation.acquire")(
          function* () {
            return yield* acquireManagedExecutable("antigravity");
          },
          Effect.mapError(toInstallationError("acquire")),
          Effect.provideService(ManagedToolStore.ManagedToolStore, store),
        ),
        compatibility: Effect.fn("AntigravityInstallation.compatibility")(function* (version) {
          return ModelManifest.providerCompatibility(yield* manifest.current, DRIVER, version);
        }),
      });
    }),
  );
}
