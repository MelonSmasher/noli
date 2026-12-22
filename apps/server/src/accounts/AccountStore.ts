/**
 * Accounts live in `<stateDir>/accounts.json`, apart from settings: a settings save never rewrites
 * them. Accounts shared with the fleet are also in the fleet journal, whose snapshot this store
 * lays over the file. Reads come from memory; each write lands on disk before it is published.
 */
import {
  ACCOUNT_ENDPOINT_MAX_MODELS,
  AccountId,
  type AccountAddInput,
  type AccountApiKeyKind,
  type AccountEndpoint,
  type AccountForgeKind,
  type AccountIdentity,
  type AccountKind,
  type AccountRecord,
  AccountRecords,
  type AccountUpdateInput,
  type AccountVendorApiKeyKind,
  FORGE_DEFAULT_HOSTS,
  forgeAuthority,
  type FleetAccountFields,
  PROVIDER_DISPLAY_NAMES,
  accountDriverKind,
  accountInstanceId,
  canonicalJson,
  isAccountApiKeyKind,
  isAccountForgeKind,
  isMachineLocalAccountEndpoint,
} from "@noli/contracts";
import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import * as Context from "effect/Context";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Redacted from "effect/Redacted";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import { HttpClient } from "effect/http";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerConfig from "../config.ts";
import * as FleetAccounts from "../fleet/FleetAccounts.ts";
import { FLEET_SECRET_ACCOUNT_KINDS, FleetSecretSync } from "../fleet/FleetSecretSync.ts";
import { forgeProfile, forgeSignInProfile } from "../forge/ForgeProfiles.ts";
import * as ProviderCredentialStore from "../provider/ProviderCredentialStore.ts";
import { codexManagedShadowHome } from "../provider/managedHomes.ts";
import { TEXT_GENERATOR_DRIVERS } from "../textGeneration/textGeneratorDrivers.ts";

export class AccountNotFoundError extends Schema.TaggedError<AccountNotFoundError>()(
  "AccountNotFoundError",
  { accountId: Schema.String },
) {
  override get message(): string {
    return "That account no longer exists.";
  }
}

export class AccountStorePersistError extends Schema.TaggedError<AccountStorePersistError>()(
  "AccountStorePersistError",
  { cause: Schema.Defect() },
) {
  override get message(): string {
    return "The account list could not be written.";
  }
}

/** An endpoint account's endpoint could not list its models. */
export class AccountEndpointError extends Schema.TaggedError<AccountEndpointError>()(
  "AccountEndpointError",
  { detail: Schema.String, cause: Schema.optional(Schema.Defect()) },
) {
  override get message(): string {
    return this.detail;
  }
}

/** An endpoint account cannot be shared with the fleet. */
export class AccountScopeRefusedError extends Schema.TaggedError<AccountScopeRefusedError>()(
  "AccountScopeRefusedError",
  { accountId: Schema.String, reason: Schema.Literals(["fleet_outdated", "machine_local"]) },
) {
  override get message(): string {
    return this.reason === "machine_local"
      ? "This endpoint is on a private network, so its account stays on this machine."
      : "A paired machine needs updating before this account can be shared.";
  }
}

/** Why an account cannot lend its API key, such as to a text generator. */
export class AccountApiKeyUnavailableError extends Schema.TaggedError<AccountApiKeyUnavailableError>()(
  "AccountApiKeyUnavailableError",
  {
    accountId: Schema.String,
    reason: Schema.Literals(["not_found", "not_api_key", "disabled", "missing", "storage"]),
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    switch (this.reason) {
      case "not_found":
        return "Its account was removed. Choose another API-key account.";
      case "not_api_key":
        return "Its account signs in to a harness and holds no API key. Choose an API-key account.";
      case "disabled":
        return "Its account is turned off. Turn it on in Settings → Providers.";
      case "missing":
        return "Its account's API key is not on this machine. Add the key again.";
      case "storage":
        return "Its account's API key could not be read from this machine's vault.";
    }
  }
}

export type AccountApiKey =
  | {
      readonly kind: AccountVendorApiKeyKind;
      readonly apiKey: Redacted.Redacted<string>;
    }
  | {
      readonly kind: "opencode-api-key";
      readonly apiKey: Redacted.Redacted<string>;
      readonly endpoint: AccountEndpoint;
    };

/** What a harness reports about its sign-in, from its provider status, or a forge client's check. */
export interface AccountSignInReport {
  readonly status: "authenticated" | "unauthenticated" | "unknown";
  readonly email?: string | undefined;
  readonly plan?: string | undefined;
  readonly login?: string | undefined;
  readonly host?: string | undefined;
  /** Why a sign-in is needed, shown with the account. */
  readonly detail?: string | undefined;
}

export class AccountStore extends Context.Service<
  AccountStore,
  {
    readonly list: Effect.Effect<ReadonlyArray<AccountRecord>>;
    /** The current accounts, then the whole list again after each change. */
    readonly changes: Stream.Stream<ReadonlyArray<AccountRecord>>;
    readonly add: (
      input: AccountAddInput,
    ) => Effect.Effect<AccountRecord, AccountStorePersistError | AccountEndpointError>;
    /**
     * Edits an account; `refreshModels` lists an endpoint account's models again. An endpoint
     * account is shared only where its endpoint is public and every member reads endpoints.
     */
    readonly update: (
      input: AccountUpdateInput,
    ) => Effect.Effect<
      AccountRecord,
      | AccountNotFoundError
      | AccountStorePersistError
      | AccountEndpointError
      | AccountScopeRefusedError
    >;
    /** Removes the account and every credential the vault holds for it. */
    readonly remove: (
      id: AccountId,
    ) => Effect.Effect<void, AccountNotFoundError | AccountStorePersistError>;
    /** Follows the harness: signed in makes the account ready, signed out asks for a sign-in. */
    readonly reportSignIn: (
      id: AccountId,
      report: AccountSignInReport,
    ) => Effect.Effect<void, AccountStorePersistError>;
    /**
     * Raises the credential generation after the vault's credential for the account changed, and
     * seals the new credential for the fleet where its kind replicates. A sign-in made here also
     * takes the account's refresh lease, so this machine renews it.
     */
    readonly noteCredentialReplaced: (
      id: AccountId,
      options?: { readonly signedIn?: boolean },
    ) => Effect.Effect<void, AccountStorePersistError>;
    /** An API-key account's key, read from the vault. */
    readonly apiKey: (id: AccountId) => Effect.Effect<AccountApiKey, AccountApiKeyUnavailableError>;
  }
>()("noli/accounts/AccountStore") {}

const StoredAccounts = Schema.Struct({ version: Schema.Literal(1), accounts: AccountRecords });
const decodeStored = Schema.decodeUnknownEffect(Schema.fromJsonString(StoredAccounts));
const encodeStored = Schema.encodeEffect(Schema.fromJsonString(StoredAccounts));

const FORGE_LABELS: Record<AccountForgeKind, string> = { github: "GitHub", gitlab: "GitLab" };

/** The label an account starts with; the first sign-in replaces it with the email or login. */
const defaultLabel = (kind: AccountKind): string => {
  if (isAccountForgeKind(kind)) return FORGE_LABELS[kind];
  const driver = accountDriverKind(kind);
  return (driver && PROVIDER_DISPLAY_NAMES[driver]) ?? kind;
};

const API_KEY_NAMESPACES: Record<AccountApiKeyKind, string> = {
  "claude-api-key": ProviderCredentialStore.CLAUDE_API_KEY_NAMESPACE,
  "codex-api-key": ProviderCredentialStore.CODEX_API_KEY_NAMESPACE,
  "antigravity-api-key": ProviderCredentialStore.ANTIGRAVITY_API_KEY_NAMESPACE,
  "opencode-api-key": ProviderCredentialStore.OPENCODE_API_KEY_NAMESPACE,
};

const sameIdentity = (a: AccountIdentity, b: AccountIdentity) =>
  a.email === b.email && a.plan === b.plan && a.host === b.host && a.login === b.login;

/** The account after a sign-in report, or the same object when nothing changes. */
export const applySignInReport = (
  account: AccountRecord,
  report: AccountSignInReport,
): AccountRecord => {
  if (account.state === "disabled" || account.state === "withdrawn") return account;
  if (report.status === "unknown") return account;
  const { stateDetail: previousDetail, ...rest } = account;
  if (report.status === "unauthenticated") {
    // A rejected API key is a failure of the turns that use it; the account has no sign-in to ask for.
    if (isAccountApiKeyKind(account.kind)) return account;
    const detail = report.detail?.trim().slice(0, 500).trim() || undefined;
    if (account.state === "needs_sign_in" && previousDetail === detail) return account;
    return { ...rest, state: "needs_sign_in", ...(detail ? { stateDetail: detail } : {}) };
  }
  const identity: AccountIdentity = {
    ...account.identity,
    ...(report.email ? { email: report.email } : {}),
    ...(report.plan ? { plan: report.plan } : {}),
    ...(report.login ? { login: report.login } : {}),
    ...(report.host ? { host: report.host } : {}),
  };
  const signedIn = account.state === "needs_sign_in";
  if (!signedIn && previousDetail === undefined && sameIdentity(identity, account.identity)) {
    return account;
  }
  const name = identity.email ?? identity.login;
  return {
    ...rest,
    state: "ready",
    identity,
    label: account.label === defaultLabel(account.kind) && name ? name : account.label,
    // A forge sign-in raises the generation where it replaces the vault's credential.
    credentialGeneration:
      account.credentialGeneration + (signedIn && !isAccountForgeKind(account.kind) ? 1 : 0),
  };
};

const fleetFieldsOf = (account: AccountRecord): FleetAccountFields => ({
  kind: account.kind,
  label: account.label,
  identity: account.identity,
  enabled: account.enabled,
  order: account.order,
  weight: account.weight,
  ...(account.endpoint === undefined ? {} : { endpoint: account.endpoint }),
});

/** This machine's context windows, while the shared endpoint leaves them out for an older member. */
const keptContextWindows = (
  local: AccountEndpoint | undefined,
  shared: AccountEndpoint | undefined,
): Pick<AccountRecord, "endpoint"> =>
  shared !== undefined &&
  shared.contextWindows === undefined &&
  local?.contextWindows !== undefined &&
  local.baseUrl === shared.baseUrl
    ? { endpoint: { ...shared, contextWindows: local.contextWindows } }
    : {};

/**
 * The accounts this machine shows: accounts.json, under what the fleet journal resolved. Shared
 * fields come from the journal; state and credential generation stay this machine's, and an
 * account received without a local record waits for its sign-in. A tombstone hides an account
 * everywhere; a withdrawal hides it everywhere but on the author that kept it, as This machine only.
 */
export const overlayFleetAccounts = (
  local: ReadonlyArray<AccountRecord>,
  shared: ReadonlyMap<AccountId, FleetAccounts.FleetSharedAccount>,
  author: string,
): ReadonlyArray<AccountRecord> => {
  const result: Array<AccountRecord> = [];
  const seen = new Set<string>();
  for (const account of local) {
    seen.add(account.id);
    const entry = shared.get(account.id);
    if (entry === undefined) {
      result.push(account);
    } else if (
      entry.tombstone ||
      (entry.withdrawnBy !== undefined && entry.withdrawnBy !== author)
    ) {
      continue;
    } else if (entry.withdrawnBy === author) {
      result.push({ ...account, scope: "this_machine" });
    } else {
      result.push({
        ...account,
        ...entry.fields,
        ...keptContextWindows(account.endpoint, entry.fields?.endpoint),
        scope: "fleet",
      });
    }
  }
  for (const entry of shared.values()) {
    if (seen.has(entry.accountId) || entry.tombstone || entry.withdrawnBy !== undefined) continue;
    if (entry.fields === undefined) continue;
    result.push({
      id: entry.accountId,
      ...entry.fields,
      state: "needs_sign_in",
      scope: "fleet",
      credentialGeneration: 0,
      awaitingFleetCredential: true,
    });
  }
  return result;
};

const make = Effect.gen(function* () {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const random = yield* SecureRandom.SecureRandom;
  const config = yield* ServerConfig.ServerConfig;
  const filePath = path.join(config.stateDir, "accounts.json");
  const services = yield* Effect.context<FileSystem.FileSystem | Path.Path>();
  const secrets = yield* ServerSecretStore.ServerSecretStore;
  const loaded = yield* fileSystem.readFileString(filePath).pipe(
    Effect.flatMap(decodeStored),
    Effect.map((stored) => stored.accounts),
    Effect.catch((cause) =>
      "reason" in cause && cause.reason._tag === "NotFound"
        ? Effect.succeed([])
        : // Moved aside rather than overwritten by the next save, so the owner can recover it.
          Effect.logError("Account list is unreadable; starting empty", cause).pipe(
            Effect.andThen(fileSystem.rename(filePath, `${filePath}.unreadable`)),
            Effect.ignore,
            Effect.as([]),
          ),
    ),
  );
  const fleet = yield* FleetAccounts.FleetAccounts;
  const secretSync = yield* FleetSecretSync;
  const http = yield* HttpClient.HttpClient;
  const local = yield* Ref.make<ReadonlyArray<AccountRecord>>(loaded);
  const view = yield* SubscriptionRef.make(
    overlayFleetAccounts(loaded, yield* fleet.snapshot, fleet.author),
  );
  const writer = yield* Semaphore.make(1);

  const recompute = Effect.gen(function* () {
    const next = overlayFleetAccounts(yield* Ref.get(local), yield* fleet.snapshot, fleet.author);
    if (canonicalJson(next) !== canonicalJson(yield* SubscriptionRef.get(view))) {
      yield* SubscriptionRef.set(view, next);
    }
  });
  yield* fleet.changes.pipe(
    Stream.runForEach(() => writer.withPermits(1)(recompute)),
    Effect.forkScoped,
  );

  const saveLocal = Effect.fnUntraced(function* (next: ReadonlyArray<AccountRecord>) {
    const contents = yield* encodeStored({ version: 1, accounts: next }).pipe(
      Effect.mapError((cause) => new AccountStorePersistError({ cause })),
    );
    yield* writeFileStringAtomically({ filePath, contents }).pipe(
      Effect.provide(services),
      Effect.mapError((cause) => new AccountStorePersistError({ cause })),
    );
    yield* Ref.set(local, next);
  });

  /**
   * Keeps `record` in accounts.json; a received account enters the file on its first local change,
   * after which it no longer awaits its credential.
   */
  const saveRecord = Effect.fnUntraced(function* (record: AccountRecord) {
    const { awaitingFleetCredential: _awaiting, ...stored } = record;
    const current = yield* Ref.get(local);
    const index = current.findIndex((account) => account.id === stored.id);
    yield* saveLocal(index === -1 ? [...current, stored] : current.with(index, stored));
    return stored;
  });

  const isAccountStorePersistError = Schema.is(AccountStorePersistError);
  const persisted = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
    effect.pipe(
      Effect.mapError((cause) =>
        isAccountStorePersistError(cause) ? cause : new AccountStorePersistError({ cause }),
      ),
    );

  // The journal is written first and is the authority for shared fields, so a restart between the
  // two writes keeps the edit: the overlay shows the journal's fields over the file's.
  const share = (previous: AccountRecord | undefined, next: AccountRecord) => {
    if (next.scope === "this_machine") {
      return previous?.scope === "fleet" ? fleet.withdraw(next.id, true) : Effect.void;
    }
    return fleet.publish(next.id, fleetFieldsOf(next));
  };

  const find = Effect.fnUntraced(function* (id: AccountId) {
    const account = (yield* SubscriptionRef.get(view)).find((candidate) => candidate.id === id);
    return account ?? (yield* new AccountNotFoundError({ accountId: id }));
  });

  /** The endpoint's models and their context windows from its `/models`, asked only when the user adds or refreshes. */
  const listEndpointModels = Effect.fnUntraced(function* (baseUrl: string, apiKey: string) {
    const models = yield* TEXT_GENERATOR_DRIVERS.openaiCompatible
      .listModels({ baseUrl, apiKey, label: new URL(baseUrl).host })
      .pipe(
        Effect.provideService(HttpClient.HttpClient, http),
        Effect.mapError((cause) => new AccountEndpointError({ detail: cause.detail, cause })),
      );
    const kept = models
      .filter((model) => model.id.length <= 256)
      .slice(0, ACCOUNT_ENDPOINT_MAX_MODELS);
    return {
      models: kept.map((model) => model.id),
      contextWindows: Object.fromEntries(
        kept.flatMap(({ id, contextWindow }) =>
          contextWindow === undefined ? [] : [[id, contextWindow] as const],
        ),
      ),
    };
  });

  /** Why an endpoint account cannot be shared with the fleet now, if it cannot. */
  const endpointShareRefusal = Effect.fnUntraced(function* (endpoint: AccountEndpoint) {
    if (isMachineLocalAccountEndpoint(endpoint)) return "machine_local" as const;
    return (yield* fleet.endpointsShared) ? undefined : ("fleet_outdated" as const);
  });

  /** Shares a new or newly shared account's credential where its kind replicates. */
  const publishCredential = (account: AccountRecord, signedIn = false) =>
    account.scope === "fleet" && FLEET_SECRET_ACCOUNT_KINDS[account.kind] !== undefined
      ? secretSync
          .publish(account.id, { signedIn })
          .pipe(
            Effect.catch((cause) =>
              Effect.logError("Could not share an account's credential with the fleet", cause),
            ),
          )
      : Effect.void;

  const add: AccountStore["Service"]["add"] = Effect.fn("AccountStore.add")(function* (input) {
    const id = AccountId.make(yield* random.uuidV4().pipe(Effect.orDie));
    const keyed = "apiKey" in input ? input : undefined;
    const forgeHost = isAccountForgeKind(input.kind)
      ? "host" in input && input.host !== undefined
        ? forgeAuthority(input.host)
        : FORGE_DEFAULT_HOSTS[input.kind]
      : undefined;
    const endpoint: AccountEndpoint | undefined =
      input.kind === "opencode-api-key"
        ? {
            api: "openaiCompatible",
            baseUrl: input.baseUrl,
            ...(yield* listEndpointModels(input.baseUrl, Redacted.value(input.apiKey))),
          }
        : undefined;
    const account = yield* writer.withPermits(1)(
      persisted(
        Effect.gen(function* () {
          // The key goes to the vault before the record, so the account's instance starts with it.
          if (keyed !== undefined) {
            yield* ProviderCredentialStore.saveAccountCredential(
              id,
              API_KEY_NAMESPACES[keyed.kind],
              new TextEncoder().encode(Redacted.value(keyed.apiKey)),
            );
          }
          const current = yield* SubscriptionRef.get(view);
          const shared =
            endpoint === undefined || (yield* endpointShareRefusal(endpoint)) === undefined;
          const account: AccountRecord = {
            id,
            kind: input.kind,
            label: defaultLabel(input.kind),
            identity: forgeHost === undefined ? {} : { host: forgeHost },
            state: keyed === undefined ? "needs_sign_in" : "ready",
            scope: shared ? "fleet" : "this_machine",
            enabled: true,
            order: current.reduce((max, candidate) => Math.max(max, candidate.order + 1), 0),
            weight: 1,
            credentialGeneration: keyed === undefined ? 0 : 1,
            ...(endpoint === undefined ? {} : { endpoint }),
          };
          yield* Effect.gen(function* () {
            yield* share(undefined, account);
            yield* saveRecord(account);
            yield* recompute;
          }).pipe(
            Effect.onError(() =>
              keyed === undefined
                ? Effect.void
                : ProviderCredentialStore.removeAccount(id).pipe(Effect.ignore),
            ),
          );
          return account;
        }).pipe(Effect.provideService(ServerSecretStore.ServerSecretStore, secrets)),
      ),
    );
    if (keyed !== undefined) yield* publishCredential(account);
    return account;
  });

  const refreshedModels = Effect.fnUntraced(function* (id: AccountId) {
    const account = yield* find(id);
    if (account.endpoint === undefined) {
      return yield* new AccountEndpointError({
        detail: "This account has no endpoint to list models from.",
      });
    }
    const key = yield* apiKey(id).pipe(
      Effect.mapError((cause) => new AccountEndpointError({ detail: cause.message, cause })),
    );
    return yield* listEndpointModels(account.endpoint.baseUrl, Redacted.value(key.apiKey));
  });

  const update: AccountStore["Service"]["update"] = Effect.fn("AccountStore.update")(function* ({
    id,
    refreshModels,
    ...patch
  }) {
    const listed = refreshModels === true ? yield* refreshedModels(id) : undefined;
    return yield* writer.withPermits(1)(
      Effect.gen(function* () {
        const previous = yield* find(id);
        const next: AccountRecord = {
          ...previous,
          ...patch,
          ...(listed !== undefined && previous.endpoint !== undefined
            ? { endpoint: { ...previous.endpoint, ...listed } }
            : {}),
        };
        if (canonicalJson(next) === canonicalJson(previous)) {
          // The journal may still lack context windows it left out for a member since updated.
          if (
            listed !== undefined &&
            next.scope === "fleet" &&
            next.endpoint !== undefined &&
            (yield* persisted(endpointShareRefusal(next.endpoint))) === undefined
          ) {
            yield* persisted(share(previous, next));
          }
          return previous;
        }
        if (next.scope === "fleet" && next.endpoint !== undefined) {
          const refusal = yield* persisted(endpointShareRefusal(next.endpoint));
          if (refusal !== undefined) {
            return yield* new AccountScopeRefusedError({ accountId: id, reason: refusal });
          }
        }
        return yield* persisted(
          Effect.gen(function* () {
            yield* share(previous, next);
            if (previous.scope !== next.scope && next.scope === "this_machine") {
              yield* secretSync.withdraw(id, true);
            } else if (previous.scope !== next.scope) {
              yield* publishCredential(next);
            }
            const saved = yield* saveRecord(next);
            yield* recompute;
            return saved;
          }),
        );
      }),
    );
  });

  const remove: AccountStore["Service"]["remove"] = Effect.fn("AccountStore.remove")(
    function* (id) {
      const removed = yield* writer.withPermits(1)(
        Effect.gen(function* () {
          const account = yield* find(id);
          yield* persisted(
            Effect.gen(function* () {
              // A tombstone on every machine; a never-shared account has nothing to withdraw.
              yield* secretSync.withdraw(id, false);
              yield* fleet.withdraw(id, false);
              yield* saveLocal((yield* Ref.get(local)).filter((account) => account.id !== id));
              yield* recompute;
            }),
          );
          return account;
        }),
      );
      // The record is gone first, so no instance can start on a credential about to vanish.
      yield* ProviderCredentialStore.removeAccount(id).pipe(
        Effect.provideService(ServerSecretStore.ServerSecretStore, secrets),
        Effect.catch((cause) =>
          Effect.logError("Could not remove an account's credentials", cause),
        ),
      );
      // A Codex account's own auth.json, an API key or a sign-in, sits in its shadow home.
      if (accountDriverKind(removed.kind) === "codex") {
        yield* fileSystem
          .remove(
            path.join(
              codexManagedShadowHome(path, config.stateDir, accountInstanceId(id)),
              "auth.json",
            ),
            { force: true },
          )
          .pipe(
            Effect.catch((cause) =>
              Effect.logError("Could not remove a Codex account's auth.json", cause),
            ),
          );
      }
      if (isAccountForgeKind(removed.kind)) {
        yield* Effect.forEach(
          [
            forgeProfile(path, config.stateDir, id).root,
            forgeSignInProfile(path, config.stateDir, id).root,
          ],
          (root) => fileSystem.remove(root, { recursive: true, force: true }),
          { discard: true },
        ).pipe(
          Effect.catch((cause) =>
            Effect.logError("Could not remove a forge account's client profile", cause),
          ),
        );
      }
    },
  );

  const reportSignIn: AccountStore["Service"]["reportSignIn"] = Effect.fn(
    "AccountStore.reportSignIn",
  )(function* (id, report) {
    yield* writer.withPermits(1)(
      persisted(
        Effect.gen(function* () {
          const previous = (yield* SubscriptionRef.get(view)).find((account) => account.id === id);
          if (previous === undefined) return;
          const next = applySignInReport(previous, report);
          if (next === previous) return;
          yield* share(previous, next);
          yield* saveRecord(next);
          yield* recompute;
        }),
      ),
    );
  });

  /** Follows a change to the vault's credential: the generation rises, and the state may follow. */
  const followCredential = Effect.fnUntraced(function* (
    id: AccountId,
    change: { readonly replaced: boolean; readonly state?: "ready" | "needs_sign_in" },
  ) {
    yield* writer.withPermits(1)(
      persisted(
        Effect.gen(function* () {
          const previous = (yield* SubscriptionRef.get(view)).find((account) => account.id === id);
          if (previous === undefined) return;
          const followsState =
            change.state !== undefined &&
            (previous.state === "ready" || previous.state === "needs_sign_in");
          const { stateDetail: _stateDetail, ...rest } = previous;
          const next: AccountRecord = {
            ...(followsState && change.state === "ready" ? rest : previous),
            ...(followsState ? { state: change.state } : {}),
            credentialGeneration: previous.credentialGeneration + (change.replaced ? 1 : 0),
          };
          if (canonicalJson(next) === canonicalJson(previous)) return;
          // State and generation stay on this machine, so the fleet journal is not written.
          yield* saveRecord(next);
          yield* recompute;
        }),
      ),
    );
  });

  // A credential received, removed or refused elsewhere in the fleet.
  yield* secretSync.changes.pipe(
    Stream.filter((change) => change._tag !== "LeaseChanged"),
    Stream.runForEach((change) =>
      followCredential(
        change.accountId,
        change._tag === "Installed"
          ? { replaced: true, state: "ready" }
          : { replaced: change._tag === "Removed", state: "needs_sign_in" },
      ).pipe(
        Effect.catch((cause) =>
          Effect.logError("Could not follow a fleet credential change", cause),
        ),
      ),
    ),
    Effect.forkScoped,
  );

  const noteCredentialReplaced: AccountStore["Service"]["noteCredentialReplaced"] = Effect.fn(
    "AccountStore.noteCredentialReplaced",
  )(function* (id, options) {
    const account = (yield* SubscriptionRef.get(view)).find((candidate) => candidate.id === id);
    // Sealed for the fleet only where the kind replicates; a this-machine account never leaves.
    // Before the generation rises: the refresher restarts on it and must find the lease here.
    if (account !== undefined) yield* publishCredential(account, options?.signedIn === true);
    yield* followCredential(id, { replaced: true });
  });

  const apiKey: AccountStore["Service"]["apiKey"] = Effect.fn("AccountStore.apiKey")(
    function* (id) {
      const unavailable = (reason: AccountApiKeyUnavailableError["reason"], cause?: unknown) =>
        new AccountApiKeyUnavailableError({ accountId: id, reason, cause });
      const account = (yield* SubscriptionRef.get(view)).find((candidate) => candidate.id === id);
      if (account === undefined) return yield* unavailable("not_found");
      if (!isAccountApiKeyKind(account.kind)) return yield* unavailable("not_api_key");
      if (!account.enabled) return yield* unavailable("disabled");
      const stored = yield* ProviderCredentialStore.readAccountCredential(
        id,
        API_KEY_NAMESPACES[account.kind],
      ).pipe(
        Effect.provideService(ServerSecretStore.ServerSecretStore, secrets),
        Effect.mapError((cause) => unavailable("storage", cause)),
      );
      if (Option.isNone(stored)) return yield* unavailable("missing");
      const key = Redacted.make(new TextDecoder().decode(stored.value));
      if (account.kind !== "opencode-api-key") return { kind: account.kind, apiKey: key };
      if (account.endpoint === undefined) return yield* unavailable("missing");
      return { kind: account.kind, apiKey: key, endpoint: account.endpoint };
    },
  );

  return AccountStore.of({
    list: SubscriptionRef.get(view),
    changes: SubscriptionRef.changes(view),
    add,
    update,
    remove,
    reportSignIn,
    noteCredentialReplaced,
    apiKey,
  });
});

export const layer = Layer.effect(AccountStore, make);
