import * as Effect from "effect/Effect";

import * as DockerService from "../../../docker/DockerService.ts";
import * as McpInvocationContext from "../../McpInvocationContext.ts";
import * as McpToolAccess from "../../McpToolAccess.ts";
import { DockerToolkit } from "./tools.ts";

/** The agent of the thread this MCP session was issued for; a scheduled task's is its thread's. */
const agent = Effect.gen(function* () {
  const scope = yield* McpInvocationContext.McpInvocationContext.pipe(
    Effect.flatMap((invocation) =>
      McpInvocationContext.requireThreadScope(invocation, "This tool"),
    ),
  );
  const docker = yield* DockerService.DockerService;
  return { docker, actor: yield* docker.agentActor(scope.thread.threadId) };
});

const handlers = {
  docker_list: McpToolAccess.readsAsCaller((input) =>
    Effect.gen(function* () {
      const { docker, actor } = yield* agent;
      return yield* docker.agentList(actor, input.scope ?? "thread");
    }),
  ),
  docker_inspect: McpToolAccess.readsAsCaller((input) =>
    Effect.gen(function* () {
      const { docker, actor } = yield* agent;
      return yield* docker.inspect(input, actor);
    }),
  ),
  docker_logs: McpToolAccess.readsAsCaller((input) =>
    Effect.gen(function* () {
      const { docker, actor } = yield* agent;
      return yield* docker.logs(input, actor);
    }),
  ),
  docker_stats: McpToolAccess.readsAsCaller((input) =>
    Effect.gen(function* () {
      const { docker, actor } = yield* agent;
      return yield* docker.agentStats(actor, input.scope ?? "thread");
    }),
  ),
  docker_stop: McpToolAccess.actsAsCaller((input) =>
    Effect.gen(function* () {
      const { docker, actor } = yield* agent;
      return { result: yield* docker.stop(input.container, actor) };
    }),
  ),
  docker_start: McpToolAccess.actsAsCaller((input) =>
    Effect.gen(function* () {
      const { docker, actor } = yield* agent;
      return { result: yield* docker.start(input.container, actor) };
    }),
  ),
  docker_restart: McpToolAccess.actsAsCaller((input) =>
    Effect.gen(function* () {
      const { docker, actor } = yield* agent;
      return { result: yield* docker.restart(input.container, actor) };
    }),
  ),
  docker_remove: McpToolAccess.actsAsCaller((input) =>
    Effect.gen(function* () {
      const { docker, actor } = yield* agent;
      return { result: yield* docker.remove(input, actor) };
    }),
  ),
  docker_keep: McpToolAccess.actsAsCaller((input) =>
    Effect.gen(function* () {
      const { docker, actor } = yield* agent;
      yield* docker.setKeep(input, actor);
      return {
        result: input.keep
          ? `Kept ${input.kind} ${input.id}: it moves to the project when this thread is deleted.`
          : `${input.kind} ${input.id} is no longer kept.`,
      };
    }),
  ),
  docker_cleanup: McpToolAccess.actsAsCaller((input) =>
    Effect.gen(function* () {
      const { docker, actor } = yield* agent;
      return yield* docker.agentCleanup(actor, input);
    }),
  ),
} satisfies McpToolAccess.Handlers<typeof DockerToolkit.tools>;

export const layer = McpToolAccess.toLayer(DockerToolkit, handlers);
