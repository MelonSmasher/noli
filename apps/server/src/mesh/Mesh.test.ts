import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Ref from "effect/Ref";

import * as Mesh from "./Mesh.ts";
import * as MeshControl from "./MeshControl.ts";
import * as MeshForward from "./MeshForward.ts";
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
            Layer.mergeAll(
              Layer.mock(MeshControl.MeshControl)({
                status: Effect.succeed(helperStatus),
                request: (request) =>
                  Ref.update(sent, (all) => [...all, request]).pipe(Effect.as(null)),
              }),
              Layer.mock(MeshForward.MeshForward)({}),
              Layer.mock(MeshSessions.MeshSessions)({}),
              Layer.mock(MeshSsh.MeshSsh)({ prune: Effect.void }),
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
