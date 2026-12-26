import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as AutoEffort from "./AutoEffort.ts";
import * as RetiredAutoModel from "./RetiredAutoModel.ts";

/** Automatic selection that changes nothing: for harnesses whose transcripts name concrete selections. */
export const layerPassthrough = Layer.mergeAll(
  Layer.mock(AutoEffort.AutoEffort)({
    beginStartingRun: () => Effect.undefined,
    resolveSteer: (input) => Effect.succeed({ selection: input.selection }),
    keepThroughFallback: () => Effect.undefined,
  }),
  Layer.mock(RetiredAutoModel.RetiredAutoModel)({ replaceIn: Effect.succeed }),
);
