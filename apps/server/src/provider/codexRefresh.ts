/**
 * Renews a Codex ChatGPT sign-in in a profile only the refresher uses, as Noli's `codex.mjs`
 * `refresh` does. Codex discards a failed renewal and still answers `account/read`, so only a
 * changed `auth.json` proves the rotation.
 */
import type { AccountId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Base64Url from "effect/encoding/Base64Url";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Result from "effect/Result";
import * as Schema from "effect/Schema";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { AccountRefreshError, type HarnessRefresh } from "../accounts/harnessRefresh.ts";
import * as ServerConfig from "../config.ts";
import { CODEX_MANAGED_ARGS } from "../managedTools/managedExecutable.ts";
import {
  decodeCodexCredential,
  encodeCodexCredential,
  holdsCodexRefreshToken,
  parseCodexChatGptAuth,
} from "./accountApiKey.ts";
import * as CodexInstallation from "./CodexInstallation.ts";
import { withCodexAppServerClient } from "./CodexProvider.ts";
import { codexRefreshProfile } from "./managedHomes.ts";
import { CODEX_CREDENTIAL_NAMESPACE } from "./ProviderCredentialStore.ts";

const PROXY_VARIABLE = /^(?:https?|all|no)_proxy$/i;
// OpenAI's answers for a refresh token it no longer honours; anything else may pass and is retried.
const REJECTED =
  /invalid_grant|refresh_token_(?:expired|reused|invalidated)|not logged in|sign in again/i;

const decodeJwtClaims = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.Struct({ exp: Schema.Finite })),
);
const encodeJson = Schema.encodeEffect(Schema.fromJsonString(Schema.Unknown));

/** The access token's expiry from its JWT `exp`, or null for a record the refresher cannot renew. */
export const codexExpiresAt = (credential: Uint8Array) => {
  const auth = decodeCodexCredential(credential);
  if (auth === undefined || !holdsCodexRefreshToken(auth)) return null;
  const payload = Base64Url.decodeString(auth.tokens.access_token.split(".")[1] ?? "");
  if (Result.isFailure(payload)) return null;
  return Option.match(decodeJwtClaims(payload.success), {
    onNone: () => null,
    onSome: (claims) => claims.exp * 1000,
  });
};

export const makeCodexRefresh = Effect.gen(function* () {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const installation = yield* CodexInstallation.CodexInstallation;
  const config = yield* ServerConfig.ServerConfig;
  const platform = yield* HostProcess.Platform;
  const hostEnvironment = yield* HostProcess.Environment;

  const refresh = Effect.fn("CodexRefresh.refresh")(
    function* (input: { readonly accountId: AccountId; readonly credential: Uint8Array }) {
      const before = decodeCodexCredential(input.credential);
      if (before === undefined || !holdsCodexRefreshToken(before)) {
        return yield* new AccountRefreshError({
          reason: "rejected",
          detail: "The account's Codex sign-in holds no refresh token.",
        });
      }
      const home = codexRefreshProfile(path, config.stateDir, input.accountId);
      const codexHome = path.join(home, ".codex");
      const runtimeDirectory = path.join(home, "run");
      // A refresh cut off by a crash may have left the profile behind.
      yield* fs.remove(home, { recursive: true, force: true });
      yield* Effect.addFinalizer(() =>
        fs.remove(home, { recursive: true, force: true }).pipe(Effect.ignore),
      );
      for (const directory of [
        codexHome,
        path.join(home, "tmp"),
        runtimeDirectory,
        path.join(home, ".config"),
        path.join(home, ".cache"),
        path.join(home, ".local", "share"),
        path.join(home, ".local", "state"),
      ]) {
        yield* fs.makeDirectory(directory, { recursive: true, mode: 0o700 });
      }
      const authPath = path.join(codexHome, "auth.json");
      yield* fs.writeFileString(authPath, yield* encodeJson(before), { mode: 0o600 });

      const executable = yield* installation.acquire();
      // Built from scratch: the client sees no session, keyring or ambient OpenAI settings.
      const environment: NodeJS.ProcessEnv = {
        ...Object.fromEntries(
          Object.entries(hostEnvironment).filter(([key]) => PROXY_VARIABLE.test(key)),
        ),
        HOME: home,
        USERPROFILE: home,
        PATH: [path.dirname(executable.executablePath), "/usr/bin", "/bin"].join(
          platform === "win32" ? ";" : ":",
        ),
        TMPDIR: path.join(home, "tmp"),
        XDG_CONFIG_HOME: path.join(home, ".config"),
        XDG_CACHE_HOME: path.join(home, ".cache"),
        XDG_DATA_HOME: path.join(home, ".local", "share"),
        XDG_STATE_HOME: path.join(home, ".local", "state"),
        XDG_RUNTIME_DIR: runtimeDirectory,
        DBUS_SESSION_BUS_ADDRESS: `unix:path=${path.join(runtimeDirectory, "dead-bus")}`,
        LANG: hostEnvironment.LANG || "C.UTF-8",
        TERM: "dumb",
        NO_COLOR: "1",
      };
      const answer = yield* Effect.scoped(
        withCodexAppServerClient({
          binaryPath: executable.executablePath,
          homePath: codexHome,
          launchArgs: CODEX_MANAGED_ARGS,
          cwd: home,
          environment,
        }).pipe(
          Effect.flatMap(({ client }) => client.request("account/read", { refreshToken: true })),
        ),
      ).pipe(
        Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
        Effect.result,
      );

      const after = yield* fs.readFileString(authPath).pipe(
        Effect.map(parseCodexChatGptAuth),
        Effect.orElseSucceed(() => undefined),
      );
      if (
        after === undefined ||
        (after.tokens.access_token === before.tokens.access_token &&
          after.tokens.refresh_token === before.tokens.refresh_token)
      ) {
        const signedOut = Result.isSuccess(answer) && answer.success.account === null;
        const message = Result.isFailure(answer) ? String(answer.failure.message) : "";
        return yield* new AccountRefreshError({
          reason: signedOut || REJECTED.test(message) ? "rejected" : "transient",
          detail: "Codex did not renew the account's sign-in.",
          ...(Result.isFailure(answer) ? { cause: answer.failure } : {}),
        });
      }
      // Codex keeps the refresh token unless OpenAI rotated it.
      return encodeCodexCredential(
        holdsCodexRefreshToken(after)
          ? after
          : { ...after, tokens: { ...after.tokens, refresh_token: before.tokens.refresh_token } },
      );
    },
    Effect.scoped,
    Effect.timeoutOrElse({
      duration: "60 seconds",
      orElse: () =>
        Effect.fail(
          new AccountRefreshError({
            reason: "transient",
            detail: "Codex did not finish renewing the account's sign-in in time.",
          }),
        ),
    }),
    Effect.mapError((cause) =>
      cause._tag === "AccountRefreshError"
        ? cause
        : new AccountRefreshError({
            reason: "transient",
            detail: "Could not run Codex to renew the account's sign-in.",
            cause,
          }),
    ),
  );

  return {
    kind: "codex",
    namespace: CODEX_CREDENTIAL_NAMESPACE,
    // Access tokens live about ten days.
    margin: Duration.hours(24),
    expiresAt: codexExpiresAt,
    refresh,
  } satisfies HarnessRefresh;
});
