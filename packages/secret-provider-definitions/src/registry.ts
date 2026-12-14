import { makeSecretProviderDefinitionRegistry } from "@noli/secret-provider-core/shared/definition";
import * as OnePassword from "@noli/secret-provider-onepassword/shared/definition";

export const builtInSecretProviderDefinitions = makeSecretProviderDefinitionRegistry([
  OnePassword.definition,
]);
