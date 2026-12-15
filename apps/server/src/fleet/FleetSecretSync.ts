/**
 * `fleet.secrets`, after Noli's `secrets_sync`. Recipients: machines that published a key, hold
 * this machine's `fleet.secrets` grant and carry no veto from an authorised signer. The lease is
 * data only here; its holder's refresher acts on it.
 */
import {
  AccountId,
  AccountKind,
  FLEET_MAX_PAGE_OPS,
  FLEET_SECRETS_DOMAIN,
  type FleetOpId,
  type FleetOperation,
  canonicalJson,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Ref from "effect/Ref";
import * as Result from "effect/Result";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import type * as SqlError from "effect/sql/SqlError";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import { accessOnlyForgeCredential } from "../forge/ForgeCredential.ts";
import { decodeCodexCredential, encodeCodexCredential } from "../provider/accountApiKey.ts";
import {
  decodeAntigravityCredential,
  encodeAntigravityCredential,
} from "../provider/antigravitySignIn.ts";
import { decodeClaudeCredential, encodeClaudeCredential } from "../provider/Drivers/ClaudeHome.ts";
import * as ProviderCredentialStore from "../provider/ProviderCredentialStore.ts";
import * as FleetAccounts from "./FleetAccounts.ts";
import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import {
  type FleetExpiredCopy,
  type FleetLease,
  fleetLeaseMayRefresh,
  fleetLeaseOutranks,
  fleetLeaseTakeover,
  initialFleetLease,
} from "./FleetLease.ts";
import * as FleetPolicy from "./FleetPolicy.ts";
import * as FleetSecrets from "./FleetSecrets.ts";
import {
  type FleetSecretValue,
  encodeFleetSecretValue,
  fleetSecretKey,
  fleetSecretValueOf,
} from "./fleetSecretOps.ts";

/** Account kinds whose credentials replicate, and the vault namespace each keeps them in. */
export const FLEET_SECRET_ACCOUNT_KINDS: Partial<Record<AccountKind, string>> = {
  claude: ProviderCredentialStore.CLAUDE_CREDENTIAL_NAMESPACE,
  codex: ProviderCredentialStore.CODEX_CREDENTIAL_NAMESPACE,
  antigravity: ProviderCredentialStore.ANTIGRAVITY_CREDENTIAL_NAMESPACE,
  "claude-api-key": ProviderCredentialStore.CLAUDE_API_KEY_NAMESPACE,
  "codex-api-key": ProviderCredentialStore.CODEX_API_KEY_NAMESPACE,
  "antigravity-api-key": ProviderCredentialStore.ANTIGRAVITY_API_KEY_NAMESPACE,
  "opencode-api-key": ProviderCredentialStore.OPENCODE_API_KEY_NAMESPACE,
  github: ProviderCredentialStore.GITHUB_CREDENTIAL_NAMESPACE,
  gitlab: ProviderCredentialStore.GITLAB_CREDENTIAL_NAMESPACE,
};

/**
 * The record a machine that does not hold the refresh lease keeps: the same sign-in without its
 * refresh token (plan §6.2). Undefined when the bytes are not a sign-in of that kind.
 */
export const accessOnlyFleetCredential = (
  kind: AccountKind,
  credential: Uint8Array,
): Uint8Array | undefined => {
  switch (kind) {
    case "claude": {
      const decoded = decodeClaudeCredential(credential);
      if (decoded === undefined) return undefined;
      const { refreshToken: _refreshToken, ...claudeAiOauth } = decoded.claudeAiOauth;
      return encodeClaudeCredential({ ...decoded, claudeAiOauth });
    }
    case "codex": {
      const auth = decodeCodexCredential(credential);
      // Present and empty: Codex reads a removed refresh token as signed out (S2).
      return auth === undefined
        ? undefined
        : encodeCodexCredential({ ...auth, tokens: { ...auth.tokens, refresh_token: "" } });
    }
    case "antigravity": {
      const data = decodeAntigravityCredential(credential);
      if (data === undefined) return undefined;
      const { refresh_token: _refreshToken, ...token } = data.token;
      return encodeAntigravityCredential({ ...data, token });
    }
    case "github":
    case "gitlab":
      return accessOnlyForgeCredential(credential);
    // An API key has no refresh token: every machine keeps the same key.
    case "claude-api-key":
    case "codex-api-key":
    case "antigravity-api-key":
    case "opencode-api-key":
      return credential.byteLength === 0 ? undefined : credential.slice();
    default:
      return undefined;
  }
};

/** What a pass did to this machine's vault, for the account list and launch material to follow. */
export type FleetSecretChange =
  | { readonly _tag: "Installed"; readonly accountId: AccountId; readonly kind: AccountKind }
  | { readonly _tag: "Removed"; readonly accountId: AccountId }
  | { readonly _tag: "NeedsSignIn"; readonly accountId: AccountId }
  /** Another machine, or this one, now holds the account's refresh lease. */
  | { readonly _tag: "LeaseChanged"; readonly accountId: AccountId };

/** Whether this machine renews an account's sign-in, from its refresh lease. */
export type FleetRefreshRight =
  | { readonly _tag: "Local" }
  | { readonly _tag: "Peer"; readonly holder: string };

export type FleetSecretSyncError =
  | FleetJournal.JournalError
  | ServerSecretStore.SecretStoreError
  | FleetSecrets.FleetSecretInvalidError
  | FleetSecrets.FleetSecretCryptoError;

export class FleetSecretSync extends Context.Service<
  FleetSecretSync,
  {
    readonly changes: Stream.Stream<FleetSecretChange>;
    /** Who holds each account's refresh lease; an account appears once its author publishes. */
    readonly leases: Effect.Effect<ReadonlyMap<AccountId, FleetLease>, SqlError.SqlError>;
    /**
     * Seals the account's vault credential to the current recipients. A no-op, returning false,
     * unless the account is shared with the fleet, its kind replicates and this machine holds its
     * lease (the author does at first). A sign-in made here takes the lease at the next epoch.
     */
    readonly publish: (
      accountId: AccountId,
      options?: { readonly signedIn?: boolean },
    ) => Effect.Effect<boolean, FleetSecretSyncError>;
    /** Ends the current envelope: for good, or kept on this machine alone. */
    readonly withdraw: (
      accountId: AccountId,
      retainLocal: boolean,
    ) => Effect.Effect<void, FleetJournal.JournalError>;
    /** The lease holder found the credential refused: every copy needs a sign-in. */
    readonly reportNeedsSignIn: (
      accountId: AccountId,
    ) => Effect.Effect<void, FleetJournal.JournalError>;
    /** Follows a local `fleet.secrets` grant with this machine's veto on that peer, or lifts it. */
    readonly setGrant: (
      peer: string,
      granted: boolean,
    ) => Effect.Effect<void, FleetJournal.JournalError>;
    /** Applies received operations, opens new envelopes into the vault and re-seals on change. */
    readonly applyReceived: Effect.Effect<number, FleetJournal.JournalError>;
    /**
     * Whether this machine renews the account: it holds the lease, or the account does not
     * replicate (this machine only, withdrawn, no fleet), so it is its own machine's lease.
     */
    readonly refreshRight: (
      accountId: AccountId,
    ) => Effect.Effect<FleetRefreshRight, SqlError.SqlError>;
    /**
     * The full record sealed in the account's current envelope, refresh token included; a machine
     * that does not hold the lease keeps it only in this sealed form. None when this machine is
     * not a recipient or the envelope does not open.
     */
    readonly sealedCredential: (
      accountId: AccountId,
    ) => Effect.Effect<Option.Option<Uint8Array>, SqlError.SqlError>;
    /**
     * Claims the lease from a holder that failed this machine for longer than the lease (§6.2):
     * unreachable, or leaving its copy expired since `expired`. The credential must be this close
     * to expiry; the full record goes into the vault to renew it.
     */
    readonly takeOver: (
      accountId: AccountId,
      input: {
        readonly expiresMs: number;
        readonly unreachableSince: ReadonlyMap<string, number>;
        readonly expired?: FleetExpiredCopy | undefined;
        readonly monotonicMs: number;
      },
    ) => Effect.Effect<boolean, FleetSecretSyncError>;
  }
>()("noli/fleet/FleetSecretSync") {}

// Sealed inside the envelope; it binds the credential to its account and kind.
const SealedCredential = Schema.fromJsonString(
  Schema.Struct({
    accountId: AccountId,
    kind: AccountKind,
    credential: Schema.Uint8ArrayFromBase64,
  }),
);
const encodeSealed = Schema.encodeSync(SealedCredential);
const decodeSealed = Schema.decodeUnknownExit(SealedCredential);
const EnvelopeJson = Schema.fromJsonString(FleetSecrets.FleetSecretEnvelope);
const encodeEnvelopeJson = Schema.encodeSync(EnvelopeJson);
const decodeEnvelopeJson = Schema.decodeUnknownExit(EnvelopeJson);
const isAccountId = Schema.is(AccountId);

// Rows are written only by the journal and this projection after validation.
const parseStored = <A>(text: string): A => JSON.parse(text);

interface Version {
  readonly epoch: number;
  readonly sequence: number;
}

interface Head {
  readonly author: string;
  readonly seq: number;
  readonly envelope: FleetSecrets.FleetSecretEnvelope;
}

interface Withdrawal {
  readonly version: Version;
  readonly retainLocal: boolean;
  readonly id: FleetOpId;
}

/** Noli's `newer`: a higher epoch, then the smaller author, then the same author's later sequence. */
const newer = (version: Version, author: string, old: Version, oldAuthor: string) =>
  version.epoch > old.epoch ||
  (version.epoch === old.epoch &&
    (author < oldAuthor || (author === oldAuthor && version.sequence > old.sequence)));

const observes = (op: FleetOperation, id: FleetOpId) => (op.context[id.author] ?? 0) >= id.seq;

const sameId = (a: FleetOpId, b: FleetOpId) => a.author === b.author && a.seq === b.seq;

const base64 = (bytes: Uint8Array) => Buffer.from(bytes).toString("base64");

const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const journal = yield* FleetJournal.FleetJournal;
  const identity = yield* FleetIdentity.FleetIdentity;
  const policy = yield* FleetPolicy.FleetPolicy;
  const accounts = yield* FleetAccounts.FleetAccounts;
  const secrets = yield* FleetSecrets.FleetSecrets;
  const vault = yield* ServerSecretStore.ServerSecretStore;
  const me = identity.author;
  const publicKey = base64(secrets.publicKey);
  const lock = yield* Semaphore.make(1);
  // A seal that failed (a vault error, a build that could not seal) is tried again once per start.
  const resealedSinceStart = yield* Ref.make(false);
  // Whose sign-ins counted at the last apply, so a machine joining again seals again.
  const lastAuthorised = yield* Ref.make<ReadonlySet<string>>(new Set());
  // Whether this start's signed vetoes were checked against the grants they follow, and the
  // members they were checked for: one joining later, Sign-ins on or off, is checked again.
  const vetoesReconciled = yield* Ref.make(false);
  const reconciledMembers = yield* Ref.make<ReadonlySet<string>>(new Set());
  const changes = yield* PubSub.unbounded<FleetSecretChange>();
  const inVault = Effect.provideService(ServerSecretStore.ServerSecretStore, vault);
  // A head marked done with nothing received (a build that could not open it) is opened again
  // once per start.
  yield* sql`
    UPDATE secret_heads SET installed = 0
    WHERE installed = 1 AND author <> ${me}
      AND account_id NOT IN (SELECT account_id FROM secret_received)
  `;

  const shareable = (authority: FleetJournal.FleetAuthority) =>
    authority.group.startsWith("solo.") || authority.members.size === 0
      ? Effect.succeed(false)
      : journal.signingPaused(authority).pipe(Effect.map((paused) => !paused));

  /**
   * This machine, the members it grants `fleet.secrets` and the machines relayed to it there:
   * whose operations and vetoes count, and whom sign-ins are sealed for.
   */
  const authorisedAuthors = Effect.fnUntraced(function* (authority: FleetJournal.FleetAuthority) {
    const granted = yield* sql<{ readonly peer: string }>`
      SELECT peer FROM domain_grants WHERE domain = ${FLEET_SECRETS_DOMAIN} AND revoked_ms IS NULL
    `;
    const authors = new Set([me]);
    for (const { peer } of granted) {
      const member = authority.members.get(peer);
      if (member !== undefined) authors.add(member.author);
    }
    for (const relayed of authority.relayed?.values() ?? []) {
      if (FleetJournal.relayedIn(relayed, FLEET_SECRETS_DOMAIN)) authors.add(relayed.author);
    }
    return authors;
  });

  /** Each authorised signer keeps its veto until it signs a later grant. */
  const vetoed = Effect.fnUntraced(function* (group: string, authors: ReadonlySet<string>) {
    const rows = yield* sql<{ readonly subject: string; readonly author: string }>`
      SELECT subject, author FROM secret_grants WHERE group_id = ${group} AND granted = 0
    `;
    return new Set(rows.filter((row) => authors.has(row.author)).map((row) => row.subject));
  });

  const recipientsOf = Effect.fnUntraced(function* (authority: FleetJournal.FleetAuthority) {
    const authors = yield* authorisedAuthors(authority);
    const excluded = yield* vetoed(authority.group, authors);
    const keys = yield* sql<{ readonly author: string; readonly public_key: string }>`
      SELECT author, public_key FROM secret_keys WHERE group_id = ${authority.group}
    `;
    const result = new Map<string, Uint8Array>();
    for (const key of keys) {
      if (authors.has(key.author) && !excluded.has(key.author)) {
        result.set(key.author, Buffer.from(key.public_key, "base64"));
      }
    }
    return result;
  });

  const leaseOf = (group: string, accountId: string) =>
    sql<{ readonly lease_json: string }>`
      SELECT lease_json FROM secret_leases WHERE group_id = ${group} AND account_id = ${accountId}
    `.pipe(
      Effect.map((rows) =>
        rows[0] === undefined ? undefined : parseStored<FleetLease>(rows[0].lease_json),
      ),
    );

  const headOf = (group: string, accountId: string) =>
    sql<{ readonly author: string; readonly seq: number; readonly envelope_json: string }>`
      SELECT author, seq, envelope_json FROM secret_heads
      WHERE group_id = ${group} AND account_id = ${accountId}
    `.pipe(
      Effect.map((rows): Head | undefined => {
        const row = rows[0];
        if (row === undefined) return undefined;
        const envelope = decodeEnvelopeJson(row.envelope_json);
        return Exit.isSuccess(envelope)
          ? { author: row.author, seq: row.seq, envelope: envelope.value }
          : undefined;
      }),
    );

  const withdrawalOf = (group: string, accountId: string) =>
    sql<{
      readonly epoch: number;
      readonly sequence: number;
      readonly retain_local: number;
      readonly author: string;
      readonly seq: number;
    }>`
      SELECT epoch, sequence, retain_local, author, seq FROM secret_withdrawals
      WHERE group_id = ${group} AND account_id = ${accountId}
    `.pipe(
      Effect.map((rows): Withdrawal | undefined => {
        const row = rows[0];
        return row === undefined
          ? undefined
          : {
              version: { epoch: row.epoch, sequence: row.sequence },
              retainLocal: row.retain_local === 1,
              id: { author: row.author, seq: row.seq },
            };
      }),
    );

  const reenabledOf = (group: string, accountId: string, withdrawal: FleetOpId) =>
    sql<{ readonly author: string; readonly seq: number }>`
      SELECT author, seq FROM secret_reenabled
      WHERE group_id = ${group} AND account_id = ${accountId}
        AND withdrawal_author = ${withdrawal.author} AND withdrawal_seq = ${withdrawal.seq}
    `.pipe(Effect.map((rows): FleetOpId | undefined => rows[0]));

  /** The account's withdrawal until its author shares it again; the row stays for envelope checks. */
  const activeWithdrawalOf = Effect.fnUntraced(function* (group: string, accountId: string) {
    const barrier = yield* withdrawalOf(group, accountId);
    if (barrier === undefined) return undefined;
    return (yield* reenabledOf(group, accountId, barrier.id)) === undefined ? barrier : undefined;
  });

  const isApplied = (id: FleetOpId) =>
    sql<{ readonly applied: number }>`
      SELECT EXISTS (
        SELECT 1 FROM applied WHERE domain = ${FLEET_SECRETS_DOMAIN} AND author = ${id.author} AND seq = ${id.seq}
      ) AS applied
    `.pipe(Effect.map((rows) => rows[0]?.applied === 1));

  const operationValue = (id: FleetOpId, group: string) =>
    sql<{ readonly key: string; readonly payload_json: string }>`
      SELECT key, payload_json FROM ops
      WHERE author = ${id.author} AND seq = ${id.seq}
        AND group_id = ${group} AND domain = ${FLEET_SECRETS_DOMAIN}
    `.pipe(
      Effect.map((rows) =>
        rows[0] === undefined
          ? undefined
          : fleetSecretValueOf(
              { key: rows[0].key, payload: parseStored(rows[0].payload_json) },
              id.author,
            ),
      ),
    );

  const followsWithdrawal = Effect.fnUntraced(function* (
    op: FleetOperation,
    accountId: string,
    version: Version,
    barrier: Withdrawal,
  ) {
    if (!barrier.retainLocal || version.epoch <= barrier.version.epoch) return false;
    if (!observes(op, barrier.id)) return false;
    const reenabled = yield* reenabledOf(op.group, accountId, barrier.id);
    return reenabled !== undefined && observes(op, reenabled);
  });

  // Runs in the transaction that records the operation's receipt.
  const projectValue = Effect.fnUntraced(function* (op: FleetOperation, value: FleetSecretValue) {
    const group = op.group;
    switch (value.kind) {
      case "key": {
        const key = base64(value.publicKey);
        yield* sql`
          INSERT INTO secret_keys (group_id, author, public_key) VALUES (${group}, ${value.instanceId}, ${key})
          ON CONFLICT (group_id, author) DO UPDATE SET public_key = excluded.public_key
          WHERE public_key <> excluded.public_key
        `;
        return;
      }
      case "lease": {
        const { kind: _, ...lease } = value;
        const old = yield* leaseOf(group, lease.accountId);
        if (old !== undefined && !fleetLeaseOutranks(lease, old)) return;
        yield* sql`
          INSERT INTO secret_leases (group_id, account_id, lease_json)
          VALUES (${group}, ${lease.accountId}, ${canonicalJson(lease)})
          ON CONFLICT (group_id, account_id) DO UPDATE SET lease_json = excluded.lease_json
        `;
        if (isAccountId(lease.accountId)) {
          yield* PubSub.publish(changes, { _tag: "LeaseChanged", accountId: lease.accountId });
        }
        return;
      }
      case "envelope": {
        const { kind: _, ...envelope } = value;
        const barrier = yield* withdrawalOf(group, envelope.accountId);
        if (
          barrier !== undefined &&
          !(yield* followsWithdrawal(op, envelope.accountId, envelope.version, barrier))
        ) {
          return;
        }
        // Only the lease holder seals, under its epoch.
        const lease = yield* leaseOf(group, envelope.accountId);
        if (
          lease === undefined ||
          lease.epoch !== envelope.version.epoch ||
          lease.holder !== envelope.author
        ) {
          return;
        }
        const old = yield* headOf(group, envelope.accountId);
        if (
          old !== undefined &&
          !newer(envelope.version, envelope.author, old.envelope.version, old.envelope.author)
        ) {
          return;
        }
        const installed = op.id.author === me ? 1 : 0;
        yield* sql`
          INSERT INTO secret_heads (group_id, account_id, author, seq, envelope_json, installed)
          VALUES (${group}, ${envelope.accountId}, ${op.id.author}, ${op.id.seq},
            ${encodeEnvelopeJson(envelope)}, ${installed})
          ON CONFLICT (group_id, account_id) DO UPDATE SET author = excluded.author,
            seq = excluded.seq, envelope_json = excluded.envelope_json, installed = excluded.installed
        `;
        yield* sql`
          UPDATE secret_withdrawals SET installed = 1
          WHERE group_id = ${group} AND account_id = ${envelope.accountId} AND installed = 0
        `;
        return;
      }
      case "withdraw": {
        const previous = yield* withdrawalOf(group, value.accountId);
        if (previous !== undefined && sameId(previous.id, op.id)) return;
        if (!observes(op, value.generation)) return;
        const source = yield* operationValue(value.generation, group);
        if (source === undefined) {
          return (yield* isApplied(value.generation))
            ? undefined
            : yield* new FleetJournal.FleetMissingContextError();
        }
        // The envelope's author or one of its recipients may end it.
        if (
          source.kind !== "envelope" ||
          source.accountId !== value.accountId ||
          (value.generation.author !== op.id.author &&
            !source.recipients.some((recipient) => recipient.instanceId === op.id.author))
        ) {
          return;
        }
        const current = yield* headOf(group, value.accountId);
        if (
          current === undefined ||
          !sameId({ author: current.author, seq: current.seq }, value.generation)
        ) {
          return (yield* isApplied(value.generation))
            ? undefined
            : yield* new FleetJournal.FleetMissingContextError();
        }
        if (
          previous !== undefined &&
          (!previous.retainLocal ||
            (value.retainLocal &&
              !newer(value.version, op.id.author, previous.version, previous.id.author)))
        ) {
          return;
        }
        yield* sql`
          INSERT INTO secret_withdrawals (group_id, account_id, epoch, sequence, retain_local, author, seq, installed)
          VALUES (${group}, ${value.accountId}, ${value.version.epoch}, ${value.version.sequence},
            ${value.retainLocal ? 1 : 0}, ${op.id.author}, ${op.id.seq}, 0)
          ON CONFLICT (group_id, account_id) DO UPDATE SET epoch = excluded.epoch,
            sequence = excluded.sequence, retain_local = excluded.retain_local,
            author = excluded.author, seq = excluded.seq, installed = 0
        `;
        yield* sql`DELETE FROM secret_reenabled WHERE group_id = ${group} AND account_id = ${value.accountId}`;
        yield* sql`DELETE FROM secret_heads WHERE group_id = ${group} AND account_id = ${value.accountId}`;
        yield* sql`DELETE FROM secret_status WHERE group_id = ${group} AND account_id = ${value.accountId}`;
        return;
      }
      case "reenable": {
        const reference = value.withdrawal;
        if (reference.author !== op.id.author || !observes(op, reference)) return;
        if (!(yield* isApplied(reference)))
          return yield* new FleetJournal.FleetMissingContextError();
        const barrier = yield* withdrawalOf(group, value.accountId);
        if (barrier === undefined || !barrier.retainLocal || !sameId(barrier.id, reference)) return;
        yield* sql`
          INSERT INTO secret_reenabled (group_id, account_id, withdrawal_author, withdrawal_seq, author, seq)
          VALUES (${group}, ${value.accountId}, ${reference.author}, ${reference.seq}, ${op.id.author}, ${op.id.seq})
          ON CONFLICT (group_id, account_id) DO UPDATE SET withdrawal_author = excluded.withdrawal_author,
            withdrawal_seq = excluded.withdrawal_seq, author = excluded.author, seq = excluded.seq
        `;
        return;
      }
      case "needs_sign_in": {
        const lease = yield* leaseOf(group, value.accountId);
        if (
          lease === undefined ||
          lease.epoch !== value.version.epoch ||
          lease.holder !== value.holder
        ) {
          return;
        }
        const [old] = yield* sql<{
          readonly epoch: number;
          readonly holder: string;
          readonly sequence: number;
        }>`
          SELECT epoch, holder, sequence FROM secret_status
          WHERE group_id = ${group} AND account_id = ${value.accountId}
        `;
        if (
          old !== undefined &&
          !newer(
            value.version,
            value.holder,
            { epoch: old.epoch, sequence: old.sequence },
            old.holder,
          )
        ) {
          return;
        }
        const handled = op.id.author === me ? 1 : 0;
        yield* sql`
          INSERT INTO secret_status (group_id, account_id, epoch, holder, sequence, handled)
          VALUES (${group}, ${value.accountId}, ${value.version.epoch}, ${value.holder},
            ${value.version.sequence}, ${handled})
          ON CONFLICT (group_id, account_id) DO UPDATE SET epoch = excluded.epoch,
            holder = excluded.holder, sequence = excluded.sequence, handled = excluded.handled
        `;
        return;
      }
      case "grant": {
        yield* sql`
          INSERT INTO secret_grants (group_id, subject, author, seq, granted)
          VALUES (${group}, ${value.instanceId}, ${op.id.author}, ${op.id.seq}, ${value.granted ? 1 : 0})
          ON CONFLICT (group_id, subject, author) DO UPDATE SET seq = excluded.seq, granted = excluded.granted
          WHERE excluded.seq > secret_grants.seq
        `;
        return;
      }
    }
  });

  const makeProjection = (
    authority: FleetJournal.FleetAuthority,
  ): FleetJournal.FleetProjection<
    | SqlError.SqlError
    | FleetJournal.FleetInvalidOperationError
    | FleetJournal.FleetUnauthorizedError
    | FleetJournal.FleetMissingContextError
  > =>
    Effect.fnUntraced(function* (op: FleetOperation) {
      const value = fleetSecretValueOf(op, op.id.author);
      if (value === undefined) return yield* new FleetJournal.FleetInvalidOperationError();
      // A vetoed machine's operations wait, unapplied, until the veto is lifted.
      if (op.id.author !== me) {
        const excluded = yield* vetoed(op.group, yield* authorisedAuthors(authority));
        if (excluded.has(op.id.author)) return yield* new FleetJournal.FleetUnauthorizedError();
      }
      yield* projectValue(op, value);
    });

  const append = (authority: FleetJournal.FleetAuthority, value: FleetSecretValue) =>
    journal.append({
      authority,
      domain: FLEET_SECRETS_DOMAIN,
      key: fleetSecretKey(value),
      payload: encodeFleetSecretValue(value),
      project: makeProjection(authority),
    });

  /** Publishes this machine's sealing key in the group once; true when it did now. */
  const ensureKey = Effect.fnUntraced(function* (authority: FleetJournal.FleetAuthority) {
    if (!(yield* shareable(authority))) return false;
    const [row] = yield* sql<{ readonly public_key: string }>`
      SELECT public_key FROM secret_keys WHERE group_id = ${authority.group} AND author = ${me}
    `;
    if (row?.public_key === publicKey) return false;
    yield* append(authority, {
      kind: "key",
      instanceId: me,
      publicKey: secrets.publicKey as typeof FleetSecrets.FleetSealingPublicKey.Type,
    });
    return true;
  });

  const publishLocked = Effect.fnUntraced(function* (accountId: AccountId, signedIn = false) {
    const authority = yield* policy.authority;
    if (!(yield* shareable(authority))) return false;
    // A this-machine account never enters `fleet.accounts`, so it is never sealed.
    const entry = (yield* accounts.snapshot).get(accountId);
    if (
      entry === undefined ||
      entry.tombstone ||
      entry.withdrawnBy !== undefined ||
      entry.fields === undefined
    ) {
      return false;
    }
    const kind = entry.fields.kind;
    const namespace = FLEET_SECRET_ACCOUNT_KINDS[kind];
    if (namespace === undefined) return false;
    const stored = yield* ProviderCredentialStore.readAccountCredential(accountId, namespace).pipe(
      inVault,
    );
    if (Option.isNone(stored)) return false;
    yield* ensureKey(authority);
    const group = authority.group;
    // Logged once the transaction stands, so a rolled-back move is never reported.
    let moved:
      | {
          readonly cause: "sign-in" | "shared again";
          readonly from: string;
          readonly epoch: number;
        }
      | undefined;
    const sealed = yield* sql.withTransaction(
      Effect.gen(function* () {
        const now = yield* Clock.currentTimeMillis;
        const barrier = yield* activeWithdrawalOf(group, accountId);
        if (barrier !== undefined && (!barrier.retainLocal || barrier.id.author !== me)) {
          return false;
        }
        const current = yield* leaseOf(group, accountId);
        let lease = current ?? initialFleetLease(accountId, entry.origin, now);
        if (barrier !== undefined) {
          // Sharing a kept credential again takes an epoch past the withdrawal, once.
          yield* append(authority, { kind: "reenable", accountId, withdrawal: barrier.id });
          lease = {
            ...initialFleetLease(accountId, me, now),
            epoch: Math.max(lease.epoch, barrier.version.epoch) + 1,
          };
          if (current !== undefined && current.holder !== me) {
            moved = { cause: "shared again", from: current.holder, epoch: lease.epoch };
          }
        }
        // The newest sign-in is the one renewed: the holder could not renew it, so the lease moves.
        if (signedIn && lease.holder !== me && lease.epoch < Number.MAX_SAFE_INTEGER) {
          moved = { cause: "sign-in", from: lease.holder, epoch: lease.epoch + 1 };
          lease = { ...lease, holder: me, epoch: lease.epoch + 1, grantedMs: now };
        }
        if (lease.holder !== me) return false;
        if (current === undefined || canonicalJson(current) !== canonicalJson(lease)) {
          yield* append(authority, { kind: "lease", ...lease });
        }
        const recipients = yield* recipientsOf(authority);
        if (recipients.size === 0) return false;
        const head = yield* headOf(group, accountId);
        const envelope = yield* secrets.seal({
          group,
          accountId,
          version: { epoch: lease.epoch, sequence: (head?.envelope.version.sequence ?? 0) + 1 },
          plaintext: FleetSecrets.fleetSecretPlaintext(
            new TextEncoder().encode(encodeSealed({ accountId, kind, credential: stored.value })),
          ),
          recipients,
        });
        yield* append(authority, { kind: "envelope", ...envelope });
        return true;
      }),
    );
    if (moved !== undefined) {
      yield* Effect.logInfo("This machine took over an account's refresh lease", {
        accountId,
        kind,
        ...moved,
      });
    }
    return sealed;
  });

  /** Seals again where the recipients moved, and seals accounts this machine holds but never sealed. */
  const resealLocked = Effect.gen(function* () {
    const authority = yield* policy.authority;
    if (!(yield* shareable(authority))) return false;
    const recipients = [...(yield* recipientsOf(authority)).keys()].sort();
    const heads = yield* sql<{ readonly account_id: string; readonly envelope_json: string }>`
      SELECT account_id, envelope_json FROM secret_heads WHERE group_id = ${authority.group} AND author = ${me}
    `;
    const sealed = new Set<string>();
    const due: Array<AccountId> = [];
    for (const head of heads) {
      sealed.add(head.account_id);
      const envelope = decodeEnvelopeJson(head.envelope_json);
      if (!isAccountId(head.account_id) || Exit.isFailure(envelope)) continue;
      const current = envelope.value.recipients.map((recipient) => recipient.instanceId).sort();
      if (canonicalJson(current) !== canonicalJson(recipients)) due.push(head.account_id);
    }
    const holders = new Map(
      (yield* sql<{ readonly account_id: string; readonly lease_json: string }>`
        SELECT account_id, lease_json FROM secret_leases WHERE group_id = ${authority.group}
      `).map((row) => [row.account_id, parseStored<FleetLease>(row.lease_json).holder]),
    );
    for (const entry of (yield* accounts.snapshot).values()) {
      // Only the lease holder seals; before any lease is known, the machine the account came from.
      if ((holders.get(entry.accountId) ?? entry.origin) !== me || sealed.has(entry.accountId))
        continue;
      if (entry.fields === undefined || FLEET_SECRET_ACCOUNT_KINDS[entry.fields.kind] === undefined)
        continue;
      if ((yield* activeWithdrawalOf(authority.group, entry.accountId)) !== undefined) continue;
      due.push(entry.accountId);
    }
    for (const accountId of due) {
      // One credential that cannot be read or sealed waits for its next change; the rest go on.
      yield* publishLocked(accountId).pipe(
        Effect.catchIf(
          (cause) =>
            ServerSecretStore.isSecretStoreError(cause) ||
            cause._tag === "FleetSecretInvalidError" ||
            cause._tag === "FleetSecretCryptoError",
          (cause) => Effect.logWarning("Could not seal a fleet credential again", cause),
        ),
      );
    }
    return true;
  });

  const dropReceived = Effect.fnUntraced(function* (accountId: AccountId) {
    const [row] = yield* sql<{ readonly namespace: string }>`
      SELECT namespace FROM secret_received WHERE account_id = ${accountId}
    `;
    if (row === undefined) return false;
    yield* ProviderCredentialStore.removeAccountCredential(accountId, row.namespace).pipe(inVault);
    yield* sql`DELETE FROM secret_received WHERE account_id = ${accountId}`;
    yield* PubSub.publish(changes, { _tag: "Removed" as const, accountId });
    return true;
  });

  /** The record sealed in `head`, when this machine opens it and it belongs to the account. */
  const openHead = Effect.fnUntraced(function* (
    group: string,
    accountId: AccountId,
    entry: FleetAccounts.FleetSharedAccount | undefined,
    head: Head,
  ) {
    const opened = yield* Effect.exit(secrets.open(group, head.envelope));
    if (Exit.isFailure(opened)) {
      yield* Effect.logWarning("A received fleet credential did not open");
      return undefined;
    }
    const sealed = decodeSealed(new TextDecoder().decode(opened.value));
    if (Exit.isFailure(sealed)) return undefined;
    const { kind, credential } = sealed.value;
    const namespace = FLEET_SECRET_ACCOUNT_KINDS[kind];
    if (
      sealed.value.accountId !== accountId ||
      namespace === undefined ||
      (entry?.fields !== undefined && entry.fields.kind !== kind)
    ) {
      return undefined;
    }
    return { kind, namespace, credential };
  });

  const openInto = Effect.fnUntraced(function* (
    group: string,
    accountId: AccountId,
    entry: FleetAccounts.FleetSharedAccount | undefined,
    head: Head,
  ) {
    const opened = yield* openHead(group, accountId, entry, head);
    if (opened === undefined) return false;
    const { kind, namespace, credential } = opened;
    // Only the lease holder keeps the refresh token; the others launch with access only.
    const holder = (yield* leaseOf(group, accountId))?.holder === me;
    const kept = holder ? credential : accessOnlyFleetCredential(kind, credential);
    if (kept === undefined) {
      credential.fill(0);
      return false;
    }
    yield* ProviderCredentialStore.saveAccountCredential(accountId, namespace, kept).pipe(inVault);
    credential.fill(0);
    yield* sql`
      INSERT INTO secret_received (account_id, namespace, author, seq)
      VALUES (${accountId}, ${namespace}, ${head.author}, ${head.seq})
      ON CONFLICT (account_id) DO UPDATE SET namespace = excluded.namespace,
        author = excluded.author, seq = excluded.seq
    `;
    yield* PubSub.publish(changes, { _tag: "Installed" as const, accountId, kind });
    return true;
  });

  // The vault write lands before the head is marked, so a crash between them installs it again.
  const installPending = Effect.gen(function* () {
    const authority = yield* policy.authority;
    const group = authority.group;
    const shared = yield* accounts.snapshot;
    const removedHere = (entry: FleetAccounts.FleetSharedAccount | undefined) =>
      entry !== undefined &&
      (entry.tombstone || (entry.withdrawnBy !== undefined && entry.withdrawnBy !== me));

    const heads = yield* NodeSqliteClient.readOnly(
      sql<{ readonly account_id: string; readonly author: string; readonly seq: number }>`
        SELECT account_id, author, seq FROM secret_heads WHERE group_id = ${group} AND installed = 0
      `,
    );
    for (const row of heads) {
      if (!isAccountId(row.account_id)) continue;
      const accountId = row.account_id;
      yield* Effect.gen(function* () {
        const head = yield* headOf(group, accountId);
        if (head === undefined || head.author !== row.author || head.seq !== row.seq) return;
        const entry = shared.get(accountId);
        const recipient = head.envelope.recipients.some((r) => r.instanceId === me);
        if (!recipient || removedHere(entry) || !(yield* openInto(group, accountId, entry, head))) {
          yield* dropReceived(accountId);
        }
        yield* sql`
          UPDATE secret_heads SET installed = 1
          WHERE group_id = ${group} AND account_id = ${accountId}
            AND author = ${head.author} AND seq = ${head.seq}
        `;
      }).pipe(
        Effect.catch((cause) => Effect.logWarning("Could not install a fleet credential", cause)),
      );
    }

    const withdrawals = yield* NodeSqliteClient.readOnly(
      sql<{ readonly account_id: string; readonly author: string; readonly retain_local: number }>`
        SELECT account_id, author, retain_local FROM secret_withdrawals
        WHERE group_id = ${group} AND installed = 0
      `,
    );
    for (const row of withdrawals) {
      if (!isAccountId(row.account_id)) continue;
      const accountId = row.account_id;
      yield* Effect.gen(function* () {
        if (row.retain_local === 0 || row.author !== me) yield* dropReceived(accountId);
        yield* sql`
          UPDATE secret_withdrawals SET installed = 1
          WHERE group_id = ${group} AND account_id = ${accountId} AND author = ${row.author}
        `;
      }).pipe(
        Effect.catch((cause) => Effect.logWarning("Could not withdraw a fleet credential", cause)),
      );
    }

    const statuses = yield* NodeSqliteClient.readOnly(
      sql<{ readonly account_id: string }>`
        SELECT account_id FROM secret_status WHERE group_id = ${group} AND handled = 0
      `,
    );
    for (const row of statuses) {
      if (!isAccountId(row.account_id)) continue;
      yield* PubSub.publish(changes, { _tag: "NeedsSignIn" as const, accountId: row.account_id });
      yield* sql`
        UPDATE secret_status SET handled = 1 WHERE group_id = ${group} AND account_id = ${row.account_id}
      `;
    }

    // Removed in `fleet.accounts`: the received copy goes, which `fleet.secrets` alone cannot see.
    const received = yield* NodeSqliteClient.readOnly(
      sql<{ readonly account_id: string }>`SELECT account_id FROM secret_received`,
    );
    for (const row of received) {
      if (!isAccountId(row.account_id) || !removedHere(shared.get(row.account_id))) continue;
      yield* dropReceived(row.account_id).pipe(
        Effect.catch((cause) =>
          Effect.logWarning("Could not remove a withdrawn fleet credential", cause),
        ),
      );
    }
  });

  const applyLocked = Effect.gen(function* () {
    const authority = yield* policy.authority;
    const project = makeProjection(authority);
    let total = 0;
    while (true) {
      let progress = 0;
      let after: FleetOpId | undefined;
      while (true) {
        const ids = yield* journal.ready({
          authority,
          domain: FLEET_SECRETS_DOMAIN,
          limit: FLEET_MAX_PAGE_OPS,
          ...(after === undefined ? {} : { after }),
        });
        if (ids.length === 0) break;
        for (const id of ids) {
          const result = yield* Effect.result(journal.apply({ authority, id, project }));
          if (Result.isSuccess(result)) {
            if (result.success) progress += 1;
            continue;
          }
          // Deferred: a predecessor it names is still pending, or its author is vetoed.
          const tag = result.failure._tag;
          if (tag === "FleetMissingContextError" || tag === "FleetUnauthorizedError") continue;
          return yield* result.failure;
        }
        after = ids.at(-1);
      }
      if (progress === 0) break;
      total += progress;
    }
    return total;
  });

  const applyReceived: FleetSecretSync["Service"]["applyReceived"] = lock
    .withPermits(1)(
      Effect.gen(function* () {
        const total = yield* applyLocked;
        const authority = yield* policy.authority;
        const keyed = yield* ensureKey(authority);
        // A machine relayed here again holds a key applied long ago, so no operation marks it.
        // One that left is not sealed out at once, as before relaying: it already holds what it
        // was sealed, and a peer that drops for a moment must not reseal every account twice.
        const authorised = yield* authorisedAuthors(authority);
        const previous = yield* Ref.getAndSet(lastAuthorised, authorised);
        const joined = [...authorised].some((author) => !previous.has(author));
        if (total > 0 || keyed || joined || !(yield* Ref.get(resealedSinceStart))) {
          if (yield* resealLocked) yield* Ref.set(resealedSinceStart, true);
        }
        // Again whenever a member joins: one paired anew may carry a veto from before, or need
        // one its refused Sign-ins call for.
        const members = new Set([...authority.members.values()].map((member) => member.author));
        const previousMembers = yield* Ref.get(reconciledMembers);
        const memberJoined = [...members].some((author) => !previousMembers.has(author));
        if (!(yield* Ref.get(vetoesReconciled)) || joined || memberJoined) {
          // Pending until it settles, so a pass that fails or must wait is tried again.
          yield* Ref.set(vetoesReconciled, false);
          if (yield* reconcileVetoesLocked) {
            yield* Ref.set(vetoesReconciled, true);
            yield* Ref.set(reconciledMembers, members);
          }
        }
        yield* installPending;
        return total;
      }),
    )
    .pipe(Effect.withSpan("FleetSecretSync.applyReceived"));

  const publish: FleetSecretSync["Service"]["publish"] = Effect.fn("FleetSecretSync.publish")(
    function* (accountId, options) {
      return yield* lock.withPermits(1)(publishLocked(accountId, options?.signedIn === true));
    },
  );

  const withdraw: FleetSecretSync["Service"]["withdraw"] = Effect.fn("FleetSecretSync.withdraw")(
    function* (accountId, retainLocal) {
      yield* lock.withPermits(1)(
        Effect.gen(function* () {
          const authority = yield* policy.authority;
          if (!(yield* shareable(authority))) return;
          const head = yield* headOf(authority.group, accountId);
          // Never sealed, or already withdrawn: nothing in the fleet to end.
          if (head === undefined) return;
          yield* append(authority, {
            kind: "withdraw",
            accountId,
            version: head.envelope.version,
            generation: { author: head.author, seq: head.seq },
            retainLocal,
          });
        }),
      );
    },
  );

  const reportNeedsSignIn: FleetSecretSync["Service"]["reportNeedsSignIn"] = Effect.fn(
    "FleetSecretSync.reportNeedsSignIn",
  )(function* (accountId) {
    yield* lock.withPermits(1)(
      Effect.gen(function* () {
        const authority = yield* policy.authority;
        if (!(yield* shareable(authority))) return;
        const lease = yield* leaseOf(authority.group, accountId);
        const head = yield* headOf(authority.group, accountId);
        if (lease?.holder !== me || head === undefined) return;
        yield* append(authority, {
          kind: "needs_sign_in",
          accountId,
          version: head.envelope.version,
          holder: me,
        });
      }),
    );
  });

  /** Signs the veto or its lift where it changed; false when signing must wait. */
  const setGrantLocked = Effect.fnUntraced(function* (peer: string, granted: boolean) {
    const authority = yield* policy.authority;
    const member = authority.members.get(peer);
    if (member === undefined || !(yield* shareable(authority))) return false;
    const key = `grant.${member.author}`;
    // The latest this machine signed, applied or not, so a restart never signs it twice.
    const [last] = yield* sql<{ readonly payload_json: string }>`
      SELECT payload_json FROM ops
      WHERE domain = ${FLEET_SECRETS_DOMAIN} AND author = ${me}
        AND group_id = ${authority.group} AND key = ${key}
      ORDER BY seq DESC LIMIT 1
    `;
    const previous =
      last === undefined
        ? undefined
        : parseStored<{ readonly granted: boolean }>(last.payload_json).granted;
    // Without an earlier veto a grant changes nothing anywhere.
    if (previous === granted || (previous === undefined && granted)) return true;
    yield* append(authority, { kind: "grant", instanceId: member.author, granted });
    yield* resealLocked;
    return true;
  });

  const setGrant: FleetSecretSync["Service"]["setGrant"] = Effect.fn("FleetSecretSync.setGrant")(
    function* (peer, granted) {
      yield* lock.withPermits(1)(setGrantLocked(peer, granted));
    },
  );

  /**
   * Brings each signed veto in line with the machine's explicit sign-ins choice, as grants made
   * per transport could leave one behind. A machine nobody chose for is left alone: a missing row
   * never signs anything. False while signing must wait.
   */
  const reconcileVetoesLocked = Effect.gen(function* () {
    const authority = yield* policy.authority;
    if (!(yield* shareable(authority))) return false;
    const transports = [...authority.members.keys()];
    if (transports.length === 0) return true;
    const choices = yield* sql<{ readonly peer: string; readonly granted: number }>`
      SELECT peer, revoked_ms IS NULL AS granted FROM domain_grants
      WHERE domain = ${FLEET_SECRETS_DOMAIN} AND peer IN ${sql.in(transports)}
    `;
    let settled = true;
    for (const choice of choices) {
      if (!(yield* setGrantLocked(choice.peer, choice.granted === 1))) settled = false;
    }
    return settled;
  });

  const leases: FleetSecretSync["Service"]["leases"] = Effect.gen(function* () {
    const authority = yield* policy.authority;
    const rows = yield* NodeSqliteClient.readOnly(
      sql<{ readonly account_id: string; readonly lease_json: string }>`
        SELECT account_id, lease_json FROM secret_leases WHERE group_id = ${authority.group}
      `,
    );
    const result = new Map<AccountId, FleetLease>();
    for (const row of rows) {
      if (isAccountId(row.account_id)) result.set(row.account_id, parseStored(row.lease_json));
    }
    return result as ReadonlyMap<AccountId, FleetLease>;
  }).pipe(Effect.withSpan("FleetSecretSync.leases"));

  /** The account's fleet entry while its credential replicates; undefined once it does not. */
  const replicatedEntry = Effect.fnUntraced(function* (accountId: AccountId) {
    const entry = (yield* accounts.snapshot).get(accountId);
    return entry === undefined ||
      entry.tombstone ||
      entry.withdrawnBy !== undefined ||
      entry.fields === undefined ||
      FLEET_SECRET_ACCOUNT_KINDS[entry.fields.kind] === undefined
      ? undefined
      : entry;
  });

  const refreshRight: FleetSecretSync["Service"]["refreshRight"] = Effect.fn(
    "FleetSecretSync.refreshRight",
  )(function* (accountId) {
    const authority = yield* policy.authority;
    const local = { _tag: "Local" } as const;
    if (authority.group.startsWith("solo.") || authority.members.size === 0) return local;
    // A withdrawn account is kept on this machine alone, which releases its lease here.
    const entry = yield* replicatedEntry(accountId);
    if (entry === undefined) return local;
    const lease = yield* NodeSqliteClient.readOnly(leaseOf(authority.group, accountId));
    const book = {
      leases: new Map(lease === undefined ? [] : [[accountId as string, lease]]),
      unreachableSince: new Map<string, number>(),
    };
    return fleetLeaseMayRefresh(book, { accountId, local: me, origin: entry.origin })
      ? local
      : ({ _tag: "Peer", holder: lease?.holder ?? entry.origin } as const);
  });

  const sealedCredential: FleetSecretSync["Service"]["sealedCredential"] = Effect.fn(
    "FleetSecretSync.sealedCredential",
  )(function* (accountId) {
    const authority = yield* policy.authority;
    const head = yield* NodeSqliteClient.readOnly(headOf(authority.group, accountId));
    if (head === undefined) return Option.none();
    const entry = (yield* accounts.snapshot).get(accountId);
    const opened = yield* openHead(authority.group, accountId, entry, head);
    return Option.fromUndefinedOr(opened?.credential);
  });

  const takeOver: FleetSecretSync["Service"]["takeOver"] = Effect.fn("FleetSecretSync.takeOver")(
    function* (accountId, input) {
      return yield* lock.withPermits(1)(
        Effect.gen(function* () {
          const authority = yield* policy.authority;
          if (!(yield* shareable(authority))) return false;
          const group = authority.group;
          const entry = yield* replicatedEntry(accountId);
          const lease = yield* leaseOf(group, accountId);
          const head = yield* headOf(group, accountId);
          if (entry === undefined || lease === undefined || head === undefined) return false;
          // A holder relayed here is never exchanged with, so it would always look unreachable.
          // The paired machine between takes over if it fails; this one follows that machine.
          if (![...authority.members.values()].some((member) => member.author === lease.holder)) {
            return false;
          }
          const claim = fleetLeaseTakeover(
            {
              leases: new Map([[accountId as string, lease]]),
              unreachableSince: input.unreachableSince,
            },
            {
              accountId,
              local: me,
              expiresMs: input.expiresMs,
              now: yield* Clock.currentTimeMillis,
              monotonicMs: input.monotonicMs,
              expired: input.expired,
            },
          );
          if (claim === undefined) return false;
          const opened = yield* openHead(group, accountId, entry, head);
          if (opened === undefined) return false;
          const { kind, namespace, credential } = opened;
          // The full record lands first: a lease without it could not renew anything.
          yield* ProviderCredentialStore.saveAccountCredential(
            accountId,
            namespace,
            credential,
          ).pipe(inVault);
          yield* append(authority, { kind: "lease", ...claim }).pipe(
            Effect.onError(() => {
              const stripped = accessOnlyFleetCredential(kind, credential);
              return stripped === undefined
                ? Effect.void
                : ProviderCredentialStore.saveAccountCredential(
                    accountId,
                    namespace,
                    stripped,
                  ).pipe(inVault, Effect.ignore);
            }),
            Effect.ensuring(Effect.sync(() => credential.fill(0))),
          );
          yield* Effect.logInfo("This machine took over an account's refresh lease", {
            accountId,
            kind,
            cause: "takeover",
            from: lease.holder,
            epoch: claim.epoch,
          });
          return true;
        }),
      );
    },
  );

  return FleetSecretSync.of({
    changes: Stream.fromPubSub(changes),
    leases,
    publish,
    withdraw,
    reportNeedsSignIn,
    setGrant,
    applyReceived,
    refreshRight,
    sealedCredential,
    takeOver,
  });
});

export const layer = Layer.effect(FleetSecretSync, make);
