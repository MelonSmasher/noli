import { it } from "@effect/vitest";
import {
  CommandId,
  MessageId,
  type ModelSelection,
  type OrchestrationV2AppThread,
  type OrchestrationV2ServerCommand,
  ProjectId,
  ProviderInstanceId,
  RETIRED_AUTO_MODEL_INSTANCE_ID,
  ThreadId,
} from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import { expect } from "vite-plus/test";

import * as ProjectionStore from "../orchestration-v2/ProjectionStore.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as RetiredAutoModel from "./RetiredAutoModel.ts";

const auto: ModelSelection = { instanceId: RETIRED_AUTO_MODEL_INSTANCE_ID, model: "auto" };
const main: ModelSelection = {
  instanceId: ProviderInstanceId.make("claudeAgent"),
  model: "claude-opus-4-8",
};
const other: ModelSelection = { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5.4" };
const threadId = ThreadId.make("thread:retired");

const message = (modelSelection?: ModelSelection): OrchestrationV2ServerCommand => ({
  type: "message.dispatch",
  commandId: CommandId.make("command:retired"),
  threadId,
  messageId: MessageId.make("message:retired"),
  text: "Fix the race in the session cache.",
  attachments: [],
  ...(modelSelection === undefined ? {} : { modelSelection }),
  dispatchMode: { type: "start_immediately" },
  createdBy: "user",
  creationSource: "web",
});

const replaced = (command: OrchestrationV2ServerCommand, onThread: ModelSelection) =>
  Effect.gen(function* () {
    const next = yield* (yield* RetiredAutoModel.RetiredAutoModel).replaceIn(command);
    return "modelSelection" in next ? next.modelSelection : undefined;
  }).pipe(
    Effect.provide(
      RetiredAutoModel.layer.pipe(
        Layer.provide(
          Layer.mergeAll(
            // oxlint-disable-next-line noli/no-mock-soup-in-tests -- it reads only the thread's own model.
            Layer.mock(ProjectionStore.ProjectionStoreV2)({
              findThread: () =>
                Effect.succeed({
                  id: threadId,
                  projectId: ProjectId.make("project:retired"),
                  modelSelection: onThread,
                } as OrchestrationV2AppThread),
            }),
            // oxlint-disable-next-line noli/no-mock-soup-in-tests -- the default model is set, so no provider is read.
            Layer.mock(ProviderRegistry.ProviderRegistry)({ getProviders: Effect.succeed([]) }),
            ServerSettings.layerTest({ defaultModelSelection: main }),
          ),
        ),
      ),
    ),
  );

it.effect("runs a message still on Auto on the thread's model, else the default", () =>
  Effect.gen(function* () {
    expect(yield* replaced(message(auto), auto)).toEqual(main);
    // The message names no model, so the thread's own Auto is what is replaced.
    expect(yield* replaced(message(), auto)).toEqual(main);
    // An older client that has not heard which model the thread moved to.
    expect(yield* replaced(message(auto), other)).toEqual(other);
    expect(yield* replaced(message(other), auto)).toEqual(other);
    expect(yield* replaced(message(), other)).toBeUndefined();
  }),
);
