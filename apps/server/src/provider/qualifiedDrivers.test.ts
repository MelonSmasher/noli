import { AcpRegistryOperationError } from "@noli/contracts";
import * as AcpRegistrySupport from "@noli/provider-acp-registry/server/AcpRegistrySupport";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";

import { guardAcpRegistryCatalog } from "./qualifiedDrivers.ts";

const unexpected = () => Effect.die("the guarded catalog must not reach the real catalog");

describe("guardAcpRegistryCatalog", () => {
  it.effect("refuses registry search, install and uninstall while acpRegistry is unqualified", () =>
    Effect.gen(function* () {
      const catalog = guardAcpRegistryCatalog(
        AcpRegistrySupport.AcpRegistryCatalog.of({
          search: unexpected,
          prepare: unexpected,
          uninstallManagedBinary: unexpected,
          refreshIndex: () => Effect.succeed(true),
          invalidateIndex: () => Effect.void,
          inspect: unexpected,
          resolve: unexpected,
        }),
      );
      const refusals = [
        yield* Effect.flip(catalog.search({} as never)),
        yield* Effect.flip(catalog.prepare({} as never)),
        yield* Effect.flip(catalog.uninstallManagedBinary({} as never)),
      ];
      for (const refusal of refusals) {
        expect(refusal.reason).toBe("registry_unavailable");
        expect(AcpRegistrySupport.toAcpRegistryOperationError(refusal)).toBeInstanceOf(
          AcpRegistryOperationError,
        );
      }
      expect(yield* catalog.refreshIndex()).toBe(true);
    }),
  );
});
