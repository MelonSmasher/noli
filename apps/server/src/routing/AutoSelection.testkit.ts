import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as AutoEffort from "./AutoEffort.ts";
import * as AutoModel from "./AutoModel.ts";

/** Automatic selection that changes nothing: for harnesses whose transcripts name concrete selections. */
export const layerPassthrough = layerWithAutoModel();

/** The same, with Auto's choice answered by `autoModel`, such as a judge a test holds. */
export function layerWithAutoModel(autoModel: Partial<AutoModel.AutoModel["Service"]> = {}) {
  return Layer.mergeAll(
    Layer.mock(AutoEffort.AutoEffort)({
      beginStartingRun: () => Effect.undefined,
      resolveSteer: (input) => Effect.succeed(input.selection),
    }),
    Layer.mock(AutoModel.AutoModel)({
      choose: () => Effect.undefined,
      prepareMessage: Effect.succeed,
      prepareChoice: Effect.succeed,
      stopChoosing: () => Effect.void,
      ...autoModel,
    }),
  );
}
