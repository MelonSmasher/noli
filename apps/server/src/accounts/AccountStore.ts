/**
 * Accounts live in `<stateDir>/accounts.json`, apart from settings: a settings save never rewrites
 * them. Accounts shared with the fleet are also in the fleet journal, whose snapshot this store
 * lays over the file. Reads come from memory; each write lands on disk before it is published.
 */
import {
  AccountId,
  type AccountAddInput,
  type AccountApiKeyKind,
  type AccountForgeKind,
  type AccountIdentity,
  type AccountKind,
  type AccountRecord,
  AccountRecords,
  type AccountUpdateInput,
  FORGE_DEFAULT_HOSTS,
  type FleetAccountFields,
  PROVIDER_DISPLAY_NAMES,
  accountDriverKind,
  accountInstanceId,
  canonicalJson,
  isAccountApiKeyKind,
  isAccountForgeKind,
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

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerConfig from "../config.ts";
import * as FleetAccounts from "../fleet/FleetAccounts.ts";
import { FLEET_SECRET_ACCOUNT_KINDS, FleetSecretSync } from "../fleet/FleetSecretSync.ts";
import { forgeProfile, forgeSignInProfile } from "../forge/ForgeProfiles.ts";
import * as ProviderCredentialStore from "../provider/ProviderCredentialStore.ts";
import { codexManagedShadowHome } from "../provider/managedHomes.ts";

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

export interface AccountApiKey {
  readonly kind: AccountApiKeyKind;
  readonly apiKey: Redacted.Redacted<string>;
}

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
    ) => Effect.Effect<AccountRecord, AccountStorePersistError>;
    readonly update: (
      input: AccountUpdateInput,
    ) => Effect.Effect<AccountRecord, AccountNotFoundError | AccountStorePersistError>;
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
     * seals the new credential for the fleet where its kind replicates.
     */
    readonly noteCredentialReplaced: (
      id: AccountId,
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
});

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
      result.push({ ...account, ...entry.fields, scope: "fleet" });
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

  /** Keeps `record` in accounts.json; a received account enters the file on its first local change. */
  const saveRecord = Effect.fnUntraced(function* (record: AccountRecord) {
    const current = yield* Ref.get(local);
    const index = current.findIndex((account) => account.id === record.id);
    yield* saveLocal(index === -1 ? [...current, record] : current.with(index, record));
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

  const add: AccountStore["Service"]["add"] = Effect.fn("AccountStore.add")(function* (input) {
    const id = AccountId.make(yield* random.uuidV4().pipe(Effect.orDie));
    const keyed = "apiKey" in input ? input : undefined;
    const forgeHost = isAccountForgeKind(input.kind)
      ? "host" in input && input.host !== undefined
        ? input.host
        : FORGE_DEFAULT_HOSTS[input.kind]
      : undefined;
    return yield* writer.withPermits(1)(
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
          const account: AccountRecord = {
            id,
            kind: input.kind,
            label: defaultLabel(input.kind),
            identity: forgeHost === undefined ? {} : { host: forgeHost },
            state: keyed === undefined ? "needs_sign_in" : "ready",
            scope: "fleet",
            enabled: true,
            order: current.reduce((max, candidate) => Math.max(max, candidate.order + 1), 0),
            weight: 1,
            credentialGeneration: keyed === undefined ? 0 : 1,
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
  });

  const update: AccountStore["Service"]["update"] = Effect.fn("AccountStore.update")(function* ({
    id,
    ...patch
  }) {
    return yield* writer.withPermits(1)(
      Effect.gen(function* () {
        const previous = yield* find(id);
        const next: AccountRecord = { ...previous, ...patch };
        if (canonicalJson(next) === canonicalJson(previous)) return previous;
        yield* persisted(
          Effect.gen(function* () {
            yield* share(previous, next);
            if (previous.scope !== next.scope && next.scope === "this_machine") {
              yield* secretSync.withdraw(id, true);
            } else if (
              previous.scope !== next.scope &&
              FLEET_SECRET_ACCOUNT_KINDS[next.kind] !== undefined
            ) {
              yield* secretSync
                .publish(id)
                .pipe(
                  Effect.catch((cause) =>
                    Effect.logError(
                      "Could not share an account's credential with the fleet",
                      cause,
                    ),
                  ),
                );
            }
            yield* saveRecord(next);
            yield* recompute;
          }),
        );
        return next;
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
  )(function* (id) {
    yield* followCredential(id, { replaced: true });
    const account = (yield* SubscriptionRef.get(view)).find((candidate) => candidate.id === id);
    // Sealed for the fleet only where the kind replicates; a this-machine account never leaves.
    if (account?.scope === "fleet" && FLEET_SECRET_ACCOUNT_KINDS[account.kind] !== undefined) {
      yield* secretSync
        .publish(id)
        .pipe(
          Effect.catch((cause) =>
            Effect.logError("Could not share an account's credential with the fleet", cause),
          ),
        );
    }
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
      return {
        kind: account.kind,
        apiKey: Redacted.make(new TextDecoder().decode(stored.value)),
      };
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
