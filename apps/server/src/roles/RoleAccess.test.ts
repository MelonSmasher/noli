import { assert, it } from "@effect/vitest";
import {
  type OrchestrationV2AppThread,
  ProjectId,
  ProviderInstanceId,
  ThreadId,
} from "@noli/contracts";
import * as ProviderAdapter from "@noli/provider-core/server/ProviderAdapter";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as RuntimePolicy from "../orchestration-v2/RuntimePolicy.ts";
import * as RoleAccess from "./RoleAccess.ts";
import * as RoleThreads from "./RoleThreads.ts";

const instanceId = ProviderInstanceId.make("codex");
const parentThreadId = ThreadId.make("thread:parent");
const reviewer = ThreadId.make("thread:delegated-task:review");
const now = DateTime.makeUnsafe("2026-12-13T00:00:00.000Z");

const thread = (id: ThreadId): OrchestrationV2AppThread => ({
  createdBy: "agent",
  creationSource: "mcp",
  id,
  projectId: ProjectId.make("project:roles"),
  title: "Review",
  providerInstanceId: instanceId,
  modelSelection: { instanceId, model: "gpt-5.5" },
  runtimeMode: "full-access",
  interactionMode: "default",
  branch: null,
  worktreePath: "/repo",
  activeProviderThreadId: null,
  lineage: { parentThreadId, relationshipToParent: "subagent", rootThreadId: parentThreadId },
  forkedFrom: null,
  createdAt: now,
  updatedAt: now,
  archivedAt: null,
  settledOverride: null,
  settledAt: null,
  lastVisitedAt: null,
  deletedAt: null,
});

// What the project policy grants the parent's mode: full access, writable workspace.
const layerProjectPolicy = Layer.succeed(
  RuntimePolicy.RuntimePolicyV2,
  RuntimePolicy.RuntimePolicyV2.of({
    resolve: () =>
      Effect.succeed(
        ProviderAdapter.ProviderAdapterV2RuntimePolicy.make({
          runtimeMode: "full-access",
          interactionMode: "default",
          cwd: "/repo",
          sandboxPolicy: { type: "workspaceWrite" },
        }),
      ),
  }),
);

it.effect("a role child's turns run read-only and never ask, whatever its parent's mode", () =>
  Effect.gen(function* () {
    const policy = yield* RuntimePolicy.RuntimePolicyV2;
    const modelSelection = { instanceId, model: "gpt-5.5" };

    const review = yield* policy.resolve({ thread: thread(reviewer), modelSelection });
    assert.equal(review.approvalPolicy, "never");
    assert.deepEqual(review.sandboxPolicy, {
      type: "readOnly",
      access: { type: "fullAccess" },
      readCommands: ["git diff", "git status", "git log", "git show"],
    });
    assert.equal(review.cwd, "/repo");

    const parent = yield* policy.resolve({ thread: thread(parentThreadId), modelSelection });
    assert.isUndefined(parent.approvalPolicy);
    assert.deepEqual(parent.sandboxPolicy, { type: "workspaceWrite" });
  }).pipe(
    Effect.provide(
      RoleAccess.layer.pipe(
        Layer.provide(layerProjectPolicy),
        Layer.provide(RoleThreads.layerTest([[reviewer, "review"]])),
      ),
    ),
  ),
);
