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

import * as SqlitePersistence from "../persistence/Sqlite.ts";
import { CodexProviderCapabilitiesV2 } from "./Adapters/CodexAdapterV2.ts";
import * as Orchestrator from "./Orchestrator.ts";
import * as ProjectionStore from "./ProjectionStore.ts";
import * as ProviderAdapterRegistry from "./ProviderAdapterRegistry.ts";
import * as ProviderReplayHarness from "./testkit/ProviderReplayHarness.ts";

const instanceId = ProviderInstanceId.make("codex");
const adapter = {
  instanceId,
  driver: ProviderDriverKind.make("codex"),
  getCapabilities: () => Effect.succeed(CodexProviderCapabilitiesV2),
  planSelectionTransition: () => Effect.succeed({ type: "apply_on_next_turn" as const }),
  openSession: () => Effect.die("This test starts no provider turn"),
} as ProviderAdapter.ProviderAdapterV2["Service"];

const layerDatabase = SqlitePersistence.layerMemory;
const layerTest = Layer.mergeAll(
  ProjectionStore.layer.pipe(Layer.provide(NodeCrypto.layerDigest), Layer.provide(layerDatabase)),
  ProviderReplayHarness.layerWithRegistry(
    { name: "held-message" },
    ProviderAdapterRegistry.layerFromAdapters([adapter]),
    { databaseLayer: layerDatabase, runEffectWorker: false },
  ),
);

// Versions before Auto effort moved to Labs held a first message in the outbox while Auto chose.
it.effect("sends a message an older version left held once, never in place of its worktree", () =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const held = (
      name: string,
      workspaceStrategy: { readonly type: "root" } | { readonly type: "worktree" },
    ) =>
      Effect.gen(function* () {
        const threadId = ThreadId.make(`thread:held:${name}`);
        yield* orchestrator.dispatch({
          type: "thread.create",
          commandId: CommandId.make(`create:${name}`),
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
          commandId: CommandId.make(`create:${name}`),
          threadId,
          messageId: MessageId.make(`message:${name}`),
          text: "Rename one variable.",
          attachments: [],
          dispatchMode: { type: "defer_start", workspaceStrategy },
          createdBy: "user",
          creationSource: "web",
        } as OrchestrationV2Command;
        const effectId = `effect:create:${name}:auto-model.dispatch`;
        yield* orchestrator.dispatchHeldMessage({ effectId, command });
        yield* orchestrator.dispatchHeldMessage({ effectId, command });
        const { runs } = yield* projections.getThreadRecords(threadId, ["runs"]);
        return runs.map((run) => [run.userMessageId, run.status]);
      });

    assert.deepEqual(yield* held("root", { type: "root" }), [["message:root", "starting"]]);
    // Its launch died with the old server, so running it would edit the project's own checkout.
    assert.deepEqual(yield* held("worktree", { type: "worktree" }), []);
  }).pipe(Effect.provide(layerTest)),
);
