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

/** An answer the helper sends as `{ ok: false, error: text }`. */
class Refusal {
  readonly text: string;
  constructor(text: string) {
    this.text = text;
  }
}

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
          const answered = answer(request);
          socket.end(
            `${JSON.stringify(answered instanceof Refusal ? { ok: false, error: answered.text } : { ok: true, value: answered })}\n`,
          );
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

it.live("a scoped context request names only the server, and a refusal reads as denied", () =>
  withHelper(
    (request) => {
      const payload = request.payload as { readonly reference_id: string };
      if (payload.reference_id === "r".repeat(64)) return new Refusal("context request denied");
      if (payload.reference_id === "u".repeat(64)) return new Refusal("context peer unavailable");
      return { active: true };
    },
    (control, sent) =>
      Effect.gen(function* () {
        const server = "a".repeat(64);
        const answered = yield* control.contextRequest(server, {
          op: "check",
          reference_id: "c".repeat(64),
        });
        expect(answered).toEqual({ active: true });
        expect(sent).toEqual([
          {
            op: "context_request",
            instance_id: server,
            payload: { op: "check", reference_id: "c".repeat(64) },
          },
        ]);

        const outcome = (referenceId: string) =>
          control
            .contextRequest(server, { op: "inspect", reference_id: referenceId })
            .pipe(Effect.match({ onFailure: (error) => error._tag, onSuccess: () => "answered" }));
        expect(yield* outcome("r".repeat(64))).toBe("MeshHelperDeniedError");
        expect(yield* outcome("u".repeat(64))).toBe("MeshHelperRejectedError");
      }),
  ),
);

it.live("a dial goes ahead only when the helper echoes whether it is forwarded", () =>
  Effect.gen(function* () {
    const dialWith = (answer: (request: Record<string, unknown>) => unknown, forwarded: boolean) =>
      withHelper(answer, (control, requests) =>
        control.dial("server", { forwarded }).pipe(
          Effect.tap((socket) => Effect.sync(() => socket.destroy())),
          Effect.as("dialled" as const),
          Effect.catchTags({
            MeshHelperProtocolError: () => Effect.succeed("refused" as const),
          }),
          Effect.map((outcome) => ({ outcome, sent: requests[0] })),
        ),
      );
    const echoing = (request: Record<string, unknown>) => ({ forwarded: request.forwarded });

    const forwarded = yield* dialWith(echoing, true);
    expect(forwarded).toEqual({
      outcome: "dialled",
      sent: { op: "dial", instance_id: "server", forwarded: true },
    });
    expect((yield* dialWith(echoing, false)).outcome).toBe("dialled");
    // A helper older than the mark answers no echo; one that ignored it echoes the wrong value.
    expect((yield* dialWith(() => null, true)).outcome).toBe("refused");
    expect((yield* dialWith(() => ({ forwarded: false }), true)).outcome).toBe("refused");
  }),
);
