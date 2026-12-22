import { normalizeHost } from "@noli/source-control-core/server/pullRequestUtils";
import * as Cache from "effect/Cache";
import * as Context from "effect/Context";
import * as Digest from "effect/crypto/Digest";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Hex from "effect/encoding/Hex";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PlatformError from "effect/PlatformError";
import * as Redacted from "effect/Redacted";
import * as Schema from "effect/Schema";

import * as HostProcess from "@noli/shared/HostProcess";

import * as ManagedCli from "@noli/source-control-core/server/ManagedCli";
import * as SourceControlHost from "@noli/source-control-core/server/SourceControlHost";
import { readSourceControlHostSettings } from "@noli/source-control-core/shared/definition";
import {
  requireSettingsSecretLiteral,
  type ServerSettings,
  type SettingsSecretUnresolvedError,
} from "@noli/contracts";

import * as GitHubClient from "../shared/definition.ts";
import { makeGhProcess } from "./gitHubCliProcess.ts";

/**
 * Every gh run on the server shares this. A burst of them (a status poll across many checkouts)
 * otherwise starts enough at once to trip GitHub's secondary rate limit.
 */
export const GH_PROCESS_CONCURRENCY = { key: "gh", limit: 4 } as const;

const TOKEN_TTL = Duration.minutes(5);
const MISSING_TTL = Duration.seconds(10);

/** Highest first: `managed` (the bound forge account), `settings`, then `env` and `gh`. */
export const GitHubCredentialSource = Schema.Literals(["managed", "settings", "env", "gh"]);
export type GitHubCredentialSource = typeof GitHubCredentialSource.Type;

export interface GitHubCredential {
  readonly host: string;
  readonly token: Redacted.Redacted<string>;
  readonly source: GitHubCredentialSource;
  /** The login the token belongs to, when gh or the bound account named it. */
  readonly account?: string;
  readonly fingerprint: string;
}

const SETTINGS = "Settings → Source control & issues";

/**
 * Follows the access hint in errors an agent reads. Without it an agent that gets the work done
 * through gh in a shell says nothing, and the repository stays unreachable from Noli.
 */
export const ACCESS_HINT_STAKES =
  "Until then Noli's own features stay broken for this repository, even if gh in a shell works, so the user needs to know.";

/** A GitHub login, with the underscore enterprise-managed ones carry. Tokens are longer. */
const LOGIN = /^[A-Za-z0-9][A-Za-z0-9_-]{0,38}$/;

/**
 * Which credential a refused request carried and how to change it, for errors an agent or user
 * reads. Built from the source and login only, never from the token.
 */
export function credentialAccessHint(input: {
  readonly host: string;
  readonly source?: GitHubCredentialSource | undefined;
  readonly account?: string | undefined;
}): string {
  const { host, source, account } = input;
  const as = account === undefined ? "" : ` (account ${account})`;
  switch (source) {
    case "managed":
      return `Noli used the account bound to ${host}${as}. If another account can see it, bind that account in ${SETTINGS}.`;
    case "gh":
      return `Noli used ${account === undefined ? "the active gh account" : `the gh account ${account}`} for ${host}. If another account can see it, pick that account in ${SETTINGS}.`;
    case "settings":
      return `Noli used the token saved in Settings for ${host}${as}. If another account can see it, replace the token in ${SETTINGS}.`;
    case "env":
      return `Noli used the server's environment token for ${host}${as}, which outranks the account picked in ${SETTINGS}. If another account can see it, change or unset that token.`;
    case undefined:
      return `If another GitHub account can see it, pick that account in ${SETTINGS}.`;
  }
}

export class GitHubCliMissingError extends Schema.TaggedError<GitHubCliMissingError>()(
  "GitHubCliMissingError",
  { host: Schema.String },
) {
  override get message(): string {
    return `No GitHub credential for ${this.host}: set GH_TOKEN, or install \`gh\` in Settings → About → Tools and run \`gh auth login\`.`;
  }
}

export class GitHubNotSignedInError extends Schema.TaggedError<GitHubNotSignedInError>()(
  "GitHubNotSignedInError",
  {
    host: Schema.String,
    account: Schema.optional(Schema.String),
    /** No account is bound to the host and this machine's own login is off. */
    blocked: Schema.optional(Schema.Boolean),
    blockedDetail: Schema.optional(Schema.String),
    noAccount: Schema.optional(Schema.Boolean),
  },
) {
  override get message(): string {
    if (this.blockedDetail) return this.blockedDetail;
    if (this.blocked)
      return "GitHub host access is paused or the assigned account is unavailable. Check Source control in Settings.";
    if (this.noAccount === true) {
      return `No GitHub account for ${this.host}: add one in ${SETTINGS}, or turn on "Use this machine's own gh and glab login" there.`;
    }
    return this.account === undefined
      ? `No GitHub credential for ${this.host}: run \`gh auth login --hostname ${this.host}\`.`
      : `No GitHub credential for ${this.account} on ${this.host}: run \`gh auth login --hostname ${this.host}\` for that account or pick another in ${SETTINGS}.`;
  }
}

export class GitHubHostDisabledError extends Schema.TaggedError<GitHubHostDisabledError>()(
  "GitHubHostDisabledError",
  { host: Schema.String },
) {
  override get message(): string {
    return `GitHub host ${this.host} is turned off in Settings → Source control & issues.`;
  }
}

export class GitHubCliFailedError extends Schema.TaggedError<GitHubCliFailedError>()(
  "GitHubCliFailedError",
  { host: Schema.String, cause: Schema.Defect() },
) {
  override get message(): string {
    return `The GitHub CLI could not hand over a credential for ${this.host}. Check \`gh auth status\` on the server.`;
  }
}

export class GitHubCliTimeoutError extends Schema.TaggedError<GitHubCliTimeoutError>()(
  "GitHubCliTimeoutError",
  { host: Schema.String, timeoutMs: Schema.Number, cause: Schema.Defect() },
) {
  override get message(): string {
    return `The GitHub CLI did not hand over a credential for ${this.host} within ${this.timeoutMs / 1000} seconds. The server may be overloaded; try again.`;
  }
}

export type GitHubCredentialUnavailableError =
  | GitHubCliMissingError
  | GitHubNotSignedInError
  | GitHubHostDisabledError
  | GitHubCliFailedError
  | GitHubCliTimeoutError
  | SettingsSecretUnresolvedError;

/** A checkout's path on this machine, never an `owner/name`: its project decides the account. */
export const GitHubCheckoutPath = Schema.String.pipe(Schema.brand("GitHubCheckoutPath"));
export type GitHubCheckoutPath = typeof GitHubCheckoutPath.Type;

/** A publish confirmation must observe an external gh account switch even with a warm cache. */
export const refreshGitHubLogin = Context.Reference<boolean>("noli/github/refreshLogin", {
  defaultValue: () => false,
});

export class GitHubCredentials extends Context.Service<
  GitHubCredentials,
  {
    /**
     * Every source in order: the bound account, the token saved in Settings, then (only when the
     * user allows this machine's own login) `GH_TOKEN` and `gh`'s own login. With a `checkout`,
     * the bound account is that checkout's project's; null is a host-only call and takes the host's.
     */
    readonly get: (
      host: string,
      checkout: GitHubCheckoutPath | null,
    ) => Effect.Effect<GitHubCredential, GitHubCredentialUnavailableError>;
    readonly fingerprint: (host: string, token: string) => Effect.Effect<string>;
    readonly invalidate: (host: string) => Effect.Effect<void>;
  }
>()("@noli/source-control-github/server/GitHubCredentials") {}

const HOSTNAME =
  /^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)*(?::\d{1,5})?$/;

/** API URLs are built from the host text, so anything but a bare hostname could redirect a token. */
export function isGitHubHost(host: string): boolean {
  return HOSTNAME.test(host);
}

function isGitHubDotCom(host: string): boolean {
  return host === "github.com" || host.endsWith(".ghe.com");
}

/** Restrict GH_ENTERPRISE_TOKEN to GH_HOST to prevent remote URLs from leaking it. */
export function environmentToken(
  host: string,
  env: Readonly<Record<string, string | undefined>>,
): string | null {
  if (!isGitHubHost(host)) return null;
  const names = isGitHubDotCom(host)
    ? ["GH_TOKEN", "GITHUB_TOKEN"]
    : env.GH_HOST?.trim().toLowerCase() === host
      ? ["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]
      : [];
  for (const name of names) {
    const value = env[name]?.trim();
    if (value) return value;
  }
  return null;
}

/** @public */
export const make = Effect.gen(function* () {
  const sourceControlHost = yield* SourceControlHost.SourceControlHost;
  const process = yield* makeGhProcess;
  const cli = yield* ManagedCli.ManagedCli;
  const crypto = yield* Digest.Digest;
  const environment = yield* HostProcess.Environment;
  const workingDirectory = yield* HostProcess.WorkingDirectory;

  const fingerprintOf = (host: string, token: string) =>
    crypto.digest(Digest.sha256, new TextEncoder().encode(token)).pipe(
      Effect.map((digest) => `${host}:${Hex.encode(digest)}`),
      Effect.orDie,
    );

  const fromGh = (host: string, account: string | undefined) =>
    process
      .run({
        operation: "GitHubCredentials.get",
        machineLoginHost: host,
        command: "gh",
        args: [
          "auth",
          "token",
          "--hostname",
          host,
          ...(account === undefined ? [] : ["--user", account]),
        ],
        cwd: workingDirectory,
        // Never let gh print the token into a debug log. gh answers any host but github.com with
        // the enterprise variables, which would undo the GH_HOST restriction above.
        env: {
          GH_DEBUG: "",
          GH_PROMPT_DISABLED: "1",
          GH_ENTERPRISE_TOKEN: "",
          GITHUB_ENTERPRISE_TOKEN: "",
        },
        timeoutMs: 10_000,
        concurrency: GH_PROCESS_CONCURRENCY,
      })
      .pipe(
        Effect.mapError((error) =>
          error._tag === "VcsProcessSpawnError" &&
          error.cause instanceof PlatformError.PlatformError &&
          error.cause.reason._tag === "NotFound"
            ? new GitHubCliMissingError({ host })
            : // gh exits non-zero with "no oauth token" when it has no login for the host.
              error._tag === "VcsProcessExitError"
              ? new GitHubNotSignedInError({ host, ...(account === undefined ? {} : { account }) })
              : error._tag === "VcsProcessTimeoutError"
                ? new GitHubCliTimeoutError({ host, timeoutMs: error.timeoutMs, cause: error })
                : new GitHubCliFailedError({ host, cause: error }),
        ),
        Effect.map((output) => output.stdout.trim()),
        Effect.filterOrFail(
          (token) => token !== "",
          () => new GitHubNotSignedInError({ host, ...(account === undefined ? {} : { account }) }),
        ),
      );

  /** The login gh uses for `host` when none is asked for, read from its config without a request. */
  const activeAccount = (host: string) =>
    process
      .run({
        operation: "GitHubCredentials.activeAccount",
        machineLoginHost: host,
        command: "gh",
        args: ["config", "get", "user", "--host", host],
        cwd: workingDirectory,
        env: { GH_DEBUG: "", GH_PROMPT_DISABLED: "1" },
        timeoutMs: 3_000,
        concurrency: GH_PROCESS_CONCURRENCY,
      })
      .pipe(
        Effect.map((output) => output.stdout.trim()),
        // Only an error names it, so a gh that cannot say leaves the credential usable.
        Effect.orElseSucceed(() => ""),
      );

  const unnamed = (host: string) =>
    fromGh(host, undefined).pipe(
      Effect.map((token) => ({ token, account: undefined as string | undefined })),
    );

  /**
   * The active login, then that login's token by name, so the name in an error is the token's
   * own. Nothing that is the token or does not read as a login is kept as a name.
   */
  const fromActive = (host: string) =>
    activeAccount(host).pipe(
      Effect.flatMap((login) =>
        LOGIN.test(login)
          ? fromGh(host, login).pipe(
              Effect.map((token) => ({ token, account: login === token ? undefined : login })),
              Effect.catchTags({ GitHubNotSignedInError: () => unnamed(host) }),
            )
          : unnamed(host),
      ),
    );

  const readSettings = (settings: ServerSettings) =>
    readSourceControlHostSettings(
      GitHubClient.settings,
      settings.sourceControlHosts[GitHubClient.definition.kind],
    );

  const hostChoice = (host: string) =>
    sourceControlHost.settings.get.pipe(
      Effect.map((settings) => readSettings(settings).hosts[host]),
      Effect.orElseSucceed(() => undefined),
    );

  const savedToken = (host: string) =>
    sourceControlHost.settings.getWithSecrets(GitHubClient.definition.kind).pipe(
      Effect.map((settings) => ({
        token: readSettings(settings).tokens[host],
        secretProviders: settings.secretProviders,
      })),
      Effect.orElseSucceed(() => ({ token: undefined, secretProviders: {} })),
      Effect.flatMap(({ token, secretProviders }) =>
        requireSettingsSecretLiteral(token, secretProviders),
      ),
      Effect.map((token) => token.trim() || null),
    );

  const cacheKey = (host: string, account: string | undefined) =>
    account === undefined ? host : `${host}\u0000${account}`;

  const lookup = Effect.fn("GitHubCredentials.lookup")(function* (key: string) {
    const [host = key, choice] = key.split("\u0000");
    const fromEnv = environmentToken(host, environment);
    const { token, account } =
      fromEnv !== null
        ? { token: fromEnv, account: undefined }
        : choice === undefined
          ? yield* fromActive(host)
          : yield* fromGh(host, choice).pipe(
              Effect.map((token) => ({ token, account: choice as string | undefined })),
              Effect.catchTags({ GitHubNotSignedInError: () => fromActive(host) }),
            );
    return {
      host,
      token: Redacted.make(token),
      source: fromEnv !== null ? "env" : "gh",
      ...(account === undefined ? {} : { account }),
      fingerprint: yield* fingerprintOf(host, token),
    } satisfies GitHubCredential;
  });

  const cache = yield* Cache.makeWith(lookup, {
    capacity: 32,
    // A timeout is remembered like a missing login: a gh that hangs once (e.g. on a stuck
    // keyring) hangs for the next reader too, and each retry holds a gh slot for the full timeout.
    timeToLive: (exit) =>
      Exit.isSuccess(exit)
        ? TOKEN_TTL
        : Exit.findErrorOption(exit).pipe(
              Option.exists((error) => error._tag === "GitHubCliFailedError"),
            )
          ? Duration.zero
          : MISSING_TTL,
  });

  /** The bound account, then the Settings token; and whether this machine's own login may follow. */
  const ranked = Effect.fn("GitHubCredentials.ranked")(function* (
    rawHost: string,
    checkout: GitHubCheckoutPath | null,
  ) {
    const host = normalizeHost(rawHost);
    if (!isGitHubHost(host)) return yield* new GitHubNotSignedInError({ host });
    if ((yield* hostChoice(host))?.enabled === false) {
      return yield* new GitHubHostDisabledError({ host });
    }
    const login = yield* cli.login("gh", host, checkout ?? undefined);
    if (login.kind === "blocked")
      return yield* new GitHubNotSignedInError({
        host,
        blocked: true,
        blockedDetail: login.detail,
      });
    if (login.kind === "account") {
      const token = Redacted.value(login.token);
      return {
        host,
        ownLogin: false,
        credential: Option.some<GitHubCredential>({
          host,
          token: login.token,
          source: "managed",
          account: login.login,
          fingerprint: yield* fingerprintOf(host, token),
        }),
      };
    }
    const token = yield* savedToken(host);
    return {
      host,
      ownLogin: login.kind === "own",
      credential:
        token === null
          ? Option.none<GitHubCredential>()
          : Option.some<GitHubCredential>({
              host,
              token: Redacted.make(token),
              source: "settings",
              fingerprint: yield* fingerprintOf(host, token),
            }),
    };
  });

  return GitHubCredentials.of({
    get: Effect.fn("GitHubCredentials.get")(function* (rawHost, checkout) {
      const { host, ownLogin, credential } = yield* ranked(rawHost, checkout);
      if (Option.isSome(credential)) return credential.value;
      if (!ownLogin) return yield* new GitHubNotSignedInError({ host, noAccount: true });
      const key = cacheKey(host, (yield* hostChoice(host))?.account);
      return yield* (yield* refreshGitHubLogin) ? Cache.refresh(cache, key) : Cache.get(cache, key);
    }),
    fingerprint: fingerprintOf,
    invalidate: Effect.fn("GitHubCredentials.invalidate")(function (rawHost) {
      const host = normalizeHost(rawHost);
      return hostChoice(host).pipe(
        Effect.flatMap((choice) => Cache.invalidate(cache, cacheKey(host, choice?.account))),
      );
    }),
  });
});

export const layer = Layer.effect(GitHubCredentials, make);
