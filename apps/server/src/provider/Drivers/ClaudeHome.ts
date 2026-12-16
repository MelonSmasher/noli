import { accountIdOfInstance, type ProviderInstanceId } from "@noli/contracts";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";

import { stripAppImageRuntimeEnv } from "@noli/shared/appImageRuntimeEnv";
import {
  CLAUDE_MANAGED_ENVIRONMENT,
  type ClaudeRuntimeSettings,
} from "../../managedTools/managedExecutable.ts";
import * as HostProcess from "@noli/shared/HostProcess";

import { parseGitfileTarget } from "../../project/worktreeContainer.ts";
import { scrubHarnessEnvironment } from "../harnessEnvironment.ts";
import { CLAUDE_CREDENTIAL_NAMESPACE } from "../ProviderCredentialStore.ts";
import { readClaudeSettingsEnv } from "./ClaudeSkills.ts";

/** Points Claude Code at Noli's home; HOME stays, so nothing else it starts moves. */
export const makeClaudeEnvironment = (
  config: Pick<ClaudeRuntimeSettings, "homePath">,
  baseEnv: NodeJS.ProcessEnv,
): NodeJS.ProcessEnv => ({ ...baseEnv, CLAUDE_CONFIG_DIR: config.homePath });

/**
 * Claude Code counts its usage read as nonessential traffic and skips it while that is off, so a
 * launch that reads limits lets it through. Telemetry, error reports and the updater stay off.
 */
export const withClaudeUsageTraffic = (environment: NodeJS.ProcessEnv): NodeJS.ProcessEnv => {
  const { CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: _nonessential, ...rest } = environment;
  return rest;
};

/**
 * Base env for the Claude processes Noli runs, before `makeClaudeEnvironment`.
 * Claude Code reads its entrypoint from the process env, not its settings `env`, so Noli applies that override itself.
 */
export const mergeClaudeProcessEnvironment = Effect.fn("mergeClaudeProcessEnvironment")(function* (
  config: Pick<ClaudeRuntimeSettings, "homePath" | "enabled">,
  hostEnvironment: NodeJS.ProcessEnv,
  /** An API-key account's key, from the vault. */
  apiKey?: string,
) {
  // Commands Claude runs inherit this env; the AppImage mount's libraries would shadow the system's.
  // Ambient Anthropic and Claude variables would move it off Noli's account, endpoint or home, or
  // make it part of a Claude Code session that launched Noli.
  const baseEnvironment: NodeJS.ProcessEnv = {
    ...scrubHarnessEnvironment("claude", stripAppImageRuntimeEnv(hostEnvironment)),
    CLAUDE_CODE_ENTRYPOINT: "noli-code",
  };
  // The desktop runs the server as Node through Electron. Commands Claude runs inherit its env, so
  // an Electron app they start (Noli itself, VS Code) would run as Node and exit.
  delete baseEnvironment.ELECTRON_RUN_AS_NODE;
  const environment: NodeJS.ProcessEnv = {
    ...baseEnvironment,
    ...CLAUDE_MANAGED_ENVIRONMENT,
    // Every Claude account shares one home, so its settings.json cannot carry one account's
    // apiKeyHelper: the key goes in the environment, after the scrub removed the host's.
    ...(apiKey === undefined ? {} : { ANTHROPIC_API_KEY: apiKey }),
  };
  // A turned-off Claude never runs, so its settings stay unread.
  if (!config.enabled) return environment;
  const settingsEntrypoint = (yield* readClaudeSettingsEnv(config, environment))
    .CLAUDE_CODE_ENTRYPOINT;
  return settingsEntrypoint
    ? { ...environment, CLAUDE_CODE_ENTRYPOINT: settingsEntrypoint }
    : environment;
});

const ClaudeAiOauth = Schema.Struct({
  accessToken: Schema.NonEmptyString,
  refreshToken: Schema.optional(Schema.String),
  expiresAt: Schema.optional(Schema.Finite),
  scopes: Schema.optional(Schema.Array(Schema.String)),
  subscriptionType: Schema.optional(Schema.NullOr(Schema.String)),
  rateLimitTier: Schema.optional(Schema.NullOr(Schema.String)),
});
const decodeClaudeAiOauth = Schema.decodeUnknownOption(ClaudeAiOauth);
const ClaudeAccount = Schema.Struct({
  organizationUuid: Schema.optional(Schema.String),
  accountUuid: Schema.optional(Schema.String),
  // Access-token mode reports no email, so the account's comes from here.
  emailAddress: Schema.optional(Schema.String),
});
export type ClaudeAccount = typeof ClaudeAccount.Type;
const ClaudeCredentialRecord = Schema.Struct({
  format: Schema.Literal("claude-code"),
  // Kept whole, so fields Claude Code adds survive the trip through the vault.
  data: Schema.Struct({ claudeAiOauth: Schema.Record(Schema.String, Schema.Unknown) }),
  account: Schema.optional(ClaudeAccount),
});
const ClaudeCredentialRecordJson = Schema.fromJsonString(ClaudeCredentialRecord);
const decodeClaudeCredentialRecord = Schema.decodeUnknownOption(ClaudeCredentialRecordJson);
const encodeClaudeCredentialRecord = Schema.encodeSync(ClaudeCredentialRecordJson);

/** A Claude subscription sign-in as the vault holds it: Claude Code's own `claudeAiOauth`. */
export interface ClaudeCredential {
  readonly oauth: typeof ClaudeAiOauth.Type;
  /** `claudeAiOauth` exactly as Claude Code wrote it. */
  readonly claudeAiOauth: Readonly<Record<string, unknown>>;
  /** The organization, account and email the sign-in belongs to, from Claude's `.claude.json`. */
  readonly account?: ClaudeAccount | undefined;
}

/** Reads Claude Code's `claudeAiOauth` object; undefined unless it holds an access token. */
export const claudeCredentialFromOauth = (
  claudeAiOauth: unknown,
  account?: ClaudeAccount,
): ClaudeCredential | undefined => {
  if (typeof claudeAiOauth !== "object" || claudeAiOauth === null) return undefined;
  const oauth = decodeClaudeAiOauth(claudeAiOauth);
  if (Option.isNone(oauth)) return undefined;
  return {
    oauth: oauth.value,
    claudeAiOauth: { ...claudeAiOauth },
    ...(account === undefined ? {} : { account }),
  };
};

export const decodeClaudeCredential = (bytes: Uint8Array): ClaudeCredential | undefined => {
  const record = decodeClaudeCredentialRecord(new TextDecoder().decode(bytes));
  return Option.isNone(record)
    ? undefined
    : claudeCredentialFromOauth(record.value.data.claudeAiOauth, record.value.account);
};

/** `{ format: "claude-code", data: { claudeAiOauth }, account? }`, the vault's `claude` record. */
export const encodeClaudeCredential = (credential: ClaudeCredential): Uint8Array =>
  new TextEncoder().encode(
    encodeClaudeCredentialRecord({
      format: "claude-code",
      data: { claudeAiOauth: credential.claudeAiOauth },
      ...(credential.account === undefined ? {} : { account: credential.account }),
    }),
  );

/** What a Claude launch gets from the vault: the access token only, never the refresh token. */
export interface ClaudeLaunchAccess {
  readonly environment: Readonly<Record<string, string>>;
  /** Changes whenever the token a new launch would get changes. */
  readonly revision: string;
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/iu;

/** Claude Code's access-token mode, as Noli launches it; the scope list only when well formed. */
export const claudeLaunchAccess = (credential: ClaudeCredential): ClaudeLaunchAccess => {
  const { oauth, account } = credential;
  const scopes =
    oauth.scopes !== undefined &&
    oauth.scopes.length > 0 &&
    oauth.scopes.every((scope) => scope.length > 0 && !/\s/u.test(scope))
      ? oauth.scopes.join(" ")
      : undefined;
  const organizationUuid = account?.organizationUuid?.trim();
  const accountUuid = account?.accountUuid?.trim();
  return {
    revision: oauth.accessToken,
    environment: {
      CLAUDE_CODE_OAUTH_TOKEN: oauth.accessToken,
      ...(scopes ? { CLAUDE_CODE_OAUTH_SCOPES: scopes } : {}),
      ...(oauth.subscriptionType ? { CLAUDE_CODE_SUBSCRIPTION_TYPE: oauth.subscriptionType } : {}),
      ...(oauth.rateLimitTier ? { CLAUDE_CODE_RATE_LIMIT_TIER: oauth.rateLimitTier } : {}),
      // The shared home's `.claude.json` names whichever account wrote it last, so the account
      // the token belongs to comes with it.
      ...(organizationUuid && UUID.test(organizationUuid)
        ? { CLAUDE_CODE_ORGANIZATION_UUID: organizationUuid }
        : {}),
      ...(accountUuid && UUID.test(accountUuid) ? { CLAUDE_CODE_ACCOUNT_UUID: accountUuid } : {}),
    },
  };
};

/**
 * The one place a launch environment gets an account's sign-in: after the scrub, so nothing the
 * host set can stand in for it.
 */
export const withClaudeLaunchAccess = (
  environment: NodeJS.ProcessEnv,
  access: ClaudeLaunchAccess | undefined,
): NodeJS.ProcessEnv =>
  access === undefined ? environment : { ...environment, ...access.environment };

/** The account's sign-in from the vault, read at each launch; undefined when it has none. */
export const readClaudeCredential = Effect.fn("readClaudeCredential")(function* (
  instanceId: ProviderInstanceId,
) {
  if (accountIdOfInstance(instanceId) === undefined) return undefined;
  const host = yield* ProviderHost.ProviderHost;
  const credentials = yield* host.credentials(CLAUDE_CREDENTIAL_NAMESPACE, instanceId);
  const stored = yield* credentials.get;
  return Option.isSome(stored) ? decodeClaudeCredential(stored.value) : undefined;
});

/** Sessions read the vault, so a sign-in file in the shared home is a leftover; it goes. */
export const removeSharedClaudeCredentials = Effect.fn("removeSharedClaudeCredentials")(function* (
  homePath: string,
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  yield* fileSystem.remove(path.join(homePath, ".credentials.json"), { force: true });
});

/** managed-mcp.json excludes other MCP config and forbids --strict-mcp-config; omit the flag when present. */
export const hasClaudeManagedMcpConfig = Effect.fn("hasClaudeManagedMcpConfig")(function* () {
  const fileSystem = yield* FileSystem.FileSystem;
  const platform = yield* HostProcess.Platform;
  const managedMcpConfigPath =
    platform === "darwin"
      ? "/Library/Application Support/ClaudeCode/managed-mcp.json"
      : platform === "win32"
        ? "C:\\Program Files\\ClaudeCode\\managed-mcp.json"
        : "/etc/claude-code/managed-mcp.json";
  return yield* fileSystem.exists(managedMcpConfigPath).pipe(Effect.orElseSucceed(() => false));
});

// A worktree's .git file points at <main>/.git/worktrees/<name>, whose commondir leads back to
// <main>/.git. A bare repository has no main checkout, so its worktree keeps its own file.
// Untraced because claudeLocalSettingsDirectory already owns the span.
const mainCheckoutRoot = Effect.fnUntraced(function* (checkout: string) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  return yield* fileSystem.readFileString(path.join(checkout, ".git")).pipe(
    Effect.flatMap((pointer) => {
      const gitDir = parseGitfileTarget(pointer);
      if (gitDir === undefined) return Effect.succeed(checkout);
      const worktreeGitDir = path.resolve(checkout, gitDir);
      return fileSystem.readFileString(path.join(worktreeGitDir, "commondir")).pipe(
        Effect.map((commonDir) => {
          const common = path.resolve(worktreeGitDir, commonDir.trim());
          return path.basename(common) === ".git" ? path.dirname(common) : checkout;
        }),
      );
    }),
    Effect.orElseSucceed(() => checkout),
  );
});

// Claude Code keeps .claude/settings.local.json at the repository root, or in cwd outside a
// repository, on Windows, or when the root is home. Its owner check is skipped, so callers must
// stay safe when Claude Code ignores the root file.
export const claudeLocalSettingsDirectory = Effect.fn("claudeLocalSettingsDirectory")(function* (
  cwd: string,
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  if ((yield* HostProcess.Platform) === "win32") return cwd;
  for (let directory = cwd; ; directory = path.dirname(directory)) {
    const isCheckout = yield* fileSystem
      .exists(path.join(directory, ".git"))
      .pipe(Effect.orElseSucceed(() => false));
    if (isCheckout) {
      const root = yield* mainCheckoutRoot(directory);
      return root === (yield* HostProcess.HomeDirectory) ? cwd : root;
    }
    if (path.dirname(directory) === directory) return cwd;
  }
});

/** Every Claude instance shares Noli's one home, so any account resumes any session. */
export const makeClaudeContinuationGroupKey = Effect.fn("makeClaudeContinuationGroupKey")(
  function* (
    config: Pick<ClaudeRuntimeSettings, "homePath">,
  ): Effect.fn.Return<string, never, FileSystem.FileSystem> {
    const fileSystem = yield* FileSystem.FileSystem;
    // Only the key uses the real path: the spawn keeps the literal path, which names the Keychain login.
    const canonicalHomePath = yield* fileSystem
      .realPath(config.homePath)
      .pipe(Effect.orElseSucceed(() => config.homePath));
    return `claude:home:${canonicalHomePath}`;
  },
);

export const makeClaudeCapabilitiesCacheKey = (
  config: Pick<ClaudeRuntimeSettings, "binaryPath" | "homePath">,
  cwd?: string,
) => `${config.binaryPath}\0${config.homePath}\0${cwd ?? ""}`;

/** Each account's sign-in lives in Noli's vault, so only Settings can renew it. */
export const CLAUDE_SIGNED_OUT_MESSAGE =
  "Claude could not authenticate. Sign in to this Claude account again in Settings → Providers, then send the message again. For an API-key account, check its key.";
