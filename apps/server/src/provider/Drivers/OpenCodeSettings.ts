import { AccountEndpoint, CustomModelSetting, makeProviderSettingsSchema } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

/**
 * The managed OpenCode driver's options. Noli installs the binary and runs its own server, so
 * upstream's binary path, server URL and server password are gone; `endpoint` is the account's,
 * filled in by hydration on every read and never saved.
 */
export const OpenCodeManagedSettings = makeProviderSettingsSchema({
  enabled: Schema.Boolean.pipe(
    Schema.withDecodingDefault(Effect.succeed(true)),
    Schema.annotateKey({ providerSettingsForm: { hidden: true } }),
  ),
  endpoint: Schema.optionalKey(AccountEndpoint).pipe(
    Schema.annotateKey({ providerSettingsForm: { hidden: true } }),
  ),
  customModels: Schema.Array(CustomModelSetting).pipe(
    Schema.withDecodingDefault(Effect.succeed([])),
    Schema.annotateKey({ providerSettingsForm: { hidden: true } }),
  ),
});
export type OpenCodeManagedSettings = typeof OpenCodeManagedSettings.Type;
