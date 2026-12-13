import { assert, describe, it } from "@effect/vitest";
import { CommandId, EnvironmentId, ProviderInstanceId, ThreadId } from "@noli/contracts";
import * as IdAllocator from "@noli/provider-core/server/IdAllocator";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as ServerSettings from "../serverSettings.ts";
import * as RoleDelegation from "./RoleDelegation.ts";
import * as RoleThreads from "./RoleThreads.ts";

const main = { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5.5" };
const seat = { instanceId: ProviderInstanceId.make("claudeAgent"), model: "claude-opus-4-8" };
const parentThreadId = ThreadId.make("thread:parent");
const commandId = CommandId.make("command:delegate");

const layer = (settings: Parameters<typeof ServerSettings.layerTest>[0]) =>
  Layer.mergeAll(ServerSettings.layerTest(settings), RoleThreads.layerTest());

describe("RoleDelegation.plan", () => {
  it.effect("an unset review runs on the main model, read-only and titled for it", () =>
    Effect.gen(function* () {
      const delegation = yield* RoleDelegation.make;
      const plan = yield* delegation.plan(
        { task: "Review the diff.", modelRole: "review" },
        undefined,
      );
      assert.deepEqual(plan.target, { providerInstanceId: main.instanceId, model: main.model });
      assert.equal(plan.title, "Review · gpt-5.5");

      const roles = yield* RoleThreads.RoleThreads;
      const child = IdAllocator.derive.delegatedTaskThread({ commandId });
      assert.isUndefined(yield* roles.roleOf(child));
      yield* plan.markChild(commandId, parentThreadId);
      assert.equal(yield* roles.roleOf(child), "review");
    }).pipe(Effect.provide(layer({ defaultModelSelection: main }))),
  );

  it.effect("a council seat runs only on its own model; an unset seat is refused", () =>
    Effect.gen(function* () {
      const delegation = yield* RoleDelegation.make;
      const set = yield* delegation.plan(
        { task: "Weigh in.", modelRole: "council-1", title: "Seat one\nignored" },
        undefined,
      );
      assert.deepEqual(set.target, { providerInstanceId: seat.instanceId, model: seat.model });
      assert.equal(set.title, "Seat one");

      const unset = yield* delegation
        .plan({ task: "Weigh in.", modelRole: "council-2" }, undefined)
        .pipe(Effect.flip);
      assert.equal(unset.code, "invalid_request");
      assert.include(unset.message, "do not substitute another model");
    }).pipe(
      Effect.provide(
        layer({ defaultModelSelection: main, accountRouting: { roles: { "council-1": seat } } }),
      ),
    ),
  );

  it.effect("a role names this machine's model, so another environment or model is refused", () =>
    Effect.gen(function* () {
      const delegation = yield* RoleDelegation.make;
      const remote = yield* delegation
        .plan({ task: "Review.", modelRole: "review" }, EnvironmentId.make("environment-box"))
        .pipe(Effect.flip);
      assert.equal(remote.code, "invalid_request");

      const both = yield* delegation
        .plan({ task: "Review.", modelRole: "review", target: { model: "gpt-5.4" } }, undefined)
        .pipe(Effect.flip);
      assert.equal(both.code, "invalid_request");
    }).pipe(Effect.provide(layer({ defaultModelSelection: main }))),
  );

  it.effect("a task without a role keeps its target and marks nothing", () =>
    Effect.gen(function* () {
      const delegation = yield* RoleDelegation.make;
      const plan = yield* delegation.plan(
        { task: "Fix it.", target: { model: "gpt-5.4" } },
        undefined,
      );
      assert.deepEqual(plan.target, { model: "gpt-5.4" });
      yield* plan.markChild(commandId, parentThreadId);
      const roles = yield* RoleThreads.RoleThreads;
      assert.isUndefined(
        yield* roles.roleOf(IdAllocator.derive.delegatedTaskThread({ commandId })),
      );
    }).pipe(Effect.provide(layer({ defaultModelSelection: main }))),
  );
});
