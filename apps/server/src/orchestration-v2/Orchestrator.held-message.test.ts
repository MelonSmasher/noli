import { assert, it } from "@effect/vitest";
import {
  CommandId,
  MessageId,
  type OrchestrationV2Command,
  ProjectId,
  ProviderDriverKind,
  ProviderInstanceId,
  ThreadId,
} from "@noli/contracts";
import type * as ProviderAdapter from "@noli/provider-core/server/ProviderAdapter";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";

import * as ProviderReplayHarness from "../../testkit/ProviderReplayHarness.ts";
import * as SqlitePersistence from "../persistence/Sqlite.ts";
import { CodexProviderCapabilities } from "./Adapters/CodexAdapterSupport.ts";
import * as EffectOutbox from "./EffectOutbox.ts";
import * as Orchestrator from "./Orchestrator.ts";
import * as ProjectionStore from "./ProjectionStore.ts";
import * as ProviderAdapterRegistry from "./ProviderAdapterRegistry.ts";

const instanceId = ProviderInstanceId.make("codex");
const adapter = {
  instanceId,
  driver: ProviderDriverKind.make("codex"),
  getCapabilities: () => Effect.succeed(CodexProviderCapabilities),
  planSelectionTransition: () => Effect.succeed({ type: "apply_on_next_turn" as const }),
  openSession: () => Effect.die("This test starts no provider turn"),
} as ProviderAdapter.ProviderAdapter["Service"];

const layerDatabase = SqlitePersistence.layerMemory;
const layerTest = Layer.mergeAll(
  EffectOutbox.layer.pipe(Layer.provide(layerDatabase)),
  ProjectionStore.layer.pipe(Layer.provide(NodeCrypto.layerDigest), Layer.provide(layerDatabase)),
  ProviderReplayHarness.layerWithRegistry(
    { name: "held-message" },
    ProviderAdapterRegistry.layerFromAdapters([adapter]),
    { databaseLayer: layerDatabase, runEffectWorker: false },
  ),
);

/** A thread with no run whose first message an older version left in the outbox. */
const heldThread = Effect.fn("heldThread")(function* (
  name: string,
  workspaceStrategy: { readonly type: "root" } | { readonly type: "worktree" },
) {
  const orchestrator = yield* Orchestrator.OrchestratorV2;
  const threadId = ThreadId.make(`thread:held:${name}`);
  const commandId = CommandId.make(`create:${name}`);
  yield* orchestrator.dispatch({
    type: "thread.create",
    commandId,
    threadId,
    projectId: ProjectId.make("project:held"),
    title: "Held",
    modelSelection: { instanceId, model: "gpt-5.1-codex" },
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: null,
    worktreePath: null,
    createdBy: "user",
    creationSource: "web",
  });
  const command = {
    type: "message.dispatch",
    commandId,
    threadId,
    messageId: MessageId.make(`message:${name}`),
    text: "Rename one variable.",
    attachments: [],
    dispatchMode: { type: "defer_start", workspaceStrategy },
    createdBy: "user",
    creationSource: "web",
  } as OrchestrationV2Command;
  return { threadId, commandId, command, effectId: `effect:create:${name}:auto-model.dispatch` };
});

// Versions before Auto effort moved to Labs held a first message in the outbox while Auto chose.
it.effect("sends a message an older version left held once, never in place of its worktree", () =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const runsAfterDispatch = Effect.fnUntraced(function* (
      name: string,
      workspaceStrategy: { readonly type: "root" } | { readonly type: "worktree" },
    ) {
      const { threadId, effectId, command } = yield* heldThread(name, workspaceStrategy);
      yield* orchestrator.dispatchHeldMessage({ effectId, command });
      yield* orchestrator.dispatchHeldMessage({ effectId, command });
      const { runs } = yield* projections.getThreadRecords(threadId, ["runs"]);
      return runs.map((run) => [run.userMessageId, run.status]);
    });

    assert.deepEqual(yield* runsAfterDispatch("root", { type: "root" }), [
      ["message:root", "starting"],
    ]);
    // Its launch died with the old server, so running it would edit the project's own checkout.
    assert.deepEqual(yield* runsAfterDispatch("worktree", { type: "worktree" }), []);
  }).pipe(Effect.provide(layerTest)),
);

// regression: a thread with no run gives Stop nothing to record, and its cancellation was dropped.
it.effect("Stop cancels a message an older version left held", () =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const outbox = yield* EffectOutbox.EffectOutboxV2;
    const { threadId, commandId, command, effectId } = yield* heldThread("stop", { type: "root" });
    yield* outbox.enqueue([
      { id: effectId, commandId, threadId, request: { type: "auto-model.dispatch", command } },
    ]);
    yield* orchestrator.dispatch({
      type: "thread.stop",
      commandId: CommandId.make("stop:held"),
      threadId,
    });
    assert.strictEqual(Option.getOrThrow(yield* outbox.get(effectId)).status, "cancelled");
  }).pipe(Effect.provide(layerTest)),
);
