import { assert, it } from "@effect/vitest";
import { ProviderInstanceId, ThreadId } from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as RoleThreads from "./RoleThreads.ts";

const parentThreadId = ThreadId.make("thread:parent");
const reviewer = ThreadId.make("thread:delegated-task:review");
const seat = ThreadId.make("thread:delegated-task:council-1");

it.effect("a role mark survives a restart, keeps its first role and goes when forgotten", () =>
  Effect.gen(function* () {
    const database = yield* Layer.build(FleetDatabase.layerMemory);
    // Fresh on every build, as after a restart over the same database.
    const open = Layer.build(Layer.fresh(RoleThreads.layer)).pipe(
      Effect.provide(database),
      Effect.map((context) => Context.get(context, RoleThreads.RoleThreads)),
    );

    const before = yield* open;
    yield* before.mark({ threadId: reviewer, role: "review", parentThreadId });
    yield* before.mark({ threadId: reviewer, role: "council-2", parentThreadId });
    yield* before.mark({ threadId: seat, role: "council-1", parentThreadId });
    assert.equal(yield* before.roleOf(reviewer), "review");

    const after = yield* open;
    assert.equal(yield* after.roleOf(reviewer), "review");
    assert.equal(yield* after.roleOf(seat), "council-1");
    assert.isUndefined(yield* after.roleOf(parentThreadId));

    yield* after.forget(seat);
    assert.isUndefined(yield* after.roleOf(seat));
    const reopened = yield* open;
    assert.isUndefined(yield* reopened.roleOf(seat));
    assert.equal(yield* reopened.roleOf(reviewer), "review");
  }),
);

it("a council seat falls back to other accounts only; review keeps the thread's chain", () => {
  const chain = [
    { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5.5" },
    { instanceId: ProviderInstanceId.make("claudeAgent"), model: "claude-opus-4-8" },
  ];
  assert.deepEqual(RoleThreads.roleFallbackChain("council-3", chain), []);
  assert.deepEqual(RoleThreads.roleFallbackChain("review", chain), chain);
  assert.deepEqual(RoleThreads.roleFallbackChain(undefined, chain), chain);
});
