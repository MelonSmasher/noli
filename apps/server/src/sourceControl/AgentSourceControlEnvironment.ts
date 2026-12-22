import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import type * as Redacted from "effect/Redacted";

/** What the forge of a checkout adds to the environment of the agents working in it. */
export class AgentSourceControlEnvironment extends Context.Service<
  AgentSourceControlEnvironment,
  {
    readonly forCheckout: (
      cwd: string,
    ) => Effect.Effect<Readonly<Record<string, Redacted.Redacted<string>>>>;
  }
>()("noli/sourceControl/AgentSourceControlEnvironment") {}

/** Noli's forge accounts hand agents their credentials, so a forge itself adds nothing. */
export const layerNone = Layer.succeed(
  AgentSourceControlEnvironment,
  AgentSourceControlEnvironment.of({
    forCheckout: Effect.fn("AgentSourceControlEnvironment.none")(() => Effect.succeed({})),
  }),
);
