import { accountIdOfInstance, type AccountId } from "@noli/contracts";
import * as Digest from "effect/crypto/Digest";
import * as Effect from "effect/Effect";
import * as Hex from "effect/encoding/Hex";
import * as Option from "effect/Option";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";

/** The vault ref of one kind of credential an account holds. */
const accountSecretRef = (accountId: AccountId, namespace: string) =>
  `account:${accountId}:${namespace}`;

/** Antigravity's exported token file, `{ format: "antigravity", data }`, kept after each sign-in. */
export const ANTIGRAVITY_CREDENTIAL_NAMESPACE = "antigravity";
/** A Claude subscription sign-in, `{ format: "claude-code", data: { claudeAiOauth } }`; it lives nowhere else. */
export const CLAUDE_CREDENTIAL_NAMESPACE = "claude";
/** A Codex ChatGPT sign-in, `{ format: "codex", data: <auth.json> }`; it lives nowhere else. */
export const CODEX_CREDENTIAL_NAMESPACE = "codex";
/** The Gemini API key of an Antigravity API-key account; it lives nowhere else. */
export const ANTIGRAVITY_API_KEY_NAMESPACE = "antigravity-api-key";
/** The Anthropic API key of a Claude API-key account. */
export const CLAUDE_API_KEY_NAMESPACE = "claude-api-key";
/** The OpenAI API key of a Codex API-key account. */
export const CODEX_API_KEY_NAMESPACE = "codex-api-key";
/** The key of an OpenCode endpoint account, for the endpoint its record names. */
export const OPENCODE_API_KEY_NAMESPACE = "opencode-api-key";
/** A GitHub account's token pair, the full pair on every machine that holds it. */
export const GITHUB_CREDENTIAL_NAMESPACE = "github";
/** A GitLab account's token pair, the full pair on every machine that holds it. */
export const GITLAB_CREDENTIAL_NAMESPACE = "gitlab";

// Every namespace a driver stores under an account, so removing the account removes them all.
const ACCOUNT_CREDENTIAL_NAMESPACES = [
  ANTIGRAVITY_CREDENTIAL_NAMESPACE,
  CLAUDE_CREDENTIAL_NAMESPACE,
  CODEX_CREDENTIAL_NAMESPACE,
  ANTIGRAVITY_API_KEY_NAMESPACE,
  CLAUDE_API_KEY_NAMESPACE,
  CODEX_API_KEY_NAMESPACE,
  OPENCODE_API_KEY_NAMESPACE,
  GITHUB_CREDENTIAL_NAMESPACE,
  GITLAB_CREDENTIAL_NAMESPACE,
];

/** Reads one credential under the account's vault ref. */
export const readAccountCredential = Effect.fn("ProviderCredentialStore.readAccountCredential")(
  function* (accountId: AccountId, namespace: string) {
    const secrets = yield* ServerSecretStore.ServerSecretStore;
    return yield* secrets.get(accountSecretRef(accountId, namespace));
  },
);

/** Stores one credential under the account's vault ref. */
export const saveAccountCredential = Effect.fn("ProviderCredentialStore.saveAccountCredential")(
  function* (accountId: AccountId, namespace: string, credential: Uint8Array) {
    const secrets = yield* ServerSecretStore.ServerSecretStore;
    yield* secrets.set(accountSecretRef(accountId, namespace), credential);
  },
);

/** Removes one credential under the account's vault ref. */
export const removeAccountCredential = Effect.fn("ProviderCredentialStore.removeAccountCredential")(
  function* (accountId: AccountId, namespace: string) {
    const secrets = yield* ServerSecretStore.ServerSecretStore;
    yield* secrets.remove(accountSecretRef(accountId, namespace));
  },
);

/** Removes everything the vault holds for an account. */
export const removeAccount = Effect.fn("ProviderCredentialStore.removeAccount")(function* (
  accountId: AccountId,
) {
  const secrets = yield* ServerSecretStore.ServerSecretStore;
  yield* Effect.forEach(
    ACCOUNT_CREDENTIAL_NAMESPACES,
    (namespace) => secrets.remove(accountSecretRef(accountId, namespace)),
    { discard: true },
  );
});

export const make = Effect.fn("ProviderCredentialStore.make")(function* (
  namespace: string,
  bindingId: string,
) {
  const secrets = yield* ServerSecretStore.ServerSecretStore;
  const digest = yield* Digest.Digest;
  // Hash the tuple so arbitrary bindings cannot escape or exceed a filename.
  const bindingHash = yield* digest
    .digest(Digest.sha256, new TextEncoder().encode(`${namespace.length}:${namespace}${bindingId}`))
    .pipe(Effect.map(Hex.encode), Effect.orDie);
  const legacyKey = `provider-auth-${bindingHash}`;
  const accountId = accountIdOfInstance(bindingId);
  if (accountId === undefined) {
    return {
      binding: { owner: "noli" as const, key: legacyKey },
      get: secrets.get(legacyKey),
      set: (credentials: Uint8Array) => secrets.set(legacyKey, credentials),
      remove: secrets.remove(legacyKey),
    };
  }
  const key = accountSecretRef(accountId, namespace);
  // A credential saved before accounts keyed the vault moves to the account's ref on first read.
  const get = secrets
    .get(key)
    .pipe(
      Effect.filterOrElse(Option.isSome, () =>
        secrets
          .get(legacyKey)
          .pipe(
            Effect.tap((legacy) =>
              Option.isSome(legacy)
                ? secrets.set(key, legacy.value).pipe(Effect.andThen(secrets.remove(legacyKey)))
                : Effect.void,
            ),
          ),
      ),
    );
  return {
    binding: { owner: "noli" as const, key },
    get,
    set: (credentials: Uint8Array) => secrets.set(key, credentials),
    remove: secrets.remove(key).pipe(Effect.andThen(secrets.remove(legacyKey))),
  };
});
