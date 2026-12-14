import { qualifiedOnly } from "@noli/contracts";
import {
  makeProviderClientRegistry,
  type ProviderClientDefinition,
} from "@noli/provider-core/client";
import { localAcpClient } from "@noli/provider-core/localAcp/client";

/** Takes upstream's client list as shipped; only qualified drivers reach pickers and dialogs. */
export const makeQualifiedProviderClientRegistry = (
  definitions: ReadonlyArray<ProviderClientDefinition>,
) => makeProviderClientRegistry([...qualifiedOnly(definitions), localAcpClient]);
