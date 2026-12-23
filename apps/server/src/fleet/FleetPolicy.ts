import {
  DEFAULT_SERVER_SETTINGS,
  FLEET_ACTIVE_DOMAINS,
  FLEET_MAX_PAGE_OPS,
  FLEET_MEMBERS_DOMAIN,
  FLEET_POLICY_DOMAIN,
  type FleetDesiredValue,
  type FleetPortableClientSetting,
  FleetDesiredValue as FleetDesiredValueSchema,
  type FleetDomain,
  type FleetGatedCapability,
  FleetPolicyValue,
  type FleetOpId,
  type FleetOperation,
  type FleetPolicyConflict,
  FleetRpcError,
  type ServerSettings,
  canonicalJson,
  decodeFleetPolicyValue,
  fleetOperationCapabilities,
  withIdleCompaction,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import type * as SqlError from "effect/sql/SqlError";
import * as Stream from "effect/Stream";

import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import {
  LOCAL_PART_POLICY_FIELDS,
  PORTABLE_POLICY_FIELDS,
  clientPolicyJson,
  clientSettingOfField,
  decodePolicySetting,
  encodeClientPolicySetting,
  encodePolicyPointer,
  encodePolicySetting,
  overlayLocalParts,
  policyFieldClass,
  policyScopeSettings,
  withHiddenMcpServers,
} from "./policyFields.ts";
import { excludedFields, targetsDesired, targetsField } from "./policyTargets.ts";

/** The replicated layers: per field, the value this machine's fleet and machine heads agree on. */
export interface FleetPolicySnapshot {
  readonly fleet: ReadonlyMap<string, FleetDesiredValue>;
  readonly machine: ReadonlyMap<string, FleetDesiredValue>;
  /** Fields whose agreed target set leaves this machine out, so the fleet layer skips them. */
  readonly excluded: ReadonlySet<string>;
}

export const EMPTY_POLICY_SNAPSHOT: FleetPolicySnapshot = {
  fleet: new Map(),
  machine: new Map(),
  excluded: new Set(),
};

/** `fromSettings` marks a change the settings service made and already published. */
export interface FleetPolicyChange {
  readonly snapshot: FleetPolicySnapshot;
  readonly fromSettings: boolean;
}

export type FleetPolicyScope = "fleet" | "machine";

/**
 * Settings as this machine uses them: settings.json, then the fleet profile unless its target set
 * leaves this machine out, then this machine's profile. Local-only settings stay the file's; an
 * unknown field waits. A model selection applies as it is: instance ids name the same account
 * on every machine.
 */
export const applyPolicySnapshot = (
  settings: ServerSettings,
  snapshot: FleetPolicySnapshot,
): ServerSettings => {
  if (snapshot.fleet.size === 0 && snapshot.machine.size === 0) return settings;
  const result: Record<string, unknown> = { ...settings };
  const defaults: Record<string, unknown> = DEFAULT_SERVER_SETTINGS;
  for (const layer of [snapshot.fleet, snapshot.machine]) {
    for (const [field, desired] of layer) {
      if (desired.mode === "inherit") continue;
      if (layer === snapshot.fleet && snapshot.excluded.has(field)) continue;
      if (policyFieldClass(field) !== "portable") continue;
      const name = field.slice(1);
      if (desired.mode === "default") {
        if (defaults[name] === undefined) delete result[name];
        else result[name] = defaults[name];
      } else {
        const decoded = decodePolicySetting(field, desired.value);
        if (decoded !== undefined) result[name] = decoded.value;
      }
      if (LOCAL_PART_POLICY_FIELDS.has(name)) {
        result[name] = overlayLocalParts(name, settings, result[name]);
      }
    }
  }
  const overlaid = result as ServerSettings;
  // Shipped clients read the legacy switch the server derives from `idleCompaction`.
  return overlaid.idleCompaction === undefined ||
    overlaid.idleCompaction === settings.idleCompaction
    ? overlaid
    : withIdleCompaction(overlaid, overlaid.idleCompaction);
};

// Encoded forms are compared, so a value that decodes to new objects still counts as unchanged.
const changedPortableFields = (before: ServerSettings, after: ServerSettings) => {
  const changed: Array<{ readonly field: string; readonly value: unknown }> = [];
  const beforeRecord: Record<string, unknown> = before;
  const afterRecord: Record<string, unknown> = after;
  for (const name of PORTABLE_POLICY_FIELDS) {
    const field = `/${name}`;
    const next = afterRecord[name];
    if (
      JSON.stringify(encodePolicySetting(field, beforeRecord[name])) !==
      JSON.stringify(encodePolicySetting(field, next))
    ) {
      changed.push({ field, value: next });
    }
  }
  return changed;
};

const withStoredPortableFields = (
  after: ServerSettings,
  stored: ServerSettings,
): ServerSettings => {
  const result: Record<string, unknown> = { ...after };
  const storedRecord: Record<string, unknown> = stored;
  for (const name of PORTABLE_POLICY_FIELDS) {
    // Their secrets are stored per entry in settings.json; the journal never holds them.
    if (LOCAL_PART_POLICY_FIELDS.has(name)) continue;
    if (storedRecord[name] === undefined) delete result[name];
    else result[name] = storedRecord[name];
  }
  return result as ServerSettings;
};

const decodeDesiredJson = Schema.decodeUnknownExit(Schema.fromJsonString(FleetDesiredValueSchema));
const decodePolicyValueJson = Schema.decodeUnknownExit(Schema.fromJsonString(FleetPolicyValue), {
  onExcessProperty: "error",
});

const desiredOf = (op: FleetOperation): FleetDesiredValue | undefined => {
  const value = decodeFleetPolicyValue(op.payload);
  return Exit.isSuccess(value) ? value.value.desired : undefined;
};

const profileOf = (op: FleetOperation): string | undefined => {
  const value = decodeFleetPolicyValue(op.payload);
  return Exit.isSuccess(value) ? value.value.profile : undefined;
};

/**
 * The client settings this machine's clients apply, as their JSON values: the fleet's unless its
 * target set leaves this machine out, then this machine's own. No value means the default.
 */
export const appliedClientSettings = (
  snapshot: FleetPolicySnapshot,
): Array<{ readonly setting: string; readonly value?: Schema.Json }> => {
  const applied = new Map<string, FleetDesiredValue>();
  for (const [field, desired] of snapshot.fleet) {
    if (desired.mode === "inherit" || snapshot.excluded.has(field)) continue;
    if (policyFieldClass(field) === "client") applied.set(field, desired);
  }
  for (const [field, desired] of snapshot.machine) {
    if (desired.mode !== "inherit" && policyFieldClass(field) === "client") {
      applied.set(field, desired);
    }
  }
  return [...applied]
    .flatMap(([field, desired]) => {
      const setting = clientSettingOfField(field);
      if (setting === undefined) return [];
      if (desired.mode !== "set") return [{ setting }];
      const json = clientPolicyJson(setting, desired.value);
      return json === undefined ? [] : [{ setting, value: json.value as Schema.Json }];
    })
    .sort((a, b) => a.setting.localeCompare(b.setting));
};

const asFleetRpcError = (
  error: FleetJournal.JournalError | FleetRpcError | SqlError.SqlError,
): FleetRpcError =>
  error._tag === "FleetRpcError"
    ? error
    : new FleetRpcError({
        reason:
          error._tag === "SqlError"
            ? "storage"
            : error._tag === "FleetRecoveringError"
              ? "recovering"
              : error._tag === "FleetUnauthorizedError"
                ? "not_member"
                : "invalid",
      });

export class FleetPolicy extends Context.Service<
  FleetPolicy,
  {
    readonly snapshot: Effect.Effect<FleetPolicySnapshot>;
    readonly changes: Stream.Stream<FleetPolicyChange>;
    /** The group and members journal calls use; solo until `join`. */
    readonly authority: Effect.Effect<FleetJournal.FleetAuthority>;
    /** One replicated edit; `machine` targets only this machine. */
    readonly edit: (input: {
      readonly field: string;
      readonly desired: FleetDesiredValue;
      readonly scope: FleetPolicyScope;
    }) => Effect.Effect<void, FleetJournal.JournalError | FleetRpcError>;
    /**
     * Appends the portable fields a settings write changed, each to the profile it shows from,
     * and returns the write with those fields as settings.json stores them.
     */
    readonly recordSettingsEdit: (input: {
      readonly before: ServerSettings;
      readonly after: ServerSettings;
      readonly stored: ServerSettings;
      /**
       * Where the edit goes when the user chose: `machine` keeps it on this machine, `fleet`
       * gives it to every machine and to this one. Absent: wherever the field is set now.
       */
      readonly scope?: "machine" | "fleet";
      /**
       * The settings the edit names. With a scope each is placed even when this machine already
       * shows that value (its own value can match what every machine should get).
       */
      readonly requested?: ReadonlyArray<string>;
    }) => Effect.Effect<ServerSettings, FleetJournal.JournalError>;
    /** Fields whose heads disagree, for the fleet and this machine's profile. */
    readonly conflicts: Effect.Effect<ReadonlyArray<FleetPolicyConflict>, SqlError.SqlError>;
    /** Signs the chosen candidate again; its context covers every head, so the conflict ends. */
    readonly resolveConflict: (input: {
      readonly profile: string;
      readonly field: string;
      readonly choice: FleetOpId;
    }) => Effect.Effect<void, FleetJournal.JournalError | FleetRpcError>;
    /** Applies received operations and publishes the snapshot if it changed. */
    readonly applyReceived: Effect.Effect<number, FleetJournal.JournalError>;
    /** Enters a fleet group and republishes this machine's solo choices there. */
    readonly join: (input: {
      readonly group: string;
      readonly members: ReadonlyMap<string, FleetJournal.FleetMember>;
      readonly relayed?: ReadonlyMap<string, FleetJournal.FleetRelayedMember>;
    }) => Effect.Effect<void, FleetJournal.JournalError>;
    /** Keeps a replicated setting for this machine, at the value `shown` has, or returns it to the fleet. */
    readonly setScope: (input: {
      readonly setting: string;
      readonly scope: FleetPolicyScope;
      readonly shown: ServerSettings;
    }) => Effect.Effect<void, FleetJournal.JournalError>;
    /**
     * The machines, by fleet author, that skip the fleet's value for `setting` and keep their
     * own; none means every machine, including machines that pair later.
     */
    readonly setTargets: (input: {
      readonly setting: string;
      readonly except: ReadonlyArray<string>;
    }) => Effect.Effect<void, FleetRpcError>;
    /**
     * Client settings a client shared, each to the profile it shows from, as `recordSettingsEdit`
     * routes them; a value already in effect there is not signed again.
     */
    readonly setClientSettings: (
      edits: ReadonlyArray<{
        readonly setting: FleetPortableClientSetting;
        readonly value?: Schema.Json;
      }>,
    ) => Effect.Effect<void, FleetRpcError>;
    /** Per replicated setting, the machines that keep their own value, this one included. */
    readonly overrides: Effect.Effect<
      ReadonlyArray<{ readonly setting: string; readonly machines: ReadonlyArray<string> }>,
      SqlError.SqlError
    >;
    /** Records what a peer's capability probe advertised, replacing its earlier record. */
    readonly advertise: (transport: string, gated: ReadonlyArray<string>) => Effect.Effect<void>;
    /**
     * Whether every member holding `domain` (policy by default) advertised `capability`, and every
     * machine relayed there whose statement arrived. One whose statement has not arrived predates
     * relaying or will name it soon; an older machine never accepts a relayed author's operations.
     */
    readonly supports: (
      capability: FleetGatedCapability,
      domain?: FleetDomain,
    ) => Effect.Effect<boolean, SqlError.SqlError>;
    /** Which gated policy paths this machine may author now. */
    readonly capabilities: Effect.Effect<
      { readonly targets: boolean; readonly client: boolean },
      SqlError.SqlError
    >;
  }
>()("noli/fleet/FleetPolicy") {}

// Solo operations sign before any pairing and are never offered to peers.
const soloGroup = (author: string) => `solo.${author}`;

const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const journal = yield* FleetJournal.FleetJournal;
  const identity = yield* FleetIdentity.FleetIdentity;
  const machineProfile = `machine:${identity.author}`;
  const solo = soloGroup(identity.author);
  // Membership and journal writes change together; the settings service takes its lock first.
  const lock = yield* Semaphore.make(1);

  const [storedGroup] = yield* NodeSqliteClient.readOnly(
    sql<{ readonly value: string }>`SELECT value FROM fleet_state WHERE key = 'group'`,
  );
  const membership = yield* Ref.make<FleetJournal.FleetAuthority>({
    group: storedGroup?.value ?? solo,
    members: new Map(),
  });

  // What each peer's latest capability probe advertised; peers probe again after every restart.
  const advertised = new Map<string, ReadonlySet<string>>();

  const supports: FleetPolicy["Service"]["supports"] = Effect.fn("FleetPolicy.supports")(function* (
    capability,
    domain = FLEET_POLICY_DOMAIN,
  ) {
    const authority = yield* Ref.get(membership);
    if (authority.members.size === 0) return true;
    const stored = new Map(
      (yield* journal.grants).map((grant) => [`${grant.peer}\u0000${grant.domain}`, grant.granted]),
    );
    const grants = (transport: string, held: FleetDomain) =>
      stored.get(`${transport}\u0000${held}`) ??
      FleetJournal.DEFAULT_GRANTED_DOMAINS.includes(held);
    for (const transport of authority.members.keys()) {
      // `fleet.members` has no switch of its own: it goes wherever any domain is shared.
      const granted =
        domain === FLEET_MEMBERS_DOMAIN
          ? FLEET_ACTIVE_DOMAINS.some((held) => grants(transport, held))
          : grants(transport, domain);
      if (granted && advertised.get(transport)?.has(capability) !== true) return false;
    }
    for (const relayed of authority.relayed?.values() ?? []) {
      if (!FleetJournal.relayedIn(relayed, domain)) continue;
      // A relayed machine already holds statements before its own arrives, so until then it may
      // be one that cannot read the field. One from before relaying never sends one, and keeps
      // such a field off statements while it is relayed.
      if (relayed.capabilities === undefined) {
        if (domain === FLEET_MEMBERS_DOMAIN) return false;
        continue;
      }
      if (!relayed.capabilities.has(capability)) return false;
    }
    return true;
  });

  const missingCapability = Effect.fnUntraced(function* (field: string) {
    for (const capability of fleetOperationCapabilities({
      domain: FLEET_POLICY_DOMAIN,
      key: field,
      payload: null,
    })) {
      if (!(yield* supports(capability))) return capability;
    }
    return undefined;
  });

  const requireCapabilities = Effect.fnUntraced(function* (field: string) {
    const capability = yield* missingCapability(field);
    if (capability !== undefined) {
      return yield* new FleetRpcError({ reason: "invalid", capability });
    }
  });

  const loadSnapshot = NodeSqliteClient.readOnly(
    sql<{ readonly profile: string; readonly field: string; readonly desired_json: string }>`
      SELECT profile, field, desired_json FROM policy_snapshot
      WHERE profile IN ('fleet', ${machineProfile})
    `,
  ).pipe(
    Effect.map((rows): FleetPolicySnapshot => {
      const fleet = new Map<string, FleetDesiredValue>();
      const machine = new Map<string, FleetDesiredValue>();
      for (const row of rows) {
        const desired = decodeDesiredJson(row.desired_json);
        if (Exit.isFailure(desired)) continue;
        (row.profile === "fleet" ? fleet : machine).set(row.field, desired.value);
      }
      return { fleet, machine, excluded: excludedFields(fleet, identity.author) };
    }),
  );

  const snapshotRef = yield* Ref.make(yield* loadSnapshot);
  const changesPubSub = yield* PubSub.unbounded<FleetPolicyChange>();

  const refresh = Effect.fnUntraced(function* (fromSettings: boolean) {
    const snapshot = yield* loadSnapshot;
    yield* Ref.set(snapshotRef, snapshot);
    yield* PubSub.publish(changesPubSub, { snapshot, fromSettings });
  });

  // Runs inside the transaction that records the operation's receipt.
  const recompute = Effect.fnUntraced(function* (profile: string, field: string) {
    const rows = yield* sql<{ readonly payload_json: string }>`
      SELECT o.payload_json FROM policy_heads h JOIN ops o ON o.author = h.author AND o.seq = h.seq
      WHERE h.profile = ${profile} AND h.key = ${field}
    `;
    const values = new Set<string>();
    for (const row of rows) {
      const value = decodePolicyValueJson(row.payload_json);
      if (Exit.isSuccess(value)) values.add(canonicalJson(value.value.desired));
    }
    // Heads that disagree leave the lower layer in effect; the conflict stays visible.
    const [agreed] = values.size === 1 ? [...values] : [];
    if (agreed === undefined) {
      yield* sql`DELETE FROM policy_snapshot WHERE profile = ${profile} AND field = ${field}`;
      return;
    }
    yield* sql`
      INSERT INTO policy_snapshot (profile, field, desired_json) VALUES (${profile}, ${field}, ${agreed})
      ON CONFLICT (profile, field) DO UPDATE SET desired_json = excluded.desired_json
      WHERE desired_json <> excluded.desired_json
    `;
  });

  const project = (op: FleetOperation) => {
    const profile = profileOf(op);
    return profile === "fleet" || profile === machineProfile
      ? recompute(profile, op.key)
      : Effect.void;
  };

  const appendLocked = Effect.fnUntraced(function* (
    profile: string,
    field: string,
    desired: FleetDesiredValue,
  ) {
    const authority = yield* Ref.get(membership);
    yield* journal.append({
      authority,
      domain: FLEET_POLICY_DOMAIN,
      key: field,
      payload: { profile, desired },
      project,
    });
  });

  // Solo operations keep their signatures but are never offered to peers. Publication is
  // restart-safe: an equal head already signed in the group is reused.
  const promoteLocked = Effect.fnUntraced(function* () {
    const authority = yield* Ref.get(membership);
    if (authority.group === solo || (yield* journal.signingPaused(authority))) return false;
    const soloHeads = yield* sql<{
      readonly profile: string;
      readonly key: string;
      readonly payload_json: string;
    }>`
      SELECT h.profile, h.key, o.payload_json FROM policy_heads h
      JOIN ops o ON o.author = h.author AND o.seq = h.seq
      WHERE o.group_id = ${solo} AND o.author = ${identity.author}
      ORDER BY h.profile, h.key
    `;
    for (const head of soloHeads) {
      const value = decodePolicyValueJson(head.payload_json);
      if (Exit.isFailure(value)) continue;
      const heads = yield* journal.policyCandidates(head.profile, head.key);
      // The journal stores payloads in canonical form, so equal choices compare equal.
      const published = heads.some(
        (candidate) =>
          candidate.group === authority.group &&
          candidate.id.author === identity.author &&
          canonicalJson(candidate.payload) === head.payload_json,
      );
      if (!published) {
        // A gated field stays a solo head until every member can receive it.
        if ((yield* missingCapability(head.key)) !== undefined) continue;
        const appended = yield* appendLocked(
          value.value.profile,
          head.key,
          value.value.desired,
        ).pipe(
          Effect.as(true),
          // A field this version no longer replicates stays a solo head.
          Effect.catchTags({ FleetInvalidOperationError: () => Effect.succeed(false) }),
        );
        if (!appended) continue;
      }
      yield* sql.withTransaction(
        Effect.gen(function* () {
          yield* sql`
            DELETE FROM policy_heads WHERE profile = ${head.profile} AND key = ${head.key}
              AND author = ${identity.author}
              AND seq IN (SELECT seq FROM ops WHERE group_id = ${solo} AND author = ${identity.author})
          `;
          yield* recompute(head.profile, head.key);
        }),
      );
    }
    return soloHeads.length > 0;
  });

  const conflicts: FleetPolicy["Service"]["conflicts"] = journal.policyConflicts.pipe(
    Effect.map((all) =>
      all.filter(
        (conflict) =>
          (conflict.profile === "fleet" || conflict.profile === machineProfile) &&
          new Set(
            conflict.candidates.map((candidate) => canonicalJson(desiredOf(candidate) ?? null)),
          ).size > 1,
      ),
    ),
    Effect.withSpan("FleetPolicy.conflicts"),
  );

  const edit: FleetPolicy["Service"]["edit"] = Effect.fn("FleetPolicy.edit")(function* ({
    field,
    desired,
    scope,
  }) {
    yield* lock.withPermits(1)(
      Effect.gen(function* () {
        yield* requireCapabilities(field);
        yield* appendLocked(scope === "machine" ? machineProfile : "fleet", field, desired);
        yield* refresh(false);
      }),
    );
  });

  const recordSettingsEdit: FleetPolicy["Service"]["recordSettingsEdit"] = Effect.fn(
    "FleetPolicy.recordSettingsEdit",
  )(function* ({ before, after, stored, scope, requested }) {
    const afterRecord: Record<string, unknown> = after;
    const changedFields = changedPortableFields(before, after);
    const changed =
      scope === undefined
        ? changedFields
        : [
            ...changedFields,
            ...(requested ?? [])
              .filter(
                // A field with parts kept on this machine (an MCP server's local secrets) is named
                // by edits that change only those parts; it is placed only when its shared form
                // changed, or the edit would pin this machine to its own copy of the list.
                (name) =>
                  (PORTABLE_POLICY_FIELDS as ReadonlySet<string>).has(name) &&
                  !(LOCAL_PART_POLICY_FIELDS as ReadonlySet<string>).has(name) &&
                  !changedFields.some((entry) => entry.field === `/${name}`),
              )
              .map((name) => ({ field: `/${name}`, value: afterRecord[name] })),
          ];
    if (changed.length === 0) return withStoredPortableFields(after, stored);
    yield* lock.withPermits(1)(
      Effect.gen(function* () {
        const snapshot = yield* Ref.get(snapshotRef);
        const appends: Array<{
          readonly profile: string;
          readonly field: string;
          readonly desired: FleetDesiredValue;
        }> = [];
        // A scoped edit compares with the layer it writes, never with what shows here, and
        // writes nothing that layer already holds.
        const holds = (layer: FleetDesiredValue | undefined, value: FleetDesiredValue) =>
          layer !== undefined && canonicalJson(layer) === canonicalJson(value);
        for (const { field, value } of changed) {
          const encoded = value === undefined ? undefined : encodePolicySetting(field, value);
          if (value !== undefined && encoded === undefined) {
            return yield* new FleetJournal.FleetInvalidOperationError();
          }
          const own = snapshot.machine.get(field);
          const ownValue = own !== undefined && own.mode !== "inherit";
          const excluded = snapshot.excluded.has(field);
          const append = (target: "fleet" | "machine", always = false) => {
            const layer = target === "fleet" ? snapshot.fleet.get(field) : own;
            const desired: FleetDesiredValue =
              encoded === undefined
                ? { mode: "default" }
                : {
                    mode: "set",
                    value: (field === "/mcpServers"
                      ? withHiddenMcpServers(before.mcpServers, encoded, layer)
                      : encoded) as Schema.Json,
                  };
            if (!always && holds(layer, desired)) return;
            appends.push({
              profile: target === "fleet" ? "fleet" : machineProfile,
              field,
              desired,
            });
          };
          if (scope === "machine") {
            append("machine");
          } else if (scope === "fleet") {
            append("fleet");
            // The fleet's value skips a machine it excludes, so the edit is also this machine's
            // own; otherwise this machine follows the fleet again.
            if (excluded) {
              append("machine");
            } else if (ownValue) {
              appends.push({ profile: machineProfile, field, desired: { mode: "inherit" } });
            }
          } else {
            // A field this machine set for itself, or one the fleet's value skips here, is
            // edited here.
            append(ownValue || excluded ? "machine" : "fleet", true);
          }
        }
        // Nothing to write: no transaction, no refresh, nothing published.
        if (appends.length === 0) return;
        // Every field of one edit lands together, published once it commits.
        yield* sql.withTransaction(
          Effect.forEach(
            appends,
            ({ profile, field, desired }) => appendLocked(profile, field, desired),
            { discard: true },
          ),
        );
        yield* refresh(true);
      }),
    );
    return withStoredPortableFields(after, stored);
  });

  const setScope: FleetPolicy["Service"]["setScope"] = Effect.fn("FleetPolicy.setScope")(
    function* ({ setting, scope, shown }) {
      const shownRecord: Record<string, unknown> = shown;
      const edits: Array<{ readonly field: string; readonly desired: FleetDesiredValue }> = [];
      for (const name of policyScopeSettings(setting)) {
        const field = `/${name}`;
        // Machine scope keeps the value as it shows now; fleet scope lets the fleet's apply again.
        const desired: FleetDesiredValue =
          scope === "fleet"
            ? { mode: "inherit" }
            : shownRecord[name] === undefined
              ? { mode: "default" }
              : {
                  mode: "set",
                  value: encodePolicySetting(field, shownRecord[name]) as Schema.Json,
                };
        if (desired.mode === "set" && desired.value === undefined) {
          return yield* new FleetJournal.FleetInvalidOperationError();
        }
        edits.push({ field, desired });
      }
      yield* lock.withPermits(1)(
        Effect.gen(function* () {
          for (const { field, desired } of edits) {
            yield* appendLocked(machineProfile, field, desired);
          }
          yield* refresh(false);
        }),
      );
    },
  );

  const setTargets: FleetPolicy["Service"]["setTargets"] = Effect.fn("FleetPolicy.setTargets")(
    function* ({ setting, except }) {
      const desired = targetsDesired(except);
      yield* lock.withPermits(1)(
        Effect.gen(function* () {
          const snapshot = yield* Ref.get(snapshotRef);
          let appended = false;
          for (const name of policyScopeSettings(setting)) {
            const field = targetsField(name);
            yield* requireCapabilities(field);
            // A conflicted set has no agreed value, so choosing any set signs and ends it.
            const current = snapshot.fleet.get(field);
            const unchanged =
              current === undefined
                ? desired.mode === "default" &&
                  (yield* journal.policyCandidates("fleet", field)).length === 0
                : canonicalJson(current) === canonicalJson(desired);
            if (unchanged) continue;
            yield* appendLocked("fleet", field, desired);
            appended = true;
          }
          if (appended) yield* refresh(false);
        }),
      );
    },
    Effect.mapError(asFleetRpcError),
  );

  const setClientSettings: FleetPolicy["Service"]["setClientSettings"] = Effect.fn(
    "FleetPolicy.setClientSettings",
  )(function* (edits) {
    const prepared: Array<{ readonly field: string; readonly desired: FleetDesiredValue }> = [];
    for (const { setting, value } of edits) {
      const field = encodePolicyPointer(["client", setting]);
      if (value === undefined) {
        prepared.push({ field, desired: { mode: "default" } });
        continue;
      }
      const encoded = encodeClientPolicySetting(setting, value);
      if (encoded === undefined) return yield* new FleetJournal.FleetInvalidOperationError();
      prepared.push({ field, desired: { mode: "set", value: encoded as Schema.Json } });
    }
    if (prepared.length === 0) return;
    yield* lock.withPermits(1)(
      Effect.gen(function* () {
        for (const { field } of prepared) yield* requireCapabilities(field);
        const snapshot = yield* Ref.get(snapshotRef);
        let appended = false;
        for (const { field, desired } of prepared) {
          const own = snapshot.machine.get(field);
          const here =
            (own !== undefined && own.mode !== "inherit") || snapshot.excluded.has(field);
          const current = here ? own : snapshot.fleet.get(field);
          if (current !== undefined && canonicalJson(current) === canonicalJson(desired)) {
            continue;
          }
          yield* appendLocked(here ? machineProfile : "fleet", field, desired);
          appended = true;
        }
        if (appended) yield* refresh(false);
      }),
    );
  }, Effect.mapError(asFleetRpcError));

  const overrides: FleetPolicy["Service"]["overrides"] = NodeSqliteClient.readOnly(
    sql<{ readonly profile: string; readonly key: string; readonly payload_json: string }>`
      SELECT h.profile, h.key, o.payload_json FROM policy_heads h
      JOIN ops o ON o.author = h.author AND o.seq = h.seq
      WHERE h.profile >= 'machine:' AND h.profile < 'machine;'
    `,
  ).pipe(
    Effect.map((rows) => {
      const machines = new Map<string, Set<string>>();
      for (const row of rows) {
        const fieldClass = policyFieldClass(row.key);
        if (fieldClass !== "portable" && fieldClass !== "client") continue;
        const value = decodePolicyValueJson(row.payload_json);
        if (Exit.isFailure(value) || value.value.desired.mode === "inherit") continue;
        const setting = row.key.slice(1);
        const authors = machines.get(setting) ?? new Set<string>();
        authors.add(row.profile.slice("machine:".length));
        machines.set(setting, authors);
      }
      return [...machines]
        .map(([setting, authors]) => ({ setting, machines: [...authors].sort() }))
        .sort((a, b) => a.setting.localeCompare(b.setting));
    }),
    Effect.withSpan("FleetPolicy.overrides"),
  );

  const resolveConflict: FleetPolicy["Service"]["resolveConflict"] = Effect.fn(
    "FleetPolicy.resolveConflict",
  )(function* ({ profile, field, choice }) {
    yield* lock.withPermits(1)(
      Effect.gen(function* () {
        const candidates = yield* journal.policyCandidates(profile, field);
        const chosen = candidates.find(
          (candidate) => candidate.id.author === choice.author && candidate.id.seq === choice.seq,
        );
        const desired = chosen === undefined ? undefined : desiredOf(chosen);
        if (desired === undefined) return yield* new FleetJournal.FleetInvalidOperationError();
        yield* requireCapabilities(field);
        yield* appendLocked(profile, field, desired);
        yield* refresh(false);
      }),
    );
  });

  const applyReceived: FleetPolicy["Service"]["applyReceived"] = lock
    .withPermits(1)(
      Effect.gen(function* () {
        const authority = yield* Ref.get(membership);
        let total = 0;
        while (true) {
          const applied = yield* journal.applyReady({
            authority,
            domain: FLEET_POLICY_DOMAIN,
            limit: FLEET_MAX_PAGE_OPS,
            project,
          });
          if (applied === 0) break;
          total += applied;
        }
        // A recovering journal skipped publication earlier; it may sign now.
        const promoted = yield* promoteLocked();
        if (total > 0 || promoted) yield* refresh(false);
        return total;
      }),
    )
    .pipe(Effect.withSpan("FleetPolicy.applyReceived"));

  const join: FleetPolicy["Service"]["join"] = Effect.fn("FleetPolicy.join")(function* ({
    group,
    members,
    relayed,
  }) {
    yield* lock.withPermits(1)(
      Effect.gen(function* () {
        const current = yield* Ref.get(membership);
        if (current.group !== group) {
          yield* sql`
            INSERT INTO fleet_state (key, value) VALUES ('group', ${group})
            ON CONFLICT (key) DO UPDATE SET value = excluded.value
          `;
        }
        yield* Ref.set(membership, {
          group,
          members,
          ...(relayed === undefined || relayed.size === 0 ? {} : { relayed }),
        });
        if (yield* promoteLocked()) yield* refresh(false);
      }),
    );
  });

  return FleetPolicy.of({
    snapshot: Ref.get(snapshotRef),
    changes: Stream.fromPubSub(changesPubSub),
    authority: Ref.get(membership),
    edit,
    recordSettingsEdit,
    conflicts,
    resolveConflict,
    applyReceived,
    join,
    setScope,
    setTargets,
    setClientSettings,
    overrides,
    advertise: Effect.fn("FleetPolicy.advertise")((transport, gated) =>
      Effect.sync(() => {
        advertised.set(transport, new Set(gated));
      }),
    ),
    supports,
    capabilities: Effect.all({ targets: supports("targets"), client: supports("client") }),
  });
});

export const layer = Layer.effect(FleetPolicy, make);

/** An unpaired machine over an in-memory journal, for tests of the services settings feed. */
export const layerTest = layer.pipe(
  Layer.provideMerge(FleetJournal.layer),
  Layer.provideMerge(FleetDatabase.layerMemory),
  Layer.provideMerge(FleetIdentity.layerFromSeed(new Uint8Array(32).fill(1))),
);
