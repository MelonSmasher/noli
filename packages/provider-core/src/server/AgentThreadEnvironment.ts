import type { ThreadId } from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import type * as Scope from "effect/Scope";

/**
 * The variables every process a thread's agent or terminal starts gets: the thread's id and,
 * while Docker is on, its Docker socket (`DOCKER_HOST` and Testcontainers' settings). The socket
 * stays bound while any holder (a provider session, a terminal) has it.
 */
export class AgentThreadEnvironment extends Context.Service<
  AgentThreadEnvironment,
  {
    /** Idempotent per holder. */
    readonly hold: (
      threadId: ThreadId,
      holder: string,
    ) => Effect.Effect<Readonly<Record<string, string>>>;
    readonly release: (threadId: ThreadId, holder: string) => Effect.Effect<void>;
  }
>()("@noli/provider-core/server/AgentThreadEnvironment") {}

/**
 * Read where an adapter is built. The function holds a thread's environment for the scope it runs
 * in; without the service (a package run on its own) a thread gets its id only.
 */
export const makeAgentThreadEnvironment = Effect.map(
  Effect.serviceOption(AgentThreadEnvironment),
  (service) =>
    (
      threadId: ThreadId,
      holder: string,
    ): Effect.Effect<Readonly<Record<string, string>>, never, Scope.Scope> =>
      Option.isNone(service)
        ? // PortScanner.AGENT_THREAD_ENV, as a literal because this package cannot reach apps/server.
          Effect.succeed({ NOLI_THREAD_ID: threadId })
        : Effect.acquireRelease(service.value.hold(threadId, holder), () =>
            service.value.release(threadId, holder),
          ),
);
