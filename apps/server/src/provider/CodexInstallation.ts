/**
 * Codex's executable: the active release of the managed tool `codex` (port plan §5.4). Installing
 * and updating belong to `ManagedTools`; there is no PATH lookup and no user-set binary.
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

const DRIVER = ProviderDriverKind.make("codex");

export class CodexInstallationError extends Schema.TaggedError<CodexInstallationError>()(
  "CodexInstallationError",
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

export type CodexExecutable = ManagedExecutable;

const toInstallationError =
  (operation: string) =>
  (cause: ManagedToolNotInstalledError): CodexInstallationError =>
    new CodexInstallationError({ operation, detail: cause.message, cause });

export class CodexInstallation extends Context.Service<
  CodexInstallation,
  {
    /** The active release through the store's `current` path, for checks. */
    readonly resolve: () => Effect.Effect<CodexExecutable, CodexInstallationError>;
    /** The active release, kept on disk until the scope (a session) closes. */
    readonly acquire: () => Effect.Effect<CodexExecutable, CodexInstallationError, Scope.Scope>;
    readonly compatibility: (
      version: string,
    ) => Effect.Effect<ServerProviderCompatibilityAdvisory | undefined>;
  }
>()("noli/provider/CodexInstallation") {
  static readonly layer = Layer.effect(
    CodexInstallation,
    Effect.gen(function* () {
      const store = yield* ManagedToolStore.ManagedToolStore;
      const manifest = yield* ModelManifest.ModelManifest;
      return CodexInstallation.of({
        resolve: Effect.fn("CodexInstallation.resolve")(
          function* () {
            return yield* resolveManagedExecutable("codex");
          },
          Effect.mapError(toInstallationError("resolve")),
          Effect.provideService(ManagedToolStore.ManagedToolStore, store),
        ),
        acquire: Effect.fn("CodexInstallation.acquire")(
          function* () {
            return yield* acquireManagedExecutable("codex");
          },
          Effect.mapError(toInstallationError("acquire")),
          Effect.provideService(ManagedToolStore.ManagedToolStore, store),
        ),
        compatibility: Effect.fn("CodexInstallation.compatibility")(function* (version) {
          return ModelManifest.providerCompatibility(yield* manifest.current, DRIVER, version);
        }),
      });
    }),
  );
}
