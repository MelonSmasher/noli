/**
 * Renews a GitLab OAuth sign-in (port plan §7 item 5, spike S4 C3): one `glab api user` in a
 * private profile that holds the full pair, with the stored expiry set in the past so glab
 * refreshes first, then the rotated pair is read back. GitHub tokens from `gh` do not expire, so
 * GitHub has no refresh. A GitLab personal access token holds no refresh token and is never renewed.
 */
import type { AccountId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as ManagedCli from "@noli/source-control-core/server/ManagedCli";
import * as DateTime from "effect/DateTime";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Result from "effect/Result";
import * as Stream from "effect/Stream";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { AccountRefreshError, type HarnessRefresh } from "../accounts/harnessRefresh.ts";
import * as ServerConfig from "../config.ts";
import { GITLAB_CREDENTIAL_NAMESPACE } from "../provider/ProviderCredentialStore.ts";
import {
  decodeForgeCredential,
  encodeForgeCredential,
  type ForgeCredentialRecord,
  readClientSignIn,
  writeForgeRefreshProfile,
} from "./ForgeCredential.ts";
import { forgeProfile, profileEnvironment } from "./ForgeProfiles.ts";

// What glab and GitLab say when the refresh token is no longer honoured; anything else is retried.
const REJECTED = /invalid_grant|invalid_client|revoked|unauthori[sz]ed|\b401\b/i;
const OUTPUT_LIMIT = 64 * 1024;

/** The refreshable record in `credential`: a GitLab sign-in that holds a refresh token. */
const refreshableRecord = (credential: Uint8Array) =>
  decodeForgeCredential(credential).pipe(
    Option.filter(
      (record): record is ForgeCredentialRecord & { readonly kind: "gitlab" } =>
        record.kind === "gitlab" && record.data.refreshToken !== undefined,
    ),
  );

/**
 * The access token's expiry, or null for a record the refresher cannot renew: a personal access
 * token, an access-only copy, or an expiry glab wrote in a form `Date` does not read (renewing it
 * on every look would never settle).
 */
export const gitlabExpiresAt = (credential: Uint8Array): number | null => {
  const expiresAt = Option.getOrUndefined(refreshableRecord(credential))?.data.expiresAt;
  if (expiresAt === undefined) return null;
  const millis = Date.parse(expiresAt);
  return Number.isFinite(millis) ? millis : null;
};

/** The refresh with `timeout` for the glab run; tests shorten it. */
export const makeGitlabRefreshWith = Effect.fn("GitlabRefresh.make")(function* (
  timeout: Duration.Input,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const cli = yield* ManagedCli.ManagedCli;
  const config = yield* ServerConfig.ServerConfig;
  const inherited = yield* HostProcess.Environment;
  const platform = yield* HostProcess.Platform;

  const refresh = Effect.fn("GitlabRefresh.refresh")(
    function* (input: { readonly accountId: AccountId; readonly credential: Uint8Array }) {
      const before = Option.getOrUndefined(refreshableRecord(input.credential));
      if (before === undefined) {
        return yield* new AccountRefreshError({
          reason: "rejected",
          detail: "The account's GitLab sign-in holds no refresh token.",
        });
      }
      const executable = yield* cli.resolve("glab");
      if (executable === null) {
        return yield* new AccountRefreshError({
          reason: "transient",
          detail: ManagedCli.notInstalledDetail("glab"),
        });
      }
      const { host } = before.account;
      // Apart from the account's own profile, which holds the access token alone; a refresh cut
      // off by a crash may have left it behind.
      const profile = forgeProfile(
        path,
        path.join(config.stateDir, "forge-refresh"),
        input.accountId,
      );
      yield* fs.remove(profile.root, { recursive: true, force: true });
      yield* Effect.addFinalizer(() =>
        fs.remove(profile.root, { recursive: true, force: true }).pipe(Effect.ignore),
      );
      const now = yield* DateTime.now;
      // glab refreshes only a token it believes expired; within the margin it still is not.
      yield* writeForgeRefreshProfile(profile, {
        ...before,
        data: {
          ...before.data,
          expiresAt: DateTime.formatIso(DateTime.subtract(now, { hours: 1 })),
        },
      });

      const run = Effect.gen(function* () {
        const child = yield* spawner.spawn(
          ChildProcess.make(executable, ["api", "user", "--hostname", host], {
            cwd: profile.home,
            env: profileEnvironment({
              path,
              profile,
              tool: "glab",
              inherited,
              platform,
              env: undefined,
            }),
            extendEnv: false,
            stdin: "ignore",
            forceKillAfter: "1 second",
          }),
        );
        const output = { stdout: "", stderr: "" };
        const collect = (name: "stdout" | "stderr", stream: typeof child.stdout) =>
          stream.pipe(
            Stream.decodeText(),
            Stream.runForEach((chunk) =>
              Effect.sync(() => {
                output[name] = (output[name] + chunk).slice(-OUTPUT_LIMIT);
              }),
            ),
          );
        yield* Effect.all([collect("stdout", child.stdout), collect("stderr", child.stderr)], {
          concurrency: 2,
          discard: true,
        });
        return { exitCode: Number(yield* child.exitCode), output };
      });
      // Only the client run is timed: GitLab spends the old refresh token as it issues the new
      // pair, so the profile is read back whatever became of glab, and a rotated pair is kept.
      const ran = yield* run.pipe(Effect.scoped, Effect.timeoutOption(timeout), Effect.result);

      // Only a changed access token proves the rotation.
      const after = yield* readClientSignIn(profile, "gitlab", host);
      if (after === undefined || after.data.accessToken === before.data.accessToken) {
        if (Result.isFailure(ran)) {
          return yield* new AccountRefreshError({
            reason: "transient",
            detail: "Could not run glab to renew the account's GitLab sign-in.",
            cause: ran.failure,
          });
        }
        if (Option.isNone(ran.success)) {
          return yield* new AccountRefreshError({
            reason: "transient",
            detail: "glab did not finish renewing the account's GitLab sign-in in time.",
          });
        }
        const { exitCode, output } = ran.success.value;
        return yield* new AccountRefreshError({
          reason:
            exitCode !== 0 && REJECTED.test(`${output.stderr}\n${output.stdout}`)
              ? "rejected"
              : "transient",
          detail: "glab did not renew the account's GitLab sign-in.",
        });
      }
      // glab writes a refresh token only when GitLab rotated it; otherwise the old one stands.
      const rotated: ForgeCredentialRecord = {
        ...before,
        account: { ...before.account, ...after.account },
        data: { ...before.data, ...after.data },
        obtainedAt: DateTime.formatIso(now),
      };
      return encodeForgeCredential(rotated);
    },
    Effect.scoped,
    Effect.provideService(FileSystem.FileSystem, fs),
    Effect.provideService(Path.Path, path),
    Effect.mapError((cause) =>
      cause._tag === "AccountRefreshError"
        ? cause
        : new AccountRefreshError({
            reason: "transient",
            detail: "Could not run glab to renew the account's GitLab sign-in.",
            cause,
          }),
    ),
  );

  return {
    kind: "gitlab",
    namespace: GITLAB_CREDENTIAL_NAMESPACE,
    // gitlab.com tokens last about two hours.
    margin: Duration.minutes(15),
    expiresAt: gitlabExpiresAt,
    refresh,
  } satisfies HarnessRefresh;
});

export const makeGitlabRefresh = makeGitlabRefreshWith(Duration.seconds(60));
