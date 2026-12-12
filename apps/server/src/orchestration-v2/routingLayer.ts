import * as Layer from "effect/Layer";
import * as IdAllocator from "@noli/provider-core/server/IdAllocator";

import * as ProviderInstallationGate from "../provider/ProviderInstallationGate.ts";
import * as AccountCooldownFeed from "../routing/AccountCooldownFeed.ts";
import * as AccountResolver from "../routing/AccountResolver.ts";
import * as AutoEffort from "../routing/AutoEffort.ts";
import * as AutoModel from "../routing/AutoModel.ts";
import * as Benchmarks from "../routing/benchmarks.ts";
import * as Judge from "../routing/Judge.ts";
import * as TextGeneration from "../textGeneration/TextGeneration.ts";
import * as JudgeUsage from "../usage/JudgeUsage.ts";
import * as FallbackWorker from "./FallbackWorker.ts";
import * as PrewalkWorker from "./PrewalkWorker.ts";
import * as ProjectionStore from "./ProjectionStore.ts";

/**
 * Text generation, the account resolver and automatic selection, as leaves of the orchestration
 * graph. One resolver serves the whole graph: text generation, the judge, the orchestrator and the
 * cooldown feed share its cooldowns. Layers memoize by reference.
 */
export const layerRoutingLeaves = <A, E, R>(eventSink: Layer.Layer<A, E, R>) => {
  const textGeneration = TextGeneration.layer.pipe(
    Layer.provide(ProviderInstallationGate.layer),
    Layer.provide(AccountResolver.layer),
  );
  // The judge asks through text generation; both route "any account" with the shared resolver.
  const judge = Judge.layer.pipe(
    Layer.provide(Layer.mergeAll(textGeneration, AccountResolver.layer, JudgeUsage.layer)),
  );
  return Layer.mergeAll(
    textGeneration,
    AccountResolver.layer,
    AutoEffort.layer.pipe(
      Layer.provide(Layer.mergeAll(judge, eventSink, IdAllocator.layer, ProjectionStore.layer)),
    ),
    AutoModel.layer.pipe(
      Layer.provide(Layer.mergeAll(judge, Benchmarks.layer, ProjectionStore.layer)),
    ),
  );
};

/** The workers that move turns between accounts and models and feed the resolver's cooldowns. */
export const layerRoutingWorkers = <OA, OE, OR, TA, TE, TR>(
  orchestrator: Layer.Layer<OA, OE, OR>,
  threadManagement: Layer.Layer<TA, TE, TR>,
) =>
  Layer.mergeAll(
    AccountCooldownFeed.layer.pipe(Layer.provide(orchestrator)),
    FallbackWorker.layer.pipe(Layer.provide(Layer.merge(threadManagement, orchestrator))),
    PrewalkWorker.layer.pipe(Layer.provide(Layer.merge(threadManagement, orchestrator))),
  );
