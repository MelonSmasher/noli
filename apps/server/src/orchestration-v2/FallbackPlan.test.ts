import {
  type FallbackTriggers,
  MessageId,
  type ModelSelection,
  NodeId,
  type OrchestrationV2ConversationMessage,
  type OrchestrationV2ProviderFailureReason,
  type OrchestrationV2Run,
  type OrchestrationV2ThreadProjection,
  type OrchestrationV2TurnItem,
  ProviderDriverKind,
  ProviderInstanceId,
  RunId,
  ThreadId,
  TurnItemId,
} from "@noli/contracts";
import { usageLimitBlockedRun } from "@noli/shared/orchestrationV2ThreadError";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import { describe, expect, it } from "@effect/vitest";

import {
  fallbackCommand,
  fallbackSource,
  fallbackTriggered,
  type FallbackRoute,
  planFallback,
  threadSelectionAfterFallback,
} from "./FallbackPlan.ts";

const threadId = ThreadId.make("thread:fallback");
const at = DateTime.makeUnsafe("2026-12-12T12:00:00.000Z");
const ALL_ON: FallbackTriggers = { limitReached: true, unavailable: true, overloaded: true };
const ALL_OFF: FallbackTriggers = { limitReached: false, unavailable: false, overloaded: false };

const codex = ProviderDriverKind.make("codex");
const claude = ProviderDriverKind.make("claudeAgent");
const accountA = ProviderInstanceId.make("account-a");
const accountB = ProviderInstanceId.make("account-b");
const claudeAccount = ProviderInstanceId.make("account-claude");
const selection = (instanceId: ProviderInstanceId, model = "gpt-5.4"): ModelSelection => ({
  instanceId,
  model,
});

const run = (ordinal: number, overrides: Partial<OrchestrationV2Run> = {}): OrchestrationV2Run => ({
  id: RunId.make(`run:${ordinal}`),
  threadId,
  ordinal,
  providerInstanceId: accountA,
  modelSelection: selection(accountA),
  providerThreadId: null,
  userMessageId: MessageId.make(`message:${ordinal}`),
  rootNodeId: NodeId.make(`node:${ordinal}`),
  activeAttemptId: null,
  status: "failed",
  requestedAt: at,
  startedAt: at,
  completedAt: DateTime.add(at, { seconds: ordinal }),
  checkpointId: null,
  contextHandoffId: null,
  ...overrides,
});

const failureItem = (
  failed: OrchestrationV2Run,
  reason: OrchestrationV2ProviderFailureReason,
): OrchestrationV2TurnItem =>
  ({
    id: TurnItemId.make(`error:${failed.id}`),
    type: "error",
    threadId,
    runId: failed.id,
    nodeId: failed.rootNodeId,
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal: failed.ordinal * 100 + 1,
    status: "failed",
    title: "Provider failure",
    startedAt: at,
    completedAt: at,
    updatedAt: at,
    failure: {
      class: reason === "usage_limit" ? "usage_limit" : "provider_error",
      reason,
      message: "The provider refused.",
      code: null,
      retryable: null,
    },
  }) as OrchestrationV2TurnItem;

const prompt = (
  failed: OrchestrationV2Run,
  overrides: Partial<OrchestrationV2ConversationMessage> = {},
): OrchestrationV2ConversationMessage => ({
  createdBy: "user",
  creationSource: "web",
  id: failed.userMessageId,
  threadId,
  runId: failed.id,
  nodeId: failed.rootNodeId,
  role: "user",
  text: "Refactor the parser.",
  attachments: [],
  streaming: false,
  createdAt: at,
  updatedAt: at,
  ...overrides,
});

const projection = (
  runs: ReadonlyArray<OrchestrationV2Run>,
  reason: OrchestrationV2ProviderFailureReason,
  extra: Partial<Pick<OrchestrationV2ThreadProjection, "turnItems" | "messages">> = {},
) => {
  const failed = runs.at(-1)!;
  return {
    thread: {
      id: threadId,
      archivedAt: null,
      deletedAt: null,
      settledOverride: null,
    } as unknown as OrchestrationV2ThreadProjection["thread"],
    runs,
    turnItems: [failureItem(failed, reason), ...(extra.turnItems ?? [])],
    messages: extra.messages ?? [prompt(failed)],
    checkpoints: [],
    runtimeRequests: [],
  };
};

describe("fallback triggers", () => {
  const triggers: ReadonlyArray<
    readonly [OrchestrationV2ProviderFailureReason, keyof FallbackTriggers]
  > = [
    ["usage_limit", "limitReached"],
    ["rate_limited", "limitReached"],
    ["auth", "unavailable"],
    ["forbidden", "unavailable"],
    ["not_found", "unavailable"],
    ["transient", "unavailable"],
    ["overloaded", "overloaded"],
  ];
  it.each(triggers)("%s follows switchWhen.%s, on and off", (reason, trigger) => {
    expect(fallbackTriggered(reason, { ...ALL_OFF, [trigger]: true })).toBe(true);
    expect(fallbackTriggered(reason, { ...ALL_ON, [trigger]: false })).toBe(false);
    expect(fallbackSource(projection([run(1)], reason), ALL_ON)?.reason).toBe(reason);
    expect(fallbackSource(projection([run(1)], reason), { ...ALL_ON, [trigger]: false })).toBe(
      null,
    );
  });

  it.each(["validation", "refused_prompt", "other"] as const)("%s never moves", (reason) => {
    expect(fallbackTriggered(reason, ALL_ON)).toBe(false);
    expect(fallbackSource(projection([run(1)], reason), ALL_ON)).toBe(null);
  });

  it("a stopped run never moves", () => {
    for (const status of ["interrupted", "cancelled"] as const) {
      expect(fallbackSource(projection([run(1, { status })], "usage_limit"), ALL_ON)).toBe(null);
    }
  });

  it("a turn that changed files never moves", () => {
    const failed = run(1);
    const edit = {
      ...failureItem(failed, "usage_limit"),
      id: TurnItemId.make("edit"),
      type: "file_change",
    } as unknown as OrchestrationV2TurnItem;
    expect(fallbackSource(projection([failed], "usage_limit", { turnItems: [edit] }), ALL_ON)).toBe(
      null,
    );
  });

  it("only a prompt someone wrote is re-sent", () => {
    const failed = run(1);
    for (const message of [
      prompt(failed, { text: "/compact" }),
      prompt(failed, {
        notification: { source: { kind: "system" }, outcome: "updated", summary: "Woke" },
      }),
    ]) {
      expect(
        fallbackSource(projection([failed], "usage_limit", { messages: [message] }), ALL_ON),
      ).toBe(null);
    }
  });
});

describe("fallback limit", () => {
  const chainOf = (length: number) => {
    const runs = [run(1)];
    for (let count = 1; count <= length; count++) {
      runs.push(
        run(count + 1, {
          fallback: {
            ofRunId: runs.at(-1)!.id,
            reason: "usage_limit",
            step: "account",
            count,
            to: selection(accountA),
          },
        }),
      );
    }
    return runs;
  };

  it("allows three fallbacks per user turn, then lets the last failure stand", () => {
    expect(fallbackSource(projection(chainOf(2), "usage_limit"), ALL_ON)?.count).toBe(3);
    expect(fallbackSource(projection(chainOf(3), "usage_limit"), ALL_ON)).toBe(null);
  });

  it("moves a run once, and not while anything runs", () => {
    const [failed, movedRun] = chainOf(1);
    const failedFirst = projection([failed!], "usage_limit");
    for (const status of ["queued", "running"] as const) {
      const runs = [failed!, { ...movedRun!, status, completedAt: null }];
      expect(fallbackSource({ ...failedFirst, runs }, ALL_ON)).toBe(null);
    }
  });
});

describe("fallback steps", () => {
  const DRIVERS: Record<string, ProviderDriverKind> = {
    codex,
    claudeAgent: claude,
    [accountA]: codex,
    [accountB]: codex,
    [claudeAccount]: claude,
  };
  const driverOf = (instanceId: ProviderInstanceId) => DRIVERS[instanceId];

  const plan = (
    routes: Record<string, FallbackRoute | undefined>,
    runs: ReadonlyArray<OrchestrationV2Run> = [run(1)],
  ) => {
    const source = fallbackSource(projection(runs, "usage_limit"), ALL_ON)!;
    const asked: Array<string> = [];
    const excluded: Array<string> = [];
    return planFallback({
      source,
      runs,
      chain: [
        selection(ProviderInstanceId.make("codex"), "gpt-5.4-mini"),
        selection(ProviderInstanceId.make("claudeAgent"), "claude-sonnet-4-6"),
      ],
      driverOf,
      route: (requested, { excludeFailedAccount }) =>
        Effect.sync(() => {
          const key = `${requested.instanceId}/${requested.model}`;
          asked.push(key);
          if (excludeFailedAccount) excluded.push(key);
          return routes[key];
        }),
    }).pipe(Effect.map((target) => ({ target, asked, excluded })));
  };

  it.effect("tries another account first, then the next model, then another harness", () =>
    Effect.gen(function* () {
      const any = "codex/gpt-5.4";
      const nextModel = "codex/gpt-5.4-mini";
      const otherHarness = "claudeAgent/claude-sonnet-4-6";
      const routed = (instanceId: ProviderInstanceId, model: string): FallbackRoute => ({
        selection: selection(instanceId, model),
        soonestOnly: false,
      });

      expect((yield* plan({ [any]: routed(accountB, "gpt-5.4") })).target).toEqual({
        step: "account",
        selection: selection(accountB),
      });

      // Every other account is cooling: the router names the soonest, which is skipped.
      const noAccount = yield* plan({
        [any]: { selection: selection(accountB), soonestOnly: true },
        [nextModel]: routed(accountA, "gpt-5.4-mini"),
      });
      expect(noAccount.target).toEqual({
        step: "model",
        selection: selection(accountA, "gpt-5.4-mini"),
      });
      expect(noAccount.asked).toEqual([any, nextModel]);

      const noModel = yield* plan({
        [any]: routed(accountA, "gpt-5.4"),
        [otherHarness]: routed(claudeAccount, "claude-sonnet-4-6"),
      });
      expect(noModel.target).toEqual({
        step: "driver",
        selection: selection(claudeAccount, "claude-sonnet-4-6"),
      });
      expect(noModel.asked).toEqual([any, nextModel, otherHarness]);
      // Only step 1 keeps the failed account out, whether or not its cooldown is recorded yet.
      expect(noModel.excluded).toEqual([any]);

      expect((yield* plan({})).target).toBe(undefined);
    }),
  );

  it.effect("never returns to a selection the turn already ran on", () =>
    Effect.gen(function* () {
      const runs = [
        run(1, { providerInstanceId: accountB, modelSelection: selection(accountB) }),
        run(2, {
          fallback: {
            ofRunId: RunId.make("run:1"),
            reason: "usage_limit",
            step: "account",
            count: 1,
            to: selection(accountA),
          },
        }),
      ];
      const { target } = yield* plan(
        { "codex/gpt-5.4": { selection: selection(accountB), soonestOnly: false } },
        runs,
      );
      expect(target).toBe(undefined);
    }),
  );
});

describe("fallback continuation", () => {
  it("re-sends the failed turn's prompt and attachments on the new selection", () => {
    const failed = run(1);
    const attachments = [
      { type: "image", id: "attachment-1", name: "plan.png", mimeType: "image/png", sizeBytes: 4 },
    ] as unknown as OrchestrationV2ConversationMessage["attachments"];
    const source = fallbackSource(
      projection([failed], "rate_limited", { messages: [prompt(failed, { attachments })] }),
      ALL_ON,
    )!;
    const command = fallbackCommand(
      threadId,
      source,
      {
        step: "account",
        selection: selection(accountB),
      },
      0,
    );
    expect(command).toMatchObject({
      type: "message.dispatch",
      text: "Refactor the parser.",
      attachments,
      modelSelection: selection(accountB),
      dispatchMode: { type: "start_immediately" },
      createdBy: "agent",
      creationSource: "server",
      fallback: {
        ofRunId: failed.id,
        reason: "rate_limited",
        step: "account",
        count: 1,
        to: selection(accountB),
      },
    });
    expect(command.usageLimitContinuationOfRunId).toBe(undefined);
  });

  it("a moved run is no thread error", () => {
    const failed = run(1);
    const turnItems = [failureItem(failed, "usage_limit")];
    expect(usageLimitBlockedRun([failed], turnItems, null)?.id).toBe(failed.id);
    const moved = run(2, {
      status: "queued",
      startedAt: null,
      completedAt: null,
      fallback: {
        ofRunId: failed.id,
        reason: "usage_limit",
        step: "account",
        count: 1,
        to: selection(accountB),
      },
    });
    expect(usageLimitBlockedRun([failed, moved], turnItems, null)).toBe(null);
  });
});

describe("switch back", () => {
  const anyCodex = ProviderInstanceId.make("codex");

  it("when_available keeps the thread's own pick for the next user turn", () => {
    for (const thread of [selection(accountA), selection(anyCodex)]) {
      expect(
        threadSelectionAfterFallback({
          thread,
          ranOn: selection(accountB, "gpt-5.4-mini"),
          step: "model",
          switchBack: "when_available",
        }),
      ).toEqual(thread);
    }
  });

  it("never stays on the fallback, keeping any account on the same harness", () => {
    const ranOn = selection(accountB, "gpt-5.4-mini");
    expect(
      threadSelectionAfterFallback({
        thread: selection(accountA),
        ranOn,
        step: "model",
        switchBack: "never",
      }),
    ).toEqual(ranOn);
    expect(
      threadSelectionAfterFallback({
        thread: selection(anyCodex),
        ranOn,
        step: "model",
        switchBack: "never",
      }),
    ).toEqual(selection(anyCodex, "gpt-5.4-mini"));
    expect(
      threadSelectionAfterFallback({
        thread: selection(anyCodex),
        ranOn: selection(claudeAccount, "claude-sonnet-4-6"),
        step: "driver",
        switchBack: "never",
      }),
    ).toEqual(selection(claudeAccount, "claude-sonnet-4-6"));
  });
});
