import {
  ProviderDriverKind,
  type AntigravitySettings,
  type ServerProviderUsageLimits,
  type ServerProviderUsageWindow,
} from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import { compareSemverVersions } from "@noli/shared/semver";
import { resolveSpawnCommand } from "@noli/shared/shell";
import { sortUsageWindows } from "@noli/shared/usageLimits";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { collectUint8StreamText } from "@noli/provider-core/server/collectStreamText";
import type { ProviderCredentialError } from "@noli/provider-core/server/errors";
import { clampPercent, makeUnavailableUsageLimits } from "@noli/provider-core/server/usageLimits";

import { antigravityCliEnvironment, resolveAntigravityCaBundle } from "./antigravityAuthSupport.ts";
import type { AntigravityInstallationError } from "./AntigravityInstallation.ts";
import {
  antigravityHomeTokenPath,
  antigravityLaunchTokenPath,
  readAntigravityToken,
  type AntigravityTokenFile,
  writeAntigravityAccessToken,
} from "./antigravitySignIn.ts";

/** The first release with `agy usage`. */
const ANTIGRAVITY_USAGE_MIN_VERSION = "1.5.22";

const PROBE_TIMEOUT_MS = 30_000;

const UPDATE_MESSAGE = `Update Antigravity to ${ANTIGRAVITY_USAGE_MIN_VERSION} or newer to see limits.`;
const SIGN_IN_MESSAGE = "Sign in with Google to see Antigravity limits.";
const FAILED_MESSAGE = "Could not read Antigravity limits. Refresh provider status to retry.";

/**
 * Why this machine, rather than the account, could not read: its own sign-in or its `agy`. An
 * account with no quota at all (an API key) is not one of them.
 */
export const antigravityUnreadableHere = (limits: ServerProviderUsageLimits) =>
  limits.unavailable?.reason !== "unsupported"
    ? undefined
    : limits.unavailable.message === SIGN_IN_MESSAGE
      ? ("needs_sign_in" as const)
      : limits.unavailable.message === UPDATE_MESSAGE
        ? ("incapable" as const)
        : undefined;

const UsageBucket = Schema.Struct({
  id: Schema.String,
  name: Schema.optional(Schema.String),
  window: Schema.optional(Schema.String),
  remaining_fraction: Schema.optional(Schema.Number),
  reset_time: Schema.optional(Schema.String),
});

const UsageOutput = Schema.Struct({
  status: Schema.String,
  command: Schema.Struct({
    name: Schema.Literal("usage"),
    data: Schema.Struct({
      groups: Schema.Array(
        Schema.Struct({
          name: Schema.optional(Schema.String),
          buckets: Schema.optional(Schema.Array(UsageBucket)),
        }),
      ),
    }),
  }),
});
const decodeUsageOutput = Schema.decodeUnknownOption(Schema.fromJsonString(UsageOutput));

const WINDOWS: Record<
  string,
  { kind: ServerProviderUsageWindow["kind"]; label: string; mins: number }
> = {
  "5h": { kind: "session", label: "Session", mins: 5 * 60 },
  weekly: { kind: "weekly", label: "Weekly", mins: 7 * 24 * 60 },
};

/**
 * Whether a quota bucket meters a model: `gemini-*` buckets meter Gemini models and `3p-*` buckets
 * every other model the client serves. Undefined for a bucket of neither kind.
 */
export function antigravityBucketMeters(bucketId: string, model: string): boolean | undefined {
  if (bucketId.startsWith("gemini-")) return /^gemini/i.test(model);
  if (bucketId.startsWith("3p-")) return !/^gemini/i.test(model);
  return undefined;
}

function gatedModelIds(bucketId: string, models: ReadonlyArray<string>) {
  if (models.length === 0 || !/^(gemini|3p)-/.test(bucketId)) return undefined;
  return models.filter((model) => antigravityBucketMeters(bucketId, model) === true);
}

/** Maps `agy usage --json` output; groups such as Gemini and Claude/GPT are metered apart. */
export function antigravityUsageOutputToLimits(
  stdout: string,
  checkedAt: string,
  models: ReadonlyArray<string> = [],
): ServerProviderUsageLimits {
  const decoded = decodeUsageOutput(stdout.trim());
  if (Option.isNone(decoded) || decoded.value.status !== "SUCCESS") {
    return makeUnavailableUsageLimits({
      checkedAt,
      reason: "probeFailed",
      message: FAILED_MESSAGE,
    });
  }
  const windows: ServerProviderUsageWindow[] = [];
  for (const group of decoded.value.command.data.groups) {
    const name = group.name?.trim().replace(/^(gemini|claude and gpt)\s+models$/i, "$1");
    for (const bucket of group.buckets ?? []) {
      const fraction = bucket.remaining_fraction;
      if (fraction === undefined || !Number.isFinite(fraction)) continue;
      const window = WINDOWS[bucket.window ?? ""];
      const family =
        name ||
        (bucket.id.startsWith("gemini-")
          ? "Gemini"
          : bucket.id.startsWith("3p-")
            ? "Claude and GPT"
            : "Antigravity");
      const reset = DateTime.make(bucket.reset_time ?? "");
      // An untouched bucket reports the Unix epoch: its window has not started.
      const resetsAt =
        Option.isSome(reset) && DateTime.toEpochMillis(reset.value) > 0
          ? DateTime.formatIso(reset.value)
          : undefined;
      const modelIds = gatedModelIds(bucket.id, models);
      windows.push({
        id: bucket.id,
        kind: window?.kind ?? "other",
        label:
          window && family.toLowerCase() === "gemini"
            ? window.label
            : `${family} ${window?.kind ?? (bucket.name?.trim() || "quota")}`,
        ...(modelIds ? { modelIds } : {}),
        usedPercent: clampPercent((1 - fraction) * 100),
        ...(resetsAt ? { resetsAt } : {}),
        ...(window ? { windowDurationMins: window.mins } : {}),
      });
    }
  }
  return windows.length > 0
    ? { checkedAt, windows: sortUsageWindows(ProviderDriverKind.make("antigravity"), windows) }
    : makeUnavailableUsageLimits({
        checkedAt,
        reason: "probeFailed",
        message: "Antigravity did not return usable quota information.",
      });
}

export const makeAntigravityUsageProbe = Effect.fn("makeAntigravityUsageProbe")(function* (input: {
  readonly profileDirectory: string;
  readonly authMethod: AntigravitySettings["authMethod"];
  readonly environment: NodeJS.ProcessEnv;
  /** The executable sessions use, held for the duration of the read. */
  readonly executable: Effect.Effect<
    { readonly executablePath: string; readonly version: string | null },
    AntigravityInstallationError,
    Scope.Scope
  >;
  /** The account's model ids, so each quota window names the models it gates. */
  readonly models?: Effect.Effect<ReadonlyArray<string>>;
  /**
   * The sign-in to read with; absent, the launch token. An account's comes from the vault, which a
   * renewal on this machine updates without rewriting the launch token.
   */
  readonly readToken?: Effect.Effect<AntigravityTokenFile | undefined, ProviderCredentialError>;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const caBundlePath = yield* resolveAntigravityCaBundle(
    yield* HostProcess.Platform,
    input.environment,
  );
  const tokenPath = antigravityLaunchTokenPath(path, input.profileDirectory);
  const readToken =
    input.readToken ??
    readAntigravityToken(tokenPath).pipe(
      Effect.map((token) => token?.data),
      Effect.provideService(FileSystem.FileSystem, fs),
    );
  // The CLI can report an address the token file lacks. Keep it only for that exact sign-in.
  let lastRead: { readonly accessToken: string; readonly email: string | undefined } | undefined;

  // Older builds left a copy in the persistent usage home.
  const removeOldCopy = fs
    .remove(antigravityHomeTokenPath(path, path.join(input.profileDirectory, "usage-home")), {
      force: true,
    })
    .pipe(Effect.ignore);

  const read = Effect.gen(function* () {
    const checkedAt = DateTime.formatIso(yield* DateTime.now);
    // API-key and Agent Platform sign-ins have no account quota.
    if (input.authMethod !== "oauth-personal") {
      return makeUnavailableUsageLimits({ checkedAt, reason: "unsupported" });
    }
    yield* removeOldCopy;
    const token = yield* readToken;
    if (token === undefined) {
      lastRead = undefined;
      return makeUnavailableUsageLimits({
        checkedAt,
        reason: "unsupported",
        message: SIGN_IN_MESSAGE,
      });
    }
    const executable = yield* input.executable;
    if (
      executable.version !== null &&
      compareSemverVersions(executable.version, ANTIGRAVITY_USAGE_MIN_VERSION) < 0
    ) {
      return makeUnavailableUsageLimits({
        checkedAt,
        reason: "unsupported",
        message: UPDATE_MESSAGE,
      });
    }
    // A new home each time, so the read follows the instance's current sign-in, not an older one.
    const usageHome = yield* fs.makeTempDirectoryScoped({ prefix: "noli-agy-usage-" });
    const logFile = path.join(usageHome, "usage.log");
    // Access-only like the launch file: only the refresher's profile may renew the sign-in.
    yield* writeAntigravityAccessToken(antigravityHomeTokenPath(path, usageHome), token).pipe(
      Effect.provideService(FileSystem.FileSystem, fs),
      Effect.provideService(Path.Path, path),
    );
    const env = antigravityCliEnvironment(path, input.environment, usageHome, caBundlePath);
    const args = ["--log-file", logFile, "usage", "--json"];
    const resolved = yield* resolveSpawnCommand(executable.executablePath, args, { env });
    const child = yield* spawner.spawn(
      ChildProcess.make(resolved.command, resolved.args, {
        cwd: usageHome,
        env,
        extendEnv: false,
        shell: resolved.shell,
        stdin: "ignore",
      }),
    );
    const [stdout, stderr, exitCode] = yield* Effect.all(
      [
        collectUint8StreamText({ stream: child.stdout, maxBytes: 256 * 1024 }),
        collectUint8StreamText({ stream: child.stderr, maxBytes: 16 * 1024 }),
        child.exitCode,
      ],
      { concurrency: "unbounded" },
    );

    // The CLI used a private copy. The sign-in may have been replaced while it ran, even when
    // neither credential carries an email.
    const accessToken = token.token.access_token;
    if ((yield* readToken)?.token.access_token !== accessToken) {
      lastRead = undefined;
      return yield* Effect.fail("credentialChanged" as const);
    }
    if (Number(exitCode) === 0) {
      const models = input.models ? yield* input.models : [];
      const limits = antigravityUsageOutputToLimits(stdout.text, checkedAt, models);
      if (!limits.windows.length) return limits;

      // The JSON omits identity; prefer this invocation's auth log over a token file without an email.
      const log = yield* collectUint8StreamText({
        stream: fs.stream(logFile, { bytesToRead: 256 * 1024 }),
      }).pipe(Effect.orElseSucceed(() => undefined));
      const email =
        log?.text.match(
          /server_oauth\.go:\d+\] applyAuthResult: email=([^,\s@]+@[^,\s@]+), authMethod=/u,
        )?.[1] ??
        (token.id_token_email?.trim() || undefined);
      lastRead = { accessToken, email };
      return { ...limits, cliEmail: email };
    }
    if (/please sign in/i.test(stderr.text)) {
      lastRead = undefined;
      return makeUnavailableUsageLimits({
        checkedAt,
        reason: "unsupported",
        message: SIGN_IN_MESSAGE,
      });
    }
    // An unversioned custom or PATH executable has no known version until it rejects the subcommand.
    if (/unexpected argument "usage"/.test(stderr.text)) {
      return makeUnavailableUsageLimits({
        checkedAt,
        reason: "unsupported",
        message: UPDATE_MESSAGE,
      });
    }
    return yield* Effect.logWarning("Antigravity usage read failed.", {
      exitCode: Number(exitCode),
    }).pipe(
      Effect.as(
        makeUnavailableUsageLimits({ checkedAt, reason: "probeFailed", message: FAILED_MESSAGE }),
      ),
    );
  });

  return {
    probe: read.pipe(
      Effect.scoped,
      Effect.retry({ times: 1, while: (error) => error === "credentialChanged" }),
      Effect.timeout(PROBE_TIMEOUT_MS),
      Effect.catch(() =>
        Effect.map(DateTime.now, (now) =>
          makeUnavailableUsageLimits({
            checkedAt: DateTime.formatIso(now),
            reason: "probeFailed",
            message: FAILED_MESSAGE,
          }),
        ),
      ),
    ),
    // A health check can detect a sign-in switch before the next quota read.
    accountEmail:
      input.authMethod === "oauth-personal"
        ? readToken.pipe(
            Effect.map((token) =>
              token !== undefined && lastRead?.accessToken === token.token.access_token
                ? lastRead.email
                : token?.id_token_email?.trim() || undefined,
            ),
            Effect.orElseSucceed(() => undefined),
          )
        : Effect.undefined,
    clear: Effect.suspend(() => {
      lastRead = undefined;
      return removeOldCopy;
    }),
    /** Whether this machine can read at all: a sign-in, and an `agy` new enough to read. */
    canRead: Effect.gen(function* () {
      if (input.authMethod !== "oauth-personal") return true;
      if ((yield* readToken) === undefined) return false;
      const { version } = yield* Effect.scoped(input.executable);
      return version === null || compareSemverVersions(version, ANTIGRAVITY_USAGE_MIN_VERSION) >= 0;
    }).pipe(Effect.orElseSucceed(() => false)),
  };
});
