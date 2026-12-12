import * as Schema from "effect/Schema";

import { NonNegativeInt, TrimmedNonEmptyString } from "./baseSchemas.ts";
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
  "github",
  "gitlab",
]);
export type AccountKind = typeof AccountKind.Type;

/** Kinds a sign-in on a harness adds; forge accounts come later. */
export const AccountSignInKind = Schema.Literals(["claude", "codex", "antigravity"]);
export type AccountSignInKind = typeof AccountSignInKind.Type;

const HARNESS_DRIVERS: Partial<Record<AccountKind, string>> = {
  claude: "claudeAgent",
  "claude-api-key": "claudeAgent",
  codex: "codex",
  "codex-api-key": "codex",
  antigravity: "antigravity",
  "antigravity-api-key": "antigravity",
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
const AccountWeight = Schema.Int.check(
  Schema.isGreaterThanOrEqualTo(1),
  Schema.isLessThanOrEqualTo(100),
);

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

/** Every account, then the whole list again on each change. */
export const AccountsView = Schema.Struct({ accounts: AccountRecords });
export type AccountsView = typeof AccountsView.Type;

/** Kinds whose credential is an API key the user enters. */
export const AccountApiKeyKind = Schema.Literals([
  "claude-api-key",
  "codex-api-key",
  "antigravity-api-key",
]);
export type AccountApiKeyKind = typeof AccountApiKeyKind.Type;

export const isAccountApiKeyKind = Schema.is(AccountApiKeyKind);

/** The API-key kind a harness accepts, if it takes one. */
export const apiKeyKindForDriver = (driver: ProviderDriverKind): AccountApiKeyKind | undefined =>
  AccountApiKeyKind.literals.find((kind) => HARNESS_DRIVERS[kind] === driver);

const AccountApiKey = TrimmedNonEmptyString.check(
  Schema.isMaxLength(4096),
  Schema.isPattern(/^[!-~]+$/),
);

/**
 * Adds an account. A sign-in kind waits for its sign-in; an API-key kind carries its key, which the
 * server keeps only in its vault.
 */
export const AccountAddInput = Schema.Union([
  Schema.Struct({ kind: AccountSignInKind }),
  Schema.Struct({ kind: AccountApiKeyKind, apiKey: Schema.RedactedFromValue(AccountApiKey) }),
]);
export type AccountAddInput = typeof AccountAddInput.Type;

export const AccountUpdateInput = Schema.Struct({
  id: AccountId,
  label: Schema.optionalKey(AccountLabel),
  enabled: Schema.optionalKey(Schema.Boolean),
  order: Schema.optionalKey(NonNegativeInt),
  weight: Schema.optionalKey(AccountWeight),
  scope: Schema.optionalKey(AccountScope),
});
export type AccountUpdateInput = typeof AccountUpdateInput.Type;

export const AccountRemoveInput = Schema.Struct({ id: AccountId });
export type AccountRemoveInput = typeof AccountRemoveInput.Type;

export class AccountsRpcError extends Schema.TaggedError<AccountsRpcError>()("AccountsRpcError", {
  reason: Schema.Literals(["not_found", "storage"]),
}) {
  override get message(): string {
    return this.reason === "not_found"
      ? "That account no longer exists."
      : "The account list could not be read or written.";
  }
}
