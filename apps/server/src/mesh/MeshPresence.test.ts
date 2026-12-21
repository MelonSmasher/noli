import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import {
  type MeshPresence as MeshPresenceSnapshot,
  type MeshStatus,
  meshControllerRole,
} from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Queue from "effect/Queue";
import type * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as TestClock from "effect/testing/TestClock";

import * as MeshPresence from "./MeshPresence.ts";

const PHONE = "1".repeat(64);
const DESKTOP = "2".repeat(64);
const SERVER = "3".repeat(64);

const status = (overrides: Partial<MeshStatus> = {}): MeshStatus => ({
  available: true,
  enabled: true,
  state: "online",
  authUrl: null,
  error: null,
  instanceId: "this-machine",
  name: "this-machine",
  peers: [{ peerId: "node-d", instanceId: DESKTOP, name: "Studio", online: false, paired: false }],
  servers: [{ instanceId: SERVER, peerId: "node-s", name: "Rack" }],
  controllers: [PHONE, DESKTOP, SERVER].map((controllerId) => ({
    controllerId,
    name: "Same name",
    createdMs: 1,
    role: "control",
  })),
  pairings: [],
  ...overrides,
});

const revoked = () =>
  status({
    controllers: status().controllers.filter((controller) => controller.controllerId !== PHONE),
  });

/** Signed out and reset: the helper answers, and lists nothing. */
const reset = () =>
  status({ enabled: false, state: "disabled", peers: [], servers: [], controllers: [] });

const PIXEL: MeshPresence.MeshClientInfo = { kind: "mobile", app: "Noli 1" };

interface Saved {
  readonly controllers: Record<
    string,
    {
      readonly kind: string | null;
      readonly app: string | null;
      readonly lastSeenMs: number | null;
    }
  >;
  readonly servers: Record<string, number>;
}

/** A record file in a fresh directory. `open` loads it as a starting server does. */
const withRecord = <A, E>(
  use: (record: {
    readonly dir: string;
    readonly file: string;
    readonly open: Effect.Effect<
      MeshPresence.MeshPresence["Service"],
      never,
      FileSystem.FileSystem | Path.Path | Scope.Scope
    >;
    readonly saved: Effect.Effect<Saved | undefined, never, FileSystem.FileSystem>;
  }) => Effect.Effect<A, E, FileSystem.FileSystem | Path.Path | Scope.Scope>,
) =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const dir = yield* fs.makeTempDirectoryScoped();
    const file = path.join(dir, "mesh-presence.json");
    const saved = fs.readFileString(file).pipe(
      Effect.map((text): Saved => JSON.parse(text)),
      Effect.orElseSucceed(() => undefined),
    );
    return yield* use({ dir, file, open: MeshPresence.make(file), saved });
  }).pipe(Effect.scoped, Effect.provide(NodeServices.layer));

/** A controller's connection whose session request named `info`, then closed. */
const visit = (
  presence: MeshPresence.MeshPresence["Service"],
  controllerId: string,
  info?: MeshPresence.MeshClientInfo,
) =>
  Effect.gen(function* () {
    yield* presence.connected(controllerId);
    if (info !== undefined) yield* presence.observe(controllerId, info);
    yield* presence.disconnected(controllerId);
  });

const controllerIn = (snapshot: MeshPresenceSnapshot, controllerId: string) =>
  snapshot.controllers.find((controller) => controller.controllerId === controllerId);

/**
 * Runs `effect` in a fiber the TestClock wakes a millisecond on. `adjust` returns only once every
 * fiber that wake set off is idle, so what `effect` feeds a stream has reached its debounce.
 */
const onTick = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  Effect.gen(function* () {
    yield* effect.pipe(Effect.delay("1 millis"), Effect.forkScoped({ startImmediately: true }));
    yield* TestClock.adjust("1 millis");
  });

describe("MeshPresence", () => {
  it("lets server ingress win, and makes only a phone client-only", () => {
    const current = status();
    // Discovered or paired as a server: ingress was observed, even if it claims to be a phone.
    expect(meshControllerRole(current, DESKTOP, "mobile")).toBe("server_capable");
    expect(meshControllerRole(current, SERVER, null)).toBe("server_capable");
    expect(meshControllerRole(current, PHONE, "mobile")).toBe("client_only");
    // A desktop this machine hasn't reached, and any silent controller, are unknown.
    expect(meshControllerRole(current, PHONE, "desktop")).toBe("unknown");
    expect(meshControllerRole(current, PHONE, null)).toBe("unknown");
    // Identity is the key, never the name.
    const renamed = status({
      peers: [
        { peerId: "node-d", instanceId: SERVER, name: "Same name", online: false, paired: false },
      ],
    });
    expect(meshControllerRole(renamed, DESKTOP, null)).toBe("unknown");
  });

  it.effect("shows kind, presence and role, and keeps them across a restart", () =>
    withRecord(({ open }) =>
      Effect.gen(function* () {
        yield* Effect.scoped(
          Effect.gen(function* () {
            const presence = yield* open;
            const first = yield* presence.snapshot(status());
            expect(
              first.controllers.every(
                (controller) =>
                  controller.kind === null &&
                  !controller.connected &&
                  controller.lastSeenMs === null,
              ),
            ).toBe(true);
            expect(first.controllers.map((controller) => controller.role)).toEqual([
              "unknown",
              "server_capable",
              "server_capable",
            ]);

            yield* presence.connected(PHONE);
            yield* presence.observe(PHONE, PIXEL);
            expect(controllerIn(yield* presence.snapshot(status()), PHONE)).toMatchObject({
              role: "client_only",
              kind: "mobile",
              app: "Noli 1",
              connected: true,
            });
            yield* presence.disconnected(PHONE);
            yield* presence.flush;
            const closed = controllerIn(yield* presence.snapshot(status()), PHONE);
            expect(closed?.connected).toBe(false);
            expect(closed?.lastSeenMs).not.toBeNull();
          }),
        );

        const restarted = yield* open;
        const phone = controllerIn(yield* restarted.snapshot(status()), PHONE);
        expect(phone).toMatchObject({ role: "client_only", kind: "mobile", connected: false });
        expect(phone?.lastSeenMs).not.toBeNull();
      }),
    ),
  );

  it.effect("keeps the kind and icon a controller named when later connections name none", () =>
    withRecord(({ open }) =>
      Effect.gen(function* () {
        yield* Effect.scoped(
          Effect.gen(function* () {
            const presence = yield* open;
            yield* visit(presence, PHONE, PIXEL);
            yield* visit(presence, DESKTOP, { kind: "desktop", machine: "laptop", app: "Noli 2" });
            // A fleet or HTTP socket counts as presence and describes nothing.
            yield* visit(presence, PHONE);
            yield* visit(presence, DESKTOP);
            // An older client names its version but no kind or icon.
            yield* visit(presence, PHONE, { kind: undefined, app: "Noli 1" });
            yield* visit(presence, DESKTOP, { kind: undefined, app: "Noli 1" });
            const current = yield* presence.snapshot(status());
            expect(controllerIn(current, PHONE)).toMatchObject({
              role: "client_only",
              kind: "mobile",
              app: "Noli 1",
            });
            expect(controllerIn(current, PHONE)).not.toHaveProperty("machine");
            expect(controllerIn(current, DESKTOP)).toMatchObject({
              kind: "desktop",
              machine: "laptop",
            });
            // A changed icon replaces the one named before.
            yield* visit(presence, DESKTOP, {
              kind: "desktop",
              machine: "mac-mini",
              app: "Noli 2",
            });
          }),
        );
        const restarted = yield* open;
        expect(controllerIn(yield* restarted.snapshot(status()), DESKTOP)).toMatchObject({
          machine: "mac-mini",
        });
      }),
    ),
  );

  it.effect("writes an unchanged connection only when it closes", () =>
    withRecord(({ open, file }) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const presence = yield* open;
        yield* visit(presence, PHONE, PIXEL);
        yield* presence.flush;
        yield* fs.remove(file);

        yield* presence.connected(PHONE);
        yield* presence.observe(PHONE, PIXEL);
        yield* presence.flush;
        expect(yield* fs.exists(file)).toBe(false);
        yield* presence.snapshot(status());
        yield* presence.reconcile(status(), yield* presence.revision);
        yield* presence.flush;
        expect(yield* fs.exists(file)).toBe(false);

        yield* presence.disconnected(PHONE);
        yield* presence.flush;
        expect(yield* fs.exists(file)).toBe(true);
        expect(((yield* fs.stat(file)).mode & 0o777).toString(8)).toBe("600");
      }),
    ),
  );

  it.effect("prunes revoked and reset keys on reconciliation alone", () =>
    withRecord(({ open, saved }) =>
      Effect.gen(function* () {
        const presence = yield* open;
        yield* visit(presence, PHONE, PIXEL);
        yield* visit(presence, DESKTOP, { kind: "desktop", app: "Noli 1" });
        yield* presence.flush;
        expect(Object.keys((yield* saved)?.controllers ?? {})).toHaveLength(2);

        yield* presence.reconcile(revoked(), yield* presence.revision);
        yield* presence.flush;
        expect(Object.keys((yield* saved)?.controllers ?? {})).toEqual([DESKTOP]);

        yield* presence.reconcile(reset(), yield* presence.revision);
        yield* presence.flush;
        expect((yield* saved)?.controllers).toEqual({});
        const restarted = yield* open;
        expect(
          (yield* restarted.snapshot(status())).controllers.every(
            (controller) => controller.kind === null && controller.lastSeenMs === null,
          ),
        ).toBe(true);
      }),
    ),
  );

  it.effect("never prunes on a status from a helper that is not answering", () =>
    withRecord(({ open }) =>
      Effect.gen(function* () {
        const presence = yield* open;
        yield* visit(presence, PHONE, PIXEL);
        yield* presence.reconcile(
          status({ available: false, controllers: [], servers: [], peers: [] }),
          yield* presence.revision,
        );
        expect(controllerIn(yield* presence.snapshot(status()), PHONE)?.kind).toBe("mobile");
      }),
    ),
  );

  it.effect("records nothing when a connection closes after its key was revoked", () =>
    withRecord(({ open, saved }) =>
      Effect.gen(function* () {
        const presence = yield* open;
        yield* presence.connected(PHONE);
        yield* presence.observe(PHONE, PIXEL);
        yield* presence.reconcile(revoked(), yield* presence.revision);
        yield* presence.disconnected(PHONE);
        yield* presence.flush;
        expect(controllerIn(yield* presence.snapshot(status()), PHONE)).toMatchObject({
          kind: null,
          lastSeenMs: null,
        });
        expect((yield* saved)?.controllers[PHONE]).toBeUndefined();
      }),
    ),
  );

  it.effect("keeps a re-paired key's own record", () =>
    withRecord(({ open }) =>
      Effect.gen(function* () {
        const presence = yield* open;
        yield* visit(presence, PHONE, PIXEL);
        const repaired = status({
          controllers: status().controllers.map((controller) =>
            controller.controllerId === PHONE ? { ...controller, createdMs: 2 } : controller,
          ),
        });
        yield* presence.reconcile(repaired, yield* presence.revision);
        const phone = controllerIn(yield* presence.snapshot(repaired), PHONE);
        expect(phone).toMatchObject({ role: "client_only", kind: "mobile", app: "Noli 1" });
        expect(phone?.lastSeenMs).not.toBeNull();
      }),
    ),
  );

  it.effect("never lets a stale status prune a fresh admission", () =>
    withRecord(({ open }) =>
      Effect.gen(function* () {
        const presence = yield* open;
        const since = yield* presence.revision;
        // Read before the phone was paired.
        const beforePairing = revoked();
        yield* presence.connected(PHONE);
        yield* presence.observe(PHONE, PIXEL);
        yield* presence.reconcile(beforePairing, since);
        expect(controllerIn(yield* presence.snapshot(status()), PHONE)).toMatchObject({
          role: "client_only",
          kind: "mobile",
          connected: true,
        });

        // Revoked later: a status read after the admission prunes it.
        yield* presence.reconcile(revoked(), yield* presence.revision);
        expect(controllerIn(yield* presence.snapshot(status()), PHONE)).toMatchObject({
          kind: null,
          connected: false,
        });
      }),
    ),
  );

  it.effect("settles the record at shutdown and writes nothing after it", () =>
    withRecord(({ open, saved, dir, file }) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const presence = yield* Effect.scoped(
          Effect.gen(function* () {
            const presence = yield* open;
            yield* presence.connected(DESKTOP);
            yield* presence.observe(DESKTOP, { kind: "desktop", app: "Noli 1" });
            yield* presence.flush;
            expect((yield* saved)?.controllers[DESKTOP]?.lastSeenMs).toBeNull();
            // Queued and not yet written when shutdown starts.
            yield* visit(presence, PHONE, PIXEL);
            return presence;
          }),
        );
        const settled = yield* fs.readFileString(file);
        const record = JSON.parse(settled) as Saved;
        expect(record.controllers[PHONE]).toMatchObject({ kind: "mobile" });
        expect(record.controllers[PHONE]?.lastSeenMs).not.toBeNull();
        // Connected at shutdown: last seen then.
        expect(record.controllers[DESKTOP]?.lastSeenMs).not.toBeNull();

        yield* presence.disconnected(DESKTOP);
        yield* visit(presence, SERVER, { kind: undefined, app: "Noli 1" });
        yield* presence.reconcile(reset(), yield* presence.revision);
        yield* presence.flush;
        expect(yield* fs.readFileString(file)).toBe(settled);
        expect(yield* fs.readDirectory(dir)).toEqual(["mesh-presence.json"]);
      }),
    ),
  );

  it.effect("drops the idle controller unseen longest past 256", () =>
    withRecord(({ open }) =>
      Effect.gen(function* () {
        const presence = yield* open;
        const ids = Array.from({ length: MeshPresence.MAX_ENTRIES + 1 }, (_, index) =>
          index.toString(16).padStart(64, "0"),
        );
        for (const id of ids) {
          yield* visit(presence, id, PIXEL);
          yield* TestClock.adjust("1 millis");
        }
        const listed = yield* presence.snapshot(
          status({
            peers: [],
            servers: [],
            controllers: [ids[0]!, ids[1]!, ids.at(-1)!].map((controllerId) => ({
              controllerId,
              name: "Phone",
              createdMs: 1,
              role: "control",
            })),
          }),
        );
        expect(listed.controllers.map((controller) => controller.kind)).toEqual([
          null,
          "mobile",
          "mobile",
        ]);
      }),
    ),
  );

  it.effect("reports each paired server's reach and keeps when it last answered", () =>
    withRecord(({ open }) =>
      Effect.gen(function* () {
        yield* TestClock.adjust("5 seconds");
        yield* Effect.scoped(
          Effect.gen(function* () {
            const presence = yield* open;
            const reach = (overrides: Partial<MeshStatus>) =>
              presence
                .snapshot(status(overrides))
                .pipe(Effect.map((snapshot) => snapshot.servers[0]));
            // Not found by a discovery pass yet: never called offline.
            expect(yield* reach({})).toEqual({
              instanceId: SERVER,
              reachable: "unknown",
              lastReachedMs: null,
            });
            yield* presence.serverReached(SERVER);
            const peer = { peerId: "node-s", instanceId: SERVER, name: "Rack", paired: true };
            expect(yield* reach({ peers: [{ ...peer, online: true }] })).toEqual({
              instanceId: SERVER,
              reachable: "online",
              lastReachedMs: 5_000,
            });
            expect((yield* reach({ peers: [{ ...peer, online: false }] }))?.reachable).toBe(
              "offline",
            );
            expect((yield* reach({ state: "needs_login" }))?.reachable).toBe("helper_offline");
          }),
        );

        const restarted = yield* open;
        expect((yield* restarted.snapshot(status())).servers[0]?.lastReachedMs).toBe(5_000);
        // Forgotten: its record goes with the pairing.
        yield* restarted.reconcile(status({ servers: [] }), yield* restarted.revision);
        expect((yield* restarted.snapshot(status())).servers[0]?.lastReachedMs).toBeNull();
      }),
    ),
  );

  it.effect("counts an answer since discovery last saw a server online as reachable", () =>
    withRecord(({ open }) =>
      Effect.gen(function* () {
        yield* TestClock.adjust("5 seconds");
        const presence = yield* open;
        const peer = { peerId: "node-s", instanceId: SERVER, name: "Rack", paired: true };
        const offline = status({ peers: [{ ...peer, online: false }] });
        const reach = (current: MeshStatus) =>
          presence.snapshot(current).pipe(Effect.map((snapshot) => snapshot.servers[0]?.reachable));

        // Answered before the helper's first status arrived, which still held a pass from
        // before the start: the answer wins.
        yield* TestClock.adjust("1 second");
        yield* presence.serverReached(SERVER);
        yield* TestClock.adjust("1 second");
        yield* presence.discovered(offline, false);
        expect(yield* reach(offline)).toBe("online");

        // Online, then gone in a later pass: an older answer no longer counts.
        yield* presence.discovered(status({ peers: [{ ...peer, online: true }] }), false);
        yield* TestClock.adjust("1 second");
        yield* presence.discovered(offline, false);
        expect(yield* reach(offline)).toBe("offline");

        // A status that changed something else does not restart the count.
        yield* TestClock.adjust("1 second");
        yield* presence.serverReached(SERVER);
        yield* TestClock.adjust("1 second");
        const unrelated = status({ peers: [{ ...peer, online: false }], name: "renamed" });
        yield* presence.discovered(unrelated, false);
        expect(yield* reach(unrelated)).toBe("online");

        // A discovery pass run now that still does not find it: that answer is old news.
        yield* TestClock.adjust("1 second");
        yield* presence.discovered(offline, true);
        expect(yield* reach(offline)).toBe("offline");
      }),
    ),
  );

  it.effect("publishes the whole snapshot after a burst settles, and only when it changed", () =>
    withRecord(({ open }) =>
      Effect.gen(function* () {
        const presence = yield* open;
        const statuses = yield* SubscriptionRef.make(status());
        const published = yield* Queue.unbounded<MeshPresenceSnapshot>();
        yield* onTick(
          MeshPresence.snapshots(presence, SubscriptionRef.changes(statuses)).pipe(
            Stream.runForEach((snapshot) => Queue.offer(published, snapshot)),
          ),
        );
        expect(yield* Queue.size(published)).toBe(0);
        yield* TestClock.adjust("250 millis");
        expect((yield* Queue.take(published)).controllers).toHaveLength(3);

        // A fleet POST: a connection opens and closes within the window, and publishes once.
        yield* onTick(presence.connected(PHONE));
        yield* TestClock.adjust("100 millis");
        yield* onTick(presence.disconnected(PHONE));
        expect(yield* Queue.size(published)).toBe(0);
        yield* TestClock.adjust("250 millis");
        const settled = yield* Queue.take(published);
        expect(controllerIn(settled, PHONE)).toMatchObject({ connected: false });
        expect(controllerIn(settled, PHONE)?.lastSeenMs).not.toBeNull();
        expect(yield* Queue.size(published)).toBe(0);

        // The helper reports again with nothing this snapshot shows changed.
        yield* onTick(SubscriptionRef.set(statuses, status({ pairings: [] })));
        yield* TestClock.adjust("250 millis");
        expect(yield* Queue.size(published)).toBe(0);
      }),
    ),
  );
});
