// Local ACP test agent for the Noli prototype's end-to-end check. It answers every prompt with a
// paced stream of chunks so streaming is visible from the controlling machine, and it never
// touches the network. Untracked on purpose: evidence tooling, not product code.
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as NodeServices from "@effect/platform-node/NodeServices";
import * as NodeRuntime from "@effect/platform-node/NodeRuntime";

import * as AcpAgent from "../../src/agent.ts";

const CHUNKS = Number(process.env.NOLI_TEST_AGENT_CHUNKS ?? "24");
const CHUNK_DELAY_MS = Number(process.env.NOLI_TEST_AGENT_DELAY_MS ?? "250");
let sessions = 0;
let turns = 0;

const program = Effect.gen(function* () {
  const agent = yield* AcpAgent.AcpAgent;

  yield* agent.handleInitialize(() =>
    Effect.succeed({
      protocolVersion: 2,
      capabilities: { session: {} },
      info: { name: "noli-test-agent", version: "0.0.0" },
    }),
  );
  yield* agent.handleAuthenticate(() => Effect.succeed({}));
  yield* agent.handleLogout(() => Effect.succeed({}));
  yield* agent.handleCreateSession(() =>
    Effect.sync(() => ({ sessionId: `noli-test-session-${++sessions}` })),
  );
  yield* agent.handleLoadSession(() => Effect.succeed({}));
  yield* agent.handleListSessions(() => Effect.succeed({ sessions: [] }));

  yield* agent.handlePrompt((request) =>
    Effect.gen(function* () {
      const turn = ++turns;
      const messageId = `noli-test-message-${turn}`;
      for (let index = 1; index <= CHUNKS; index += 1) {
        yield* agent.client.sessionUpdate({
          sessionId: request.sessionId,
          update: {
            sessionUpdate: "agent_message_chunk",
            messageId,
            // One paragraph per chunk: the server delivers assistant text a paragraph at a time.
            content: {
              type: "text",
              text: `chunk ${index}/${CHUNKS} from the paired machine.\n\n`,
            },
          },
        });
        yield* Effect.sleep(CHUNK_DELAY_MS);
      }
      yield* agent.client.sessionUpdate({
        sessionId: request.sessionId,
        update: { sessionUpdate: "state_update", state: "idle", stopReason: "end_turn" },
      });
      return {};
    }),
  );

  return yield* Effect.never;
});

program.pipe(
  Effect.provide(Layer.provide(AcpAgent.layerStdio(), NodeServices.layer)),
  NodeRuntime.runMain,
);
