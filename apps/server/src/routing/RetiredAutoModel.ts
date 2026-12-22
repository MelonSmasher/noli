/**
 * Noli once offered "Auto" as a thread's model. An older client, a saved default or a thread that
 * never ran can still name it; each runs on the default model.
 */
import {
  ANY_ACCOUNT_DRIVERS,
  anyAccountInstanceId,
  isProviderAvailable,
  type ModelSelection,
  type OrchestrationV2ServerCommand,
  type ProjectId,
  RETIRED_AUTO_MODEL_INSTANCE_ID,
  type ServerProvider,
  type ServerSettings as ServerSettingsValue,
  type ThreadId,
} from "@noli/contracts";
import { resolveProjectSettings } from "@noli/shared/projectSettings";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as ProjectionStore from "../orchestration-v2/ProjectionStore.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as ServerSettings from "../serverSettings.ts";

const isRetiredAuto = (selection: { readonly instanceId: string }): boolean =>
  selection.instanceId === RETIRED_AUTO_MODEL_INSTANCE_ID;

/** The project's default model, else a harness's default model, else the first usable instance's. */
const defaultSelectionFor = (
  settings: ServerSettingsValue,
  providers: ReadonlyArray<ServerProvider>,
  projectId: ProjectId | null,
): ModelSelection | undefined => {
  const configured = resolveProjectSettings(settings, projectId).settings.defaultModelSelection;
  if (configured !== null && !isRetiredAuto(configured)) return configured;
  const usable = providers.filter(
    (candidate) =>
      candidate.enabled && isProviderAvailable(candidate) && candidate.models.length > 0,
  );
  const provider =
    usable.find((candidate) =>
      ANY_ACCOUNT_DRIVERS.some((driver) => anyAccountInstanceId(driver) === candidate.instanceId),
    ) ?? usable[0];
  const model = provider?.models.find((candidate) => candidate.isDefault) ?? provider?.models[0];
  return provider === undefined || model === undefined
    ? undefined
    : { instanceId: provider.instanceId, model: model.slug };
};

export class RetiredAutoModel extends Context.Service<
  RetiredAutoModel,
  {
    /** The command on the default model where it, or the thread it messages, still names Auto. */
    readonly replaceIn: <C extends OrchestrationV2ServerCommand>(command: C) => Effect.Effect<C>;
  }
>()("noli/routing/RetiredAutoModel") {}

const make = Effect.gen(function* () {
  const providerRegistry = yield* ProviderRegistry.ProviderRegistry;
  const serverSettings = yield* ServerSettings.ServerSettingsService;
  const projectionStore = yield* ProjectionStore.ProjectionStoreV2;

  const findThread = (threadId: ThreadId) =>
    projectionStore.findThread(threadId).pipe(Effect.orElseSucceed(() => null));

  const replaceIn = Effect.fn("RetiredAutoModel.replaceIn")(function* <
    C extends OrchestrationV2ServerCommand,
  >(command: C) {
    const named = "modelSelection" in command ? command.modelSelection : undefined;
    // Only a message can leave its model out and run on the thread's.
    if (named === undefined && command.type !== "message.dispatch") return command;
    if (named !== undefined && !isRetiredAuto(named)) return command;
    const thread = "threadId" in command ? yield* findThread(command.threadId) : null;
    if (named === undefined && (thread === null || !isRetiredAuto(thread.modelSelection))) {
      return command;
    }
    // A client that has not heard which model the thread moved to still names Auto on it.
    const modelSelection =
      thread !== null && !isRetiredAuto(thread.modelSelection)
        ? thread.modelSelection
        : defaultSelectionFor(
            yield* serverSettings.getSettings.pipe(Effect.orDie),
            yield* providerRegistry.getProviders,
            thread?.projectId ?? ("projectId" in command ? (command.projectId ?? null) : null),
          );
    return modelSelection === undefined ? command : { ...command, modelSelection };
  });

  return RetiredAutoModel.of({ replaceIn });
});

export const layer = Layer.effect(RetiredAutoModel, make);
