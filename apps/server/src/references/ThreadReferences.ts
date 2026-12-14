import {
  decodeThreadReferenceGrant,
  type ThreadId,
  type ThreadReferenceActivateInput,
  type ThreadReferenceDelegateInput,
  type ThreadReferenceEndpoint,
  ThreadReferenceError,
  type ThreadReferenceGrant,
  type ThreadReferencePrepareInput,
  type ThreadReferenceStatus,
  type ThreadReferenceTarget,
  THREAD_REFERENCE_LOCAL_MACHINE_PREFIX,
  THREAD_REFERENCE_MAX_READ_ITEMS,
} from "@noli/contracts";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FiberSet from "effect/FiberSet";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import type * as SqlError from "effect/sql/SqlError";

import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as MeshContextIngress from "../mesh/MeshContextIngress.ts";
import * as MeshControl from "../mesh/MeshControl.ts";
import * as MeshIngress from "../mesh/MeshIngress.ts";
import { type ReferenceRecord, ReferenceStore } from "./ReferenceStore.ts";
import {
  chunkCursor,
  chunkOf,
  MAX_TRANSFER_BYTES,
  parseChunkCursor,
  ReadChunk,
  sha256Hex,
  TRANSFER_CHUNK_BYTES,
  TransferCache,
} from "./referenceTransfer.ts";
import {
  ThreadReferenceHost,
  ThreadReferenceReadResult,
  type ReferenceSubmission,
} from "./ThreadReferenceHost.ts";

const PENDING_LIFETIME_MS = 10 * 60 * 1000;
const DEFAULT_READ_LIMIT = 20;
const MAX_CURSOR_BYTES = 4096;
const MAX_ACTIVE_READS = 64;
const MESH_STATUS_TIMEOUT = Duration.seconds(3);
const SCOPED_CALL_TIMEOUT = Duration.seconds(10);
const SOURCE_READ_TIMEOUT = Duration.seconds(10);
const READ_TIMEOUT = Duration.seconds(120);
const MAINTENANCE_INTERVAL_MS = 10_000;
const MAINTENANCE_MAX_INTERVAL_MS = 5 * 60_000;
const HEX64 = /^[0-9a-f]{64}$/;

export const LOCAL_CONTROLLER_ID = "local";

/** The controller a session acts for: its Mesh controller, or `local` for this machine's own. */
export const controllerIdOfSubject = (subject: string) => {
  const prefix = MeshIngress.meshSessionSubject({ controllerId: "" });
  return subject.startsWith(prefix) ? subject.slice(prefix.length) : LOCAL_CONTROLLER_ID;
};

export interface ThreadReferenceReadInput {
  /** The thread whose agent reads: the grant's destination, on this server. */
  readonly threadId: ThreadId;
  readonly referenceId: string;
  readonly before?: string | undefined;
  readonly limit?: number | undefined;
}

const CheckAnswer = Schema.Struct({
  active: Schema.Boolean,
  pending: Schema.optionalKey(Schema.Literal(true)),
});
const decodeCheckAnswer = Schema.decodeUnknownOption(CheckAnswer, { onExcessProperty: "error" });
const decodeConfirmAnswer = Schema.decodeUnknownOption(
  Schema.Struct({ confirmed: Schema.Literal(true) }),
  { onExcessProperty: "error" },
);
const decodeReadChunk = Schema.decodeUnknownOption(ReadChunk, { onExcessProperty: "error" });
const ReadResultJson = Schema.fromJsonString(ThreadReferenceReadResult);
const encodeReadResult = Schema.encodeEffect(ReadResultJson);
const decodeReadResultJson = Schema.decodeUnknownEffect(ReadResultJson);

const fail = (reason: ThreadReferenceError["reason"]) =>
  Effect.fail(new ThreadReferenceError({ reason }));

/**
 * Grants that let one thread's agent read another thread, here or on another machine. The
 * source issues them; the destination imports them; a message carrying one in the destination
 * thread activates it once that message reached the agent.
 */
export class ThreadReferences extends Context.Service<
  ThreadReferences,
  {
    /** Destination: the endpoint a source grants a reference to. */
    readonly prepare: (
      input: ThreadReferencePrepareInput,
    ) => Effect.Effect<ThreadReferenceEndpoint, ThreadReferenceError>;
    /** Source: issues a grant for `controllerId`, valid for ten minutes until a send uses it. */
    readonly delegate: (
      input: ThreadReferenceDelegateInput,
      controllerId: string,
    ) => Effect.Effect<ThreadReferenceGrant, ThreadReferenceError>;
    /** Destination: fetches the grant from its source, checks it names this thread, keeps it. */
    readonly activate: (
      input: ThreadReferenceActivateInput,
    ) => Effect.Effect<ThreadReferenceGrant, ThreadReferenceError>;
    /** Either end. Final, and cancels reads in progress. */
    readonly revoke: (input: ThreadReferenceTarget) => Effect.Effect<void, ThreadReferenceError>;
    readonly status: (
      input: ThreadReferenceTarget,
    ) => Effect.Effect<ThreadReferenceStatus, ThreadReferenceError>;
    /** Destination: the referenced thread's history, for the agent of `threadId` only. */
    readonly read: (
      input: ThreadReferenceReadInput,
    ) => Effect.Effect<ThreadReferenceReadResult, ThreadReferenceError>;
    /** Source and destination: one scoped request another machine's helper relayed. */
    readonly handleScoped: MeshContextIngress.MeshContextHandler["Service"]["handle"];
  }
>()("noli/references/ThreadReferences") {}

const make = Effect.gen(function* () {
  const store = yield* ReferenceStore;
  const host = yield* ThreadReferenceHost;
  const mesh = yield* MeshControl.MeshControl;
  const random = yield* SecureRandom.SecureRandom;
  const environmentId = yield* (yield* ServerEnvironment.ServerEnvironmentIdentity)
    .getEnvironmentId;
  const localMachine = `${THREAD_REFERENCE_LOCAL_MACHINE_PREFIX}${environmentId}`;
  const transfers = new TransferCache();
  const reads = new Map<string, Set<Deferred.Deferred<void>>>();
  let activeReads = 0;
  const loops = yield* FiberSet.make<void, never>();
  let maintaining = false;
  let rerun = false;

  const storage = <A>(effect: Effect.Effect<A, SqlError.SqlError>) =>
    effect.pipe(
      Effect.catchTags({
        SqlError: (cause) =>
          Effect.logWarning("Thread reference storage failed", { cause }).pipe(
            Effect.andThen(fail("unavailable")),
          ),
      }),
    );

  const meshStatus = mesh.status.pipe(
    Effect.timeoutOrElse({
      duration: MESH_STATUS_TIMEOUT,
      orElse: () => Effect.fail(new MeshControl.MeshHelperUnavailableError({})),
    }),
    // A helper that is down is an expected state here, so it is not worth a warning.
    Effect.tapError((cause) => Effect.logDebug("Mesh helper status unavailable", { cause })),
    Effect.mapError(() => new ThreadReferenceError({ reason: "unavailable" })),
  );

  /** This machine's Mesh identity, or its local name while it has none. */
  const ownMachine = meshStatus.pipe(
    Effect.map((status) => (HEX64.test(status.instance_id) ? status.instance_id : localMachine)),
    Effect.orElseSucceed(() => localMachine),
  );

  const isThisMachine = (machineId: string) =>
    machineId === localMachine
      ? Effect.succeed(true)
      : Effect.map(ownMachine, (own) => own === machineId);

  const scopedCall = Effect.fn("ThreadReferences.scopedCall")(function* (
    machineId: string,
    request: MeshContextIngress.MeshContextRequest,
  ) {
    if (!HEX64.test(machineId)) return yield* fail("capability");
    const status = yield* meshStatus;
    if ((status.context_api ?? 0) < 1) return yield* fail("capability");
    if (status.state !== "online") return yield* fail("unavailable");
    return yield* mesh.contextRequest(machineId, request).pipe(
      Effect.timeoutOrElse({
        duration: SCOPED_CALL_TIMEOUT,
        orElse: () => Effect.fail(new MeshControl.MeshHelperUnavailableError({})),
      }),
      Effect.mapError(
        (error) =>
          new ThreadReferenceError({
            reason: error._tag === "MeshHelperDeniedError" ? "denied" : "unavailable",
          }),
      ),
    );
  });

  const verifyDestination = Effect.fn("ThreadReferences.verifyDestination")(function* (
    grant: ThreadReferenceGrant,
    threadId: ThreadId,
  ) {
    if (
      grant.destination.environmentId !== environmentId ||
      grant.destination.threadId !== threadId ||
      !(yield* isThisMachine(grant.destination.machineId)) ||
      (yield* host.thread(threadId)) === "gone"
    ) {
      return yield* fail("denied");
    }
  });

  /** Source: the issued grant, when `peer` is its destination and its authority still holds. */
  const verifySource = Effect.fn("ThreadReferences.verifySource")(function* (
    referenceId: string,
    peer: string,
  ) {
    const record = yield* storage(store.record(referenceId, true));
    if (Option.isNone(record) || record.value.revoked) return yield* fail("denied");
    const { grant } = record.value;
    if (
      grant.destination.machineId !== peer ||
      grant.source.environmentId !== environmentId ||
      !(yield* isThisMachine(grant.source.machineId)) ||
      (yield* host.thread(grant.source.threadId)) !== "live"
    ) {
      return yield* fail("denied");
    }
    if (grant.controllerId !== LOCAL_CONTROLLER_ID) {
      const status = yield* meshStatus;
      const current = status.controllers.some(
        (controller) =>
          controller.controller_id === grant.controllerId &&
          controller.generation !== "" &&
          controller.generation === grant.controllerGeneration,
      );
      if (!current) {
        yield* storage(store.revokeController(grant.controllerId));
        return yield* fail("denied");
      }
    }
    return record.value;
  });

  /**
   * Destination: whether a message here carrying the imported grant reached the agent. Binds
   * the message when found, so later checks read only that message.
   */
  const destinationState = Effect.fn("ThreadReferences.destinationState")(function* (
    referenceId: string,
  ) {
    const found = yield* storage(store.record(referenceId, false));
    if (Option.isNone(found) || found.value.revoked) return "none" as const;
    const record = found.value;
    const verified = yield* Effect.exit(
      verifyDestination(record.grant, record.grant.destination.threadId),
    );
    if (Exit.isFailure(verified)) return "none" as const;
    const submission: ReferenceSubmission = yield* host.submission({
      threadId: record.grant.destination.threadId,
      referenceId,
      source: record.grant.source,
      sinceMs: record.storedAtMs,
      untilMs: record.grant.expiresAtMs,
      messageId: record.messageId,
    });
    if (submission.state === "active" && !record.activated) {
      yield* storage(store.activate(referenceId, false, submission.messageId));
    } else if (
      submission.state === "pending" &&
      submission.messageId !== null &&
      record.messageId === null
    ) {
      yield* storage(store.bindMessage(referenceId, submission.messageId));
    }
    return submission.state;
  });

  /** Source: whether the destination says a message carrying the grant reached its agent. */
  const destinationCheck = Effect.fn("ThreadReferences.destinationCheck")(function* (
    grant: ThreadReferenceGrant,
  ) {
    if (grant.destination.environmentId === environmentId) {
      if ((yield* destinationState(grant.referenceId)) !== "active") return yield* fail("denied");
      return;
    }
    const answer = decodeCheckAnswer(
      yield* scopedCall(grant.destination.machineId, {
        op: "check",
        reference_id: grant.referenceId,
      }),
    );
    if (Option.isNone(answer) || !answer.value.active) return yield* fail("denied");
  });

  const destinationPending = (grant: ThreadReferenceGrant) =>
    grant.destination.environmentId === environmentId
      ? destinationState(grant.referenceId).pipe(
          Effect.map((state) => state === "pending"),
          Effect.orElseSucceed(() => false),
        )
      : scopedCall(grant.destination.machineId, {
          op: "check",
          reference_id: grant.referenceId,
        }).pipe(
          Effect.map((value) =>
            Option.exists(
              decodeCheckAnswer(value),
              (answer) => !answer.active && answer.pending === true,
            ),
          ),
          Effect.orElseSucceed(() => false),
        );

  /** Runs `effect` as a read that revoking the reference cancels. */
  const asActiveRead = <A>(
    referenceId: string,
    effect: Effect.Effect<A, ThreadReferenceError>,
  ): Effect.Effect<A, ThreadReferenceError> =>
    Effect.acquireUseRelease(
      Effect.gen(function* () {
        if (activeReads >= MAX_ACTIVE_READS) return yield* fail("limit");
        const gate = yield* Deferred.make<void>();
        const gates = reads.get(referenceId) ?? new Set();
        reads.set(referenceId, gates.add(gate));
        activeReads += 1;
        return gate;
      }),
      (gate) =>
        Effect.raceFirst(effect, Deferred.await(gate).pipe(Effect.andThen(fail("cancelled")))),
      (gate) =>
        Effect.sync(() => {
          activeReads -= 1;
          const gates = reads.get(referenceId);
          gates?.delete(gate);
          if (gates?.size === 0) reads.delete(referenceId);
        }),
    );

  const validReadBounds = (before: string | null | undefined, limit: number | null | undefined) =>
    (limit === null ||
      limit === undefined ||
      (Number.isInteger(limit) && limit >= 1 && limit <= THREAD_REFERENCE_MAX_READ_ITEMS)) &&
    (before === null || before === undefined || Buffer.byteLength(before) <= MAX_CURSOR_BYTES);

  /** Source: one page of the referenced thread, for the destination `peer`, and its JSON. */
  const sourceRead = (
    peer: string,
    referenceId: string,
    before: string | null,
    limit: number | null,
  ) =>
    asActiveRead(
      referenceId,
      Effect.gen(function* () {
        if (!validReadBounds(before, limit)) return yield* fail("limit");
        const { grant } = yield* verifySource(referenceId, peer);
        yield* destinationCheck(grant);
        yield* storage(store.activate(referenceId, true, null));
        const value = yield* host.read({
          threadId: grant.source.threadId,
          before,
          limit: limit ?? DEFAULT_READ_LIMIT,
        });
        // Encoding a value of this exact schema cannot fail.
        const json = yield* encodeReadResult(value).pipe(Effect.orDie);
        if (Buffer.byteLength(json) > MAX_TRANSFER_BYTES - 128) return yield* fail("limit");
        yield* destinationCheck(grant);
        yield* verifySource(referenceId, peer);
        return { value, json };
      }).pipe(
        Effect.timeoutOrElse({ duration: SOURCE_READ_TIMEOUT, orElse: () => fail("unavailable") }),
      ),
    );

  /** Source: the next chunk of a serialized read, for a destination on another machine. */
  const sourceChunk = Effect.fn("ThreadReferences.sourceChunk")(function* (
    peer: string,
    referenceId: string,
    cursor: {
      readonly before: string | null;
      readonly offset: number;
      readonly digest: string | null;
    },
    limit: number | null,
  ) {
    const { grant } = yield* verifySource(referenceId, peer);
    yield* destinationCheck(grant);
    const nowMs = yield* Clock.currentTimeMillis;
    let bytes: Uint8Array;
    let digest: string;
    if (cursor.offset === 0) {
      const { json } = yield* sourceRead(peer, referenceId, cursor.before, limit);
      bytes = Buffer.from(json);
      digest = yield* Effect.promise(() => sha256Hex(bytes));
      if (
        !transfers.put(referenceId, digest, { peer, before: cursor.before, limit, bytes }, nowMs)
      ) {
        return yield* fail("limit");
      }
    } else {
      const transfer =
        cursor.digest === null ? undefined : transfers.get(referenceId, cursor.digest, nowMs);
      if (
        transfer === undefined ||
        cursor.digest === null ||
        transfer.peer !== peer ||
        transfer.before !== cursor.before ||
        transfer.limit !== limit
      ) {
        return yield* fail("denied");
      }
      bytes = transfer.bytes;
      digest = cursor.digest;
    }
    yield* verifySource(referenceId, peer);
    if (cursor.offset >= bytes.length) return yield* fail("denied");
    if (cursor.offset + TRANSFER_CHUNK_BYTES >= bytes.length) transfers.delete(referenceId, digest);
    return chunkOf(bytes, digest, cursor.offset);
  });

  const handleRequest = Effect.fn("ThreadReferences.handleRequest")(function* (
    peer: string,
    request: MeshContextIngress.MeshContextRequest,
  ) {
    const referenceId = request.reference_id;
    if (!HEX64.test(peer) || !HEX64.test(referenceId)) return yield* fail("denied");
    switch (request.op) {
      case "inspect": {
        const { grant } = yield* verifySource(referenceId, peer);
        const nowMs = yield* Clock.currentTimeMillis;
        // A lapsed grant is still answered when the destination proves a send used it.
        if (grant.expiresAtMs <= nowMs && !(yield* destinationPending(grant))) {
          yield* destinationCheck(grant);
          yield* storage(store.activate(referenceId, true, null));
        }
        return grant;
      }
      case "check": {
        const record = yield* storage(store.record(referenceId, false));
        if (Option.isNone(record)) return { active: false };
        if (record.value.grant.source.machineId !== peer) return yield* fail("denied");
        if (record.value.revoked) return { active: false };
        const state = yield* destinationState(referenceId);
        return state === "active"
          ? { active: true }
          : state === "pending"
            ? { active: false, pending: true }
            : { active: false };
      }
      case "confirm": {
        const { grant } = yield* verifySource(referenceId, peer);
        yield* destinationCheck(grant);
        yield* verifySource(referenceId, peer);
        yield* storage(store.activate(referenceId, true, null));
        return { confirmed: true };
      }
      case "read": {
        const limit = request.limit ?? null;
        const before = request.before ?? null;
        const chunked = parseChunkCursor(before);
        if (Option.isNone(chunked)) {
          return (yield* sourceRead(peer, referenceId, before, limit)).value;
        }
        if (Option.isNone(chunked.value)) return yield* fail("denied");
        return yield* sourceChunk(peer, referenceId, chunked.value.value, limit);
      }
    }
  });

  const handleScoped: ThreadReferences["Service"]["handleScoped"] = (peer, request) =>
    handleRequest(peer, request).pipe(
      Effect.mapError(
        (error) =>
          new MeshContextIngress.MeshContextRefusal({
            reason:
              error.reason === "unavailable" || error.reason === "capability"
                ? "unavailable"
                : "denied",
          }),
      ),
    );

  /** Destination: reassembles a read the source sends in chunks, and checks its digest. */
  const remoteRead = Effect.fn("ThreadReferences.remoteRead")(function* (
    grant: ThreadReferenceGrant,
    before: string | null,
    limit: number | null,
  ) {
    const parts: Array<Buffer> = [];
    let received = 0;
    let digest: string | null = null;
    let total: number | null = null;
    while (true) {
      yield* verifyDestination(grant, grant.destination.threadId);
      if ((yield* destinationState(grant.referenceId)) !== "active") return yield* fail("denied");
      const cursor = chunkCursor({ before, offset: received, digest });
      if (Option.isNone(cursor)) return yield* fail("limit");
      const chunk = decodeReadChunk(
        yield* scopedCall(grant.source.machineId, {
          op: "read",
          reference_id: grant.referenceId,
          before: cursor.value,
          ...(limit === null ? {} : { limit }),
        }),
      );
      if (
        Option.isNone(chunk) ||
        (total !== null && chunk.value.total !== total) ||
        chunk.value.offset !== received ||
        (digest !== null && digest !== chunk.value.digest)
      ) {
        return yield* fail("denied");
      }
      total = chunk.value.total;
      digest = chunk.value.digest;
      const part = Buffer.from(chunk.value.data, "base64");
      if (
        part.length === 0 ||
        part.length > TRANSFER_CHUNK_BYTES ||
        received + part.length > total
      ) {
        return yield* fail("denied");
      }
      parts.push(part);
      received += part.length;
      if (received === total) {
        const body = Buffer.concat(parts);
        if ((yield* Effect.promise(() => sha256Hex(body))) !== digest) return yield* fail("denied");
        yield* verifyDestination(grant, grant.destination.threadId);
        return yield* decodeReadResultJson(body.toString("utf8")).pipe(
          Effect.catchTags({
            SchemaError: (cause) =>
              Effect.logWarning("A referenced machine sent history this build cannot read", {
                cause,
              }).pipe(Effect.andThen(fail("denied"))),
          }),
        );
      }
      if (part.length !== TRANSFER_CHUNK_BYTES) return yield* fail("denied");
    }
  });

  const maintenancePass = Effect.gen(function* () {
    let progressed = false;
    const nowMs = yield* Clock.currentTimeMillis;
    yield* storage(store.collectAbandoned(nowMs));
    for (const record of yield* storage(store.importedPending(nowMs))) {
      if ((yield* destinationState(record.grant.referenceId)) === "active") progressed = true;
    }
    yield* Effect.forEach(
      yield* storage(store.importedUnconfirmed),
      (record: ReferenceRecord) =>
        Effect.gen(function* () {
          const { grant } = record;
          if (grant.source.environmentId === environmentId) {
            yield* destinationCheck(grant);
            yield* storage(store.activate(grant.referenceId, true, null));
          } else {
            const answer = yield* scopedCall(grant.source.machineId, {
              op: "confirm",
              reference_id: grant.referenceId,
            });
            if (Option.isNone(decodeConfirmAnswer(answer))) return;
          }
          yield* storage(store.markConfirmed(grant.referenceId));
          progressed = true;
        }).pipe(Effect.ignore),
      { concurrency: 4, discard: true },
    );
    yield* Effect.forEach(
      yield* storage(store.issuedExpired(nowMs)),
      ({ grant }: ReferenceRecord) =>
        Effect.gen(function* () {
          const unused =
            grant.destination.environmentId === environmentId
              ? (yield* destinationState(grant.referenceId)) === "none"
              : Option.exists(
                  decodeCheckAnswer(
                    yield* scopedCall(grant.destination.machineId, {
                      op: "check",
                      reference_id: grant.referenceId,
                    }),
                  ),
                  (answer) => !answer.active && answer.pending === undefined,
                );
          if (!unused) return;
          yield* storage(store.purgeUnused(grant.referenceId, nowMs));
          progressed = true;
        }).pipe(Effect.ignore),
      { concurrency: 4, discard: true },
    );
    return progressed;
  });

  // Runs only while some grant waits on activation, confirmation or collection, and backs off
  // while a pass changes nothing (a machine that stays offline).
  const maintain = Effect.gen(function* () {
    let intervalMs = MAINTENANCE_INTERVAL_MS;
    while (true) {
      rerun = false;
      const progressed = yield* maintenancePass.pipe(Effect.orElseSucceed(() => false));
      const open = yield* Clock.currentTimeMillis.pipe(
        Effect.flatMap(store.hasOpenWork),
        Effect.orElseSucceed(() => false),
      );
      if (!open && !rerun) return;
      intervalMs =
        progressed || rerun
          ? MAINTENANCE_INTERVAL_MS
          : Math.min(intervalMs * 2, MAINTENANCE_MAX_INTERVAL_MS);
      yield* Effect.sleep(Duration.millis(intervalMs));
    }
  }).pipe(Effect.ensuring(Effect.sync(() => (maintaining = false))));

  const kick = Effect.suspend(() => {
    rerun = true;
    if (maintaining) return Effect.void;
    maintaining = true;
    return FiberSet.run(loops, maintain).pipe(Effect.asVoid);
  });

  const openAtStart = yield* Clock.currentTimeMillis.pipe(
    Effect.flatMap(store.hasOpenWork),
    Effect.orElseSucceed(() => false),
  );
  if (openAtStart) yield* kick;

  const prepare: ThreadReferences["Service"]["prepare"] = Effect.fn("ThreadReferences.prepare")(
    function* ({ threadId }) {
      if ((yield* host.thread(threadId)) === "gone") return yield* fail("denied");
      return { environmentId, machineId: yield* ownMachine, threadId };
    },
  );

  const delegate: ThreadReferences["Service"]["delegate"] = Effect.fn("ThreadReferences.delegate")(
    function* ({ threadId, destination }, controllerId) {
      if ((yield* host.thread(threadId)) !== "live") return yield* fail("denied");
      const machineId = yield* ownMachine;
      const remote = destination.environmentId !== environmentId;
      if (!remote) {
        if (
          destination.machineId !== machineId ||
          (yield* host.thread(destination.threadId)) === "gone"
        ) {
          return yield* fail("denied");
        }
      } else if (!HEX64.test(machineId) || !HEX64.test(destination.machineId)) {
        return yield* fail("capability");
      }
      const status = remote || controllerId !== LOCAL_CONTROLLER_ID ? yield* meshStatus : undefined;
      if (remote && status !== undefined) {
        if ((status.context_api ?? 0) < 1) return yield* fail("capability");
        if (status.state !== "online") return yield* fail("unavailable");
      }
      let controllerGeneration = "";
      if (controllerId !== LOCAL_CONTROLLER_ID) {
        const controller = status?.controllers.find(
          (entry) => entry.controller_id === controllerId,
        );
        if (controller === undefined) return yield* fail("denied");
        if (controller.generation === "") return yield* fail("capability");
        controllerGeneration = controller.generation;
      }
      const referenceId = Buffer.from(yield* random.randomBytes(32)).toString("hex");
      const nowMs = yield* Clock.currentTimeMillis;
      // Decoding brands the ids and refuses a controller id over its bound.
      const decoded = decodeThreadReferenceGrant({
        referenceId,
        source: { environmentId, machineId, threadId },
        destination,
        controllerId,
        controllerGeneration,
        expiresAtMs: nowMs + PENDING_LIFETIME_MS,
      });
      if (Exit.isFailure(decoded)) return yield* fail("denied");
      const grant = decoded.value;
      const refusal = yield* storage(store.store(grant, true, nowMs));
      if (refusal !== null) return yield* fail(refusal === "capacity" ? "limit" : "denied");
      yield* kick;
      return grant;
    },
  );

  const activate: ThreadReferences["Service"]["activate"] = Effect.fn("ThreadReferences.activate")(
    function* ({ threadId, sourceMachineId, referenceId }) {
      const nowMs = yield* Clock.currentTimeMillis;
      let grant: ThreadReferenceGrant;
      if (yield* isThisMachine(sourceMachineId)) {
        const issued = yield* storage(store.record(referenceId, true));
        if (
          Option.isNone(issued) ||
          issued.value.revoked ||
          (!issued.value.activated && issued.value.grant.expiresAtMs <= nowMs)
        ) {
          return yield* fail("denied");
        }
        grant = issued.value.grant;
      } else {
        const decoded = decodeThreadReferenceGrant(
          yield* scopedCall(sourceMachineId, { op: "inspect", reference_id: referenceId }),
        );
        if (Exit.isFailure(decoded) || decoded.value.referenceId !== referenceId) {
          return yield* fail("denied");
        }
        grant = decoded.value;
      }
      yield* verifyDestination(grant, threadId);
      if (grant.source.machineId !== sourceMachineId) return yield* fail("denied");
      const refusal = yield* storage(store.store(grant, false, nowMs));
      if (refusal !== null) return yield* fail(refusal === "capacity" ? "limit" : "denied");
      yield* kick;
      return grant;
    },
  );

  const revoke: ThreadReferences["Service"]["revoke"] = Effect.fn("ThreadReferences.revoke")(
    function* ({ threadId, referenceId }) {
      const issued = yield* storage(store.record(referenceId, true));
      const imported = yield* storage(store.record(referenceId, false));
      const ownsSource = Option.exists(issued, ({ grant }) => grant.source.threadId === threadId);
      const ownsDestination = Option.exists(
        imported,
        ({ grant }) => grant.destination.threadId === threadId,
      );
      if (!ownsSource && !ownsDestination) return yield* fail("denied");
      yield* storage(store.revoke(referenceId, threadId));
      transfers.drop(referenceId);
      for (const gate of reads.get(referenceId) ?? []) yield* Deferred.succeed(gate, undefined);
    },
  );

  const sourceStatus = Effect.fn("ThreadReferences.sourceStatus")(function* (
    record: ReferenceRecord,
  ) {
    const { grant } = record;
    const verified = yield* Effect.exit(
      verifySource(grant.referenceId, grant.destination.machineId),
    );
    if (Exit.isFailure(verified)) {
      return Option.exists(
        Exit.findErrorOption(verified),
        (error) => error.reason === "unavailable",
      )
        ? ("unavailable" as const)
        : ("revoked" as const);
    }
    const checked = yield* Effect.exit(destinationCheck(grant));
    if (Exit.isSuccess(checked)) return "active" as const;
    const reason = Option.getOrUndefined(Exit.findErrorOption(checked))?.reason;
    if (reason === "unavailable" || reason === "capability") return "unavailable" as const;
    if (record.activated) return "revoked" as const;
    if (yield* destinationPending(grant)) return "pending" as const;
    return grant.expiresAtMs <= (yield* Clock.currentTimeMillis)
      ? ("expired" as const)
      : ("pending" as const);
  });

  const destinationStatus = Effect.fn("ThreadReferences.destinationStatus")(function* (
    record: ReferenceRecord,
    threadId: ThreadId,
  ) {
    const { grant } = record;
    if (Exit.isFailure(yield* Effect.exit(verifyDestination(grant, threadId)))) {
      return "revoked" as const;
    }
    const source = yield* Effect.exit(
      grant.source.environmentId === environmentId
        ? verifySource(grant.referenceId, grant.destination.machineId)
        : scopedCall(grant.source.machineId, { op: "inspect", reference_id: grant.referenceId }),
    );
    if (Exit.isFailure(source)) {
      const reason = Option.getOrUndefined(Exit.findErrorOption(source))?.reason;
      return reason === "unavailable" || reason === "capability"
        ? ("unavailable" as const)
        : ("revoked" as const);
    }
    return (yield* destinationState(grant.referenceId)) === "active"
      ? ("active" as const)
      : ("pending" as const);
  });

  const status: ThreadReferences["Service"]["status"] = Effect.fn("ThreadReferences.status")(
    function* ({ threadId, referenceId }) {
      const imported = Option.filter(
        yield* storage(store.record(referenceId, false)),
        ({ grant }) => grant.destination.threadId === threadId,
      );
      const issued = Option.filter(
        yield* storage(store.record(referenceId, true)),
        ({ grant }) => grant.source.threadId === threadId,
      );
      const record = Option.orElse(imported, () => issued);
      if (Option.isNone(record)) return yield* fail("denied");
      if (record.value.revoked) return { state: "revoked" } as const;
      if (Option.isSome(imported)) {
        const lapsed =
          !record.value.activated &&
          record.value.grant.expiresAtMs <= (yield* Clock.currentTimeMillis) &&
          (yield* destinationState(referenceId)) === "none";
        if (lapsed) return { state: "expired" } as const;
        return { state: yield* destinationStatus(record.value, threadId) };
      }
      return { state: yield* sourceStatus(record.value) };
    },
  );

  const read: ThreadReferences["Service"]["read"] = Effect.fn("ThreadReferences.read")(function* ({
    threadId,
    referenceId,
    before,
    limit,
  }) {
    const record = yield* storage(store.record(referenceId, false));
    if (Option.isNone(record) || record.value.revoked) return yield* fail("denied");
    const { grant } = record.value;
    yield* verifyDestination(grant, threadId);
    if ((yield* destinationState(referenceId)) !== "active") return yield* fail("denied");
    if (!validReadBounds(before, limit)) return yield* fail("limit");
    const result = yield* asActiveRead(
      referenceId,
      grant.source.environmentId === environmentId
        ? sourceRead(grant.destination.machineId, referenceId, before ?? null, limit ?? null).pipe(
            Effect.map(({ value }) => value),
          )
        : remoteRead(grant, before ?? null, limit ?? null),
    ).pipe(Effect.timeoutOrElse({ duration: READ_TIMEOUT, orElse: () => fail("unavailable") }));
    if ((yield* destinationState(referenceId)) !== "active") return yield* fail("denied");
    yield* verifyDestination(grant, threadId);
    return result;
  });

  return ThreadReferences.of({
    prepare,
    delegate,
    activate,
    revoke,
    status,
    read,
    handleScoped,
  });
});

export const layer = Layer.effect(ThreadReferences, make);

const layerContextHandler = Layer.effect(
  MeshContextIngress.MeshContextHandler,
  Effect.gen(function* () {
    const references = yield* ThreadReferences;
    return MeshContextIngress.MeshContextHandler.of({ handle: references.handleScoped });
  }),
);

/** The grant service, answering other machines on the helper's context socket. */
export const layerWithIngress = MeshContextIngress.layer.pipe(
  Layer.provide(layerContextHandler),
  Layer.provideMerge(layer),
);
