import { accountIdOfInstance, type ProviderInstanceId } from "@noli/contracts";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import * as FileSystem from "effect/FileSystem";

import { CODEX_CREDENTIAL_NAMESPACE } from "./ProviderCredentialStore.ts";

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

const CodexChatGptAuthShape = Schema.Struct({
  tokens: Schema.Struct({
    access_token: Schema.NonEmptyString,
    refresh_token: Schema.optional(Schema.String),
  }),
});
/** Codex's `auth.json` for a ChatGPT sign-in; fields Noli does not read stay as Codex wrote them. */
export interface CodexChatGptAuth {
  readonly tokens: {
    readonly access_token: string;
    readonly refresh_token?: string | undefined;
    readonly [key: string]: unknown;
  };
  readonly [key: string]: unknown;
}
const isChatGptAuthShape = Schema.is(CodexChatGptAuthShape);
const isCodexChatGptAuth = (value: unknown): value is CodexChatGptAuth => isChatGptAuthShape(value);
const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown));
const decodeRecord = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.Struct({ format: Schema.Literal("codex"), data: Schema.Unknown })),
);

/** A ChatGPT `auth.json`'s text, or undefined for anything else (an API key, signed out). */
export const parseCodexChatGptAuth = (text: string) =>
  Option.getOrUndefined(Option.filter(decodeJson(text), isCodexChatGptAuth));

/** True when the file can renew itself: only the vault and a refresh profile may hold one. */
export const holdsCodexRefreshToken = (auth: CodexChatGptAuth) =>
  (auth.tokens.refresh_token ?? "").length > 0;

/** The vault record of a Codex ChatGPT sign-in: `{ format: "codex", data: <auth.json> }`. */
export const encodeCodexCredential = (auth: CodexChatGptAuth) =>
  new TextEncoder().encode(JSON.stringify({ format: "codex", data: auth }));

export const decodeCodexCredential = (bytes: Uint8Array) =>
  Option.getOrUndefined(
    decodeRecord(new TextDecoder().decode(bytes)).pipe(
      Option.map((record) => record.data),
      Option.filter(isCodexChatGptAuth),
    ),
  );

/**
 * What a session's Codex reads: the sign-in with its refresh token present and empty. Codex reads
 * a removed refresh token as signed out (spike S2), and an empty one never renews.
 */
export const codexAccessAuthJson = (auth: CodexChatGptAuth) =>
  `${JSON.stringify({ ...auth, tokens: { ...auth.tokens, refresh_token: "" } }, null, 2)}\n`;

/** Writes the access-only `auth.json` into a Codex home, owner-only, unless it already holds it. */
export const writeCodexAccessAuth = Effect.fn("writeCodexAccessAuth")(function* (
  homePath: string,
  auth: CodexChatGptAuth,
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const filePath = path.join(homePath, "auth.json");
  const contents = codexAccessAuthJson(auth);
  const current = yield* fileSystem
    .readFileString(filePath)
    .pipe(Effect.orElseSucceed(() => undefined));
  if (current === contents) return;
  yield* writeFileStringAtomically({ filePath, contents });
  yield* fileSystem.chmod(filePath, 0o600);
});

/**
 * Brings a ChatGPT account's Codex home in line with the vault before Codex runs in it, and
 * returns the access token it now holds (undefined when signed out). A full `auth.json` found in
 * the home is a native sign-in (an older Noli's, or `codex login` in the account's terminal): the
 * vault takes it first, so the home never keeps a refresh token.
 */
export const syncCodexAccountAuth = Effect.fn("syncCodexAccountAuth")(function* (
  instanceId: ProviderInstanceId,
  homePath: string,
) {
  const host = yield* ProviderHost.ProviderHost;
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const filePath = path.join(homePath, "auth.json");
  const credentials = yield* host.credentials(CODEX_CREDENTIAL_NAMESPACE, instanceId);
  const onDisk = yield* fileSystem.readFileString(filePath).pipe(
    Effect.map(parseCodexChatGptAuth),
    Effect.orElseSucceed(() => undefined),
  );
  if (onDisk !== undefined && holdsCodexRefreshToken(onDisk)) {
    yield* credentials.set(encodeCodexCredential(onDisk), { signIn: true });
  }
  const stored = yield* credentials.get;
  const auth = Option.isSome(stored) ? decodeCodexCredential(stored.value) : undefined;
  if (auth === undefined) {
    // Signed out, here or on the machine the vault record came from.
    if (onDisk !== undefined) yield* fileSystem.remove(filePath, { force: true });
    return undefined;
  }
  yield* writeCodexAccessAuth(homePath, auth);
  return auth.tokens.access_token;
});
