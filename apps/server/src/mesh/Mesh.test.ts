import {
  AuthEnvironmentMaintainScope,
  AuthFilesystemReadScope,
  AuthFilesystemWriteScope,
  AuthOrchestrationOperateScope,
  AuthPreviewOperateScope,
  WS_METHODS,
} from "@noli/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";

import * as RpcAuthorization from "../auth/RpcAuthorization.ts";
import * as Mesh from "./Mesh.ts";
import * as MeshControl from "./MeshControl.ts";
import * as MeshControlTestkit from "./MeshControl.testkit.ts";
import * as MeshForward from "./MeshForward.ts";
import * as MeshHelper from "./MeshHelper.ts";
import * as MeshPresenceTestkit from "./MeshPresence.testkit.ts";
import * as MeshSessions from "./MeshSessions.ts";
import * as MeshSsh from "./MeshSsh.ts";

const SERVER = "c".repeat(64);
const PHONE = "d".repeat(64);

const pairing = (requestId: string, instanceId: string) => ({
  request_id: requestId,
  peer_id: `peer-${requestId}`,
  instance_id: instanceId,
  name: requestId,
  direction: "incoming" as const,
  code: "",
  state: "pending",
  expires_ms: 0,
  error: null,
});

const helperStatus: MeshControl.HelperStatus = {
  enabled: true,
  state: "online",
  auth_url: null,
  error: null,
  instance_id: "this-machine",
  name: "this-machine",
  // Discovery finds a server that listens; a phone only dials out and is never among the peers.
  peers: [
    { peer_id: "peer-server", instance_id: SERVER, name: "server", online: true, paired: false },
  ],
  servers: [],
  controllers: [
    {
      controller_id: "e".repeat(64),
      name: "Build box",
      created_ms: 0,
      generation: "f".repeat(64),
      request_id: "0".repeat(64),
      role: "control_fleet_sync",
    },
  ],
  pairings: [pairing("from-server", SERVER), pairing("from-phone", PHONE)],
};

const unreached = (name: string) => () => Effect.die(`${name} is not reached by these tests`);

/** Mesh's forwards, sessions and SSH aliases, which these tests never reach. */
const layerUnreached = Layer.mergeAll(
  MeshPresenceTestkit.layerTemp,
  MeshHelper.layerStopped,
  Layer.succeed(
    MeshForward.MeshForward,
    MeshForward.MeshForward.of({ portFor: unreached("portFor"), close: () => Effect.void }),
  ),
  Layer.succeed(
    MeshSessions.MeshSessions,
    MeshSessions.MeshSessions.of({ tokenFor: unreached("tokenFor"), end: () => Effect.void }),
  ),
  Layer.succeed(
    MeshSsh.MeshSsh,
    MeshSsh.MeshSsh.of({
      status: unreached("status")(),
      refresh: unreached("refresh")(),
      aliasFor: unreached("aliasFor"),
      prune: Effect.void,
      rewrite: Effect.void,
    }),
  ),
);

const withMesh = <A, E>(
  use: (
    mesh: Mesh.Mesh["Service"],
    sent: Ref.Ref<ReadonlyArray<MeshControl.HelperRequest>>,
  ) => Effect.Effect<A, E>,
) =>
  Effect.gen(function* () {
    const sent = yield* Ref.make<ReadonlyArray<MeshControl.HelperRequest>>([]);
    const mesh = yield* Mesh.Mesh.pipe(
      Effect.provide(
        Mesh.layer.pipe(
          Layer.provide(
            Layer.merge(
              MeshControlTestkit.layer(Effect.succeed(helperStatus), {
                request: (request) =>
                  Ref.update(sent, (all) => [...all, request]).pipe(Effect.as(null)),
              }),
              layerUnreached,
            ),
          ),
        ),
      ),
    );
    return yield* use(mesh, sent);
  });

describe("Mesh roles", () => {
  it.effect("reports each controller's role from the helper", () =>
    withMesh((mesh) =>
      Effect.gen(function* () {
        const status = yield* mesh.status;
        expect(status.controllers.map((controller) => controller.role)).toEqual([
          "control_fleet_sync",
        ]);
      }),
    ),
  );

  it.effect("sends the role chosen at approval, and fleet sync only to a discovered server", () =>
    withMesh((mesh, sent) =>
      Effect.gen(function* () {
        yield* mesh.run({
          _tag: "approvePairing",
          requestId: "from-server",
          role: "control_fleet_sync",
        });
        const refused = yield* mesh
          .run({ _tag: "approvePairing", requestId: "from-phone", role: "control_fleet_sync" })
          .pipe(Effect.flip);
        expect(refused.reason).toBe("rejected");
        yield* mesh.run({ _tag: "approvePairing", requestId: "from-phone" });

        expect(yield* Ref.get(sent)).toEqual([
          { op: "pair_approve", request_id: "from-server", role: "control_fleet_sync" },
          { op: "pair_approve", request_id: "from-phone", role: "control" },
        ]);
      }),
    ),
  );

  it.effect("looks for a requester it had not found before deciding on fleet sync", () =>
    Effect.gen(function* () {
      const sent = yield* Ref.make<ReadonlyArray<MeshControl.HelperRequest>>([]);
      const control = yield* MeshControl.MeshControl.pipe(
        Effect.provide(
          MeshControlTestkit.layer(Effect.succeed({ ...helperStatus, peers: [] }), {
            // Looking finds the server.
            statusAfter: () => Effect.succeed(helperStatus),
            request: (request) =>
              Ref.update(sent, (all) => [...all, request]).pipe(Effect.as(null)),
          }),
        ),
      );
      yield* MeshControl.approvePairing(control, "from-server", "control_fleet_sync");
      expect(yield* Ref.get(sent)).toEqual([
        { op: "pair_approve", request_id: "from-server", role: "control_fleet_sync" },
      ]);
    }),
  );

  it.effect("changes a grant's role in place, fleet sync only for a discovered server", () =>
    Effect.gen(function* () {
      const sent = yield* Ref.make<ReadonlyArray<MeshControl.HelperRequest>>([]);
      const grant = (controllerId: string) => ({
        ...helperStatus.controllers[0]!,
        controller_id: controllerId,
        role: "control",
      });
      const control = yield* MeshControl.MeshControl.pipe(
        Effect.provide(
          MeshControlTestkit.layer(
            Effect.succeed({ ...helperStatus, controllers: [grant(SERVER), grant(PHONE)] }),
            {
              request: (request) =>
                Ref.update(sent, (all) => [...all, request]).pipe(Effect.as(null)),
            },
          ),
        ),
      );
      expect(yield* MeshControl.setControllerRole(control, PHONE, "control")).toBe(false);
      const refused = yield* MeshControl.setControllerRole(
        control,
        PHONE,
        "control_fleet_sync",
      ).pipe(Effect.flip);
      expect(refused._tag).toBe("MeshHelperRejectedError");
      const missing = yield* MeshControl.setControllerRole(control, "gone", "control").pipe(
        Effect.flip,
      );
      expect(missing._tag).toBe("MeshHelperRejectedError");
      expect(yield* MeshControl.setControllerRole(control, PHONE, "control_no_ssh")).toBe(true);
      expect(yield* MeshControl.setControllerRole(control, SERVER, "control_fleet_sync")).toBe(
        true,
      );
      expect(yield* Ref.get(sent)).toEqual([
        { op: "set_role", controller_id: PHONE, role: "control_no_ssh" },
        { op: "set_role", controller_id: SERVER, role: "control_fleet_sync" },
      ]);
    }),
  );
});

describe("Mesh refusals", () => {
  it("tells a chat-only grant's SSH refusal apart from a revoked pairing", () => {
    const chatOnly = MeshControl.toMeshError(
      MeshControl.helperRefusal("the paired server does not allow SSH for this device"),
    );
    expect(chatOnly.reason).toBe("chat_only");
    expect(chatOnly.detail).toBe("This machine allows chat only from this device.");
    expect(
      MeshControl.toMeshError(
        MeshControl.helperRefusal("the paired server refused this device; pair with it again"),
      ).reason,
    ).toBe("denied");
    expect(
      MeshControl.toMeshError(MeshControl.helperRefusal("active tunnel limit reached")),
    ).toMatchObject({ reason: "rejected", detail: "active tunnel limit reached" });
  });
});

describe("Mesh status push", () => {
  it.effect("follows the helper with one long poll, only while someone subscribes", () =>
    Effect.gen(function* () {
      const asked = yield* Ref.make<ReadonlyArray<number>>([]);
      const waiting = yield* Deferred.make<void>();
      const stopped = yield* Deferred.make<void>();
      const layer = Mesh.layer.pipe(
        Layer.provide(
          Layer.merge(
            MeshControlTestkit.layer(Effect.succeed(helperStatus), {
              statusWait: (afterSeq) =>
                Ref.update(asked, (all) => [...all, afterSeq]).pipe(
                  Effect.andThen(
                    afterSeq === 0
                      ? Effect.succeed({ seq: 3, status: helperStatus })
                      : Deferred.succeed(waiting, undefined).pipe(
                          Effect.andThen(Effect.never),
                          Effect.onInterrupt(() => Deferred.succeed(stopped, undefined)),
                        ),
                  ),
                ),
            }),
            layerUnreached,
          ),
        ),
      );
      yield* Effect.gen(function* () {
        const mesh = yield* Mesh.Mesh;
        // Nothing asks the helper before a client subscribes.
        expect(yield* Ref.get(asked)).toEqual([]);

        const delivered = yield* Deferred.make<string>();
        const subscriber = yield* mesh.statusChanges.pipe(
          Stream.runForEach((status) => Deferred.succeed(delivered, status.state)),
          Effect.forkChild,
        );
        expect(yield* Deferred.await(delivered)).toBe("online");
        yield* Deferred.await(waiting);
        // It asked once for the status, then waits for the next change after it.
        expect(yield* Ref.get(asked)).toEqual([0, 3]);

        yield* Fiber.interrupt(subscriber);
        yield* Deferred.await(stopped);
      }).pipe(Effect.provide(layer));
    }),
  );

  it.effect("publishes a request from a machine it had not found only after looking for it", () =>
    Effect.gen(function* () {
      const looks = yield* Ref.make(0);
      const layer = Mesh.layer.pipe(
        Layer.provide(
          Layer.merge(
            MeshControlTestkit.layer(Effect.succeed(helperStatus), {
              statusWait: (afterSeq) =>
                afterSeq === 0
                  ? Effect.succeed({ seq: 3, status: { ...helperStatus, peers: [] } })
                  : Effect.never,
              statusAfter: () =>
                Ref.update(looks, (count) => count + 1).pipe(Effect.as(helperStatus)),
            }),
            layerUnreached,
          ),
        ),
      );
      yield* Effect.gen(function* () {
        const mesh = yield* Mesh.Mesh;
        const { status } = yield* mesh.waitStatus(0);
        // What a client first sees already says whether approving may offer sharing.
        expect(status.peers.map((peer) => peer.instanceId)).toEqual([SERVER]);
        expect(yield* Ref.get(looks)).toBe(1);
      }).pipe(Effect.provide(layer));
    }),
  );

  it.effect("tells a subscriber why the helper stopped, once it has", () =>
    Effect.gen(function* () {
      const stopped = yield* Ref.make<string | null>(null);
      const seen = yield* Queue.unbounded<string | null>();
      const layer = Mesh.layer.pipe(
        Layer.provide(
          Layer.mergeAll(
            MeshControlTestkit.layer(Effect.fail(new MeshControl.MeshHelperUnavailableError({})), {
              statusWait: () => Effect.fail(new MeshControl.MeshHelperUnavailableError({})),
            }),
            layerUnreached,
            Layer.succeed(MeshHelper.MeshHelperStopped, stopped),
          ),
        ),
      );
      yield* Effect.gen(function* () {
        const mesh = yield* Mesh.Mesh;
        yield* mesh.statusChanges.pipe(
          Stream.runForEach((status) => Queue.offer(seen, status.error)),
          Effect.forkScoped,
        );
        expect(yield* Queue.take(seen)).toBeNull();
        yield* Ref.set(stopped, "It runs as administrator.");
        // The clock moves on until the next ask, whenever its delay began.
        const next = yield* Effect.raceFirst(
          Queue.take(seen),
          Effect.forever(TestClock.adjust("1 second").pipe(Effect.andThen(Effect.yieldNow))),
        );
        expect(next).toBe("It runs as administrator.");
        expect(yield* mesh.status).toMatchObject({
          available: false,
          error: "It runs as administrator.",
        });
        // Asked again and again, it is said once.
        yield* TestClock.adjust("1 minute");
        expect(yield* Queue.size(seen)).toBe(0);
      }).pipe(Effect.scoped, Effect.provide(layer));
    }),
  );

  it.effect(
    "rewrites SSH aliases at start, and prunes them whenever the paired servers change",
    () =>
      Effect.gen(function* () {
        const calls = yield* Ref.make<ReadonlyArray<string>>([]);
        const prunedTwice = yield* Deferred.make<void>();
        const record = (call: string) =>
          Ref.updateAndGet(calls, (all) => [...all, call]).pipe(
            Effect.flatMap((all) =>
              all.filter((entry) => entry === "prune").length === 2
                ? Deferred.succeed(prunedTwice, undefined)
                : Effect.void,
            ),
          );
        // No open request: one from a machine not found yet would make Mesh look for it.
        const unpaired = { ...helperStatus, pairings: [] };
        const paired = {
          ...unpaired,
          servers: [{ instance_id: SERVER, peer_id: "p", name: "s" }],
        };
        // The same servers twice, then the pairing gone.
        const answers = [paired, paired, unpaired];
        const layer = Mesh.layer.pipe(
          Layer.provide(
            Layer.mergeAll(
              MeshControlTestkit.layer(Effect.succeed(helperStatus), {
                statusWait: (afterSeq) =>
                  afterSeq < answers.length
                    ? Effect.succeed({ seq: afterSeq + 1, status: answers[afterSeq]! })
                    : Effect.never,
              }),
              MeshPresenceTestkit.layerTemp,
              MeshHelper.layerStopped,
              Layer.succeed(
                MeshForward.MeshForward,
                MeshForward.MeshForward.of({
                  portFor: unreached("portFor"),
                  close: () => Effect.void,
                }),
              ),
              Layer.succeed(
                MeshSessions.MeshSessions,
                MeshSessions.MeshSessions.of({
                  tokenFor: unreached("tokenFor"),
                  end: () => Effect.void,
                }),
              ),
              Layer.succeed(
                MeshSsh.MeshSsh,
                MeshSsh.MeshSsh.of({
                  status: unreached("status")(),
                  refresh: unreached("refresh")(),
                  aliasFor: unreached("aliasFor"),
                  prune: record("prune"),
                  rewrite: record("rewrite"),
                }),
              ),
            ),
          ),
        );
        yield* Effect.gen(function* () {
          const mesh = yield* Mesh.Mesh;
          const subscriber = yield* mesh.statusChanges.pipe(Stream.runDrain, Effect.forkChild);
          yield* Deferred.await(prunedTwice);
          yield* Fiber.interrupt(subscriber);
          expect((yield* Ref.get(calls)).toSorted()).toEqual(["prune", "prune", "rewrite"]);
        }).pipe(Effect.provide(layer));
      }),
  );
});

describe("Mesh chat-only grants", () => {
  it("leave out terminals, files, previews and updates, which full control keeps", () => {
    const chatOnly = MeshSessions.meshControllerScopes("control_no_ssh");
    const full = MeshSessions.meshControllerScopes("control");
    for (const method of [
      WS_METHODS.terminalOpen,
      WS_METHODS.terminalWrite,
      WS_METHODS.terminalObserve,
    ]) {
      const scope = RpcAuthorization.requiredScopeForRpcMethod(method);
      expect(chatOnly).not.toContain(scope);
      expect(full).toContain(scope);
    }
    for (const scope of [
      AuthFilesystemReadScope,
      AuthFilesystemWriteScope,
      AuthPreviewOperateScope,
      AuthEnvironmentMaintainScope,
    ]) {
      expect(chatOnly).not.toContain(scope);
    }
    expect(chatOnly).toContain(AuthOrchestrationOperateScope);
    // A role this build does not know is never granted more than chat.
    expect(MeshSessions.meshControllerScopes("control_future")).toEqual(chatOnly);
  });
});
