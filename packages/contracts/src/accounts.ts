import * as Schema from "effect/Schema";

import { NonNegativeInt, ProjectId, TrimmedNonEmptyString } from "./baseSchemas.ts";
import { portablePolicyValue } from "./fleet.ts";
import { ProviderDriverKind, ProviderInstanceId } from "./providerInstance.ts";

const ACCOUNT_ID_PATTERN = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

/** A random UUID made once, when the account is added; the same on every machine. */
export const AccountId = Schema.String.check(Schema.isPattern(ACCOUNT_ID_PATTERN)).pipe(
  Schema.brand("AccountId"),
);
export type AccountId = typeof AccountId.Type;

export const AccountKind = Schema.Literals([
  "claude",
  "codex",
  "antigravity",
  "claude-api-key",
  "codex-api-key",
  "antigravity-api-key",
  "opencode-api-key",
  "github",
  "gitlab",
]);
export type AccountKind = typeof AccountKind.Type;

/** Kinds a sign-in on a harness adds. */
export const AccountSignInKind = Schema.Literals(["claude", "codex", "antigravity"]);
export type AccountSignInKind = typeof AccountSignInKind.Type;

/** Kinds a forge sign-in adds: a `gh` or `glab` login the server keeps in its vault. */
export const AccountForgeKind = Schema.Literals(["github", "gitlab"]);
export type AccountForgeKind = typeof AccountForgeKind.Type;

export const SourceControlProfileKind = Schema.Literals([
  "cursor-origin",
  "azure-devops",
  "forgejo",
  "gitcafe",
  "bitbucket",
  "tanstack-source",
]);
export type SourceControlProfileKind = typeof SourceControlProfileKind.Type;
export const isSourceControlProfileKind = Schema.is(SourceControlProfileKind);

export const isAccountForgeKind = Schema.is(AccountForgeKind);

/** A managed forge assignment names the HTTPS API, independent of how Git connects. */
export const forgeAuthority = (host: string) => host.replace(/:0*443$/, "");

/** The bare key wins over an old explicit HTTPS port. Either spelling can pause a host. */
export function canonicalForgeHosts<T>(
  values: Readonly<Record<string, T>>,
): Readonly<Record<string, T>> {
  let result: Record<string, T> | undefined;
  for (const [key, value] of Object.entries(values)) {
    const host = forgeAuthority(key);
    if (host === key) continue;
    result ??= { ...values };
    delete result[key];
    if (!Object.hasOwn(result, host) || value === true) result[host] = value;
  }
  return result ?? values;
}

/** The host a forge account signs in to when it names none. */
export const FORGE_DEFAULT_HOSTS: Record<AccountForgeKind, string> = {
  github: "github.com",
  gitlab: "gitlab.com",
};

/**
 * Whether the managed client can run a device sign-in for the host. glab's built-in OAuth
 * application exists on gitlab.com only; a self-managed host takes a personal access token.
 */
export const forgeDeviceSignInAvailable = (kind: AccountForgeKind, host: string): boolean =>
  kind === "github" || host === FORGE_DEFAULT_HOSTS.gitlab;

/** A forge host as the clients take it: a lowercase host name, with a port if it needs one. */
export const ForgeHost = TrimmedNonEmptyString.check(
  Schema.isMaxLength(253),
  Schema.isPattern(/^[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?(?::\d{1,5})?$/),
);

const HARNESS_DRIVERS: Partial<Record<AccountKind, string>> = {
  claude: "claudeAgent",
  "claude-api-key": "claudeAgent",
  codex: "codex",
  "codex-api-key": "codex",
  antigravity: "antigravity",
  "antigravity-api-key": "antigravity",
  "opencode-api-key": "opencode",
};

/** The harness an account runs on; forge accounts run none. */
export const accountDriverKind = (kind: AccountKind): ProviderDriverKind | undefined => {
  const driver = HARNESS_DRIVERS[kind];
  return driver === undefined ? undefined : ProviderDriverKind.make(driver);
};

/** The kind a sign-in on this harness adds, if it is one. */
export const signInKindForDriver = (driver: ProviderDriverKind): AccountSignInKind | undefined =>
  AccountSignInKind.literals.find((kind) => HARNESS_DRIVERS[kind] === driver);

export const AccountState = Schema.Literals(["ready", "needs_sign_in", "disabled", "withdrawn"]);
export type AccountState = typeof AccountState.Type;

/** Where the account's credential may go: every machine in the fleet, or only the one it was added on. */
export const AccountScope = Schema.Literals(["fleet", "this_machine"]);
export type AccountScope = typeof AccountScope.Type;

/** What the provider reported about the signed-in identity; never a credential. */
export const AccountIdentity = Schema.Struct({
  email: Schema.optionalKey(TrimmedNonEmptyString),
  plan: Schema.optionalKey(TrimmedNonEmptyString),
  host: Schema.optionalKey(TrimmedNonEmptyString),
  login: Schema.optionalKey(TrimmedNonEmptyString),
});
export type AccountIdentity = typeof AccountIdentity.Type;

const AccountLabel = TrimmedNonEmptyString.check(Schema.isMaxLength(120));
const AccountStateDetail = TrimmedNonEmptyString.check(Schema.isMaxLength(500));
const AccountWeight = Schema.Int.check(
  Schema.isGreaterThanOrEqualTo(1),
  Schema.isLessThanOrEqualTo(100),
);

const AccountEndpointBaseUrl = TrimmedNonEmptyString.check(
  Schema.isMaxLength(2048),
  Schema.makeFilter((value: string) => {
    if (!URL.canParse(value)) return false;
    const url = new URL(value);
    return (
      (url.protocol === "http:" || url.protocol === "https:") &&
      url.username === "" &&
      url.password === "" &&
      url.search === "" &&
      url.hash === ""
    );
  }),
);

/** The most model ids an endpoint account keeps from its `/models` list. */
export const ACCOUNT_ENDPOINT_MAX_MODELS = 500;

/**
 * The model API an endpoint account (`opencode-api-key`) reaches, and the models it listed when
 * added or last refreshed. Its key stays in the vault.
 */
export const AccountEndpoint = Schema.Struct({
  api: Schema.Literals(["openaiCompatible"]),
  baseUrl: AccountEndpointBaseUrl,
  models: Schema.Array(TrimmedNonEmptyString.check(Schema.isMaxLength(256))).check(
    Schema.isMaxLength(ACCOUNT_ENDPOINT_MAX_MODELS),
  ),
  /**
   * Context window by model id, for the models whose listing states one. `{}` means none did;
   * absent means never read, or left out for a fleet member too old for it.
   */
  contextWindows: Schema.optionalKey(
    Schema.Record(
      Schema.String,
      Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: Number.MAX_SAFE_INTEGER })),
    ).check(Schema.isMaxProperties(ACCOUNT_ENDPOINT_MAX_MODELS)),
  ),
});
export type AccountEndpoint = typeof AccountEndpoint.Type;

/** An endpoint on a private network means something else on another machine, so it stays here. */
export const isMachineLocalAccountEndpoint = (endpoint: AccountEndpoint): boolean =>
  !portablePolicyValue(endpoint.baseUrl);

export const AccountRecord = Schema.Struct({
  id: AccountId,
  kind: AccountKind,
  label: AccountLabel,
  identity: AccountIdentity,
  state: AccountState,
  scope: AccountScope,
  enabled: Schema.Boolean,
  /** Lower first under "Your order". */
  order: NonNegativeInt,
  /** Share under "Balanced", 1 to 100. */
  weight: AccountWeight,
  /** Bumped whenever the stored credential is replaced. */
  credentialGeneration: NonNegativeInt,
  /** Why the account needs a sign-in, from this machine's last check; never shared. */
  stateDetail: Schema.optionalKey(AccountStateDetail),
  endpoint: Schema.optionalKey(AccountEndpoint),
  /**
   * A fleet account this machine has no record of yet, whose credential is expected from
   * another machine.
   */
  awaitingFleetCredential: Schema.optionalKey(Schema.Literal(true)),
});
export type AccountRecord = typeof AccountRecord.Type;

export const AccountRecords = Schema.Array(AccountRecord);

/** The fields every machine in the fleet shares; state and credential generation stay per machine. */
export const FleetAccountFields = Schema.Struct({
  kind: AccountKind,
  label: AccountLabel,
  identity: AccountIdentity,
  enabled: Schema.Boolean,
  order: NonNegativeInt,
  weight: AccountWeight,
  /** Newer than the first fleet codec: authored only once every member advertises `accounts.endpoint`. */
  endpoint: Schema.optionalKey(AccountEndpoint),
});
export type FleetAccountFields = typeof FleetAccountFields.Type;

/**
 * One `fleet.accounts` operation, keyed `account.<id>`. An upsert carries the shared fields and the
 * author that first published the account. A withdrawal with `retainLocal` keeps the account on its
 * author only, until that author upserts it again; without it the account is gone for good.
 */
export const FleetAccountValue = Schema.Union([
  Schema.Struct({
    op: Schema.Literal("upsert"),
    origin: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(256)),
    account: FleetAccountFields,
  }),
  Schema.Struct({ op: Schema.Literal("withdraw"), retainLocal: Schema.Boolean }),
]);
export type FleetAccountValue = typeof FleetAccountValue.Type;

export const decodeFleetAccountValue = Schema.decodeUnknownExit(FleetAccountValue, {
  onExcessProperty: "error",
});

const FLEET_ACCOUNT_KEY_PREFIX = "account.";

export const fleetAccountKey = (id: AccountId) => `${FLEET_ACCOUNT_KEY_PREFIX}${id}`;

export const accountIdOfFleetKey = (key: string): AccountId | undefined => {
  if (!key.startsWith(FLEET_ACCOUNT_KEY_PREFIX)) return undefined;
  const id = key.slice(FLEET_ACCOUNT_KEY_PREFIX.length);
  return isAccountId(id) ? id : undefined;
};

const ACCOUNT_INSTANCE_PREFIX = "account-";

/**
 * The provider instance an account projects to. Derived, so a thread's selection names the same
 * account on every machine; it fits both the instance slug and the fleet identifier patterns.
 */
export const accountInstanceId = (id: AccountId): ProviderInstanceId =>
  ProviderInstanceId.make(`${ACCOUNT_INSTANCE_PREFIX}${id}`);

const isAccountId = Schema.is(AccountId);

export const accountIdOfInstance = (instanceId: string): AccountId | undefined => {
  if (!instanceId.startsWith(ACCOUNT_INSTANCE_PREFIX)) return undefined;
  const id = instanceId.slice(ACCOUNT_INSTANCE_PREFIX.length);
  return isAccountId(id) ? id : undefined;
};

/** Which machine renews an account's sign-in: this one, or the peer holding its refresh lease. */
export const AccountRenewer = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("this_machine") }),
  /** `name` is null when this machine does not know the holder as a peer. */
  Schema.Struct({
    kind: Schema.Literal("peer"),
    name: Schema.NullOr(TrimmedNonEmptyString),
    /**
     * Why the renewer's sign-ins do not reach this machine, only when known: this machine turned
     * Sign-ins off for it, or it shares no sign-ins back as of the last exchange. Absent otherwise.
     */
    sharing: Schema.optionalKey(Schema.Literals(["off_here", "off_there"])),
  }),
]);
export type AccountRenewer = typeof AccountRenewer.Type;

/** Every account, then the whole list again on each change, with who renews each sign-in. */
export const AccountsView = Schema.Struct({
  accounts: AccountRecords,
  /** Keyed by account id; absent from servers that predate it. */
  renewers: Schema.optionalKey(Schema.Record(Schema.String, AccountRenewer)),
});
export type AccountsView = typeof AccountsView.Type;

/** API-key kinds whose vendor fixes the endpoint. */
export const AccountVendorApiKeyKind = Schema.Literals([
  "claude-api-key",
  "codex-api-key",
  "antigravity-api-key",
]);
export type AccountVendorApiKeyKind = typeof AccountVendorApiKeyKind.Type;

/** Kinds whose credential is an API key the user enters. */
export const AccountApiKeyKind = Schema.Literals([
  ...AccountVendorApiKeyKind.literals,
  "opencode-api-key",
]);
export type AccountApiKeyKind = typeof AccountApiKeyKind.Type;

export const isAccountApiKeyKind = Schema.is(AccountApiKeyKind);

/** The key-only API-key kind a harness accepts, if it takes one; an endpoint kind also needs its URL. */
export const apiKeyKindForDriver = (
  driver: ProviderDriverKind,
): AccountVendorApiKeyKind | undefined =>
  AccountVendorApiKeyKind.literals.find((kind) => HARNESS_DRIVERS[kind] === driver);

const AccountApiKey = TrimmedNonEmptyString.check(
  Schema.isMaxLength(4096),
  Schema.isPattern(/^[!-~]+$/),
);

/**
 * Adds an account. A sign-in kind waits for its sign-in; an API-key kind carries its key, which the
 * server keeps only in its vault; an endpoint kind also names the endpoint, whose models the server
 * lists. A forge kind names its host, GitLab only: GitHub is github.com.
 */
export const AccountAddInput = Schema.Union([
  Schema.Struct({ kind: AccountSignInKind }),
  Schema.Struct({ kind: AccountVendorApiKeyKind, apiKey: Schema.RedactedFromValue(AccountApiKey) }),
  Schema.Struct({
    kind: Schema.Literal("opencode-api-key"),
    apiKey: Schema.RedactedFromValue(AccountApiKey),
    baseUrl: AccountEndpointBaseUrl,
  }),
  Schema.Struct({ kind: Schema.Literal("github") }),
  Schema.Struct({ kind: Schema.Literal("gitlab"), host: Schema.optionalKey(ForgeHost) }),
]);
export type AccountAddInput = typeof AccountAddInput.Type;

/** A forge account's sign-in, run by its managed client. */
export const AccountSignInInput = Schema.Struct({ id: AccountId });
export type AccountSignInInput = typeof AccountSignInInput.Type;

/** A personal access token for a forge account, which the server keeps only in its vault. */
export const AccountTokenSignInInput = Schema.Struct({
  id: AccountId,
  token: Schema.RedactedFromValue(AccountApiKey),
});
export type AccountTokenSignInInput = typeof AccountTokenSignInInput.Type;

/** A device code the user enters at `verificationUri` in any browser. */
export const AccountSignInPrompt = Schema.Struct({
  userCode: TrimmedNonEmptyString,
  verificationUri: TrimmedNonEmptyString,
  expiresAt: Schema.Number,
});
export type AccountSignInPrompt = typeof AccountSignInPrompt.Type;

export class AccountSignInError extends Schema.TaggedError<AccountSignInError>()(
  "AccountSignInError",
  {
    reason: Schema.Literals([
      "not_found",
      "unsupported",
      "not_installed",
      "not_started",
      "cancelled",
      "denied",
      "expired",
      "failed",
      "storage",
    ]),
    detail: Schema.String,
  },
) {
  override get message(): string {
    return this.detail;
  }
}

export const AccountUpdateInput = Schema.Struct({
  id: AccountId,
  label: Schema.optionalKey(AccountLabel),
  enabled: Schema.optionalKey(Schema.Boolean),
  order: Schema.optionalKey(NonNegativeInt),
  weight: Schema.optionalKey(AccountWeight),
  scope: Schema.optionalKey(AccountScope),
  /** An endpoint account lists its endpoint's models again. */
  refreshModels: Schema.optionalKey(Schema.Literal(true)),
});
export type AccountUpdateInput = typeof AccountUpdateInput.Type;

export const AccountRemoveInput = Schema.Struct({ id: AccountId });
export type AccountRemoveInput = typeof AccountRemoveInput.Type;

/**
 * The forge account a write acts as, for `kind`'s managed client: in the checkout at `cwd`, whose
 * project and remote the server finds, or on `host` for a project the caller already knows.
 */
export const ForgeActingAccountInput = Schema.Union([
  Schema.Struct({ kind: AccountForgeKind, cwd: TrimmedNonEmptyString }),
  Schema.Struct({
    kind: Schema.Union([AccountForgeKind, SourceControlProfileKind]),
    projectId: ProjectId,
    host: TrimmedNonEmptyString,
  }),
]);
export type ForgeActingAccountInput = typeof ForgeActingAccountInput.Type;

/**
 * The provider API identity. A machine-local assignment identifies the selected profile
 * by label. Git transport credentials can differ from the API login.
 */
export const ForgeActingAccount = Schema.Struct({
  host: TrimmedNonEmptyString,
  source: Schema.Literals(["account", "own", "none"]),
  profileLabel: Schema.optionalKey(Schema.String),
  apiCredential: Schema.optionalKey(Schema.Literals(["saved", "blocked"])),
  accountId: Schema.optionalKey(AccountId),
  login: Schema.optionalKey(TrimmedNonEmptyString),
});
export type ForgeActingAccount = typeof ForgeActingAccount.Type;

export class AccountsRpcError extends Schema.TaggedError<AccountsRpcError>()("AccountsRpcError", {
  reason: Schema.Literals(["not_found", "storage", "endpoint", "fleet_outdated", "machine_local"]),
  detail: Schema.optionalKey(Schema.String),
}) {
  override get message(): string {
    switch (this.reason) {
      case "not_found":
        return "That account no longer exists.";
      case "storage":
        return "The account list could not be read or written.";
      case "endpoint":
        return this.detail ?? "Couldn't list the endpoint's models.";
      case "fleet_outdated":
        return "A paired machine needs updating before this account can be shared.";
      case "machine_local":
        return "This endpoint is on a private network, so its account stays on this machine.";
    }
  }
}
