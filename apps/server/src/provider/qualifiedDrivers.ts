import { isQualifiedDriver } from "@noli/contracts";
import * as AcpRegistryRuntimeCoordinator from "@noli/provider-acp-registry/server/AcpRegistryRuntimeCoordinator";
import * as AcpRegistrySupport from "@noli/provider-acp-registry/server/AcpRegistrySupport";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

const refused = () =>
  Effect.fail(
    new AcpRegistrySupport.AcpRegistryError({
      reason: "registry_unavailable",
      detail: "Agents from the ACP registry are not available in Noli.",
    }),
  );

/**
 * The catalog upstream's ACP registry driver runs on. Until `acpRegistry` is qualified, the paths
 * that reach the network or install a binary without a configured instance are refused.
 */
export const guardAcpRegistryCatalog = (
  catalog: AcpRegistrySupport.AcpRegistryCatalog["Service"],
): AcpRegistrySupport.AcpRegistryCatalog["Service"] =>
  isQualifiedDriver("acpRegistry")
    ? catalog
    : AcpRegistrySupport.AcpRegistryCatalog.of({
        ...catalog,
        search: refused,
        prepare: refused,
        uninstallManagedBinary: refused,
      });

/** Stands in for `AcpRegistrySupport.layerFromHost`. */
export const acpRegistryCatalogLayer = Layer.merge(
  Layer.effect(
    AcpRegistrySupport.AcpRegistryCatalog,
    Effect.gen(function* () {
      return guardAcpRegistryCatalog(yield* AcpRegistrySupport.AcpRegistryCatalog);
    }),
  ).pipe(Layer.provide(AcpRegistrySupport.layerFromHost)),
  AcpRegistryRuntimeCoordinator.layer,
);
