// oxlint-disable effecttsgo/node-builtin-import -- the tests stand up a real Unix-socket control server in a temp dir.
import * as NodeFS from "node:fs";
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as MeshControl from "./MeshControl.ts";
import * as MeshPaths from "./MeshPaths.ts";

const STATUS: MeshControl.HelperStatus = {
  enabled: true,
  state: "online",
  auth_url: null,
  error: null,
  instance_id: "this-machine",
  name: "this-machine",
  peers: [],
  servers: [],
  controllers: [],
  pairings: [],
};

/** A helper control socket that answers each request line with `answer(request)`. */
const withHelper = <A, E>(
  answer: (request: Record<string, unknown>) => unknown,
  use: (
    control: MeshControl.MeshControl["Service"],
    requests: Array<Record<string, unknown>>,
  ) => Effect.Effect<A, E>,
) => {
  const requests: Array<Record<string, unknown>> = [];
  return Effect.acquireRelease(
    Effect.callback<{ readonly directory: string; readonly server: NodeNet.Server }>((resume) => {
      const directory = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-control-"));
      const server = NodeNet.createServer((socket) => {
        let buffer = "";
        socket.on("data", (chunk) => {
          buffer += chunk.toString("utf8");
          const newline = buffer.indexOf("\n");
          if (newline < 0) return;
          const request = JSON.parse(buffer.slice(0, newline)) as Record<string, unknown>;
          requests.push(request);
          socket.end(`${JSON.stringify({ ok: true, value: answer(request) })}\n`);
        });
      });
      server.listen(NodePath.join(directory, "mesh.sock"), () =>
        resume(Effect.succeed({ directory, server })),
      );
    }),
    ({ directory, server }) =>
      Effect.sync(() => {
        server.close();
        NodeFS.rmSync(directory, { recursive: true, force: true });
      }),
  ).pipe(
    Effect.flatMap(({ directory }) =>
      MeshControl.MeshControl.pipe(
        Effect.flatMap((control) => use(control, requests)),
        Effect.provide(
          MeshControl.layer.pipe(
            Layer.provide(
              Layer.succeed(
                MeshPaths.MeshPaths,
                MeshPaths.MeshPaths.of({
                  stateDir: directory,
                  controlPath: NodePath.join(directory, "mesh.sock"),
                  ingressPath: "",
                }),
              ),
            ),
          ),
        ),
      ),
    ),
    Effect.scoped,
  );
};

it.live("status_wait answers a change with its status, and a timeout with none", () =>
  withHelper(
    (request) =>
      request.after_seq === 0
        ? { seq: 4, status: STATUS }
        : { seq: request.after_seq, status: null },
    (control, sent) =>
      Effect.gen(function* () {
        const changed = yield* control.statusWait(0, 60_000);
        expect(changed).toEqual({ seq: 4, status: STATUS });
        const unchanged = yield* control.statusWait(4, 1_000);
        expect(unchanged).toEqual({ seq: 4, status: null });
        // The wait is capped below the control timeout.
        expect(sent).toEqual([
          { op: "status_wait", after_seq: 0, timeout_ms: MeshControl.MAX_STATUS_WAIT_MS },
          { op: "status_wait", after_seq: 4, timeout_ms: 1_000 },
        ]);
      }),
  ),
);
