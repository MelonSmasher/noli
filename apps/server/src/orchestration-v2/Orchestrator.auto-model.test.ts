import { assert, it } from "@effect/vitest";
import {
  AUTO_MODEL_SELECTION,
  CommandId,
  isAutoModelSelection,
  MessageId,
  ProjectId,
  ProviderDriverKind,
  ProviderInstanceId,
  ThreadId,
} from "@noli/contracts";
import type * as ProviderAdapter from "@noli/provider-core/server/ProviderAdapter";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";

import * as SqlitePersistence from "../persistence/Sqlite.ts";
import * as WorktreeSetupTracker from "../project/WorktreeSetupTracker.ts";
import { CodexProviderCapabilitiesV2 } from "./Adapters/CodexAdapterV2.ts";
import * as EffectOutbox from "./EffectOutbox.ts";
import * as EffectWorker from "./EffectWorker.ts";
import * as Orchestrator from "./Orchestrator.ts";
import * as ProjectionStore from "./ProjectionStore.ts";
import * as ProviderAdapterRegistry from "./ProviderAdapterRegistry.ts";
import * as ProviderReplayHarness from "./testkit/ProviderReplayHarness.ts";

const instanceId = ProviderInstanceId.make("codex");
const chosen = { instanceId, model: "gpt-5.1-codex" };
const adapter = {
  instanceId,
  driver: ProviderDriverKind.make("codex"),
  getCapabilities: () => Effect.succeed(CodexProviderCapabilitiesV2),
  planSelectionTransition: () => Effect.succeed({ type: "apply_on_next_turn" as const }),
  openSession: () => Effect.die("This test starts no provider turn"),
} as ProviderAdapter.ProviderAdapterV2["Service"];

// The judge answers only when a test opens it, so a receipt that waited on it would hang.
const judgeAnswer = Deferred.makeUnsafe<void>();
const judging = Deferred.makeUnsafe<void>();
let judged = 0;
const layerDatabase = SqlitePersistence.layerMemory;
const layerTest = Layer.mergeAll(
  layerDatabase,
  ProjectionStore.layer.pipe(Layer.provide(NodeCrypto.layerDigest), Layer.provide(layerDatabase)),
  EffectOutbox.layer.pipe(Layer.provide(layerDatabase)),
  ProviderReplayHarness.layerWithRegistry(
    { name: "auto-model-acceptance" },
    ProviderAdapterRegistry.layerFromAdapters([adapter]),
    {
      databaseLayer: layerDatabase,
      runEffectWorker: false,
      autoModel: {
        // The first message carries Auto; a later one follows the thread, which by then holds
        // Auto's choice (asserted below), so the real one judges it no more than this does.
        prepareChoice: (command) =>
          command.modelSelection === undefined || !isAutoModelSelection(command.modelSelection)
            ? Effect.succeed(command)
            : Effect.gen(function* () {
                judged += 1;
                yield* Deferred.succeed(judging, undefined);
                yield* Deferred.await(judgeAnswer);
                return {
                  ...command,
                  modelSelection: chosen,
                  autoModel: { selection: chosen, outcome: "selected" as const, reason: "low" },
                };
              }),
      },
    },
  ),
);

it.effect("accepts a first message on Auto before the judge answers, then runs it", () =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const outbox = yield* EffectOutbox.EffectOutboxV2;
    const worker = yield* EffectWorker.OrchestrationEffectWorkerV2;
    const threadId = ThreadId.make("thread:auto-model");
    const createId = CommandId.make("create:auto-model");
    const firstId = MessageId.make("message:auto-model:first");
    const followUpId = MessageId.make("message:auto-model:follow-up");

    // Noli rule 1: the receipt returns while the judge has not answered.
    yield* orchestrator.dispatch({
      type: "thread.create",
      commandId: createId,
      threadId,
      projectId: ProjectId.make("project:auto-model"),
      title: "Auto",
      modelSelection: AUTO_MODEL_SELECTION,
      runtimeMode: "full-access",
      interactionMode: "default",
      branch: null,
      worktreePath: null,
      createdBy: "user",
      creationSource: "web",
      initialMessage: { messageId: firstId, text: "Rename one variable.", attachments: [] },
    });
    const accepted = yield* projections.getThreadRecords(threadId, ["runs", "messages"]);
    assert.deepEqual(accepted.runs, []);
    assert.deepEqual(
      accepted.messages.map((message) => [message.id, message.runId]),
      [[firstId, null]],
    );
    const firstSentAt = accepted.messages[0]!.createdAt;

    // A message sent while Auto chooses waits behind the first, and is never judged.
    yield* orchestrator.dispatch({
      type: "message.dispatch",
      commandId: CommandId.make("send:auto-model:follow-up"),
      threadId,
      messageId: followUpId,
      text: "Then add a test.",
      attachments: [],
      dispatchMode: { type: "start_immediately" },
      createdBy: "user",
      creationSource: "web",
    });
    assert.lengthOf(yield* outbox.listUnsettledAutoModelEffectIds(threadId), 2);

    const choosing = yield* worker.runOnce().pipe(Effect.forkChild);
    yield* Deferred.await(judging);
    assert.strictEqual(judged, 1);
    assert.deepEqual((yield* projections.getThreadRecords(threadId, ["runs"])).runs, []);
    yield* Deferred.succeed(judgeAnswer, undefined);
    assert.isTrue(yield* Fiber.join(choosing));
    assert.deepEqual((yield* projections.getThreadShell(threadId))?.modelSelection, chosen);
    assert.isTrue(yield* worker.runOnce());
    assert.strictEqual(judged, 1);

    const started = yield* projections.getThreadRecords(threadId, ["runs", "messages"]);
    assert.deepEqual(
      started.runs.map((run) => [run.userMessageId, run.modelSelection.model, run.status]),
      [
        [firstId, chosen.model, "starting"],
        [followUpId, chosen.model, "queued"],
      ],
    );
    assert.strictEqual(started.runs[0]!.autoModel?.outcome, "selected");
    const first = started.messages.find((message) => message.id === firstId);
    assert.strictEqual(first?.runId, started.runs[0]!.id);
    assert.deepEqual(first?.createdAt, firstSentAt);
    assert.deepEqual(yield* outbox.listUnsettledAutoModelEffectIds(threadId), []);

    // The held message's dispatch has its own command id, so a replay starts nothing twice.
    const effectId = Orchestrator.autoModelDispatchEffectId(createId);
    assert.isTrue(Option.isSome(yield* outbox.get(effectId)));
    yield* orchestrator.runAutoModelDispatch({
      effectId,
      request: {
        type: "auto-model.dispatch",
        command: {
          type: "message.dispatch",
          commandId: createId,
          threadId,
          messageId: firstId,
          text: "Rename one variable.",
          attachments: [],
          modelSelection: chosen,
          dispatchMode: { type: "start_immediately" },
          createdBy: "user",
          creationSource: "web",
        },
      },
    });
    assert.lengthOf((yield* projections.getThreadRecords(threadId, ["runs"])).runs, 2);

    // A follow-up still sent on Auto after the choice (from a client that hadn't heard it yet)
    // runs on the choice, not on Auto's default, and is judged no more.
    const lateId = MessageId.make("message:auto-model:late");
    yield* orchestrator.dispatch({
      type: "message.dispatch",
      commandId: CommandId.make("send:auto-model:late"),
      threadId,
      messageId: lateId,
      text: "And a docstring.",
      attachments: [],
      modelSelection: AUTO_MODEL_SELECTION,
      dispatchMode: { type: "start_immediately" },
      createdBy: "user",
      creationSource: "web",
    });
    const late = (yield* projections.getThreadRecords(threadId, ["runs"])).runs.find(
      (run) => run.userMessageId === lateId,
    );
    assert.deepEqual(late?.modelSelection, chosen);
    assert.strictEqual(judged, 1);
  }).pipe(Effect.provide(layerTest)),
);

it.effect("Stop before Auto chooses leaves the message unsent and starts no run", () =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const outbox = yield* EffectOutbox.EffectOutboxV2;
    const worker = yield* EffectWorker.OrchestrationEffectWorkerV2;
    const threadId = ThreadId.make("thread:auto-model:stop");
    const messageId = MessageId.make("message:auto-model:stop");
    yield* orchestrator.dispatch({
      type: "thread.create",
      commandId: CommandId.make("create:auto-model:stop"),
      threadId,
      projectId: ProjectId.make("project:auto-model"),
      title: "Auto",
      modelSelection: AUTO_MODEL_SELECTION,
      runtimeMode: "full-access",
      interactionMode: "default",
      branch: null,
      worktreePath: null,
      createdBy: "user",
      creationSource: "web",
      initialMessage: { messageId, text: "Rename one variable.", attachments: [] },
    });
    yield* orchestrator.dispatch({
      type: "thread.stop",
      commandId: CommandId.make("stop:auto-model"),
      threadId,
    });
    assert.deepEqual(yield* outbox.listUnsettledAutoModelEffectIds(threadId), []);
    assert.isFalse(yield* worker.runOnce());
    const stopped = yield* projections.getThreadRecords(threadId, ["runs", "messages"]);
    assert.deepEqual(stopped.runs, []);
    assert.deepEqual(
      stopped.messages.map((message) => [message.id, message.runId]),
      [[messageId, null]],
    );
  }).pipe(Effect.provide(layerTest)),
);

it.effect("a model the user picks while Auto holds the message is the one it runs on", () =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const worker = yield* EffectWorker.OrchestrationEffectWorkerV2;
    const threadId = ThreadId.make("thread:auto-model:pick");
    const messageId = MessageId.make("message:auto-model:pick");
    const picked = { instanceId, model: "gpt-6" };
    const judgedBefore = judged;
    yield* orchestrator.dispatch({
      type: "thread.create",
      commandId: CommandId.make("create:auto-model:pick"),
      threadId,
      projectId: ProjectId.make("project:auto-model"),
      title: "Auto",
      modelSelection: AUTO_MODEL_SELECTION,
      runtimeMode: "full-access",
      interactionMode: "default",
      branch: null,
      worktreePath: null,
      createdBy: "user",
      creationSource: "web",
      initialMessage: { messageId, text: "Rename one variable.", attachments: [] },
    });
    yield* orchestrator.dispatch({
      type: "thread.model-selection.set",
      commandId: CommandId.make("pick:auto-model"),
      threadId,
      modelSelection: picked,
    });
    assert.isTrue(yield* worker.runOnce());
    assert.strictEqual(judged, judgedBefore);
    const { runs } = yield* projections.getThreadRecords(threadId, ["runs"]);
    assert.deepEqual(
      runs.map((run) => [run.userMessageId, run.modelSelection.model, run.autoModel]),
      [[messageId, picked.model, undefined]],
    );
  }).pipe(Effect.provide(layerTest)),
);

it.effect(
  "a held launch waits as a preparing run while its workspace is still being prepared",
  () =>
    Effect.gen(function* () {
      const orchestrator = yield* Orchestrator.OrchestratorV2;
      const projections = yield* ProjectionStore.ProjectionStoreV2;
      const worker = yield* EffectWorker.OrchestrationEffectWorkerV2;
      const setup = yield* WorktreeSetupTracker.WorktreeSetupTracker;
      const threadId = ThreadId.make("thread:auto-model:launch");
      // The launch holds the workspace from before its claim until setup is done.
      const release = yield* setup.holdWorkspace(threadId);
      yield* orchestrator.dispatch({
        type: "thread.create",
        commandId: CommandId.make("create:auto-model:launch"),
        threadId,
        projectId: ProjectId.make("project:auto-model"),
        title: "Auto",
        modelSelection: AUTO_MODEL_SELECTION,
        runtimeMode: "full-access",
        interactionMode: "default",
        branch: null,
        worktreePath: null,
        createdBy: "user",
        creationSource: "web",
        initialMessage: {
          messageId: MessageId.make("message:auto-model:launch"),
          text: "Rename one variable.",
          attachments: [],
          workspaceStrategy: { type: "worktree", baseRef: "main" },
        },
      });
      yield* Deferred.succeed(judgeAnswer, undefined);
      assert.isTrue(yield* worker.runOnce());
      const { runs } = yield* projections.getThreadRecords(threadId, ["runs"]);
      assert.deepEqual(
        runs.map((run) => [run.status, run.modelSelection.model]),
        [["preparing", chosen.model]],
      );
      yield* release;
    }).pipe(Effect.provide(layerTest)),
);
