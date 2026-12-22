import { assert, it } from "@effect/vitest";
import {
  AccountId,
  accountInstanceId,
  DEFAULT_SERVER_SETTINGS,
  type EnvironmentMachineKind,
  FLEET_ACTIVE_DOMAINS,
  FLEET_DEFAULT_GROUP,
  FLEET_GATED_CAPABILITIES,
  FLEET_PORTABLE_SETTINGS,
  FLEET_SECRETS_DOMAIN,
  FLEET_USAGE_DOMAIN,
  type FleetDesiredValue,
  type FleetDomain,
  type FleetEnvelope,
  type FleetOperation,
  type FleetReplicaRequest,
  type FleetReplicaResponse,
  type FleetView,
  fleetSettingProvenance,
} from "@noli/contracts";
import * as Digest from "effect/crypto/Digest";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import * as SqlClient from "effect/sql/SqlClient";
import * as TestClock from "effect/testing/TestClock";
import * as SubscriptionRef from "effect/SubscriptionRef";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerMachine from "../environment/ServerEnvironmentMachine.ts";
import * as FleetUsage from "../usageLedger/FleetUsage.ts";
import * as FleetAccounts from "./FleetAccounts.ts";
import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import * as FleetMembers from "./FleetMembers.ts";
import * as FleetPeers from "./FleetPeers.ts";
import * as FleetPolicy from "./FleetPolicy.ts";
import * as FleetSecrets from "./FleetSecrets.ts";
import * as FleetSecretSync from "./FleetSecretSync.ts";
import * as FleetSync from "./FleetSync.ts";
import * as FleetUsageReadings from "./FleetUsageReadings.ts";
import AlignMachineGrants from "./Migrations/015_AlignMachineGrants.ts";
import * as FleetTransport from "./FleetTransport.ts";
import { fleetPrivateKeyFromSeed, fleetPublicKeyBytes } from "./fleetSignature.ts";

const seedOf = (byte: number) => new Uint8Array(32).fill(byte);
const keyOf = (byte: number) =>
  Buffer.from(fleetPublicKeyBytes(fleetPrivateKeyFromSeed(seedOf(byte)))).toString("base64");
const set = (value: unknown) => ({ mode: "set", value }) as FleetDesiredValue;

// Each machine keeps its own vault.
const layerVault = Layer.effect(
  ServerSecretStore.ServerSecretStore,
  Effect.sync(() => {
    const vault = new Map<string, Uint8Array>();
    return ServerSecretStore.ServerSecretStore.of({
      get: (name) => Effect.sync(() => Option.fromUndefinedOr(vault.get(name))),
      set: (name, value) => Effect.sync(() => void vault.set(name, value)),
      remove: (name) => Effect.sync(() => void vault.delete(name)),
      create: () => Effect.die("unused"),
      getOrCreateRandom: (name, bytes) =>
        Effect.sync(() => {
          const value = vault.get(name) ?? new Uint8Array(bytes).fill(9);
          vault.set(name, value);
          return value;
        }),
    });
  }),
);

const layerFleet = (seed: Uint8Array) =>
  FleetPeers.layer.pipe(
    Layer.provideMerge(FleetUsageReadings.layer),
    Layer.provideMerge(FleetSecretSync.layer),
    Layer.provideMerge(FleetMembers.layer),
    Layer.provideMerge(FleetUsage.layer),
    Layer.provideMerge(FleetAccounts.layer),
    Layer.provideMerge(FleetPolicy.layer),
    Layer.provideMerge(FleetJournal.layer),
    Layer.provideMerge(FleetDatabase.layerMemory),
    Layer.provideMerge(FleetSecrets.layer),
    Layer.provideMerge(FleetIdentity.layerFromSeed(seed)),
    Layer.provideMerge(Layer.fresh(layerVault)),
    Layer.provideMerge(Digest.layerWebCrypto),
  );

it.effect("pins a peer's first key and refuses a changed one until it is approved", () =>
  Effect.gen(function* () {
    const peers = yield* FleetPeers.FleetPeers;
    const first = yield* peers.admit("server.x", { publicKey: keyOf(5), group: null });
    assert.deepEqual(first, { _tag: "Admitted", group: FLEET_DEFAULT_GROUP });
    assert.strictEqual((yield* peers.members(["server.x"])).size, 1);

    const changed = yield* peers.admit("server.x", { publicKey: keyOf(6), group: null });
    assert.deepEqual(changed, { _tag: "Refused", refusal: "key_changed" });
    assert.isTrue((yield* peers.pins).get("server.x")?.keyChanged);
    assert.strictEqual((yield* peers.members(["server.x"])).size, 0);

    assert.isTrue(yield* peers.approveKey("server.x"));
    const approved = yield* peers.admit("server.x", { publicKey: keyOf(6), group: null });
    assert.strictEqual(approved._tag, "Admitted");
    assert.isFalse((yield* peers.pins).get("server.x")?.keyChanged);

    const own = yield* peers.admit("server.self", { publicKey: keyOf(1), group: null });
    assert.deepEqual(own, { _tag: "Refused", refusal: "invalid" });
  }).pipe(Effect.provide(layerFleet(seedOf(1)))),
);

it.effect("keeps one key per machine across the transports that reach it", () =>
  Effect.gen(function* () {
    const peers = yield* FleetPeers.FleetPeers;
    yield* peers.admit("server.m", { publicKey: keyOf(5), group: null });
    // The same machine dialling in with another key gets nothing until a local approval.
    const other = yield* peers.admit("controller.m", { publicKey: keyOf(6), group: null });
    assert.deepEqual(other, { _tag: "Refused", refusal: "key_changed" });
    assert.strictEqual((yield* peers.members(["server.m", "controller.m"])).size, 1);
    const same = yield* peers.admit("controller.n", { publicKey: keyOf(7), group: null });
    assert.strictEqual(same._tag, "Admitted");

    // Approval names the key the approver saw; a different one waiting is refused.
    const shown = (yield* peers.pins).get("controller.m")?.pendingAuthor;
    assert.isDefined(shown);
    assert.isFalse(yield* peers.approveKey("controller.m", "someone-else"));
    assert.isTrue(yield* peers.approveKey("controller.m", shown));
    // The approved key is the machine's: the transport that kept the old one now waits.
    assert.deepEqual(yield* peers.admit("controller.m", { publicKey: keyOf(6), group: null }), {
      _tag: "Admitted",
      group: FLEET_DEFAULT_GROUP,
    });
    assert.deepEqual(yield* peers.admit("server.m", { publicKey: keyOf(5), group: null }), {
      _tag: "Refused",
      refusal: "key_changed",
    });
  }).pipe(Effect.provide(layerFleet(seedOf(1)))),
);

it.effect("shares every category with a new sync pairing, once, and only after the baseline", () =>
  Effect.gen(function* () {
    const peers = yield* FleetPeers.FleetPeers;
    const journal = yield* FleetJournal.FleetJournal;
    const { sql } = yield* FleetDatabase.FleetDatabase;
    const grantedFor = (transport: string) =>
      journal.grants.pipe(
        Effect.map((grants) =>
          grants
            .filter((grant) => grant.peer === transport && grant.granted)
            .map((grant) => grant.domain)
            .sort(),
        ),
      );
    // Until Mesh has answered once, no pairing can be told apart from one made before.
    assert.isFalse(yield* peers.grantNewPairing("server.new"));
    yield* peers.recordPairingBaseline(["server.old", "controller.chosen"]);
    assert.isFalse(yield* peers.grantNewPairing("server.old"));

    assert.isTrue(yield* peers.grantNewPairing("server.new"));
    assert.deepEqual(yield* grantedFor("server.new"), [...FLEET_ACTIVE_DOMAINS].sort());
    // The same machine dialling in later is that machine, with the same choices.
    assert.deepEqual(yield* grantedFor("controller.new"), [...FLEET_ACTIVE_DOMAINS].sort());
    assert.isFalse(yield* peers.grantNewPairing("server.new"));

    // Reached the other way with a choice made, a machine keeps it.
    yield* sql`
      INSERT INTO domain_grants (peer, domain, granted_ms, revoked_ms)
      VALUES ('controller.chosen', ${FLEET_SECRETS_DOMAIN}, 1, 2)
    `;
    assert.isFalse(yield* peers.grantNewPairing("server.chosen"));
    assert.deepEqual(yield* grantedFor("server.chosen"), []);

    // Forgotten both ways, pairing it again is a fresh choice.
    yield* peers.forgetPairing("server.new", new Set());
    yield* peers.forgetPairing("controller.new", new Set());
    assert.deepEqual(yield* grantedFor("server.new"), []);
    assert.isTrue(yield* peers.grantNewPairing("server.new"));
  }).pipe(Effect.provide(layerFleet(seedOf(1)))),
);

it.effect("a category turned off stays off for the direction paired later", () =>
  Effect.gen(function* () {
    const peers = yield* FleetPeers.FleetPeers;
    const journal = yield* FleetJournal.FleetJournal;
    yield* peers.recordPairingBaseline([]);
    yield* peers.admit("server.m", { publicKey: keyOf(5), group: null });
    assert.isTrue(yield* peers.grantNewPairing("server.m"));
    const member = FleetJournal.fleetMember("server.m", Buffer.from(keyOf(5), "base64"));
    assert.isDefined(member);
    yield* journal.setGrant({
      authority: { group: "g", members: new Map([["server.m", member!]]) },
      peer: "server.m",
      domain: FLEET_USAGE_DOMAIN,
      granted: false,
    });
    // The machine dialling in later is the same machine, with usage still off.
    const usage = (yield* journal.grants).filter((grant) => grant.domain === FLEET_USAGE_DOMAIN);
    assert.deepEqual(
      usage.map((grant) => [grant.peer, grant.granted]),
      [
        ["controller.m", false],
        ["server.m", false],
      ],
    );
  }).pipe(Effect.provide(layerFleet(seedOf(1)))),
);

it.effect("adopts the local group, else the peer's, and refuses two different groups", () =>
  Effect.gen(function* () {
    const peers = yield* FleetPeers.FleetPeers;
    const policy = yield* FleetPolicy.FleetPolicy;
    assert.deepEqual(yield* peers.admit("server.a", { publicKey: keyOf(5), group: "g-remote" }), {
      _tag: "Admitted",
      group: "g-remote",
    });
    yield* policy.join({ group: "g-local", members: new Map() });
    assert.strictEqual((yield* peers.bootstrap).group, "g-local");
    assert.deepEqual(yield* peers.admit("server.b", { publicKey: keyOf(6), group: "g-other" }), {
      _tag: "Refused",
      refusal: "group_mismatch",
    });
    assert.deepEqual(yield* peers.admit("server.c", { publicKey: keyOf(7), group: null }), {
      _tag: "Admitted",
      group: "g-local",
    });
  }).pipe(Effect.provide(layerFleet(seedOf(1)))),
);

interface Machine {
  readonly sync: FleetSync.FleetSync["Service"];
  readonly policy: FleetPolicy.FleetPolicy["Service"];
  readonly identity: FleetIdentity.FleetIdentity["Service"];
  readonly journal: FleetJournal.FleetJournal["Service"];
  readonly accounts: FleetAccounts.FleetAccounts["Service"];
  readonly readings: FleetUsageReadings.FleetUsageReadings["Service"];
}

const CONTROLLER_A = "a".repeat(64);
const INSTANCE_B = "instance-b";

interface FakeLink {
  /** The controller this machine is to the server it dials. */
  readonly controllerId: string;
  readonly peers: SubscriptionRef.SubscriptionRef<FleetTransport.FleetTransportPeers>;
  target: FleetSync.FleetSync["Service"] | undefined;
  readonly posted: Array<FleetReplicaRequest>;
  intercept: ((frame: FleetReplicaRequest) => FleetReplicaResponse | undefined) | undefined;
  /** Rewrites the server's answer after it handled the frame, unlike `intercept`. */
  answered:
    | ((frame: FleetReplicaRequest, answer: FleetReplicaResponse) => FleetReplicaResponse)
    | undefined;
  readonly reached: PubSub.PubSub<string>;
}

const fakeTransport = (link: FakeLink) =>
  Layer.succeed(
    FleetTransport.FleetTransport,
    FleetTransport.FleetTransport.of({
      peers: SubscriptionRef.get(link.peers),
      peerChanges: SubscriptionRef.changes(link.peers),
      reached: Stream.fromPubSub(link.reached),
      post: (_instanceId, frame) =>
        Effect.suspend(() => {
          link.posted.push(frame);
          const intercepted = link.intercept?.(frame);
          if (intercepted !== undefined) return Effect.succeed(intercepted);
          return link.target === undefined
            ? Effect.fail(new FleetTransport.FleetTransportError({ reason: "unreachable" }))
            : link.target
                .serve(FleetSync.controllerTransport(link.controllerId), frame)
                .pipe(Effect.map((answer) => link.answered?.(frame, answer) ?? answer));
        }),
    }),
  );

const makeLink = (peers: FleetTransport.FleetTransportPeers, controllerId = CONTROLLER_A) =>
  Effect.gen(function* () {
    const link: FakeLink = {
      controllerId,
      peers: yield* SubscriptionRef.make(peers),
      target: undefined,
      posted: [],
      intercept: undefined,
      answered: undefined,
      reached: yield* PubSub.unbounded<string>(),
    };
    return link;
  });

const start = (seed: Uint8Array, link: FakeLink, icon: EnvironmentMachineKind = "server") =>
  Effect.gen(function* () {
    const context = yield* Layer.build(
      FleetSync.layerWorker.pipe(
        Layer.provideMerge(layerFleet(seed)),
        Layer.provide(fakeTransport(link)),
        Layer.provide(
          Layer.succeed(
            ServerMachine.ServerMachine,
            ServerMachine.ServerMachine.of({
              detected: Effect.succeed(icon),
              icon: Effect.succeed(icon),
              iconChanges: Stream.empty,
            }),
          ),
        ),
      ),
    );
    return yield* Effect.gen(function* () {
      const machine: Machine = {
        sync: yield* FleetSync.FleetSync,
        policy: yield* FleetPolicy.FleetPolicy,
        identity: yield* FleetIdentity.FleetIdentity,
        journal: yield* FleetJournal.FleetJournal,
        accounts: yield* FleetAccounts.FleetAccounts,
        readings: yield* FleetUsageReadings.FleetUsageReadings,
      };
      return machine;
    }).pipe(Effect.provide(context));
  });

// Every exchange ends by publishing status, so a condition is rechecked after each one.
const until = <E>(machine: Machine, check: Effect.Effect<boolean, E>) =>
  machine.sync.statusChanges.pipe(
    Stream.mapEffect(() => check),
    Stream.filter((done) => done),
    Stream.runHead,
  );

const shows = (machine: Machine, field: string, desired: FleetDesiredValue) =>
  machine.policy.snapshot.pipe(
    Effect.map((snapshot) => JSON.stringify(snapshot.fleet.get(field)) === JSON.stringify(desired)),
  );

/** A dials B: B lists A as a fleet-sync controller, A lists B as a server. */
const pair = (linked: boolean, iconOfA?: EnvironmentMachineKind) =>
  Effect.gen(function* () {
    const toA = yield* makeLink({
      servers: [],
      controllers: linked ? [{ controllerId: CONTROLLER_A, name: "A" }] : [],
    });
    const b = yield* start(seedOf(2), toA);
    const fromA = yield* makeLink({
      servers: linked ? [{ instanceId: INSTANCE_B, name: "B" }] : [],
      controllers: [],
    });
    fromA.target = b.sync;
    const a = yield* start(seedOf(1), fromA, iconOfA);
    const link = Effect.gen(function* () {
      yield* SubscriptionRef.set(toA.peers, {
        servers: [],
        controllers: [{ controllerId: CONTROLLER_A, name: "A" }],
      });
      yield* SubscriptionRef.set(fromA.peers, {
        servers: [{ instanceId: INSTANCE_B, name: "B" }],
        controllers: [],
      });
    });
    return { a, b, fromA, link };
  });

const syncedWithB = (a: Machine) =>
  until(
    a,
    a.sync.status.pipe(
      Effect.map((status) =>
        status.peers.some(
          (peer) =>
            peer.transport === FleetSync.serverTransport(INSTANCE_B) &&
            peer.problem === null &&
            peer.lastExchangeMs !== null,
        ),
      ),
    ),
  );

it.effect("two machines converge on policy edits both ways over one dialled direction", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pair(true);
      yield* syncedWithB(a);
      assert.strictEqual((yield* a.sync.status).group, FLEET_DEFAULT_GROUP);

      // The worker wakes on the append alone: nothing here asks it to sync.
      yield* a.policy.edit({ field: "/branchNamePrefix", desired: set("from-a"), scope: "fleet" });
      yield* until(b, shows(b, "/branchNamePrefix", set("from-a")));

      // B cannot dial A; A's long poll on B carries B's change back.
      yield* b.policy.edit({ field: "/reviewGuidesEnabled", desired: set(true), scope: "fleet" });
      yield* until(a, shows(a, "/reviewGuidesEnabled", set(true)));
    }),
  ),
);

const offers = (machine: Machine, transport: string, domains: ReadonlyArray<FleetDomain>) =>
  until(
    machine,
    machine.sync.status.pipe(
      Effect.map((status) =>
        status.peers.some(
          (peer) =>
            peer.transport === transport && JSON.stringify(peer.offers) === JSON.stringify(domains),
        ),
      ),
    ),
  );

it.effect("status lists the domains a peer shares back once both machines turn them on", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pair(true);
      const toB = FleetSync.serverTransport(INSTANCE_B);
      const toA = FleetSync.controllerTransport(CONTROLLER_A);
      yield* syncedWithB(a);
      yield* offers(a, toB, ["fleet.policy"]);

      yield* b.sync.setGrant({ transport: toA, domain: "fleet.accounts", granted: true });
      yield* a.sync.setGrant({ transport: toB, domain: "fleet.accounts", granted: true });
      yield* offers(a, toB, ["fleet.policy", "fleet.accounts"]);
      yield* offers(b, toA, ["fleet.policy", "fleet.accounts"]);
    }),
  ),
);

const READ_ACCOUNT = AccountId.make("6f1d3c2b-8a4e-4f5d-9c7b-0e1a2b3c4d5e");

/** A shares a Codex account with B: A, its origin, holds the lease and reads; B follows. */
const sharedAccount = Effect.gen(function* () {
  const { a, b } = yield* pair(true);
  const toB = FleetSync.serverTransport(INSTANCE_B);
  const toA = FleetSync.controllerTransport(CONTROLLER_A);
  yield* syncedWithB(a);
  yield* b.sync.setGrant({ transport: toA, domain: "fleet.accounts", granted: true });
  yield* a.sync.setGrant({ transport: toB, domain: "fleet.accounts", granted: true });
  yield* a.accounts.publish(READ_ACCOUNT, {
    kind: "codex",
    label: "Work",
    identity: { email: "work@example.com" },
    enabled: true,
    order: 0,
    weight: 1,
  });
  const instance = accountInstanceId(READ_ACCOUNT);
  yield* until(b, b.readings.seam.role(instance).pipe(Effect.map((role) => role === "follow")));
  assert.strictEqual(yield* a.readings.seam.role(instance), "read");
  return { a, b, instance };
});

it.effect("one machine reads a shared account's limits, and the other follows its readings", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b, instance } = yield* sharedAccount;

      const followed = yield* b.readings.seam
        .followed(instance)
        .pipe(Stream.runHead, Effect.forkChild);
      const limits = {
        checkedAt: "2026-12-14T23:00:00.000Z",
        windows: [{ id: "five_hour", kind: "session", label: "Session", usedPercent: 42 }],
      } as const;
      yield* a.readings.seam.publish(
        instance,
        { limits, label: "Plus" },
        { answered: {}, urgent: false },
      );
      assert.deepStrictEqual(Option.getOrUndefined(yield* Fiber.join(followed)), {
        limits,
        label: "Plus",
      });

      // B's request reaches A, its reader, as demand it answers.
      const demanded = yield* a.readings.seam
        .demands(instance)
        .pipe(Stream.runHead, Effect.forkChild);
      yield* b.readings.seam.request(instance, { urgent: false, capable: true });
      assert.strictEqual(Option.getOrUndefined(yield* Fiber.join(demanded)), false);
      assert.isFalse((yield* a.readings.seam.begin(instance)).urgent);
      // An urgent ask marks the reader's ticket, so no reading made before it answers it.
      yield* b.readings.seam
        .request(instance, { urgent: true, capable: true })
        .pipe(Effect.forkChild);
      yield* until(a, a.readings.seam.begin(instance).pipe(Effect.map((ticket) => ticket.urgent)));
    }),
  ),
);

it.effect("a machine that asked takes over from a reader that stays silent", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b, instance } = yield* sharedAccount;
      // A never answers: nothing on it reads.
      yield* b.readings.seam.request(instance, { urgent: false, capable: true });
      yield* TestClock.adjust("2 minutes");
      yield* until(a, a.readings.seam.role(instance).pipe(Effect.map((role) => role === "follow")));
      // B waits for its claim to settle before its first read.
      assert.strictEqual(yield* b.readings.seam.role(instance), "follow");
      yield* TestClock.adjust("1 minute");
      assert.strictEqual(yield* b.readings.seam.role(instance), "read");
    }),
  ),
);

it.effect("a machine that asked takes over from a new reader that goes silent before reading", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { b, instance } = yield* sharedAccount;
      const fromA = FleetSync.controllerTransport(CONTROLLER_A);
      yield* b.readings.seam.request(instance, { urgent: false, capable: true });
      yield* TestClock.adjust("90 seconds");
      // Another machine claims the account, and is never heard from again.
      yield* b.readings.receive(fromA, [
        { accountId: READ_ACCOUNT, reader: { holder: "c".repeat(64), epoch: 1 } },
      ]);
      // The ask's own grace ends, but the claim gave the new reader a grace of its own.
      yield* TestClock.adjust("30 seconds");
      assert.strictEqual(yield* b.readings.seam.role(instance), "follow");
      yield* TestClock.adjust("90 seconds");
      yield* until(
        b,
        b.readings
          .versions(fromA)
          .pipe(
            Effect.map(
              (versions) => versions[READ_ACCOUNT]?.startsWith(`2:${b.identity.author}`) === true,
            ),
          ),
      );
      yield* TestClock.adjust("1 minute");
      assert.strictEqual(yield* b.readings.seam.role(instance), "read");
    }),
  ),
);

it.effect("a machine asks again once its reader answered with a failure", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b, instance } = yield* sharedAccount;
      const asked = yield* Queue.unbounded<boolean>();
      yield* a.readings.seam.demands(instance).pipe(
        Stream.runForEach((urgent) => Queue.offer(asked, urgent)),
        Effect.forkChild,
      );
      yield* b.readings.seam.request(instance, { urgent: false, capable: true });
      assert.strictEqual(yield* Queue.take(asked), false);
      // A's read fails; B hears of it, so its next ask is a new demand A answers again.
      const heard = yield* b.readings.seam
        .followed(instance)
        .pipe(Stream.runHead, Effect.forkChild);
      yield* a.readings.seam.attempt(instance, "failed");
      yield* Fiber.join(heard);
      yield* b.readings.seam.request(instance, { urgent: false, capable: true });
      assert.strictEqual(yield* Queue.take(asked), false);
    }),
  ),
);

it.effect("two solo journals joining keep a disagreement visible on both machines", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b, link } = yield* pair(false);
      yield* a.policy.edit({ field: "/branchNamePrefix", desired: set("alpha"), scope: "fleet" });
      yield* b.policy.edit({ field: "/branchNamePrefix", desired: set("beta"), scope: "fleet" });
      yield* link;
      const conflicted = (machine: Machine) =>
        machine.policy.conflicts.pipe(
          Effect.map(
            (conflicts) =>
              conflicts.length === 1 &&
              conflicts[0]?.field === "/branchNamePrefix" &&
              conflicts[0].candidates.length === 2,
          ),
        );
      yield* until(a, conflicted(a));
      yield* until(b, conflicted(b));
      assert.isUndefined((yield* a.policy.snapshot).fleet.get("/branchNamePrefix"));
    }),
  ),
);

it.effect("a failed capability probe fails closed", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, fromA, link } = yield* pair(false);
      fromA.intercept = (frame) =>
        "policy_capabilities" in frame ? { refused: "invalid" } : undefined;
      yield* link;
      yield* until(
        a,
        a.sync.status.pipe(
          Effect.map((status) => status.peers.some((peer) => peer.problem === "probe_failed")),
        ),
      );
      assert.isFalse(fromA.posted.some((frame) => "envelope" in frame || "watch" in frame));
      assert.strictEqual((yield* a.policy.authority).members.size, 0);
    }),
  ),
);

const NEEDS_UPDATE = "A paired machine needs updating before this can be shared.";

it.effect("an old peer blocks gated paths", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, fromA, link } = yield* pair(false);
      // B answers as a version from before gated capabilities.
      fromA.intercept = (frame) =>
        "policy_capabilities" in frame ? { policy_capabilities: 1, gated: [] } : undefined;
      yield* link;
      yield* syncedWithB(a);
      // An old server would refuse a probe that names capabilities.
      assert.isFalse(fromA.posted.some((frame) => "gated" in frame));
      assert.deepEqual(yield* a.policy.capabilities, { targets: false, client: false });
      for (const field of ["/targets/branchNamePrefix", "/client/confirmQuit"]) {
        const refused = yield* Effect.flip(
          a.policy.edit({ field, desired: set({ except: [] }), scope: "fleet" }),
        );
        assert.strictEqual(refused.message, NEEDS_UPDATE);
      }
    }),
  ),
);

it.effect("signs a machine's icon only once every machine holding statements can read it", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, fromA, link } = yield* pair(false, "laptop");
      // B answers as the version before icons, which would refuse a statement that names one. It
      // still hears A's probe, so it offers statements and A sends its own.
      fromA.answered = (_frame, answer) =>
        "policy_capabilities" in answer
          ? { ...answer, gated: answer.gated.filter((gated) => gated !== "members.machine") }
          : answer;
      yield* link;
      yield* syncedWithB(a);
      // What A signed, read from its own journal: sending holds back what B cannot read anyway.
      const { operations } = yield* a.journal.page({
        authority: yield* a.policy.authority,
        peer: FleetSync.serverTransport(INSTANCE_B),
        known: { "fleet.members": {} },
        accepted: { "fleet.members": [a.identity.author] },
      });
      const signed = operations.filter((op) => op.domain === "fleet.members");
      assert.isNotEmpty(signed);
      assert.isTrue(signed.every((op) => !Object.hasOwn(Object(op.payload), "machine")));
    }),
  ),
);

it.effect("an all-capable fleet allows gated paths on both machines", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b, fromA } = yield* pair(true);
      yield* syncedWithB(a);
      assert.deepEqual(yield* b.sync.serve("controller.other", { policy_capabilities: 1 }), {
        policy_capabilities: 1,
        gated: FLEET_GATED_CAPABILITIES,
      });
      // A learned B's capabilities from its answer and told B its own in a second probe.
      assert.deepInclude(fromA.posted, { policy_capabilities: 1, gated: FLEET_GATED_CAPABILITIES });
      assert.deepEqual(yield* a.policy.capabilities, { targets: true, client: true });
      assert.deepEqual(yield* b.policy.capabilities, { targets: true, client: true });
    }),
  ),
);

const CONTROLLER_C = "c".repeat(64);

it.effect("a setting edited on one machine reaches a machine it shares only through another", () =>
  Effect.scoped(
    Effect.gen(function* () {
      // A and C each dial B; A and C are not paired.
      const toB = yield* makeLink({
        servers: [],
        controllers: [
          { controllerId: CONTROLLER_A, name: "A" },
          { controllerId: CONTROLLER_C, name: "C" },
        ],
      });
      const b = yield* start(seedOf(2), toB);
      const fromA = yield* makeLink({
        servers: [{ instanceId: INSTANCE_B, name: "B" }],
        controllers: [],
      });
      fromA.target = b.sync;
      const a = yield* start(seedOf(1), fromA, "laptop");
      const fromC = yield* makeLink(
        { servers: [{ instanceId: INSTANCE_B, name: "B" }], controllers: [] },
        CONTROLLER_C,
      );
      fromC.target = b.sync;
      const c = yield* start(seedOf(3), fromC);
      yield* syncedWithB(a);
      yield* syncedWithB(c);

      yield* a.policy.edit({ field: "/branchNamePrefix", desired: set("from-a"), scope: "fleet" });
      yield* until(c, shows(c, "/branchNamePrefix", set("from-a")));
      yield* c.policy.edit({ field: "/reviewGuidesEnabled", desired: set(true), scope: "fleet" });
      yield* until(a, shows(a, "/reviewGuidesEnabled", set(true)));

      // Each names the other as B knows it, reached through B.
      const relayed = (yield* c.sync.status).relayed ?? [];
      assert.deepStrictEqual(
        relayed.map(({ author, name, via }) => ({ author, name, via })),
        [{ author: a.identity.author, name: "A", via: FleetSync.serverTransport(INSTANCE_B) }],
      );
      assert.isTrue(
        (yield* a.sync.status).relayed?.some((peer) => peer.author === c.identity.author),
      );
      // A's icon reaches C in A's own statement, once every machine holding it can read it.
      const iconOfA = Effect.map(
        c.sync.status,
        (status) => status.relayed?.find((peer) => peer.author === a.identity.author)?.machine,
      );
      yield* until(
        c,
        Effect.map(iconOfA, (icon) => icon === "laptop"),
      );
      assert.strictEqual(yield* iconOfA, "laptop");

      // Statements are signed when membership changes, never per exchange.
      const statements = Effect.map(
        b.journal.frontiers,
        (frontiers) => frontiers["fleet.members"]?.[b.identity.author],
      );
      const signed = yield* statements;
      assert.isDefined(signed);
      yield* a.policy.edit({ field: "/branchNamePrefix", desired: set("again"), scope: "fleet" });
      yield* until(c, shows(c, "/branchNamePrefix", set("again")));
      assert.strictEqual(yield* statements, signed);
    }),
  ),
);

it("leaves the members domain out of a page for a peer that predates it", () => {
  const statement = {
    id: { author: "author-a", seq: 3 },
    group: FLEET_DEFAULT_GROUP,
    domain: "fleet.members",
    key: "statement",
    payload: { members: [], capabilities: [] },
    context: { "author-a": 2 },
    signature: "",
  } as FleetOperation;
  const policyOp = operation(1, "fleet.policy", "/branchNamePrefix", null);
  const envelope = {
    protocol: 1,
    group: FLEET_DEFAULT_GROUP,
    sender: "author-a",
    frontier: { "fleet.policy": { "author-a": 1 }, "fleet.members": { "author-a": 3 } },
    authors: { "fleet.policy": ["author-a"], "fleet.members": ["author-a"] },
    operations: [statement, policyOp],
    more: false,
  } as FleetEnvelope;
  const old = FleetSync.pageFor(
    envelope,
    new Set(["targets", "client", "accounts.endpoint", "usage"]),
  );
  assert.deepStrictEqual(Object.keys(old.frontier), ["fleet.policy"]);
  assert.deepStrictEqual(Object.keys(old.authors), ["fleet.policy"]);
  assert.deepStrictEqual(old.operations, [policyOp]);
  assert.strictEqual(FleetSync.pageFor(envelope, new Set(FLEET_GATED_CAPABILITIES)), envelope);
});

const operation = (seq: number, domain: FleetDomain, key: string, payload: unknown) =>
  ({
    id: { author: "author-a", seq },
    group: FLEET_DEFAULT_GROUP,
    domain,
    key,
    payload,
    context: {},
    signature: "",
  }) as FleetOperation;

it("holds back the first operation a peer lacks a capability for, and the rest of its domain", () => {
  const account = { op: "upsert", origin: "author-a", account: {} };
  const envelope: FleetEnvelope = {
    protocol: 1,
    group: FLEET_DEFAULT_GROUP,
    sender: "author-a",
    frontier: {},
    authors: {},
    operations: [
      operation(1, "fleet.policy", "/branchNamePrefix", { profile: "fleet" }),
      operation(2, "fleet.policy", "/targets/branchNamePrefix", { profile: "fleet" }),
      operation(3, "fleet.policy", "/reviewGuidesEnabled", { profile: "fleet" }),
      operation(1, "fleet.accounts", "account.x", account),
      operation(2, "fleet.accounts", "account.y", {
        ...account,
        account: { endpoint: "https://example.invalid" },
      }),
      operation(3, "fleet.accounts", "account.x", { op: "withdraw", retainLocal: false }),
      operation(1, "fleet.usage", "turn.a", {}),
    ],
    more: true,
  };
  const old = FleetSync.pageFor(envelope, new Set());
  assert.deepEqual(
    old.operations.map((op) => `${op.domain} ${op.key}`),
    ["fleet.policy /branchNamePrefix", "fleet.accounts account.x"],
  );
  assert.isFalse(old.more);
  assert.strictEqual(FleetSync.pageFor(envelope, new Set(FLEET_GATED_CAPABILITIES)), envelope);
  const withWindows: FleetEnvelope = {
    ...envelope,
    operations: [
      operation(1, "fleet.accounts", "account.y", {
        ...account,
        account: { endpoint: { contextWindows: {} } },
      }),
    ],
  };
  assert.lengthOf(FleetSync.pageFor(withWindows, new Set(["accounts.endpoint"])).operations, 0);
  const targetsOnly = FleetSync.pageFor(envelope, new Set(["targets"]));
  assert.strictEqual(targetsOnly.operations.length, 4);
  // A peer from before `fleet.usage` receives none of it, whatever else it reads.
  const beforeUsage = FleetSync.pageFor(
    envelope,
    new Set(FLEET_GATED_CAPABILITIES.filter((capability) => capability !== "usage")),
  );
  assert.deepEqual(
    beforeUsage.operations.map((op) => op.domain),
    [
      "fleet.policy",
      "fleet.policy",
      "fleet.policy",
      "fleet.accounts",
      "fleet.accounts",
      "fleet.accounts",
    ],
  );
});

it("counts the machines a peer holds accounts from that are not paired here", () => {
  // B holds A's accounts; C is this machine and pairs only with B.
  const authors = {
    "fleet.accounts": ["A", "B", "C", "E"],
    "fleet.secrets": ["A", "B", "C", "D"],
  };
  const frontier = {
    "fleet.accounts": { A: 3, B: 1, C: 2, E: 0, F: 9 },
    // Every member writes its sealing key here, so D added nothing to receive.
    "fleet.secrets": { A: 1, D: 1 },
  };
  // E holds nothing yet and F is no longer accepted by B.
  assert.strictEqual(FleetSync.unpairedAccountSources(authors, frontier, new Set(["B", "C"])), 1);
  assert.strictEqual(
    FleetSync.unpairedAccountSources(authors, frontier, new Set(["A", "B", "C"])),
    0,
  );
});

const firstView = (machine: Machine, check: (view: FleetView) => boolean) =>
  machine.sync.view.pipe(Stream.filter(check), Stream.runHead);

it.effect(
  "the view shows peers, grants, conflicts with machine names, and machine-only settings",
  () =>
    Effect.scoped(
      Effect.gen(function* () {
        const { a, b, link } = yield* pair(false);
        yield* a.policy.edit({ field: "/branchNamePrefix", desired: set("alpha"), scope: "fleet" });
        yield* b.policy.edit({ field: "/branchNamePrefix", desired: set("beta"), scope: "fleet" });
        yield* link;
        const transport = FleetSync.serverTransport(INSTANCE_B);
        const view = yield* firstView(
          a,
          (current) =>
            current.conflicts.length === 1 &&
            current.status.peers.some(
              (peer) => peer.transport === transport && peer.author !== null,
            ),
        );
        assert.strictEqual(view._tag, "Some");
        if (view._tag !== "Some") return;
        const [conflict] = view.value.conflicts;
        assert.strictEqual(conflict?.scope, "fleet");
        assert.strictEqual(conflict?.setting, "branchNamePrefix");
        assert.sameMembers(conflict?.candidates.map((candidate) => candidate.machine) ?? [], [
          null,
          "B",
        ]);
        assert.deepEqual(
          view.value.grants.filter((grant) => grant.transport === transport),
          [
            // A sync pairing made after the baseline shares every category.
            { transport, domain: "fleet.policy", granted: true },
            { transport, domain: "fleet.accounts", granted: true },
            { transport, domain: "fleet.secrets", granted: true },
            { transport, domain: "fleet.usage", granted: true },
          ],
        );

        // Picking a candidate ends the conflict on this machine at once.
        const beta = conflict!.candidates.find((candidate) => candidate.machine === "B")!;
        yield* a.sync.resolveConflict({
          scope: "fleet",
          setting: "branchNamePrefix",
          author: beta.author,
          seq: beta.seq,
        });
        yield* firstView(a, (current) => current.conflicts.length === 0);

        yield* a.sync.setGrant({ transport, domain: "fleet.policy", granted: false });
        yield* firstView(a, (current) =>
          current.grants.some((grant) => grant.transport === transport && !grant.granted),
        );

        const shown = { ...DEFAULT_SERVER_SETTINGS, branchNamePrefix: "beta" };
        yield* a.sync.setScope({ setting: "branchNamePrefix", scope: "machine" }, shown);
        yield* firstView(a, (current) => current.machineSettings.includes("branchNamePrefix"));
        assert.deepEqual((yield* a.policy.snapshot).machine.get("/branchNamePrefix"), set("beta"));
        yield* a.sync.setScope({ setting: "branchNamePrefix", scope: "fleet" }, shown);
        yield* firstView(a, (current) => !current.machineSettings.includes("branchNamePrefix"));

        const refused = yield* Effect.flip(a.sync.approveKey("server.nobody"));
        assert.strictEqual(refused.reason, "unknown_peer");
      }),
    ),
);

it.effect(
  "the view carries each setting's machines, overrides and fleet values, and stays small",
  () =>
    Effect.scoped(
      Effect.gen(function* () {
        const { a, b } = yield* pair(true);
        yield* syncedWithB(a);
        yield* a.policy.edit({ field: "/branchNamePrefix", desired: set("team"), scope: "fleet" });
        yield* a.sync.setScope(
          { setting: "reviewGuidesEnabled", scope: "machine" },
          DEFAULT_SERVER_SETTINGS,
        );
        yield* a.policy.setTargets({ setting: "branchNamePrefix", except: [b.identity.author] });
        const onA = yield* firstView(
          a,
          (current) => current.targets?.length === 1 && current.overrides?.length === 1,
        );
        assert.strictEqual(onA._tag, "Some");
        if (onA._tag !== "Some") return;
        assert.strictEqual(onA.value.author, a.identity.author);
        assert.deepEqual(onA.value.targets, [
          { setting: "branchNamePrefix", except: [b.identity.author] },
        ]);
        assert.deepEqual(onA.value.overrides, [
          { setting: "reviewGuidesEnabled", machines: [a.identity.author] },
        ]);
        assert.deepEqual(onA.value.fleetSettings, ["branchNamePrefix"]);
        assert.deepEqual(onA.value.capabilities, { targets: true, client: true });
        const here = { managed: false, changed: true };
        assert.strictEqual(fleetSettingProvenance(onA.value, "branchNamePrefix", here), "fleet");
        assert.strictEqual(
          fleetSettingProvenance(onA.value, "reviewGuidesEnabled", here),
          "override",
        );
        assert.strictEqual(
          fleetSettingProvenance(onA.value, "agentInstructions", here),
          "local-file",
        );

        const onB = yield* firstView(b, (current) => current.targets?.length === 1);
        assert.strictEqual(onB._tag, "Some");
        if (onB._tag !== "Some") return;
        assert.strictEqual(
          fleetSettingProvenance(onB.value, "branchNamePrefix", here),
          "not-applied",
        );

        // Every replicated setting leaving a machine out still makes a small view.
        for (const setting of FLEET_PORTABLE_SETTINGS) {
          yield* a.policy.setTargets({ setting, except: [b.identity.author] });
        }
        const full = yield* firstView(
          a,
          (current) => current.targets?.length === FLEET_PORTABLE_SETTINGS.length,
        );
        assert.strictEqual(full._tag, "Some");
        if (full._tag !== "Some") return;
        assert.isBelow(JSON.stringify(full.value).length, 16_384);
      }),
    ),
);

it.effect("asks a server that did not answer again soon, not only at the fallback", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const toA = yield* makeLink({
        servers: [],
        controllers: [{ controllerId: CONTROLLER_A, name: "A" }],
      });
      const b = yield* start(seedOf(2), toA);
      // B does not answer yet, as right after a start.
      const fromA = yield* makeLink({
        servers: [{ instanceId: INSTANCE_B, name: "B" }],
        controllers: [],
      });
      const a = yield* start(seedOf(1), fromA);
      yield* until(
        a,
        a.sync.status.pipe(
          Effect.map((status) => status.peers.some((peer) => peer.problem === "unreachable")),
        ),
      );
      fromA.target = b.sync;
      yield* TestClock.adjust("30 seconds");
      yield* syncedWithB(a);
    }),
  ),
);

it.effect("asks a server that did not answer again as soon as anything reaches it", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const toA = yield* makeLink({
        servers: [],
        controllers: [{ controllerId: CONTROLLER_A, name: "A" }],
      });
      const b = yield* start(seedOf(2), toA);
      const fromA = yield* makeLink({
        servers: [{ instanceId: INSTANCE_B, name: "B" }],
        controllers: [],
      });
      const a = yield* start(seedOf(1), fromA);
      yield* until(
        a,
        a.sync.status.pipe(
          Effect.map((status) => status.peers.some((peer) => peer.problem === "unreachable")),
        ),
      );
      // Its route came up and a connection reached it, before the retry is due.
      fromA.target = b.sync;
      yield* PubSub.publish(fromA.reached, INSTANCE_B);
      yield* syncedWithB(a);
    }),
  ),
);

it("counts pairing again with a server as a change, so it is asked again at once", () => {
  const status = (completed: ReadonlyArray<string>) => ({
    available: true,
    enabled: true,
    state: "online",
    authUrl: null,
    error: null,
    instanceId: "instance-a",
    name: "A",
    peers: [],
    servers: [{ instanceId: INSTANCE_B, peerId: "peer-b", name: "B" }],
    controllers: [],
    pairings: completed.map((requestId) => ({
      requestId,
      peerId: "peer-b",
      instanceId: INSTANCE_B,
      name: "B",
      direction: "outgoing" as const,
      code: "",
      state: "complete",
      expiresMs: 0,
      error: null,
    })),
  });
  const paired = FleetTransport.peersOf(status(["first"]));
  assert.isTrue(FleetTransport.samePeers(paired, FleetTransport.peersOf(status(["first"]))));
  // The server may have refused fleet sync before and allow it since this pairing.
  assert.isFalse(
    FleetTransport.samePeers(paired, FleetTransport.peersOf(status(["first", "second"]))),
  );
});

it("counts a Mesh listing as complete only when the helper is on and online", () => {
  const status = (fields: object) =>
    ({ servers: [], controllers: [], pairings: [], ...fields }) as unknown as Parameters<
      typeof FleetTransport.peersOf
    >[0];
  assert.isTrue(
    FleetTransport.peersOf(status({ available: true, enabled: true, state: "online" })).available,
  );
  for (const fields of [
    { available: false, enabled: true, state: "online" },
    { available: true, enabled: false, state: "disabled" },
    { available: true, enabled: true, state: "needs_login" },
    { available: true, enabled: true, state: "starting" },
  ]) {
    assert.isFalse(FleetTransport.peersOf(status(fields)).available);
  }
});

it.effect("migration 015 gives each machine one key and one decision per domain", () =>
  Effect.gen(function* () {
    const { sql } = yield* FleetDatabase.FleetDatabase;
    const insertGrant = (peer: string, domain: string, granted: number, revoked: number | null) =>
      sql`INSERT INTO domain_grants (peer, domain, granted_ms, revoked_ms)
          VALUES (${peer}, ${domain}, ${granted}, ${revoked})`;
    // Machine a: two keys; controller.a was pinned last and keeps the machine's key.
    yield* sql`INSERT INTO peers (transport, public_key, pending_key, pinned_ms)
               VALUES ('server.a', ${keyOf(5)}, NULL, 1), ('controller.a', ${keyOf(6)}, NULL, 2)`;
    yield* insertGrant("server.a", FLEET_SECRETS_DOMAIN, 1, null);
    yield* insertGrant("server.a", "fleet.policy", 20, null);
    yield* insertGrant("controller.a", "fleet.policy", 1, 10);
    yield* insertGrant("controller.a", FLEET_USAGE_DOMAIN, 3, null);
    // Machine b: one key; choices differ per transport.
    yield* sql`INSERT INTO peers (transport, public_key, pending_key, pinned_ms)
               VALUES ('server.b', ${keyOf(7)}, NULL, 1), ('controller.b', ${keyOf(7)}, NULL, 1)`;
    yield* insertGrant("server.b", "fleet.policy", 5, null);
    yield* insertGrant("controller.b", "fleet.policy", 1, 3);
    yield* insertGrant("server.b", "fleet.accounts", 1, 10);
    yield* insertGrant("controller.b", "fleet.accounts", 10, null);
    yield* insertGrant("server.b", FLEET_USAGE_DOMAIN, 1, 4);
    yield* insertGrant("controller.b", FLEET_USAGE_DOMAIN, 9, null);
    // Machine c: reached one way only, with Settings refused.
    yield* insertGrant("server.c", "fleet.policy", 1, 2);

    yield* AlignMachineGrants.pipe(Effect.provideService(SqlClient.SqlClient, sql));

    const pins = yield* sql<{
      readonly transport: string;
      readonly public_key: string;
      readonly pending_key: string | null;
    }>`SELECT transport, public_key, pending_key FROM peers WHERE transport LIKE '%.a'`;
    // The other transport takes the kept key and waits on nothing it would never present.
    for (const pin of pins) {
      assert.strictEqual(pin.public_key, keyOf(6));
      assert.isNull(pin.pending_key);
    }
    const decisions = yield* sql<{
      readonly peer: string;
      readonly domain: string;
      readonly granted: number;
    }>`SELECT peer, domain, revoked_ms IS NULL AS granted FROM domain_grants ORDER BY peer, domain`;
    const of = (peer: string) =>
      Object.fromEntries(
        decisions.filter((row) => row.peer === peer).map((row) => [row.domain, row.granted === 1]),
      );
    // The quarantined key's own choices are gone; it takes the machine's.
    assert.deepEqual(of("server.a"), of("controller.a"));
    assert.deepEqual(of("controller.a"), { "fleet.policy": false, "fleet.usage": true });
    // Any refusal of Settings stands; a refusal wins a tie; otherwise the latest choice wins.
    assert.deepEqual(of("server.b"), of("controller.b"));
    assert.deepEqual(of("server.b"), {
      "fleet.accounts": false,
      "fleet.policy": false,
      "fleet.usage": true,
    });
    // The direction never seen yet carries the refusal too, for when it pairs.
    assert.deepEqual(of("controller.c"), { "fleet.policy": false });
  }).pipe(Effect.provide(layerFleet(seedOf(1)))),
);

it.effect("forgets only the pairings Mesh no longer lists", () =>
  Effect.gen(function* () {
    const peers = yield* FleetPeers.FleetPeers;
    const { sql } = yield* FleetDatabase.FleetDatabase;
    yield* peers.recordPairingBaseline(["server.x", "controller.x", "controller.low", "server.y"]);
    for (const peer of ["server.x", "controller.x", "controller.low", "server.y", "server.z"]) {
      yield* sql`INSERT INTO domain_grants (peer, domain, granted_ms, revoked_ms)
                 VALUES (${peer}, ${FLEET_SECRETS_DOMAIN}, 1, NULL)`;
    }
    yield* peers.forgetUnlisted(new Set(["server.x"]), new Set(["low"]));
    const known = yield* sql<{ readonly machine_id: string; readonly direction: string }>`
      SELECT machine_id, direction FROM known_machines ORDER BY machine_id, direction
    `;
    assert.deepEqual(
      known.map((row) => `${row.machine_id}:${row.direction}`),
      ["low:controller_sync", "x:dialed"],
    );
    const granted = yield* sql<{ readonly peer: string }>`
      SELECT peer FROM domain_grants ORDER BY peer
    `;
    // Still paired the other way, or lowered to control: choices stay. Gone both ways: gone.
    assert.deepEqual(
      granted.map((row) => row.peer),
      ["controller.low", "controller.x", "server.x"],
    );
  }).pipe(Effect.provide(layerFleet(seedOf(1)))),
);

it.effect("the pinned key coming back clears a key that waited instead", () =>
  Effect.gen(function* () {
    const peers = yield* FleetPeers.FleetPeers;
    yield* peers.admit("server.w", { publicKey: keyOf(5), group: null });
    yield* peers.admit("server.w", { publicKey: keyOf(6), group: null });
    assert.isTrue((yield* peers.pins).get("server.w")?.keyChanged);
    const back = yield* peers.admit("server.w", { publicKey: keyOf(5), group: null });
    assert.strictEqual(back._tag, "Admitted");
    assert.isFalse((yield* peers.pins).get("server.w")?.keyChanged);
    assert.strictEqual((yield* peers.members(["server.w"])).size, 1);
  }).pipe(Effect.provide(layerFleet(seedOf(1)))),
);
