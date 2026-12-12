import { accountIdOfInstance, type ProviderInstanceId } from "@noli/contracts";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import * as FileSystem from "effect/FileSystem";

/**
 * The API key an account instance holds in the vault, or undefined for an instance that is not an
 * account's or whose account signs in instead. A vault that cannot be read fails, so the harness
 * never falls back to another sign-in in its shared home.
 */
export const readAccountApiKey = Effect.fn("readAccountApiKey")(function* (
  namespace: string,
  instanceId: ProviderInstanceId,
) {
  if (accountIdOfInstance(instanceId) === undefined) return undefined;
  const host = yield* ProviderHost.ProviderHost;
  const stored = yield* host.credentials(namespace, instanceId).pipe(Effect.flatMap((c) => c.get));
  return Option.isSome(stored) ? new TextDecoder().decode(stored.value) : undefined;
});

/** What `codex login --with-api-key` writes to `CODEX_HOME/auth.json` (checked on Codex 0.177.3). */
export const codexApiKeyAuthJson = (apiKey: string) =>
  `${JSON.stringify({ auth_mode: "apikey", OPENAI_API_KEY: apiKey }, null, 2)}\n`;

/** Puts the key in the Codex home's `auth.json`, owner-only, unless it already holds it. */
export const writeCodexApiKeyAuth = Effect.fn("writeCodexApiKeyAuth")(function* (
  homePath: string,
  apiKey: string,
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const filePath = path.join(homePath, "auth.json");
  const contents = codexApiKeyAuthJson(apiKey);
  const current = yield* fileSystem
    .readFileString(filePath)
    .pipe(Effect.orElseSucceed(() => undefined));
  if (current === contents) return;
  yield* writeFileStringAtomically({ filePath, contents });
});
