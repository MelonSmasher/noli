import {
  BearerConnectionCredential,
  BearerConnectionProfile,
  BearerConnectionRegistration,
  BearerConnectionTarget,
} from "@noli/client-runtime/connection";
import { EnvironmentId, MeshError, type MeshStatus, type MeshStatusUpdate } from "@noli/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Clock from "effect/Clock";
import * as Effect from "effect/Effect";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";
import { FetchHttpClient } from "effect/http";

import type { LaunchMeshServers } from "./launch.logic";
import { makeMeshRouteFollower, type MeshRouteSource } from "./routes";

// What the helper reports: at load every paired server reads offline until discovery reaches it.
const helperStatus = (
  seq: number,
  { online = false, state = "online" }: { readonly online?: boolean; readonly state?: string },
  ...instanceIds: ReadonlyArray<string>
): MeshStatusUpdate => ({
  seq,
  status: {
    available: true,
    enabled: true,
    state,
    authUrl: null,
    error: null,
    instanceId: "this-machine",
    name: "This machine",
    peers: instanceIds.map((instanceId) => ({
      peerId: `peer-${instanceId}`,
      instanceId,
      name: instanceId,
      online,
      paired: true,
    })),
    servers: instanceIds.map((instanceId) => ({
      instanceId,
      peerId: `peer-${instanceId}`,
      name: instanceId,
    })),
    controllers: [],
    pairings: [],
  } satisfies MeshStatus,
});
const statusAtLoad = (...instanceIds: ReadonlyArray<string>) => helperStatus(1, {}, ...instanceIds);

const opened = (instanceId: string) => ({
  registration: new BearerConnectionRegistration({
    target: new BearerConnectionTarget({
      environmentId: EnvironmentId.make(`environment-${instanceId}`),
      label: instanceId,
      connectionId: `mesh:${instanceId}`,
    }),
    profile: new BearerConnectionProfile({
      connectionId: `mesh:${instanceId}`,
      environmentId: EnvironmentId.make(`environment-${instanceId}`),
      label: instanceId,
      httpBaseUrl: "http://127.0.0.1:4001/",
      wsBaseUrl: "ws://127.0.0.1:4001/",
    }),
    credential: new BearerConnectionCredential({ token: "session" }),
  }),
  alwaysOn: undefined,
});

const notInNetmapYet = new MeshError({ reason: "unavailable", detail: "not in the netmap yet" });

/** A helper whose status answers come from `updates`, and which records when each server is dialled. */
const fakeHelper = Effect.fnUntraced(function* (
  open: (instanceId: string, attempt: number) => ReturnType<MeshRouteSource["open"]>,
  launch: LaunchMeshServers = {},
) {
  const updates = yield* Queue.unbounded<MeshStatusUpdate>();
  const dials = yield* Queue.unbounded<string>();
  const dialledAt = new Map<string, Array<number>>();
  const state = { launch };
  const follower = yield* makeMeshRouteFollower({
    waitStatus: () => Queue.take(updates),
    open: (server) =>
      Effect.gen(function* () {
        const times = dialledAt.get(server.instanceId) ?? [];
        dialledAt.set(server.instanceId, [...times, yield* Clock.currentTimeMillis]);
        yield* Queue.offer(dials, server.instanceId);
        return yield* open(server.instanceId, times.length);
      }),
    updateLaunchServers: (update) => Effect.sync(() => (state.launch = update(state.launch))),
  });
  const routed = (instanceId: string) =>
    follower.changes.pipe(
      Stream.mapEffect(() => follower.registrations),
      Stream.filter((registrations) =>
        registrations.some(
          (registration) => registration.target.connectionId === `mesh:${instanceId}`,
        ),
      ),
      Stream.runHead,
    );
  return { updates, dials, dialledAt, state, follower, routed };
});

describe("Mesh route follower", () => {
  it.effect("dials a server the helper lists offline as soon as the helper comes online", () =>
    Effect.gen(function* () {
      const helper = yield* fakeHelper((instanceId, attempt) =>
        attempt < 2 ? Effect.fail(notInNetmapYet) : Effect.succeed(opened(instanceId)),
      );
      yield* Queue.offer(helper.updates, statusAtLoad("box"));
      yield* Queue.take(helper.dials);
      yield* TestClock.adjust("1 minute");

      yield* helper.routed("box");
      expect(helper.dialledAt.get("box")).toEqual([0, 250, 750]);
      expect(helper.state.launch).toEqual({ box: {} });
    }).pipe(Effect.scoped, Effect.provide(FetchHttpClient.layer)),
  );

  it.effect("does not let a server whose dial hangs hold another's route", () =>
    Effect.gen(function* () {
      const helper = yield* fakeHelper((instanceId) =>
        instanceId === "asleep" ? Effect.never : Effect.succeed(opened(instanceId)),
      );
      yield* Queue.offer(helper.updates, statusAtLoad("asleep", "box"));

      yield* helper.routed("box");
      expect((yield* helper.follower.registrations).map((r) => r.target.connectionId)).toEqual([
        "mesh:box",
      ]);
    }).pipe(Effect.scoped, Effect.provide(FetchHttpClient.layer)),
  );

  it.effect("stops retrying at the burst's deadline, and at once for a server that refused", () =>
    Effect.gen(function* () {
      const helper = yield* fakeHelper(
        (instanceId) =>
          Effect.fail(
            instanceId === "revoked"
              ? new MeshError({ reason: "denied", detail: "pair with it again" })
              : notInNetmapYet,
          ),
        { off: {}, revoked: {} },
      );
      yield* Queue.offer(helper.updates, statusAtLoad("off", "revoked"));
      yield* Queue.take(helper.dials);
      yield* TestClock.adjust("1 minute");
      // Nothing runs on a timer once the burst is over: the next attempt waits for a status.
      yield* TestClock.adjust("10 minutes");

      expect(helper.dialledAt.get("off")).toEqual([0, 250, 750, 1_750, 3_750, 7_750]);
      expect(helper.dialledAt.get("revoked")).toEqual([0]);
      // Neither holds the next launch's splash.
      expect(helper.state.launch).toEqual({});
    }).pipe(Effect.scoped, Effect.provide(FetchHttpClient.layer)),
  );

  it.effect("dials a waiting server again as soon as the helper lists it online", () =>
    Effect.gen(function* () {
      const helper = yield* fakeHelper((instanceId, attempt) =>
        attempt < 3 ? Effect.fail(notInNetmapYet) : Effect.succeed(opened(instanceId)),
      );
      yield* Queue.offer(helper.updates, statusAtLoad("box"));
      yield* Queue.take(helper.dials);
      // Failed at 0, 250 and 750 ms; the next retry would be at 1750 ms.
      yield* TestClock.adjust("1 second");
      yield* Queue.offer(helper.updates, helperStatus(2, { online: true }, "box"));

      yield* helper.routed("box");
      expect(helper.dialledAt.get("box")).toEqual([0, 250, 750, 1_000]);
    }).pipe(Effect.scoped, Effect.provide(FetchHttpClient.layer)),
  );

  it.effect("retries at once when the helper lists the server online during a dial", () =>
    Effect.gen(function* () {
      const helper = yield* fakeHelper((instanceId, attempt) =>
        attempt === 0
          ? Effect.fail(notInNetmapYet)
          : attempt === 1
            ? Effect.sleep("500 millis").pipe(Effect.andThen(Effect.fail(notInNetmapYet)))
            : Effect.succeed(opened(instanceId)),
      );
      yield* Queue.offer(helper.updates, statusAtLoad("box"));
      yield* Queue.take(helper.dials);
      // The second dial starts at 250 ms and fails at 750 ms.
      yield* TestClock.adjust("500 millis");
      yield* Queue.offer(helper.updates, helperStatus(2, { online: true }, "box"));
      yield* TestClock.adjust("100 millis");
      yield* TestClock.adjust("1 second");

      yield* helper.routed("box");
      // Without the trigger the third dial would wait out the backoff, to 1250 ms.
      expect(helper.dialledAt.get("box")).toEqual([0, 250, 750]);
    }).pipe(Effect.scoped, Effect.provide(FetchHttpClient.layer)),
  );

  it.effect("stops dialling when the helper goes offline or forgets the server", () =>
    Effect.gen(function* () {
      const stopped = yield* Queue.unbounded<string>();
      const helper = yield* fakeHelper((instanceId) =>
        Effect.never.pipe(Effect.onInterrupt(() => Queue.offer(stopped, instanceId))),
      );
      yield* Queue.offer(helper.updates, statusAtLoad("box"));
      yield* Queue.take(helper.dials);
      yield* Queue.offer(helper.updates, helperStatus(2, { state: "needs_login" }, "box"));
      expect(yield* Queue.take(stopped)).toBe("box");

      yield* Queue.offer(helper.updates, helperStatus(3, {}, "box"));
      yield* Queue.take(helper.dials);
      yield* Queue.offer(helper.updates, helperStatus(4, {}));
      expect(yield* Queue.take(stopped)).toBe("box");
      expect(yield* helper.follower.registrations).toEqual([]);
    }).pipe(Effect.scoped, Effect.provide(FetchHttpClient.layer)),
  );
});
