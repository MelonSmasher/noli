import {
  FLEET_ACCOUNTS_DOMAIN,
  FLEET_ACTIVE_DOMAINS,
  FLEET_GATED_CAPABILITIES,
  FLEET_MEMBERS_DOMAIN,
  FLEET_SECRETS_DOMAIN,
  type FleetDomain,
  type FleetDomainAuthors,
  type FleetDomainFrontiers,
  type FleetEnvelope,
  type FleetRefusal,
  type FleetPeerProblem,
  type FleetPeerStatus,
  type FleetRelayedPeer,
  type FleetReplicaRequest,
  type FleetReplicaResponse,
  type FleetResolveConflictInput,
  FleetRpcError,
  type FleetSetGrantInput,
  type FleetSetScopeInput,
  type FleetSyncStatus,
  type FleetView,
  type ServerSettings,
  decodeFleetPolicyValue,
  fleetOperationCapabilities,
  fleetMachineTransports,
  fleetPeerProblemExcludes,
} from "@noli/contracts";
import * as Exit from "effect/Exit";
import * as Option from "effect/Option";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";

import * as ServerMachine from "../environment/ServerEnvironmentMachine.ts";
import * as FleetUsage from "../usageLedger/FleetUsage.ts";
import * as FleetUsageReadings from "./FleetUsageReadings.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import * as FleetMembers from "./FleetMembers.ts";
import * as FleetPeers from "./FleetPeers.ts";
import * as FleetAccounts from "./FleetAccounts.ts";
import * as FleetPolicy from "./FleetPolicy.ts";
import * as FleetSecretSync from "./FleetSecretSync.ts";
import * as FleetTransport from "./FleetTransport.ts";
import { agreedFleetSettings, settingTargets } from "./policyTargets.ts";

/** Without any wake, every server is exchanged with this often. */
const FALLBACK_INTERVAL = Duration.minutes(5);
/** A watch answers unchanged after this long; the dialler's request outlives it. */
const WATCH_WAIT = Duration.seconds(25);
const WATCH_TIMEOUT = Duration.seconds(40);
const FRAME_TIMEOUT = Duration.seconds(60);
const RETRY_DELAY = Duration.seconds(30);
/** Each round pages at most one bounded envelope each way. */
const MAX_ROUNDS = 16;

export const serverTransport = (instanceId: string) => `server.${instanceId}`;
export const controllerTransport = (controllerId: string) => `controller.${controllerId}`;

interface PeerState {
  readonly transport: string;
  readonly direction: "server" | "controller";
  /** The id to dial; only servers are dialled. */
  readonly instanceId: string | undefined;
  name: string;
  problem: FleetPeerProblem | null;
  lastExchangeMs: number | null;
  /** Bootstrapped and probed since this process started, or since the last failure. */
  ready: boolean;
  /** Capabilities its latest probe advertised; held in memory and refreshed on each probe. */
  gated: ReadonlySet<string>;
  watcher: Fiber.Fiber<unknown> | undefined;
}

export class FleetSync extends Context.Service<
  FleetSync,
  {
    readonly status: Effect.Effect<FleetSyncStatus>;
    readonly statusChanges: Stream.Stream<FleetSyncStatus>;
    /** Answers one frame from a controller that already passed the ingress gate. */
    readonly serve: (
      transport: string,
      frame: FleetReplicaRequest,
    ) => Effect.Effect<FleetReplicaResponse>;
    /** Pushes the whole view on each change: status, grants, conflicts and machine-only settings. */
    readonly view: Stream.Stream<FleetView>;
    /** Local administrators only: accepts a peer's changed key, then syncs. */
    readonly approveKey: (
      transport: string,
      pendingAuthor?: string,
    ) => Effect.Effect<void, FleetRpcError>;
    /** Local administrators only. */
    readonly setGrant: (input: FleetSetGrantInput) => Effect.Effect<void, FleetRpcError>;
    readonly resolveConflict: (
      input: FleetResolveConflictInput,
    ) => Effect.Effect<void, FleetRpcError>;
    /** `shown` is the settings as this machine shows them, whose value a machine scope keeps. */
    readonly setScope: (
      input: FleetSetScopeInput,
      shown: ServerSettings,
    ) => Effect.Effect<void, FleetRpcError>;
    /** Exchanges with every server now. */
    readonly syncNow: Effect.Effect<void>;
  }
>()("noli/fleet/FleetSync") {}

type FleetAnswer = Exclude<FleetReplicaResponse, { readonly refused: FleetRefusal }>;
const isAnswer = (response: FleetReplicaResponse): response is FleetAnswer =>
  !("refused" in response);

const refusalOf = (error: { readonly _tag: string }): FleetRefusal =>
  error._tag === "FleetRecoveringError"
    ? "recovering"
    : error._tag === "FleetUnauthorizedError"
      ? "not_member"
      : "invalid";

const NONE: ReadonlySet<string> = new Set();

/**
 * Authors whose accounts the peer holds and accepts that reach this machine neither directly nor
 * relayed: one side predates relaying, or this machine pinned them and keeps them out itself.
 * Sign-ins are left out: every member writes its sealing key there, accounts or not.
 */
export const unpairedAccountSources = (
  authors: FleetDomainAuthors,
  frontier: FleetDomainFrontiers,
  paired: ReadonlySet<string>,
): number => {
  const accepted = new Set(authors[FLEET_ACCOUNTS_DOMAIN]);
  return Object.entries(frontier[FLEET_ACCOUNTS_DOMAIN] ?? {}).filter(
    ([author, seq]) => seq > 0 && accepted.has(author) && !paired.has(author),
  ).length;
};

/**
 * Holds back operations the peer did not advertise it can take. Later operations in the same
 * domain may depend on a held one, so that domain's page stops there until the peer updates.
 */
export const pageFor = (envelope: FleetEnvelope, gated: ReadonlySet<string>): FleetEnvelope => {
  // An older codec refuses the whole envelope over a domain name it does not know.
  if (!gated.has("members")) envelope = withoutMembers(envelope);
  const held = new Set<FleetDomain>();
  const operations = envelope.operations.filter((op) => {
    if (held.has(op.domain)) return false;
    if (fleetOperationCapabilities(op).every((capability) => gated.has(capability))) return true;
    held.add(op.domain);
    return false;
  });
  return held.size === 0 ? envelope : { ...envelope, operations, more: false };
};

const withoutMembers = (envelope: FleetEnvelope): FleetEnvelope => {
  if (!(FLEET_MEMBERS_DOMAIN in envelope.frontier)) return envelope;
  const { [FLEET_MEMBERS_DOMAIN]: _frontier, ...frontier } = envelope.frontier;
  const { [FLEET_MEMBERS_DOMAIN]: _authors, ...authors } = envelope.authors;
  return {
    ...envelope,
    frontier,
    authors,
    operations: envelope.operations.filter((op) => op.domain !== FLEET_MEMBERS_DOMAIN),
  };
};

// Only machines whose sharing reaches this one; one whose statement has not arrived shares nothing yet.
const relayedStatus = (authority: FleetJournal.FleetAuthority): Array<FleetRelayedPeer> =>
  [...(authority.relayed?.values() ?? [])]
    .map((relayed) => ({
      author: relayed.author,
      name: relayed.name,
      via: relayed.via,
      domains: FLEET_ACTIVE_DOMAINS.filter((domain) => FleetJournal.relayedIn(relayed, domain)),
      ...(relayed.machine === undefined ? {} : { machine: relayed.machine }),
    }))
    .filter((relayed) => relayed.domains.length > 0)
    .sort((a, b) => a.author.localeCompare(b.author));

const make = Effect.gen(function* () {
  const policy = yield* FleetPolicy.FleetPolicy;
  const members = yield* FleetMembers.FleetMembers;
  const accounts = yield* FleetAccounts.FleetAccounts;
  const secrets = yield* FleetSecretSync.FleetSecretSync;
  const usage = yield* FleetUsage.FleetUsage;
  const readings = yield* FleetUsageReadings.FleetUsageReadings;
  const journal = yield* FleetJournal.FleetJournal;
  const peers = yield* FleetPeers.FleetPeers;
  const identity = yield* FleetIdentity.FleetIdentity;
  const transport = yield* FleetTransport.FleetTransport;
  const machine = yield* ServerMachine.ServerMachine;
  const scope = yield* Effect.scope;

  const states = new Map<string, PeerState>();
  const exchangeLock = yield* Semaphore.make(1);
  const revision = yield* SubscriptionRef.make(0);
  const wakes = yield* Queue.sliding<void>(1);
  const initial: FleetSyncStatus = { group: null, recovering: false, peers: [] };
  const statusRef = yield* SubscriptionRef.make(initial);
  const wake = Queue.offer(wakes, undefined).pipe(Effect.asVoid);

  const publishStatus = Effect.gen(function* () {
    const authority = yield* policy.authority;
    const pins = yield* peers.pins.pipe(
      Effect.orElseSucceed(() => new Map<string, FleetPeers.FleetPin>()),
    );
    const recovering = yield* journal
      .signingPaused(authority)
      .pipe(Effect.orElseSucceed(() => false));
    // Pins outlive unpairing; only machines Mesh still lists count as paired. A new key waiting
    // for approval is still that machine, and its own row asks for the approval.
    const paired = new Set([identity.author]);
    for (const state of states.values()) {
      const pin = pins.get(state.transport);
      if (pin !== undefined) paired.add(pin.author);
      if (pin?.pendingAuthor !== undefined) paired.add(pin.pendingAuthor);
    }
    // A relayed machine's accounts reach this one through the peer, so it is not a gap; one whose
    // own statement has not arrived, as from a machine that predates relaying, still is.
    for (const relayed of authority.relayed?.values() ?? []) {
      if (FleetJournal.relayedIn(relayed, FLEET_ACCOUNTS_DOMAIN)) paired.add(relayed.author);
    }
    const list: Array<FleetPeerStatus> = (yield* Effect.forEach(states.values(), (state) =>
      // What a peer offers is stored at each exchange; before one this process saw, it is unknown.
      (state.lastExchangeMs === null
        ? Effect.succeedNone
        : Effect.all([
            journal.peerAuthors(state.transport),
            journal.peerFrontier(state.transport),
          ]).pipe(Effect.option)
      ).pipe(
        Effect.map((known): FleetPeerStatus => ({
          transport: state.transport,
          direction: state.direction,
          name: state.name,
          author: pins.get(state.transport)?.author ?? null,
          problem: pins.get(state.transport)?.keyChanged === true ? "key_changed" : state.problem,
          ...(pins.get(state.transport)?.pendingAuthor === undefined
            ? {}
            : { pendingAuthor: pins.get(state.transport)?.pendingAuthor }),
          lastExchangeMs: state.lastExchangeMs,
          ...(Option.isSome(known)
            ? {
                offers: FLEET_ACTIVE_DOMAINS.filter((domain) => domain in known.value[0]),
                unpairedAccountSources: unpairedAccountSources(...known.value, paired),
              }
            : {}),
        })),
      ),
    )).sort((a, b) => a.transport.localeCompare(b.transport));
    const relayed = relayedStatus(authority);
    yield* SubscriptionRef.set(statusRef, {
      group: authority.group.startsWith("solo.") ? null : authority.group,
      recovering,
      peers: list,
      ...(relayed.length === 0 ? {} : { relayed }),
    });
  });

  // This machine's statement follows its members, grants and their names. One that cannot be
  // signed yet, or failed, is tried again after the next exchange; membership stands meanwhile.
  // One publish at a time, and the flag clears before it reads anything, so a reason to sign that
  // arrives mid-publish is never lost.
  let statementDue = false;
  const statementLock = yield* Semaphore.make(1);
  const publishStatement = Effect.gen(function* () {
    if (!statementDue) return;
    statementDue = false;
    const outcome = yield* members.publish({
      authority: yield* policy.authority,
      // Every pinned machine Mesh lists, whatever its passing problem: a blip must not sign twice.
      // One in another fleet is pinned too, but is no machine of this one.
      paired: yield* peers.members(
        [...states.values()]
          .filter((state) => state.problem !== "group_mismatch")
          .map((state) => state.transport),
      ),
      names: new Map([...states.values()].map((state) => [state.transport, state.name])),
      machine: yield* machine.icon,
    });
    if (outcome === "deferred") statementDue = true;
    // Peers long-polling here and servers this machine dials learn of it, as of any other change.
    if (outcome === "signed") {
      yield* SubscriptionRef.update(revision, (value) => value + 1);
      yield* wake;
    }
  }).pipe(
    // Also on interruption: a peer's request that times out ends the fiber running it.
    Effect.onError(() => Effect.sync(() => (statementDue = true))),
    Effect.catchCause((cause) => Effect.logWarning("fleet-members.publish-failed", { cause })),
    statementLock.withPermits(1),
  );

  // Members are pinned peers Mesh still lists that have not refused this machine. Relayed machines
  // follow from their statements, and this machine's own statement follows its members and grants.
  const refreshMembership = Effect.fnUntraced(function* (group?: string) {
    const authority = yield* policy.authority;
    const joined = group ?? (authority.group.startsWith("solo.") ? undefined : authority.group);
    if (joined === undefined) return;
    const eligible = [...states.values()]
      .filter((state) => state.problem === null || !fleetPeerProblemExcludes(state.problem))
      .map((state) => state.transport);
    const direct = yield* peers.members(eligible);
    const pinned = new Set<string>();
    for (const pin of (yield* peers.pins).values()) {
      pinned.add(pin.author);
      if (pin.pendingAuthor !== undefined) pinned.add(pin.pendingAuthor);
    }
    const relayed = yield* members.relayed({ members: direct, pinned });
    yield* policy.join({ group: joined, members: direct, relayed });
    statementDue = true;
    yield* publishStatement;
  });

  // A statement received changes who is relayed, so membership is computed again before the
  // other domains apply with it.
  const applyAll = Effect.gen(function* () {
    if ((yield* members.applyReceived) > 0) yield* refreshMembership();
    else yield* publishStatement;
    yield* policy.applyReceived;
    yield* accounts.applyReceived;
    yield* secrets.applyReceived;
    yield* usage.applyReceived;
  });

  const reconcileWith = Effect.fnUntraced(function* (current: FleetTransport.FleetTransportPeers) {
    const listed = new Map<
      string,
      { direction: "server" | "controller"; name: string; instanceId?: string }
    >();
    for (const server of current.servers) {
      listed.set(serverTransport(server.instanceId), {
        direction: "server",
        name: server.name,
        instanceId: server.instanceId,
      });
    }
    for (const controller of current.controllers) {
      listed.set(controllerTransport(controller.controllerId), {
        direction: "controller",
        name: controller.name,
      });
    }
    // A helper that is not on and online lists nothing, even when it answers: only a complete
    // listing says what is still paired.
    const complete = current.available !== false;
    if (complete) yield* peers.recordPairingBaseline([...listed.keys()]);
    // From the recorded pairings, so one removed while this process was not watching goes too.
    if (complete) {
      yield* peers.forgetUnlisted(new Set(listed.keys()), new Set(current.pairedControllers ?? []));
    }
    for (const [key, state] of states) {
      if (listed.has(key)) continue;
      states.delete(key);
      yield* policy.advertise(key, []);
      if (state.watcher !== undefined) yield* Fiber.interrupt(state.watcher);
    }
    for (const [key, peer] of listed) {
      const state = states.get(key);
      if (state !== undefined) {
        state.name = peer.name;
        continue;
      }
      states.set(key, {
        transport: key,
        direction: peer.direction,
        instanceId: peer.instanceId,
        name: peer.name,
        problem: null,
        lastExchangeMs: null,
        ready: false,
        gated: NONE,
        watcher: undefined,
      });
    }
    yield* refreshMembership();
    yield* publishStatus;
  });

  // Reconciling writes pairings and forgets grants, so it runs one at a time on the newest
  // status: a stream event older than a bootstrap's own read must never undo what it granted.
  const reconcileLock = yield* Semaphore.make(1);
  const reconcile = (_trigger: FleetTransport.FleetTransportPeers) =>
    reconcileLock.withPermits(1)(transport.peers.pipe(Effect.flatMap(reconcileWith)));

  const recordCapabilities = (state: PeerState, gated: ReadonlyArray<string>) => {
    state.gated = new Set(gated);
    // A field the statement held back may be signed now that this peer can read it.
    return policy
      .advertise(state.transport, gated)
      .pipe(Effect.andThen(Effect.sync(() => (statementDue = true))));
  };

  const setProblem = Effect.fnUntraced(function* (state: PeerState, problem: FleetPeerProblem) {
    state.problem = problem;
    state.ready = false;
    if (fleetPeerProblemExcludes(problem)) yield* refreshMembership();
  });

  // One request; a refusal or failure becomes the peer's problem and ends the exchange.
  const post = (state: PeerState, frame: FleetReplicaRequest, timeout: Duration.Input) =>
    transport.post(state.instanceId ?? state.transport, frame, timeout).pipe(
      Effect.filterOrElse(isAnswer, (refusal) =>
        setProblem(state, refusal.refused).pipe(Effect.as(undefined)),
      ),
      Effect.catchTags({
        FleetTransportError: (error) => setProblem(state, error.reason).pipe(Effect.as(undefined)),
      }),
    );

  const bootstrapServer = Effect.fnUntraced(function* (state: PeerState) {
    const answer = yield* post(state, { bootstrap: yield* peers.bootstrap }, FRAME_TIMEOUT);
    if (answer === undefined) return false;
    if (!("bootstrap" in answer)) {
      yield* setProblem(state, "invalid");
      return false;
    }
    const admission = yield* peers.admit(state.transport, answer.bootstrap);
    if (admission._tag === "Refused") {
      yield* setProblem(state, admission.refusal);
      return false;
    }
    state.problem = null;
    // Answering the bootstrap shows the server lets this machine sync: a new pairing shares all.
    const granted = yield* peers.grantNewPairing(state.transport);
    yield* refreshMembership(admission.group);
    if (granted) {
      // A machine paired again may still carry this machine's earlier Sign-ins veto. Best effort:
      // reconciliation lifts it when the machine joins if this cannot.
      yield* secrets.setGrant(state.transport, true).pipe(Effect.ignoreCause({ log: true }));
      yield* bumpView;
    }
    // Fails closed: a peer that does not answer the probe exactly gets nothing.
    const probe = yield* post(state, { policy_capabilities: 1 }, FRAME_TIMEOUT);
    if (probe === undefined || !("policy_capabilities" in probe)) {
      yield* setProblem(state, "probe_failed");
      return false;
    }
    // Only a server that advertised capabilities accepts this machine's in return.
    if (probe.gated.length > 0) {
      const told = yield* post(
        state,
        { policy_capabilities: 1, gated: FLEET_GATED_CAPABILITIES },
        FRAME_TIMEOUT,
      );
      if (told === undefined || !("policy_capabilities" in told)) {
        yield* setProblem(state, "probe_failed");
        return false;
      }
    }
    yield* recordCapabilities(state, probe.gated);
    state.ready = true;
    return true;
  });

  const exchangeWith = Effect.fnUntraced(
    function* (state: PeerState) {
      if (!state.ready && !(yield* bootstrapServer(state))) return;
      for (let round = 0; round < MAX_ROUNDS; round += 1) {
        const authority = yield* policy.authority;
        if (!authority.members.has(state.transport)) {
          yield* setProblem(state, "not_member");
          return;
        }
        const sent = pageFor(
          yield* journal.page({
            authority,
            peer: state.transport,
            known: yield* journal.peerFrontier(state.transport),
            accepted: yield* journal.peerAuthors(state.transport),
          }),
          state.gated,
        );
        const answer = yield* post(state, { envelope: sent }, FRAME_TIMEOUT);
        if (answer === undefined) return;
        if (!("envelope" in answer)) {
          yield* setProblem(state, "invalid");
          return;
        }
        yield* journal.receive({ authority, peer: state.transport, envelope: answer.envelope });
        yield* applyAll;
        // The first round learns what the server holds; later rounds stop once nothing moves.
        if (
          round > 0 &&
          sent.operations.length === 0 &&
          answer.envelope.operations.length === 0 &&
          !sent.more &&
          !answer.envelope.more
        ) {
          break;
        }
      }
      if (state.gated.has("usage.readings") && !(yield* exchangeReadings(state))) return;
      state.problem = null;
      state.lastExchangeMs = yield* Clock.currentTimeMillis;
    },
    (effect, state) => effect.pipe(Effect.catch((error) => setProblem(state, refusalOf(error)))),
  );

  // Usage readings, after the journal: each side's versions, then only the records that differ.
  // False once a request failed, which then is the peer's problem.
  const exchangeReadings = Effect.fnUntraced(function* (state: PeerState) {
    const answer = yield* post(
      state,
      { readings: { versions: yield* readings.versions(state.transport), records: [] } },
      FRAME_TIMEOUT,
    );
    if (answer === undefined) return false;
    if (!("readings" in answer)) {
      yield* setProblem(state, "invalid");
      return false;
    }
    yield* readings.receive(state.transport, answer.readings.records);
    const records = yield* readings.recordsFor(state.transport, answer.readings.versions);
    if (records.length === 0) return true;
    const again = yield* post(
      state,
      { readings: { versions: yield* readings.versions(state.transport), records } },
      FRAME_TIMEOUT,
    );
    if (again === undefined) return false;
    if (!("readings" in again)) {
      yield* setProblem(state, "invalid");
      return false;
    }
    yield* readings.receive(state.transport, again.readings.records);
    return true;
  });

  // A server's own changes reach this machine through its answer to a long poll.
  const watchServer = (state: PeerState): Effect.Effect<never> => {
    let seen = 0;
    return Effect.gen(function* () {
      const answer = yield* post(state, { watch: { revision: seen } }, WATCH_TIMEOUT);
      if (answer === undefined || !("watch" in answer)) {
        yield* Effect.sleep(RETRY_DELAY);
        return;
      }
      if (answer.watch.revision !== seen) {
        seen = answer.watch.revision;
        yield* wake;
      }
    }).pipe(
      Effect.catch(() => Effect.sleep(RETRY_DELAY)),
      Effect.forever,
    );
  };

  // A server that did not answer is asked again as soon as any request reaches it, and failing
  // that sooner than the fallback, each time after twice as long: after a start its route needs
  // some seconds, and nothing else may dial it on a machine with no client open.
  let retryMs = Duration.toMillis(RETRY_DELAY);
  let retrying = false;
  const retryUnreachable = Effect.suspend(() => {
    const unreachable = [...states.values()].some(
      (state) => state.direction === "server" && state.problem === "unreachable",
    );
    if (!unreachable) {
      retryMs = Duration.toMillis(RETRY_DELAY);
      return Effect.void;
    }
    if (retrying || retryMs >= Duration.toMillis(FALLBACK_INTERVAL)) return Effect.void;
    retrying = true;
    const delay = retryMs;
    retryMs *= 2;
    return Effect.sleep(delay).pipe(
      Effect.andThen(Effect.sync(() => (retrying = false))),
      Effect.andThen(wake),
      Effect.forkIn(scope),
      Effect.asVoid,
    );
  });

  // A server another request reaches while a pass runs is asked again after the pass if it is
  // still unreachable: the pass may have tried it before that request got through.
  let exchanging = false;
  const reachedDuringPass = new Set<string>();
  const onReached = (instanceId: string) =>
    Effect.suspend(() => {
      if (exchanging) {
        reachedDuringPass.add(instanceId);
        return Effect.void;
      }
      return states.get(serverTransport(instanceId))?.problem === "unreachable"
        ? wake
        : Effect.void;
    });

  const exchangeAll = exchangeLock.withPermits(1)(
    Effect.gen(function* () {
      exchanging = true;
      reachedDuringPass.clear();
      // Ledger rows wait for the next exchange; usage is not worth a wake of its own.
      const published = yield* usage.publishPending.pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("fleet-usage.publish-failed", { cause }).pipe(Effect.as(0)),
        ),
      );
      if (published > 0) yield* SubscriptionRef.update(revision, (value) => value + 1);
      for (const state of states.values()) {
        if (state.direction !== "server") continue;
        yield* exchangeWith(state);
        if (state.ready && state.watcher === undefined) {
          state.watcher = yield* watchServer(state).pipe(Effect.forkIn(scope));
        }
      }
      exchanging = false;
      const missed = [...reachedDuringPass].some(
        (instanceId) => states.get(serverTransport(instanceId))?.problem === "unreachable",
      );
      reachedDuringPass.clear();
      if (missed) yield* wake;
      else yield* retryUnreachable;
      yield* publishStatus;
    }).pipe(Effect.ensuring(Effect.sync(() => (exchanging = false)))),
  );

  const serve: FleetSync["Service"]["serve"] = Effect.fn("FleetSync.serve")(
    function* (peer, frame): Effect.fn.Return<FleetReplicaResponse, never> {
      let state = states.get(peer);
      if ("policy_capabilities" in frame) {
        if (state === undefined) {
          yield* reconcile(yield* transport.peers).pipe(Effect.orDie);
          state = states.get(peer);
        }
        // A controller that sent no list has none, or has not yet learned this machine has any.
        if (state !== undefined) yield* recordCapabilities(state, frame.gated ?? []);
        return { policy_capabilities: 1, gated: FLEET_GATED_CAPABILITIES };
      }
      if ("watch" in frame) {
        const current = yield* SubscriptionRef.get(revision);
        if (current !== frame.watch.revision) return { watch: { revision: current } };
        yield* SubscriptionRef.changes(revision).pipe(
          Stream.filter((value) => value !== frame.watch.revision),
          Stream.runHead,
          Effect.timeoutOption(WATCH_WAIT),
        );
        return { watch: { revision: yield* SubscriptionRef.get(revision) } };
      }
      if ("bootstrap" in frame) {
        // A controller that granted itself fleet sync a moment ago may precede the status push.
        if (state === undefined) {
          yield* reconcile(yield* transport.peers).pipe(Effect.orDie);
          state = states.get(peer);
        }
        const admission = yield* peers.admit(peer, frame.bootstrap).pipe(Effect.orDie);
        if (admission._tag === "Refused") {
          if (state !== undefined) state.problem = admission.refusal;
          // A refused key must not keep the membership its old key earned for the next frame.
          if (fleetPeerProblemExcludes(admission.refusal)) {
            yield* refreshMembership().pipe(Effect.orDie);
          }
          yield* publishStatus;
          return { refused: admission.refusal };
        }
        if (state !== undefined) state.problem = null;
        const granted = yield* peers.grantNewPairing(peer).pipe(Effect.orDie);
        yield* refreshMembership(admission.group).pipe(Effect.orDie);
        yield* publishStatus;
        if (granted) {
          yield* secrets.setGrant(peer, true).pipe(Effect.ignoreCause({ log: true }));
          yield* bumpView;
          yield* wake;
        }
        return { bootstrap: yield* peers.bootstrap };
      }
      const authority = yield* policy.authority;
      if (!authority.members.has(peer)) return { refused: "not_member" };
      if ("readings" in frame) {
        yield* readings.receive(peer, frame.readings.records);
        return {
          readings: {
            versions: yield* readings.versions(peer),
            records: yield* readings.recordsFor(peer, frame.readings.versions),
          },
        };
      }
      const answer = yield* Effect.gen(function* () {
        yield* journal.receive({ authority, peer, envelope: frame.envelope });
        yield* applyAll;
        return pageFor(
          yield* journal.page({
            authority: yield* policy.authority,
            peer,
            known: yield* journal.peerFrontier(peer),
            accepted: yield* journal.peerAuthors(peer),
          }),
          state?.gated ?? NONE,
        );
      }).pipe(
        Effect.map((envelope): FleetReplicaResponse => ({ envelope })),
        Effect.catch((error) =>
          Effect.succeed<FleetReplicaResponse>({ refused: refusalOf(error) }),
        ),
      );
      if (state !== undefined && "envelope" in answer) {
        state.problem = null;
        state.lastExchangeMs = yield* Clock.currentTimeMillis;
        yield* publishStatus;
      }
      return answer;
    },
  );

  // Any change to the journal, local or applied from a peer, wakes servers' long polls here and
  // this machine's own exchanges.
  yield* policy.changes.pipe(
    Stream.runForEach(() =>
      SubscriptionRef.update(revision, (value) => value + 1).pipe(Effect.andThen(wake)),
    ),
    Effect.forkIn(scope),
  );
  yield* Stream.concat(Stream.fromEffect(transport.peers), transport.peerChanges).pipe(
    Stream.runForEach((current) =>
      exchangeLock
        .withPermits(1)(reconcile(current))
        .pipe(Effect.ignoreCause({ log: true }), Effect.andThen(wake)),
    ),
    Effect.forkIn(scope),
  );
  yield* transport.reached.pipe(Stream.runForEach(onReached), Effect.forkIn(scope));
  // A new icon is signed into this machine's statement, so machines that reach it show it.
  yield* machine.iconChanges.pipe(
    Stream.runForEach(() =>
      Effect.sync(() => (statementDue = true)).pipe(Effect.andThen(publishStatement)),
    ),
    Effect.forkIn(scope),
  );
  // A usage reading, demand or claim changed: peers long-polling here and servers hear of it.
  yield* readings.changes.pipe(
    Stream.runForEach(() =>
      SubscriptionRef.update(revision, (value) => value + 1).pipe(Effect.andThen(wake)),
    ),
    Effect.forkIn(scope),
  );
  yield* wake.pipe(Effect.repeat(Schedule.spaced(FALLBACK_INTERVAL)), Effect.forkIn(scope));
  yield* Queue.take(wakes).pipe(
    Effect.andThen(exchangeAll),
    Effect.ignoreCause({ log: true }),
    Effect.forever,
    Effect.forkIn(scope),
  );

  const viewChanged = yield* SubscriptionRef.make(0);
  const bumpView = SubscriptionRef.update(viewChanged, (value) => value + 1);

  const buildView = Effect.gen(function* () {
    const status = yield* SubscriptionRef.get(statusRef);
    const names = new Map([
      ...(status.relayed ?? []).map((relayed) => [relayed.author, relayed.name] as const),
      ...status.peers.flatMap((peer) =>
        peer.author === null ? [] : [[peer.author, peer.name] as const],
      ),
    ]);
    const stored = new Map(
      (yield* journal.grants).map((grant) => [`${grant.peer}\u0000${grant.domain}`, grant.granted]),
    );
    const grants = status.peers.flatMap((peer) =>
      FLEET_ACTIVE_DOMAINS.map((domain) => ({
        transport: peer.transport,
        domain,
        // A peer with no row yet is offered the defaults on its next exchange; accounts need a grant.
        granted:
          stored.get(`${peer.transport}\u0000${domain}`) ??
          FleetJournal.DEFAULT_GRANTED_DOMAINS.includes(domain),
      })),
    );
    const conflicts = (yield* policy.conflicts).map((conflict) => ({
      scope: conflict.profile === "fleet" ? ("fleet" as const) : ("machine" as const),
      setting: conflict.field.slice(1),
      candidates: conflict.candidates.flatMap((candidate) => {
        const value = decodeFleetPolicyValue(candidate.payload);
        return Exit.isFailure(value)
          ? []
          : [
              {
                author: candidate.id.author,
                seq: candidate.id.seq,
                machine:
                  candidate.id.author === identity.author
                    ? null
                    : (names.get(candidate.id.author) ?? candidate.id.author.slice(0, 12)),
                desired: value.value.desired,
              },
            ];
      }),
    }));
    const snapshot = yield* policy.snapshot;
    const machineSettings = [...snapshot.machine]
      .filter(([, desired]) => desired.mode !== "inherit")
      .map(([field]) => field.slice(1));
    const view: FleetView = {
      status,
      grants,
      conflicts,
      machineSettings,
      author: identity.author,
      targets: settingTargets(snapshot.fleet),
      overrides: yield* policy.overrides,
      fleetSettings: agreedFleetSettings(snapshot.fleet),
      capabilities: yield* policy.capabilities,
      clientSettings: FleetPolicy.appliedClientSettings(snapshot),
    };
    return view;
  });

  const view: FleetSync["Service"]["view"] = Stream.mergeAll(
    [
      Stream.as(SubscriptionRef.changes(statusRef), undefined),
      Stream.as(policy.changes, undefined),
      Stream.as(SubscriptionRef.changes(viewChanged).pipe(Stream.drop(1)), undefined),
    ],
    { concurrency: "unbounded" },
  ).pipe(
    // A view that cannot be read now is skipped; the next change sends a whole one.
    Stream.mapEffect(() => buildView.pipe(Effect.asSome, Effect.orElseSucceed(Option.none))),
    Stream.filter(Option.isSome),
    Stream.map((built) => built.value),
  );

  const isRpcError = Schema.is(FleetRpcError);
  const toRpcError = (error: { readonly _tag: string }) =>
    isRpcError(error)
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

  return FleetSync.of({
    status: SubscriptionRef.get(statusRef),
    statusChanges: SubscriptionRef.changes(statusRef),
    view,
    serve,
    approveKey: Effect.fn("FleetSync.approveKey")(function* (peer, pendingAuthor) {
      if (!(yield* peers.approveKey(peer, pendingAuthor)))
        return yield* new FleetRpcError({ reason: "unknown_peer" });
      const state = states.get(peer);
      if (state !== undefined) state.problem = null;
      // The approved key is the machine's: its other transport may wait on the same change.
      for (const transport of fleetMachineTransports(peer)) {
        const sibling = states.get(transport);
        if (sibling?.problem === "key_changed") sibling.problem = null;
      }
      // Members first, as everywhere a problem clears: the status must not count it before them.
      // If they cannot be read, the approval stands and the next exchange publishes both.
      yield* refreshMembership().pipe(
        Effect.andThen(publishStatus),
        Effect.ignoreCause({ log: true }),
      );
      yield* wake;
    }, Effect.mapError(toRpcError)),
    setGrant: Effect.fn("FleetSync.setGrant")(function* ({ transport: peer, domain, granted }) {
      yield* journal.setGrant({ authority: yield* policy.authority, peer, domain, granted });
      if (domain === FLEET_SECRETS_DOMAIN) yield* secrets.setGrant(peer, granted);
      // Who is relayed here, and what this machine's statement says, both follow its grants.
      yield* refreshMembership().pipe(
        Effect.andThen(publishStatus),
        Effect.ignoreCause({ log: true }),
      );
      yield* bumpView;
      yield* wake;
    }, Effect.mapError(toRpcError)),
    resolveConflict: Effect.fn("FleetSync.resolveConflict")(function* ({
      scope,
      setting,
      author,
      seq,
    }) {
      yield* policy.resolveConflict({
        profile: scope === "fleet" ? "fleet" : `machine:${identity.author}`,
        field: `/${setting}`,
        choice: { author, seq },
      });
    }, Effect.mapError(toRpcError)),
    setScope: Effect.fn("FleetSync.setScope")(function* (input, shown) {
      yield* policy.setScope({ ...input, shown });
    }, Effect.mapError(toRpcError)),
    syncNow: wake,
  });
});

export const layerWorker = Layer.effect(FleetSync, make);

/** The worker with its peers and the Mesh transport; the fleet journal comes from settings. */
export const layer = layerWorker.pipe(
  Layer.provide(FleetPeers.layer),
  Layer.provide(FleetTransport.layerMesh),
  Layer.provide(ServerMachine.layer),
);
