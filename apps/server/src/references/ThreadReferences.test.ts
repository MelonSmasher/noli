import { describe, expect, it } from "@effect/vitest";
import {
  ComposerContextRecord,
  EnvironmentId,
  MessageId,
  OrchestratorMcpThreadTimelineItem,
  type OrchestrationV2Run,
  ThreadId,
  type ThreadReferenceGrant,
  TurnItemId,
} from "@noli/contracts";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as TestClock from "effect/testing/TestClock";

import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as MeshControl from "../mesh/MeshControl.ts";
import * as MeshControlTestkit from "../mesh/MeshControl.testkit.ts";
import * as ReferenceStore from "./ReferenceStore.ts";
import { PENDING_REFERENCE_CAP } from "./ReferenceStore.ts";
import { TRANSFER_CHUNK_BYTES } from "./referenceTransfer.ts";
import {
  carriesReference,
  type ReferenceSubmission,
  runState,
  sentWhileOpen,
  ThreadReferenceHost,
  type ThreadReferenceImage,
} from "./ThreadReferenceHost.ts";
import * as ThreadReferences from "./ThreadReferences.ts";

const SOURCE_ENV = EnvironmentId.make("env-source");
const DEST_ENV = EnvironmentId.make("env-destination");
const SOURCE_MACHINE = "a".repeat(64);
const DEST_MACHINE = "b".repeat(64);
const SOURCE_THREAD = ThreadId.make("thread-source");
const DEST_THREAD = ThreadId.make("thread-destination");
const CONTROLLER = "c".repeat(64);
const ITEM_TEXT = "x".repeat(60_000);

const decodeRecord = Schema.decodeUnknownSync(ComposerContextRecord);
const decodeItem = Schema.decodeUnknownSync(OrchestratorMcpThreadTimelineItem);

type RunFacts = Pick<OrchestrationV2Run, "status" | "startedAt">;
const STARTED: RunFacts = { status: "running", startedAt: DateTime.makeUnsafe(0) };
const QUEUED: RunFacts = { status: "queued", startedAt: null };

interface SentMessage {
  readonly threadId: ThreadId;
  readonly sentAtMs: number;
  /** When the user last edited it while queued, which replaces its record. */
  editedAtMs?: number;
  record: ComposerContextRecord;
  run: RunFacts | undefined;
}

/** One machine's threads, messages, helper and wire, as the grant service sees them. */
class Machine {
  readonly threads = new Set<ThreadId>();
  /** Deleted or archived threads, which still exist. */
  readonly gone = new Set<ThreadId>();
  readonly sent: Array<SentMessage> = [];
  images: ReadonlyArray<ThreadReferenceImage> | undefined;
  readonly generation = { value: "g1" };
  held:
    | { readonly entered: Deferred.Deferred<void>; readonly release: Deferred.Deferred<void> }
    | undefined;
  /** Rewrites answers this machine receives over Mesh, as a broken or hostile path would. */
  tamper: (value: unknown) => unknown = (value) => value;
  readonly environmentId: EnvironmentId;
  readonly machineId: string;
  constructor(environmentId: EnvironmentId, machineId: string, thread: ThreadId) {
    this.environmentId = environmentId;
    this.machineId = machineId;
    this.threads.add(thread);
  }
}

const hostOf = (machine: Machine) =>
  ThreadReferenceHost.of({
    thread: (threadId) =>
      Effect.succeed(
        machine.gone.has(threadId) ? "gone" : machine.threads.has(threadId) ? "live" : "missing",
      ),
    submission: ({ threadId, referenceId, source, sinceMs, untilMs, messageId }) =>
      Effect.sync(() => {
        let best: ReferenceSubmission = { state: "none", messageId: null };
        machine.sent.forEach((message, index) => {
          const id = MessageId.make(`message-${index}`);
          const inWindow =
            messageId === null
              ? sentWhileOpen(
                  {
                    createdAt: DateTime.makeUnsafe(message.sentAtMs),
                    updatedAt: DateTime.makeUnsafe(message.editedAtMs ?? message.sentAtMs),
                  },
                  sinceMs,
                  untilMs,
                )
              : id === messageId;
          if (
            message.threadId !== threadId ||
            !inWindow ||
            !carriesReference(
              { role: "user", context: { version: 1, records: [message.record] } },
              referenceId,
              source,
            )
          ) {
            return;
          }
          const state = runState(message.run);
          if (state === "active" || (state === "pending" && best.state === "none")) {
            best = { state, messageId: id };
          }
        });
        return best;
      }),
    read: ({ threadId, limit }) =>
      Effect.gen(function* () {
        const held = machine.held;
        if (held !== undefined) {
          yield* Deferred.succeed(held.entered, undefined);
          yield* Deferred.await(held.release);
        }
        return {
          thread: { threadId, title: `Title of ${threadId}` },
          items: Array.from({ length: limit }, (_, position) =>
            decodeItem({
              position,
              visibility: "local",
              sourceThreadId: threadId,
              itemId: `item-${position}`,
              runId: null,
              messageId: null,
              createdBy: null,
              creationSource: null,
              type: "assistant_message",
              status: "completed",
              title: null,
              text: ITEM_TEXT,
              textTruncated: false,
              updatedAt: "2026-01-01T00:00:00.000Z",
            }),
          ),
          before: null,
          readOnly: true as const,
          ...(machine.images === undefined ? {} : { images: machine.images }),
        };
      }),
  });

const helperStatus = (machine: Machine): MeshControl.HelperStatus => ({
  enabled: true,
  state: "online",
  auth_url: null,
  error: null,
  instance_id: machine.machineId,
  name: machine.machineId,
  peers: [],
  servers: [],
  controllers: [
    {
      controller_id: CONTROLLER,
      name: "Phone",
      created_ms: 0,
      generation: machine.generation.value,
      request_id: "request",
      role: "control",
    },
  ],
  pairings: [],
  context_api: 1,
});

const setup = Effect.gen(function* () {
  const services = new Map<string, ThreadReferences.ThreadReferences["Service"]>();
  const source = new Machine(SOURCE_ENV, SOURCE_MACHINE, SOURCE_THREAD);
  const destination = new Machine(DEST_ENV, DEST_MACHINE, DEST_THREAD);
  const databases = new Map([
    [source, yield* Layer.build(FleetDatabase.layerMemory)],
    [destination, yield* Layer.build(FleetDatabase.layerMemory)],
  ]);
  // Builds the machine's grant service again over the same database, as after a restart.
  const start = (machine: Machine) =>
    Effect.gen(function* () {
      const context = yield* Layer.build(
        Layer.fresh(
          ThreadReferences.layer.pipe(
            Layer.provide(ReferenceStore.layer),
            Layer.provide(Layer.succeedContext(databases.get(machine)!)),
            Layer.provide(Layer.succeed(ThreadReferenceHost, hostOf(machine))),
            Layer.provide(
              MeshControlTestkit.layer(
                Effect.sync(() => helperStatus(machine)),
                {
                  contextRequest: (instanceId, payload) => {
                    const target = services.get(instanceId);
                    if (target === undefined) {
                      return Effect.fail(
                        new MeshControl.MeshHelperRejectedError({ detail: "context peer offline" }),
                      );
                    }
                    return target.handleScoped(machine.machineId, payload).pipe(
                      Effect.map((value) => machine.tamper(JSON.parse(JSON.stringify(value)))),
                      Effect.mapError((refusal) =>
                        refusal.reason === "denied"
                          ? new MeshControl.MeshHelperDeniedError({})
                          : new MeshControl.MeshHelperRejectedError({
                              detail: "context request unavailable",
                            }),
                      ),
                    );
                  },
                },
              ),
            ),
            Layer.provide(
              Layer.succeed(
                ServerEnvironment.ServerEnvironmentIdentity,
                ServerEnvironment.ServerEnvironmentIdentity.of({
                  getEnvironmentId: Effect.succeed(machine.environmentId),
                }),
              ),
            ),
            Layer.provide(SecureRandom.layerWebCrypto),
          ),
        ),
      );
      const service = Context.get(context, ThreadReferences.ThreadReferences);
      services.set(machine.machineId, service);
      return service;
    });
  return {
    source,
    destination,
    src: yield* start(source),
    dst: yield* start(destination),
    restartDestination: start(destination),
  };
});

type World = Effect.Success<typeof setup>;

/** The client's three calls before a send: prepare, delegate, activate. */
const grantFor = (world: World, controllerId = ThreadReferences.LOCAL_CONTROLLER_ID) =>
  Effect.gen(function* () {
    const endpoint = yield* world.dst.prepare({ threadId: DEST_THREAD });
    const grant = yield* world.src.delegate(
      { threadId: SOURCE_THREAD, destination: endpoint },
      controllerId,
    );
    yield* world.dst.activate({
      threadId: DEST_THREAD,
      sourceMachineId: grant.source.machineId,
      referenceId: grant.referenceId,
    });
    return grant;
  });

const threadRecord = (grant: ThreadReferenceGrant, overrides: Record<string, unknown> = {}) =>
  decodeRecord({
    version: 1,
    contextId: "ctx_reference",
    kind: "thread",
    label: "Source",
    environmentId: grant.source.environmentId,
    threadId: grant.source.threadId,
    title: "Source",
    referenceId: grant.referenceId,
    ...overrides,
  });

/** The user's message in the destination thread, carrying `record`. */
const send = (
  world: World,
  record: ComposerContextRecord,
  run: RunFacts | undefined,
  threadId = DEST_THREAD,
) =>
  Effect.gen(function* () {
    const message: SentMessage = {
      threadId,
      sentAtMs: yield* Clock.currentTimeMillis,
      record,
      run,
    };
    world.destination.sent.push(message);
    return message;
  });

const readFailure = (world: World, grant: ThreadReferenceGrant) =>
  world.dst.read({ threadId: DEST_THREAD, referenceId: grant.referenceId, limit: 3 }).pipe(
    Effect.flip,
    Effect.map((error) => error.reason),
  );

const statusOf = (world: World, grant: ThreadReferenceGrant, end: "src" | "dst") =>
  world[end]
    .status({
      threadId: end === "src" ? SOURCE_THREAD : DEST_THREAD,
      referenceId: grant.referenceId,
    })
    .pipe(Effect.map(({ state }) => state));

describe("live thread references between machines", () => {
  it.effect("a sent reference reads the source thread on another machine, read-only", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const world = yield* setup;
        const grant = yield* grantFor(world);
        yield* send(world, threadRecord(grant), STARTED);

        const result = yield* world.dst.read({
          threadId: DEST_THREAD,
          referenceId: grant.referenceId,
          limit: 3,
        });
        // Three 60 KB items cross the helper's 128 KiB bound only in chunks.
        expect(JSON.stringify(result).length).toBeGreaterThan(2 * TRANSFER_CHUNK_BYTES);
        expect(result.thread).toEqual({
          threadId: SOURCE_THREAD,
          title: `Title of ${SOURCE_THREAD}`,
        });
        expect(result.items.map((item) => item.text)).toEqual([ITEM_TEXT, ITEM_TEXT, ITEM_TEXT]);
        expect(result.readOnly).toBe(true);
        expect(yield* statusOf(world, grant, "dst")).toBe("active");
        expect(yield* statusOf(world, grant, "src")).toBe("active");
        // Only the destination thread's agent may read it.
        const other = yield* world.dst
          .read({ threadId: ThreadId.make("thread-other"), referenceId: grant.referenceId })
          .pipe(Effect.flip);
        expect(other.reason).toBe("denied");
      }),
    ),
  );

  it.effect("images in the source's history reach the destination with the page", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const world = yield* setup;
        const images: ReadonlyArray<ThreadReferenceImage> = [
          {
            itemId: TurnItemId.make("item-0"),
            mimeType: "image/png",
            data: Buffer.from("p".repeat(100_000)).toString("base64"),
          },
          {
            itemId: TurnItemId.make("item-0"),
            mimeType: "image/png",
            image_error: "History image transport limit exceeded; request fewer items",
          },
        ];
        world.source.images = images;
        const grant = yield* grantFor(world);
        yield* send(world, threadRecord(grant), STARTED);

        const result = yield* world.dst.read({
          threadId: DEST_THREAD,
          referenceId: grant.referenceId,
          limit: 1,
        });
        expect(result.images).toEqual(images);
      }),
    ),
  );

  it.effect(
    "a draft's thread can be referenced before its first send creates it, but not once gone",
    () =>
      Effect.scoped(
        Effect.gen(function* () {
          const world = yield* setup;
          const draft = ThreadId.make("thread-draft");
          const endpoint = yield* world.dst.prepare({ threadId: draft });
          const grant = yield* world.src.delegate(
            { threadId: SOURCE_THREAD, destination: endpoint },
            ThreadReferences.LOCAL_CONTROLLER_ID,
          );
          yield* world.dst.activate({
            threadId: draft,
            sourceMachineId: grant.source.machineId,
            referenceId: grant.referenceId,
          });
          expect(
            yield* world.dst
              .read({ threadId: draft, referenceId: grant.referenceId, limit: 1 })
              .pipe(
                Effect.flip,
                Effect.map((error) => error.reason),
              ),
          ).toBe("denied");

          // The first send creates the thread, and its message reached the agent.
          world.destination.threads.add(draft);
          yield* send(world, threadRecord(grant), STARTED, draft);
          const result = yield* world.dst.read({
            threadId: draft,
            referenceId: grant.referenceId,
            limit: 1,
          });
          expect(result.items).toHaveLength(1);

          world.destination.gone.add(DEST_THREAD);
          expect(
            yield* world.dst.prepare({ threadId: DEST_THREAD }).pipe(
              Effect.flip,
              Effect.map((error) => error.reason),
            ),
          ).toBe("denied");
          world.destination.gone.delete(DEST_THREAD);
          const archived = yield* grantFor(world);
          world.destination.gone.add(DEST_THREAD);
          yield* send(world, threadRecord(archived), STARTED);
          expect(yield* readFailure(world, archived)).toBe("denied");
        }),
      ),
  );

  it.effect("an unsent, failed, rolled back or forged reference reads nothing", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const world = yield* setup;
        const unsent = yield* grantFor(world);
        expect(yield* readFailure(world, unsent)).toBe("denied");
        expect(yield* statusOf(world, unsent, "dst")).toBe("pending");

        const failed = yield* grantFor(world);
        yield* send(world, threadRecord(failed), { status: "failed", startedAt: null });
        expect(yield* readFailure(world, failed)).toBe("denied");

        const rolledBack = yield* grantFor(world);
        yield* send(world, threadRecord(rolledBack), {
          status: "rolled_back",
          startedAt: DateTime.makeUnsafe(0),
        });
        expect(yield* readFailure(world, rolledBack)).toBe("denied");

        // A record naming another reference, or another source thread, carries no authority.
        const forged = yield* grantFor(world);
        yield* send(world, threadRecord(forged, { referenceId: "f".repeat(64) }), STARTED);
        yield* send(world, threadRecord(forged, { threadId: "thread-elsewhere" }), STARTED);
        expect(yield* readFailure(world, forged)).toBe("denied");
      }),
    ),
  );

  it.effect("a sent reference stays readable after the destination restarts", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const world = yield* setup;
        const grant = yield* grantFor(world);
        yield* send(world, threadRecord(grant), STARTED);
        yield* world.dst.read({ threadId: DEST_THREAD, referenceId: grant.referenceId, limit: 1 });

        const restarted = yield* world.restartDestination;
        const result = yield* restarted.read({
          threadId: DEST_THREAD,
          referenceId: grant.referenceId,
          limit: 1,
        });
        expect(result.items).toHaveLength(1);
      }),
    ),
  );

  it.effect("revoking is final and cancels a read in progress", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const world = yield* setup;
        const grant = yield* grantFor(world);
        yield* send(world, threadRecord(grant), STARTED);
        const held = {
          entered: yield* Deferred.make<void>(),
          release: yield* Deferred.make<void>(),
        };
        world.source.held = held;

        const reading = yield* world.dst
          .read({ threadId: DEST_THREAD, referenceId: grant.referenceId, limit: 1 })
          .pipe(Effect.flip, Effect.forkChild);
        yield* Deferred.await(held.entered);
        yield* world.dst.revoke({ threadId: DEST_THREAD, referenceId: grant.referenceId });
        expect((yield* Fiber.join(reading)).reason).toBe("cancelled");
        world.source.held = undefined;
        yield* Deferred.succeed(held.release, undefined);

        expect(yield* statusOf(world, grant, "dst")).toBe("revoked");
        const again = yield* world.dst
          .activate({
            threadId: DEST_THREAD,
            sourceMachineId: SOURCE_MACHINE,
            referenceId: grant.referenceId,
          })
          .pipe(Effect.flip);
        expect(again.reason).toBe("denied");
        expect(yield* readFailure(world, grant)).toBe("denied");

        // Revoking at the source ends a grant the destination still holds.
        const second = yield* grantFor(world);
        yield* send(world, threadRecord(second), STARTED);
        yield* world.src.revoke({ threadId: SOURCE_THREAD, referenceId: second.referenceId });
        expect(yield* readFailure(world, second)).toBe("denied");
        expect(yield* statusOf(world, second, "dst")).toBe("revoked");
      }),
    ),
  );

  it.effect(
    "a message queued before the grant lapsed keeps it; none, or a later one, does not",
    () =>
      Effect.scoped(
        Effect.gen(function* () {
          const world = yield* setup;
          const queued = yield* grantFor(world);
          const message = yield* send(world, threadRecord(queued), QUEUED);
          const unused = yield* grantFor(world);

          yield* TestClock.adjust(Duration.minutes(11));
          expect(yield* statusOf(world, queued, "dst")).toBe("pending");
          expect(yield* readFailure(world, queued)).toBe("denied");
          message.run = STARTED;
          const result = yield* world.dst.read({
            threadId: DEST_THREAD,
            referenceId: queued.referenceId,
            limit: 1,
          });
          expect(result.items).toHaveLength(1);

          expect(yield* statusOf(world, unused, "dst")).toBe("expired");
          yield* send(world, threadRecord(unused), STARTED);
          expect(yield* readFailure(world, unused)).toBe("denied");
        }),
      ),
  );

  it.effect("a queued message edited to carry a reference holds it, and reads once it runs", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const world = yield* setup;
        const first = yield* grantFor(world);
        const message = yield* send(world, threadRecord(first), QUEUED);
        yield* TestClock.adjust(Duration.minutes(1));
        const added = yield* grantFor(world);
        message.record = threadRecord(added);
        message.editedAtMs = yield* Clock.currentTimeMillis;

        // Asking binds the message, as the destination does once the grant arrives.
        yield* statusOf(world, added, "dst");
        message.run = STARTED;
        expect(yield* statusOf(world, added, "dst")).toBe("active");
        const result = yield* world.dst.read({
          threadId: DEST_THREAD,
          referenceId: added.referenceId,
          limit: 1,
        });
        expect(result.items).toHaveLength(1);
      }),
    ),
  );

  it.effect("a source issues no more than the pending cap", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const world = yield* setup;
        const destination = yield* world.dst.prepare({ threadId: DEST_THREAD });
        for (let index = 0; index < PENDING_REFERENCE_CAP; index += 1) {
          yield* world.src.delegate(
            { threadId: SOURCE_THREAD, destination },
            ThreadReferences.LOCAL_CONTROLLER_ID,
          );
        }
        const refused = yield* world.src
          .delegate({ threadId: SOURCE_THREAD, destination }, ThreadReferences.LOCAL_CONTROLLER_ID)
          .pipe(Effect.flip);
        expect(refused.reason).toBe("limit");
      }),
    ),
  );

  it.effect("only the grant's destination machine may ask the source about it", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const world = yield* setup;
        const grant = yield* grantFor(world);
        const stranger = yield* world.src
          .handleScoped("d".repeat(64), { op: "inspect", reference_id: grant.referenceId })
          .pipe(
            Effect.match({ onFailure: (refusal) => refusal.reason, onSuccess: () => "answered" }),
          );
        expect(stranger).toBe("denied");
        expect(
          yield* world.src.handleScoped(DEST_MACHINE, {
            op: "inspect",
            reference_id: grant.referenceId,
          }),
        ).toEqual(grant);
      }),
    ),
  );

  it.effect("a history chunk altered on the way is refused", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const world = yield* setup;
        const grant = yield* grantFor(world);
        yield* send(world, threadRecord(grant), STARTED);
        world.destination.tamper = (value) =>
          typeof value === "object" &&
          value !== null &&
          "offset" in value &&
          value.offset === TRANSFER_CHUNK_BYTES &&
          "data" in value &&
          typeof value.data === "string"
            ? { ...value, data: `B${value.data.slice(1)}` }
            : value;
        expect(yield* readFailure(world, grant)).toBe("denied");
      }),
    ),
  );

  it.effect("pairing the controller again revokes what it was issued", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const world = yield* setup;
        const grant = yield* grantFor(world, CONTROLLER);
        yield* send(world, threadRecord(grant), STARTED);
        yield* world.dst.read({ threadId: DEST_THREAD, referenceId: grant.referenceId, limit: 1 });

        world.source.generation.value = "g2";
        expect(yield* readFailure(world, grant)).toBe("denied");
        world.source.generation.value = "g1";
        expect(yield* statusOf(world, grant, "src")).toBe("revoked");
      }),
    ),
  );
});

describe("a reference's message", () => {
  it("counts when it was sent, or edited while queued, while the grant was open", () => {
    const at = (ms: number) => DateTime.makeUnsafe(ms);
    const message = (createdMs: number, updatedMs: number) => ({
      createdAt: at(createdMs),
      updatedAt: at(updatedMs),
    });
    expect(sentWhileOpen(message(150, 150), 100, 200)).toBe(true);
    expect(sentWhileOpen(message(100, 100), 100, 200)).toBe(true);
    expect(sentWhileOpen(message(200, 200), 100, 200)).toBe(false);
    expect(sentWhileOpen(message(50, 100), 100, 200)).toBe(true);
    expect(sentWhileOpen(message(50, 200), 100, 200)).toBe(false);
    expect(sentWhileOpen(message(250, 250), 100, 200)).toBe(false);
    expect(sentWhileOpen(message(50, 150), 100, 200)).toBe(true);
    expect(sentWhileOpen(message(50, 50), 100, 200)).toBe(false);
    expect(sentWhileOpen(message(50, 250), 100, 200)).toBe(false);
  });
});
