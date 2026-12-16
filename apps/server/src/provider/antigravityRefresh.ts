/**
 * Renews an Antigravity sign-in in a profile only the refresher uses, as Noli's worker does
 * (`.noli-prototype/reference/antigravity/src/provider/native_cli/antigravity.mjs:1227-1254`):
 * the client renews only a token it believes expired, and only for an authenticated request, so
 * the profile's copy is marked due and `usage --json`, its cheapest such request, runs the exchange.
 */
import type { AccountId } from "@noli/contracts";
import { collectUint8StreamText } from "@noli/provider-core/server/collectStreamText";
import * as HostProcess from "@noli/shared/HostProcess";
import { resolveSpawnCommand } from "@noli/shared/shell";
import * as Clock from "effect/Clock";
import * as DateTime from "effect/DateTime";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { AccountRefreshError, type HarnessRefresh } from "../accounts/harnessRefresh.ts";
import * as ServerConfig from "../config.ts";
import { ANTIGRAVITY_MANAGED_ENVIRONMENT } from "../managedTools/managedExecutable.ts";
import { resolveAntigravityCaBundle } from "./antigravityAuthSupport.ts";
import * as AntigravityInstallation from "./AntigravityInstallation.ts";
import {
  antigravityHomeTokenPath,
  decodeAntigravityCredential,
  encodeAntigravityCredential,
  encodeAntigravityTokenFile,
  readAntigravityToken,
} from "./antigravitySignIn.ts";
import { ANTIGRAVITY_CREDENTIAL_NAMESPACE } from "./ProviderCredentialStore.ts";

const PROXY_VARIABLE = /^(?:https?|all|no)_proxy$/i;
// A grant Google no longer honours; anything else may pass and is retried.
const INVALID_GRANT = /invalid_grant/i;
const PLEASE_SIGN_IN = /please sign in/i;

/** The access token's expiry, or null for a record the refresher cannot renew. */
export const antigravityExpiresAt = (credential: Uint8Array) => {
  const token = decodeAntigravityCredential(credential)?.token;
  if (!token?.refresh_token || token.expiry === undefined) return null;
  const expiresAt = Date.parse(token.expiry);
  return Number.isFinite(expiresAt) ? expiresAt : null;
};

export const makeAntigravityRefresh = Effect.gen(function* () {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const installation = yield* AntigravityInstallation.AntigravityInstallation;
  const config = yield* ServerConfig.ServerConfig;
  const platform = yield* HostProcess.Platform;
  const hostEnvironment = yield* HostProcess.Environment;
  const caBundlePath = yield* resolveAntigravityCaBundle(platform, hostEnvironment);

  const refresh = Effect.fn("AntigravityRefresh.refresh")(
    function* (input: { readonly accountId: AccountId; readonly credential: Uint8Array }) {
      const before = decodeAntigravityCredential(input.credential);
      const refreshToken = before?.token.refresh_token;
      if (before === undefined || !refreshToken) {
        return yield* new AccountRefreshError({
          reason: "rejected",
          detail: "The account's Antigravity sign-in holds no refresh token.",
        });
      }
      const home = path.join(
        config.stateDir,
        "providers",
        "antigravity",
        "refresh",
        input.accountId,
      );
      const tokenFile = antigravityHomeTokenPath(path, home);
      const runtimeDirectory = path.join(home, "run");
      // A refresh cut off by a crash may have left the profile behind.
      yield* fs.remove(home, { recursive: true, force: true });
      yield* Effect.addFinalizer(() =>
        fs.remove(home, { recursive: true, force: true }).pipe(Effect.ignore),
      );
      for (const directory of [
        path.dirname(tokenFile),
        path.join(home, "tmp"),
        runtimeDirectory,
        path.join(home, ".config"),
        path.join(home, ".cache"),
        path.join(home, ".local", "share"),
        path.join(home, ".local", "state"),
      ]) {
        yield* fs.makeDirectory(directory, { recursive: true, mode: 0o700 });
      }
      // An hour past due, as Noli's worker marks it.
      const due = DateTime.subtract(yield* DateTime.now, { hours: 1 });
      yield* fs.writeFileString(
        tokenFile,
        encodeAntigravityTokenFile({
          ...before,
          token: { ...before.token, expiry: DateTime.formatIso(due), expires_in: 0 },
        }),
        { mode: 0o600 },
      );

      const executable = yield* installation.acquire();
      // Built from scratch: the client sees no session, keyring or ambient Google settings.
      const env: NodeJS.ProcessEnv = {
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
        ...(caBundlePath === undefined ? {} : { SSL_CERT_FILE: caBundlePath }),
        ...ANTIGRAVITY_MANAGED_ENVIRONMENT,
      };
      const resolved = yield* resolveSpawnCommand(executable.executablePath, ["usage", "--json"], {
        env,
      });
      const child = yield* spawner.spawn(
        ChildProcess.make(resolved.command, resolved.args, {
          cwd: home,
          env,
          extendEnv: false,
          shell: resolved.shell,
          stdin: "ignore",
        }),
      );
      const [, stderr, exitCode] = yield* Effect.all(
        [
          collectUint8StreamText({ stream: child.stdout, maxBytes: 256 * 1024 }),
          collectUint8StreamText({ stream: child.stderr, maxBytes: 16 * 1024 }),
          child.exitCode,
        ],
        { concurrency: "unbounded" },
      );

      // Rotation is proven by the file itself: a new access token that is not about to expire.
      const after = (yield* readAntigravityToken(tokenFile).pipe(
        Effect.provideService(FileSystem.FileSystem, fs),
      ))?.data;
      const expiresAt = Date.parse(after?.token.expiry ?? "");
      if (
        after === undefined ||
        after.token.access_token === before.token.access_token ||
        !(expiresAt > (yield* Clock.currentTimeMillis) + 30_000)
      ) {
        // Which refusal matched goes in the trace, never stderr itself.
        const refusal = INVALID_GRANT.test(stderr.text)
          ? "invalid_grant"
          : PLEASE_SIGN_IN.test(stderr.text)
            ? "please_sign_in"
            : "none";
        yield* Effect.annotateCurrentSpan({ refusal, exitCode });
        return yield* new AccountRefreshError({
          reason: refusal === "none" ? "transient" : "rejected",
          detail: "Antigravity did not renew the account's sign-in.",
        });
      }
      // The client keeps the refresh token unless Google rotated it.
      return encodeAntigravityCredential(
        after.token.refresh_token
          ? after
          : { ...after, token: { ...after.token, refresh_token: refreshToken } },
      );
    },
    Effect.scoped,
    Effect.timeoutOrElse({
      duration: "60 seconds",
      orElse: () =>
        Effect.fail(
          new AccountRefreshError({
            reason: "transient",
            detail: "Antigravity did not finish renewing the account's sign-in in time.",
          }),
        ),
    }),
    Effect.mapError((cause) =>
      cause._tag === "AccountRefreshError"
        ? cause
        : new AccountRefreshError({
            reason: "transient",
            detail: "Could not run Antigravity to renew the account's sign-in.",
            cause,
          }),
    ),
  );

  return {
    kind: "antigravity",
    namespace: ANTIGRAVITY_CREDENTIAL_NAMESPACE,
    // Access tokens live 60 minutes.
    margin: Duration.minutes(10),
    expiresAt: antigravityExpiresAt,
    refresh,
  } satisfies HarnessRefresh;
});
