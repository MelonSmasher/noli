import { assert, it } from "@effect/vitest";
import {
  AccountId,
  type AccountKind,
  FLEET_ACCOUNTS_DOMAIN,
  FLEET_GATED_CAPABILITIES,
  FLEET_SECRETS_DOMAIN,
  type FleetEnvelope,
} from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ProviderCredentialStore from "../provider/ProviderCredentialStore.ts";
import * as FleetAccounts from "./FleetAccounts.ts";
import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import * as FleetLease from "./FleetLease.ts";
import * as FleetPolicy from "./FleetPolicy.ts";
import * as FleetSecrets from "./FleetSecrets.ts";
import * as FleetSecretSync from "./FleetSecretSync.ts";

const GROUP = "fleet-test";
const FORGE = AccountId.make("6f1d3c2b-8a4e-4f5d-9c7b-0e1a2b3c4d5e");
const HARNESS = AccountId.make("0b8d5f8e-2c4a-4e1b-9d3f-7a6c5b4e3d2f");
const NAMESPACE = ProviderCredentialStore.GITHUB_CREDENTIAL_NAMESPACE;
const decodeEnvelopeJson = Schema.decodeEffect(
  Schema.fromJsonString(FleetSecrets.FleetSecretEnvelope),
);
const seedOf = (byte: number) => new Uint8Array(32).fill(byte);
const fieldsOf = (kind: AccountKind) => ({
  kind,
  label: "Work",
  identity: {},
  enabled: true,
  order: 0,
  weight: 1,
});

// Each machine has its own vault, and with it its own sealing key.
const layerVault = () => {
  const vault = new Map<string, Uint8Array>();
  return Layer.succeed(
    ServerSecretStore.ServerSecretStore,
    ServerSecretStore.ServerSecretStore.of({
      get: (name) => Effect.sync(() => Option.fromUndefinedOr(vault.get(name))),
      set: (name, value) => Effect.sync(() => void vault.set(name, Uint8Array.from(value))),
      remove: (name) => Effect.sync(() => void vault.delete(name)),
      create: () => Effect.die("unused"),
      getOrCreateRandom: (name, bytes) =>
        Effect.sync(() => {
          const value = vault.get(name) ?? crypto.getRandomValues(new Uint8Array(bytes));
          vault.set(name, value);
          return value;
        }),
    }),
  );
};

const layerBase = (seed: Uint8Array) =>
  FleetJournal.layer.pipe(
    Layer.provideMerge(FleetDatabase.layerMemory),
    Layer.provideMerge(FleetSecrets.layer),
    Layer.provideMerge(FleetIdentity.layerFromSeed(seed)),
    Layer.provideMerge(layerVault()),
  );
// Fresh on every build, as after a restart over the same database and vault.
const layerSync = Layer.fresh(
  FleetSecretSync.layer.pipe(
    Layer.provideMerge(FleetAccounts.layer),
    Layer.provideMerge(Layer.fresh(FleetPolicy.layer)),
  ),
);

type Base = Context.Context<
  | FleetJournal.FleetJournal
  | FleetDatabase.FleetDatabase
  | FleetSecrets.FleetSecrets
  | FleetIdentity.FleetIdentity
  | ServerSecretStore.ServerSecretStore
>;

interface Machine {
  readonly transport: string;
  readonly base: Base;
  readonly sync: FleetSecretSync.FleetSecretSync["Service"];
  readonly accounts: FleetAccounts.FleetAccounts["Service"];
  readonly policy: FleetPolicy.FleetPolicy["Service"];
  readonly journal: FleetJournal.FleetJournal["Service"];
  readonly identity: FleetIdentity.FleetIdentity["Service"];
  /** The services built again over the same database and vault, as after a restart. */
  readonly reopen: Effect.Effect<Machine, never, Scope.Scope>;
}

type Opened = Context.Context<
  FleetSecretSync.FleetSecretSync | FleetAccounts.FleetAccounts | FleetPolicy.FleetPolicy
>;

const machineOf = (
  transport: string,
  base: Base,
  open: Effect.Effect<Opened, never, Scope.Scope>,
): Effect.Effect<Machine, never, Scope.Scope> =>
  open.pipe(
    Effect.map((context) => ({
      transport,
      base,
      sync: Context.get(context, FleetSecretSync.FleetSecretSync),
      accounts: Context.get(context, FleetAccounts.FleetAccounts),
      policy: Context.get(context, FleetPolicy.FleetPolicy),
      journal: Context.get(base, FleetJournal.FleetJournal),
      identity: Context.get(base, FleetIdentity.FleetIdentity),
      reopen: machineOf(transport, base, open),
    })),
  );

const start = (transport: string, seed: Uint8Array) =>
  Effect.gen(function* () {
    const base = yield* Layer.build(layerBase(seed));
    return yield* machineOf(
      transport,
      base,
      Layer.build(layerSync).pipe(Effect.provide(base), Effect.orDie),
    );
  });

const join = (machine: Machine, peers: ReadonlyArray<Machine>) =>
  machine.policy.join({
    group: GROUP,
    members: new Map(
      peers.map((peer) => [
        peer.transport,
        FleetJournal.fleetMember(peer.transport, peer.identity.publicKey.bytes)!,
      ]),
    ),
  });

const grantAccounts = (machine: Machine, peer: Machine) =>
  Effect.gen(function* () {
    yield* machine.journal.setGrant({
      authority: yield* machine.policy.authority,
      peer: peer.transport,
      domain: FLEET_ACCOUNTS_DOMAIN,
      granted: true,
    });
  });

/** As Settings does it: the local grant, then this machine's veto follows it. */
const grantSecrets = (machine: Machine, peer: Machine, granted = true) =>
  Effect.gen(function* () {
    yield* machine.journal.setGrant({
      authority: yield* machine.policy.authority,
      peer: peer.transport,
      domain: FLEET_SECRETS_DOMAIN,
      granted,
    });
    yield* machine.sync.setGrant(peer.transport, granted);
  });

const send = (from: Machine, to: Machine) =>
  Effect.gen(function* () {
    const envelope: FleetEnvelope = yield* from.journal.page({
      authority: yield* from.policy.authority,
      peer: to.transport,
      known: yield* from.journal.peerFrontier(to.transport),
      accepted: yield* from.journal.peerAuthors(to.transport),
    });
    yield* to.journal.receive({
      authority: yield* to.policy.authority,
      peer: from.transport,
      envelope,
    });
    yield* to.accounts.applyReceived;
    yield* to.sync.applyReceived;
  });

const exchange = (...machines: ReadonlyArray<Machine>) =>
  Effect.gen(function* () {
    for (let round = 0; round < 4; round += 1) {
      for (const from of machines) {
        for (const to of machines) if (from !== to) yield* send(from, to);
      }
    }
  });

/** Joined and replicating accounts everywhere; `fleet.secrets` stays for each test to grant. */
const fleetOf = (count: number) =>
  Effect.gen(function* () {
    const machines: Array<Machine> = [];
    for (let index = 0; index < count; index += 1) {
      machines.push(yield* start(`mesh-${index}`, seedOf(index + 1)));
    }
    for (const machine of machines) {
      yield* join(
        machine,
        machines.filter((peer) => peer !== machine),
      );
    }
    yield* exchange(...machines);
    for (const machine of machines) {
      for (const peer of machines) if (peer !== machine) yield* grantAccounts(machine, peer);
    }
    return machines;
  });

const grantBoth = (a: Machine, b: Machine) =>
  Effect.gen(function* () {
    yield* grantSecrets(a, b);
    yield* grantSecrets(b, a);
  });

const vaultOf = (machine: Machine, id = FORGE, namespace = NAMESPACE) =>
  ProviderCredentialStore.readAccountCredential(id, namespace).pipe(
    Effect.provide(machine.base),
    Effect.map((stored) =>
      Option.isSome(stored) ? new TextDecoder().decode(stored.value) : undefined,
    ),
  );

/** A sign-in on `machine`: the account is shared, its credential lands in the vault and is sealed. */
const signIn = (machine: Machine, token: string, id = FORGE, kind: AccountKind = "github") =>
  Effect.gen(function* () {
    yield* machine.accounts.publish(id, fieldsOf(kind));
    yield* ProviderCredentialStore.saveAccountCredential(
      id,
      FleetSecretSync.FLEET_SECRET_ACCOUNT_KINDS[kind] ?? kind,
      new TextEncoder().encode(token),
    ).pipe(Effect.provide(machine.base));
    return yield* machine.sync.publish(id);
  });

const headEnvelope = (machine: Machine, id = FORGE) =>
  Effect.gen(function* () {
    const { sql } = Context.get(machine.base, FleetDatabase.FleetDatabase);
    const [row] = yield* sql<{ readonly envelope_json: string }>`
      SELECT envelope_json FROM secret_heads WHERE account_id = ${id}
    `;
    assert.isDefined(row);
    return yield* decodeEnvelopeJson(row!.envelope_json);
  });

it.effect("seals a forge credential only to granted machines, and only they open it", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b, c] = yield* fleetOf(3);
      // C takes A's operations through B, but A never grants C, so A never seals to it.
      yield* grantBoth(a!, b!);
      yield* grantBoth(b!, c!);
      yield* grantSecrets(c!, a!);
      yield* exchange(a!, b!, c!);

      assert.isTrue(yield* signIn(a!, "token-1"));
      yield* exchange(a!, b!, c!);
      assert.strictEqual(yield* vaultOf(b!), "token-1");
      assert.isUndefined(yield* vaultOf(c!));

      const envelope = yield* headEnvelope(c!);
      assert.deepEqual(
        envelope.recipients.map((recipient) => recipient.instanceId).sort(),
        [a!.identity.author, b!.identity.author].sort(),
      );
      const opened = yield* Effect.exit(
        Context.get(c!.base, FleetSecrets.FleetSecrets).open(GROUP, envelope),
      );
      assert.isTrue(Exit.isFailure(opened));
      if (Exit.isFailure(opened))
        assert.include(String(opened.cause), "FleetSecretNotRecipientError");
    }),
  ),
);

it.effect("publishes the author's lease, applies it everywhere and re-seals an update", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = yield* fleetOf(2);
      yield* grantBoth(a!, b!);
      yield* exchange(a!, b!);
      yield* signIn(a!, "token-1");
      yield* exchange(a!, b!);
      for (const machine of [a!, b!]) {
        const lease = (yield* machine.sync.leases).get(FORGE);
        assert.strictEqual(lease?.holder, a!.identity.author);
        assert.strictEqual(lease?.epoch, 1);
      }
      // Only the holder seals: B's own copy changes nothing for A.
      yield* ProviderCredentialStore.saveAccountCredential(
        FORGE,
        NAMESPACE,
        new TextEncoder().encode("token-b"),
      ).pipe(Effect.provide(b!.base));
      assert.isFalse(yield* b!.sync.publish(FORGE));

      yield* ProviderCredentialStore.saveAccountCredential(
        FORGE,
        NAMESPACE,
        new TextEncoder().encode("token-2"),
      ).pipe(Effect.provide(a!.base));
      assert.isTrue(yield* a!.sync.publish(FORGE));
      yield* exchange(a!, b!);
      assert.strictEqual(yield* vaultOf(b!), "token-2");
      assert.strictEqual(yield* vaultOf(a!), "token-2");
      assert.deepEqual((yield* headEnvelope(b!)).version, { epoch: 1, sequence: 2 });
    }),
  ),
);

it.effect("re-seals for a machine whose key arrives after the credential", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = yield* fleetOf(2);
      yield* grantSecrets(a!, b!);
      // B has not granted A yet, so its key has not reached A.
      assert.isTrue(yield* signIn(a!, "token-1"));
      yield* exchange(a!, b!);
      assert.isUndefined(yield* vaultOf(b!));

      yield* grantSecrets(b!, a!);
      yield* exchange(a!, b!);
      assert.strictEqual(yield* vaultOf(b!), "token-1");
    }),
  ),
);

it.effect("never seals a this-machine account, and a kept account leaves the others", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = yield* fleetOf(2);
      yield* grantBoth(a!, b!);
      yield* exchange(a!, b!);
      // Never shared in `fleet.accounts`: the credential stays on A.
      yield* ProviderCredentialStore.saveAccountCredential(
        FORGE,
        NAMESPACE,
        new TextEncoder().encode("private"),
      ).pipe(Effect.provide(a!.base));
      assert.isFalse(yield* a!.sync.publish(FORGE));
      yield* exchange(a!, b!);
      assert.isUndefined(yield* vaultOf(b!));
      assert.isFalse((yield* a!.sync.leases).has(FORGE));

      // Shared, then kept on A alone: B's copy goes, A's stays, and nothing is sealed meanwhile.
      yield* signIn(a!, "token-1");
      yield* exchange(a!, b!);
      assert.strictEqual(yield* vaultOf(b!), "token-1");
      yield* a!.sync.withdraw(FORGE, true);
      yield* a!.accounts.withdraw(FORGE, true);
      yield* exchange(a!, b!);
      assert.isUndefined(yield* vaultOf(b!));
      assert.strictEqual(yield* vaultOf(a!), "token-1");
      assert.isFalse(yield* a!.sync.publish(FORGE));

      // Shared again by its author: a new epoch past the withdrawal.
      assert.isTrue(yield* signIn(a!, "token-2"));
      yield* exchange(a!, b!);
      assert.strictEqual(yield* vaultOf(b!), "token-2");
      assert.strictEqual((yield* b!.sync.leases).get(FORGE)?.epoch, 2);

      // Once shared again, the withdrawal no longer decides: a renewal keeps the epoch, a sign-in
      // elsewhere takes the lease, and A's next renewal leaves it there.
      yield* ProviderCredentialStore.saveAccountCredential(
        FORGE,
        NAMESPACE,
        new TextEncoder().encode("token-2-renewed"),
      ).pipe(Effect.provide(a!.base));
      assert.isTrue(yield* a!.sync.publish(FORGE));
      yield* exchange(a!, b!);
      assert.strictEqual(yield* vaultOf(b!), "token-2-renewed");
      assert.deepEqual((yield* headEnvelope(b!)).version, { epoch: 2, sequence: 2 });
      yield* ProviderCredentialStore.saveAccountCredential(
        FORGE,
        NAMESPACE,
        new TextEncoder().encode("token-b"),
      ).pipe(Effect.provide(b!.base));
      assert.isTrue(yield* b!.sync.publish(FORGE, { signedIn: true }));
      yield* exchange(a!, b!);
      assert.strictEqual(yield* vaultOf(a!), "token-b");
      yield* ProviderCredentialStore.saveAccountCredential(
        FORGE,
        NAMESPACE,
        new TextEncoder().encode("token-a-renewed"),
      ).pipe(Effect.provide(a!.base));
      assert.isFalse(yield* a!.sync.publish(FORGE));
      yield* exchange(a!, b!);
      for (const machine of [a!, b!]) {
        const lease = (yield* machine.sync.leases).get(FORGE);
        assert.strictEqual(lease?.holder, b!.identity.author);
        assert.strictEqual(lease?.epoch, 3);
      }
    }),
  ),
);

it.effect("deletes a received credential once its account is removed", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = yield* fleetOf(2);
      yield* grantBoth(a!, b!);
      yield* exchange(a!, b!);
      yield* signIn(a!, "token-1");
      yield* exchange(a!, b!);
      assert.strictEqual(yield* vaultOf(b!), "token-1");

      // The account's tombstone alone, as an older author leaves it, clears the received copy.
      yield* a!.accounts.withdraw(FORGE, false);
      yield* exchange(a!, b!);
      assert.isUndefined(yield* vaultOf(b!));
    }),
  ),
);

it.effect("a harness sign-in reaches a non-holder without its refresh token", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = yield* fleetOf(2);
      yield* grantBoth(a!, b!);
      yield* exchange(a!, b!);
      const record = JSON.stringify({
        format: "codex",
        data: { auth_mode: "chatgpt", tokens: { access_token: "access-1", refresh_token: "rt-1" } },
      });
      assert.isTrue(yield* signIn(a!, record, HARNESS, "codex"));
      yield* exchange(a!, b!);
      assert.strictEqual(yield* vaultOf(a!, HARNESS, "codex"), record);
      const received = JSON.parse((yield* vaultOf(b!, HARNESS, "codex"))!);
      assert.deepStrictEqual(received.data.tokens, { access_token: "access-1", refresh_token: "" });
      assert.deepStrictEqual(yield* a!.sync.refreshRight(HARNESS), { _tag: "Local" });
      assert.deepStrictEqual(yield* b!.sync.refreshRight(HARNESS), {
        _tag: "Peer",
        holder: a!.identity.author,
      });
      // The non-holder keeps the full record only sealed, for a takeover.
      const sealed = yield* b!.sync.sealedCredential(HARNESS);
      assert.strictEqual(new TextDecoder().decode(Option.getOrThrow(sealed)), record);

      // Bytes that are not a sign-in of their kind are never kept.
      assert.isTrue(yield* signIn(a!, "sk-harness", HARNESS, "codex"));
      yield* exchange(a!, b!);
      assert.isUndefined(yield* vaultOf(b!, HARNESS, "codex"));
    }),
  ),
);

it.effect("a sign-in on a non-holder takes the lease, and the old holder keeps access only", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = yield* fleetOf(2);
      yield* grantBoth(a!, b!);
      yield* exchange(a!, b!);
      const recordOf = (token: string) =>
        JSON.stringify({
          format: "codex",
          data: {
            auth_mode: "chatgpt",
            tokens: { access_token: `access-${token}`, refresh_token: `rt-${token}` },
          },
        });
      assert.isTrue(yield* signIn(a!, recordOf("a"), HARNESS, "codex"));
      yield* exchange(a!, b!);

      // A renewal written on B changes nothing; B signing in again moves the lease to B.
      yield* ProviderCredentialStore.saveAccountCredential(
        HARNESS,
        "codex",
        new TextEncoder().encode(recordOf("b")),
      ).pipe(Effect.provide(b!.base));
      assert.isFalse(yield* b!.sync.publish(HARNESS));
      assert.isTrue(yield* b!.sync.publish(HARNESS, { signedIn: true }));
      yield* exchange(a!, b!);

      for (const machine of [a!, b!]) {
        const lease = (yield* machine.sync.leases).get(HARNESS);
        assert.strictEqual(lease?.holder, b!.identity.author);
        assert.strictEqual(lease?.epoch, 2);
      }
      assert.deepStrictEqual(yield* b!.sync.refreshRight(HARNESS), { _tag: "Local" });
      assert.deepStrictEqual(yield* a!.sync.refreshRight(HARNESS), {
        _tag: "Peer",
        holder: b!.identity.author,
      });
      assert.strictEqual(yield* vaultOf(b!, HARNESS, "codex"), recordOf("b"));
      const received = JSON.parse((yield* vaultOf(a!, HARNESS, "codex"))!);
      assert.deepStrictEqual(received.data.tokens, { access_token: "access-b", refresh_token: "" });
      // The old holder's renewal no longer seals.
      assert.isFalse(yield* a!.sync.publish(HARNESS));

      // A takes the lease back over; the head is still B's, so A seals it again as the holder.
      assert.isTrue(
        yield* a!.sync.takeOver(HARNESS, {
          expiresMs: 60_000,
          unreachableSince: new Map([[b!.identity.author, 0]]),
          monotonicMs: FleetLease.FLEET_LEASE_TTL_MS + 1,
        }),
      );
      const restarted = yield* a!.reopen;
      yield* join(restarted, [b!]);
      yield* exchange(restarted, b!);
      const head = yield* headEnvelope(b!, HARNESS);
      assert.strictEqual(head.author, a!.identity.author);
      assert.strictEqual(head.version.epoch, 3);
    }),
  ),
);

it.effect("a veto from one machine takes a recipient out of everyone's envelopes", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b, c] = yield* fleetOf(3);
      yield* grantBoth(a!, b!);
      yield* grantBoth(a!, c!);
      yield* grantBoth(b!, c!);
      yield* exchange(a!, b!, c!);
      yield* signIn(a!, "token-1");
      yield* exchange(a!, b!, c!);
      assert.strictEqual(yield* vaultOf(c!), "token-1");

      yield* grantSecrets(b!, c!, false);
      yield* exchange(a!, b!, c!);
      assert.isUndefined(yield* vaultOf(c!));
      assert.strictEqual(yield* vaultOf(b!), "token-1");
      assert.notInclude(
        (yield* headEnvelope(a!)).recipients.map((recipient) => recipient.instanceId),
        c!.identity.author,
      );
    }),
  ),
);

/** `voucher` relays `machine` to the machine joining, in accounts and sign-ins. */
const relayedVia = (voucher: Machine, machine: Machine, name: string) =>
  new Map([
    [
      machine.identity.author,
      {
        author: machine.identity.author,
        publicKey: machine.identity.publicKey,
        domains: new Set([FLEET_ACCOUNTS_DOMAIN, FLEET_SECRETS_DOMAIN]),
        via: voucher.transport,
        name,
        // Its own statement arrived; before that only `fleet.members` accepts it.
        capabilities: new Set<string>(FLEET_GATED_CAPABILITIES),
      },
    ],
  ]);

it.effect("a sign-in passes on through a paired machine, and only that machine takes it over", () =>
  Effect.scoped(
    Effect.gen(function* () {
      // A and C each pair only with B; B's statements relay each to the other.
      const a = yield* start("mesh-a", seedOf(1));
      const b = yield* start("mesh-b", seedOf(2));
      const c = yield* start("mesh-c", seedOf(3));
      const memberOf = (peer: Machine) =>
        [
          peer.transport,
          FleetJournal.fleetMember(peer.transport, peer.identity.publicKey.bytes)!,
        ] as const;
      yield* a.policy.join({
        group: GROUP,
        members: new Map([memberOf(b)]),
        relayed: relayedVia(b, c, "C"),
      });
      yield* b.policy.join({ group: GROUP, members: new Map([memberOf(a), memberOf(c)]) });
      yield* c.policy.join({
        group: GROUP,
        members: new Map([memberOf(b)]),
        relayed: relayedVia(b, a, "A"),
      });
      const chain = Effect.gen(function* () {
        for (let round = 0; round < 6; round += 1) {
          yield* send(a, b);
          yield* send(b, a);
          yield* send(c, b);
          yield* send(b, c);
        }
      });
      yield* chain;
      for (const [machine, peer] of [
        [a, b],
        [b, a],
        [b, c],
        [c, b],
      ] as const) {
        yield* grantAccounts(machine, peer);
        yield* grantSecrets(machine, peer);
      }
      yield* chain;

      const record = JSON.stringify({
        format: "codex",
        data: { auth_mode: "chatgpt", tokens: { access_token: "access-1", refresh_token: "rt-1" } },
      });
      assert.isTrue(yield* signIn(a, record, HARNESS, "codex"));
      yield* chain;
      // A sealed it for C, which it never paired with, and B passed it on.
      assert.include(
        (yield* headEnvelope(a, HARNESS)).recipients.map((recipient) => recipient.instanceId),
        c.identity.author,
      );
      const received = JSON.parse((yield* vaultOf(c, HARNESS, "codex"))!);
      assert.deepStrictEqual(received.data.tokens, { access_token: "access-1", refresh_token: "" });
      assert.deepStrictEqual(yield* c.sync.refreshRight(HARNESS), {
        _tag: "Peer",
        holder: a.identity.author,
      });

      // C never reaches A, so A always looks unreachable there; only B, which pairs with A, claims.
      const failing = {
        expiresMs: 60_000,
        unreachableSince: new Map([[a.identity.author, 0]]),
        monotonicMs: FleetLease.FLEET_LEASE_TTL_MS + 1,
      };
      assert.isFalse(yield* c.sync.takeOver(HARNESS, failing));
      assert.isTrue(yield* b.sync.takeOver(HARNESS, failing));
    }),
  ),
);

it.effect("keeps leases and received credentials across a restart, and installs after it", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = yield* fleetOf(2);
      yield* grantBoth(a!, b!);
      yield* exchange(a!, b!);
      yield* signIn(a!, "token-1");
      yield* exchange(a!, b!);

      // Membership is memory; the replica worker hands it to a restarted machine again.
      const restarted = yield* b!.reopen;
      yield* join(restarted, [a!]);
      assert.strictEqual((yield* restarted.sync.leases).get(FORGE)?.holder, a!.identity.author);
      assert.strictEqual(yield* restarted.sync.applyReceived, 0);
      assert.strictEqual(yield* vaultOf(b!), "token-1");

      yield* ProviderCredentialStore.saveAccountCredential(
        FORGE,
        NAMESPACE,
        new TextEncoder().encode("token-2"),
      ).pipe(Effect.provide(a!.base));
      assert.isTrue(yield* a!.sync.publish(FORGE));
      yield* exchange(a!, restarted);
      assert.strictEqual(yield* vaultOf(b!), "token-2");
    }),
  ),
);

it.effect(
  "seals a credential left unsealed by an earlier failure once the machine starts again",
  () =>
    Effect.scoped(
      Effect.gen(function* () {
        const [a, b] = yield* fleetOf(2);
        yield* grantBoth(a!, b!);
        yield* exchange(a!, b!);
        // Shared and in the vault but never sealed: what a failed seal leaves behind.
        yield* a!.accounts.publish(FORGE, fieldsOf("github"));
        yield* ProviderCredentialStore.saveAccountCredential(
          FORGE,
          NAMESPACE,
          new TextEncoder().encode("token-1"),
        ).pipe(Effect.provide(a!.base));
        yield* exchange(a!, b!);
        assert.isUndefined(yield* vaultOf(b!));

        const restarted = yield* a!.reopen;
        yield* join(restarted, [b!]);
        yield* exchange(restarted, b!);
        assert.strictEqual(yield* vaultOf(b!), "token-1");
      }),
    ),
);

it.effect("opens again after a restart a credential that did not open before", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = yield* fleetOf(2);
      yield* grantBoth(a!, b!);
      yield* exchange(a!, b!);
      yield* signIn(a!, "token-1");
      yield* exchange(a!, b!);
      // What a build that cannot open leaves: the head marked done, nothing received.
      const { sql } = Context.get(b!.base, FleetDatabase.FleetDatabase);
      yield* sql`DELETE FROM secret_received`;
      yield* ProviderCredentialStore.removeAccountCredential(FORGE, NAMESPACE).pipe(
        Effect.provide(b!.base),
      );

      const restarted = yield* b!.reopen;
      yield* join(restarted, [a!]);
      yield* restarted.sync.applyReceived;
      assert.strictEqual(yield* vaultOf(b!), "token-1");
    }),
  ),
);

it.effect("shares an endpoint account only once every member reads endpoints, key unchanged", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = yield* fleetOf(2);
      yield* grantBoth(a!, b!);
      yield* exchange(a!, b!);
      const fields = {
        ...fieldsOf("opencode-api-key"),
        endpoint: {
          api: "openaiCompatible" as const,
          baseUrl: "https://models.example.com/v1",
          models: ["big-model"],
        },
      };
      // B has not advertised `accounts.endpoint`: an older machine would drop the upsert.
      const refused = yield* a!.accounts.publish(HARNESS, fields).pipe(Effect.flip);
      assert.strictEqual(refused._tag, "FleetAccountsOutdatedError");

      yield* a!.policy.advertise(b!.transport, ["accounts.endpoint"]);
      yield* a!.accounts.publish(HARNESS, fields);
      yield* ProviderCredentialStore.saveAccountCredential(
        HARNESS,
        ProviderCredentialStore.OPENCODE_API_KEY_NAMESPACE,
        new TextEncoder().encode("sk-endpoint-key"),
      ).pipe(Effect.provide(a!.base));
      assert.isTrue(yield* a!.sync.publish(HARNESS));
      yield* exchange(a!, b!);

      // B does not hold the lease, yet launches with the whole key: an API key has no refresh half.
      assert.notStrictEqual((yield* b!.sync.leases).get(HARNESS)?.holder, b!.identity.author);
      assert.strictEqual(
        yield* vaultOf(b!, HARNESS, ProviderCredentialStore.OPENCODE_API_KEY_NAMESPACE),
        "sk-endpoint-key",
      );
      assert.deepStrictEqual(
        (yield* b!.accounts.snapshot).get(HARNESS)?.fields?.endpoint,
        fields.endpoint,
      );
    }),
  ),
);
