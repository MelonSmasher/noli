import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";

import * as Orchestrator from "../orchestration-v2/Orchestrator.ts";
import { forkParked } from "../serverActivation.ts";
import * as RoleThreads from "./RoleThreads.ts";

/** Forgets each role thread as it is deleted, so its mark does not outlive it. */
export const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const roles = yield* RoleThreads.RoleThreads;
    yield* forkParked(
      Stream.runForEach(orchestrator.streamDomainEvents, (event) =>
        event.type === "thread.deleted"
          ? roles
              .forget(event.threadId)
              .pipe(
                Effect.catchCause((cause) =>
                  Effect.logWarning("Could not forget a deleted role thread", { cause }),
                ),
              )
          : Effect.void,
      ),
    );
  }),
);
