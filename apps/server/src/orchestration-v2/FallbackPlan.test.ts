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
  type UsageLimitAction,
} from "@noli/contracts";
import { usageLimitBlockedRun } from "@noli/shared/orchestrationV2ThreadError";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import { describe, expect, it } from "@effect/vitest";

import {
  FALLBACK_CONTINUE_TEXT,
  fallbackCommand,
  type FallbackPolicy,
  fallbackSource,
  fallbackTriggered,
  type FallbackRoute,
  planFallback,
  threadSelectionAfterFallback,
} from "./FallbackPlan.ts";

const threadId = ThreadId.make("thread:fallback");
const at = DateTime.makeUnsafe("2026-12-12T12:00:00.000Z");
const TRIGGERS_ON: FallbackTriggers = { limitReached: true, unavailable: true, overloaded: true };
const TRIGGERS_OFF: FallbackTriggers = {
  limitReached: false,
  unavailable: false,
  overloaded: false,
};
const policy = (
  switchWhen: FallbackTriggers,
  onUsageLimit: UsageLimitAction = "move",
): FallbackPolicy => ({ switchWhen, onUsageLimit });
const ALL_ON = policy(TRIGGERS_ON);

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
    ["rate_limited", "limitReached"],
    ["auth", "unavailable"],
    ["forbidden", "unavailable"],
    ["not_found", "unavailable"],
    ["transient", "unavailable"],
    ["overloaded", "overloaded"],
  ];
  it.each(triggers)("%s follows switchWhen.%s, on and off", (reason, trigger) => {
    expect(fallbackTriggered(reason, policy({ ...TRIGGERS_OFF, [trigger]: true }))).toBe(true);
    expect(fallbackTriggered(reason, policy({ ...TRIGGERS_ON, [trigger]: false }))).toBe(false);
    expect(fallbackSource(projection([run(1)], reason), ALL_ON)?.reason).toBe(reason);
    expect(
      fallbackSource(projection([run(1)], reason), policy({ ...TRIGGERS_ON, [trigger]: false })),
    ).toBe(null);
  });

  it("a usage limit follows onUsageLimit, and Wait leaves rate limits moving", () => {
    for (const action of ["move", "ask"] as const) {
      expect(fallbackTriggered("usage_limit", policy(TRIGGERS_OFF, action))).toBe(true);
    }
    const waits = policy(TRIGGERS_ON, "wait");
    expect(fallbackTriggered("usage_limit", waits)).toBe(false);
    expect(fallbackSource(projection([run(1)], "usage_limit"), waits)).toBe(null);
    expect(fallbackTriggered("rate_limited", waits)).toBe(true);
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

  const itemOf = (failed: OrchestrationV2Run, type: OrchestrationV2TurnItem["type"]) =>
    ({
      ...failureItem(failed, "usage_limit"),
      id: TurnItemId.make(`item:${type}`),
      type,
    }) as unknown as OrchestrationV2TurnItem;

  it("a turn that did work continues instead of re-sending its prompt", () => {
    const failed = run(1);
    for (const type of ["file_change", "command_execution", "dynamic_tool"] as const) {
      const source = fallbackSource(
        projection([failed], "usage_limit", { turnItems: [itemOf(failed, type)] }),
        ALL_ON,
      );
      expect(source).toMatchObject({ mode: "continue", stalled: 0, count: 1 });
    }
  });

  it("assistant text alone is not work, since a provider's limit notice arrives as text", () => {
    const failed = run(1);
    const notice = itemOf(failed, "assistant_message");
    expect(
      fallbackSource(projection([failed], "usage_limit", { turnItems: [notice] }), ALL_ON),
    ).toMatchObject({ mode: "resend", stalled: 1 });
  });

  it("a wake that did work continues, though it is never re-sent", () => {
    const failed = run(1);
    const wake = prompt(failed, {
      notification: { source: { kind: "system" }, outcome: "updated", summary: "Woke" },
    });
    const worked = projection([failed], "usage_limit", {
      messages: [wake],
      turnItems: [itemOf(failed, "command_execution")],
    });
    expect(fallbackSource(worked, ALL_ON)?.mode).toBe("continue");
  });

  const notification = {
    source: { kind: "background_task" as const },
    outcome: "failed" as const,
    summary: "/review failed",
  };
  const moved = (
    message: Partial<OrchestrationV2ConversationMessage>,
    step: "account" | "driver",
  ) => {
    const failed = run(1);
    const source = fallbackSource(
      projection([failed], "usage_limit", { messages: [prompt(failed, message)] }),
      ALL_ON,
    );
    if (source === null) return null;
    const command = fallbackCommand(
      failed.threadId,
      source,
      { step, selection: selection(accountB) },
      0,
    );
    return { text: command.text, notification: command.notification, stalled: source.stalled };
  };

  it("a command and a compaction are not re-sent", () => {
    expect(moved({ text: "/compact" }, "account")).toBe(null);
    expect(moved({ text: "Compact.", idleCompaction: "onReturn" }, "account")).toBe(null);
  });

  it("a resume and a delegated result re-send their own text, however it starts", () => {
    const text = "/tmp/report is ready.";
    const delegatedCompletion = {
      parentRunId: run(1).id,
      generation: 1,
      taskIds: [],
    };
    for (const message of [
      { text, notification },
      { text, delegatedCompletion },
    ]) {
      expect(
        moved({ createdBy: "agent", creationSource: "server", ...message }, "account"),
      ).toEqual({
        text,
        notification: undefined,
        stalled: 1,
      });
    }
  });

  it("a buffered wake continues, and only another harness needs to be told what woke it", () => {
    const wake = {
      createdBy: "agent",
      creationSource: "provider",
      text: "/review failed",
      notification,
    } as const;
    expect(moved(wake, "account")?.text).toBe("Continue where you left off.");
    expect(moved(wake, "driver")?.text).toBe("/review failed\n\nContinue where you left off.");
  });

  it("a prompt this chain already re-sent moves again, although it now looks like a command", () => {
    const first = run(1);
    const second = run(2, {
      fallback: {
        ofRunId: first.id,
        reason: "usage_limit",
        step: "account",
        count: 1,
        to: selection(accountB),
        mode: "resend",
        stalled: 1,
      },
    });
    const source = fallbackSource(
      projection([first, second], "usage_limit", {
        messages: [prompt(second, { text: "/tmp/report is ready." })],
      }),
      ALL_ON,
    );
    expect(source).toMatchObject({ mode: "resend", count: 2, stalled: 2 });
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

  it("allows three fallbacks in a row after runs that did no work, then lets the failure stand", () => {
    expect(fallbackSource(projection(chainOf(2), "usage_limit"), ALL_ON)).toMatchObject({
      count: 3,
      stalled: 3,
    });
    expect(fallbackSource(projection(chainOf(3), "usage_limit"), ALL_ON)).toBe(null);
  });

  it("an account refused for its sign-in does not use up a move after runs that did no work", () => {
    expect(fallbackSource(projection(chainOf(3), "auth"), ALL_ON)).toMatchObject({
      count: 4,
      stalled: 3,
      mode: "resend",
    });
  });

  it("a turn that keeps working moves through up to eight fallbacks", () => {
    const working = (length: number) => {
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
              mode: "continue",
              stalled: 0,
            },
          }),
        );
      }
      const failed = runs.at(-1)!;
      const work = {
        ...failureItem(failed, "usage_limit"),
        id: TurnItemId.make("work"),
        type: "command_execution",
      } as unknown as OrchestrationV2TurnItem;
      return projection(runs, "usage_limit", { turnItems: [work] });
    };
    expect(fallbackSource(working(7), ALL_ON)).toMatchObject({ count: 8, mode: "continue" });
    expect(fallbackSource(working(8), ALL_ON)).toBe(null);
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
    options: {
      readonly chain?: ReadonlyArray<ModelSelection>;
      readonly modelOf?: (selection: ModelSelection) => string;
      readonly failedAccountOut?: boolean;
    } = {},
  ) => {
    const source = fallbackSource(projection(runs, "usage_limit"), ALL_ON)!;
    const asked: Array<string> = [];
    const excluded: Array<string> = [];
    return planFallback({
      source,
      runs,
      chain: options.chain ?? [
        selection(ProviderInstanceId.make("codex"), "gpt-5.4-mini"),
        selection(ProviderInstanceId.make("claudeAgent"), "claude-sonnet-4-6"),
      ],
      driverOf,
      ...(options.modelOf === undefined ? {} : { modelOf: options.modelOf }),
      ...(options.failedAccountOut === undefined
        ? {}
        : { failedAccountOut: options.failedAccountOut }),
      route: (requested, { excludeInstanceIds }) =>
        Effect.sync(() => {
          const key = `${requested.instanceId}/${requested.model}`;
          asked.push(key);
          if (excludeInstanceIds.length > 0)
            excluded.push(`${key}-${excludeInstanceIds.join(",")}`);
          return routes[key];
        }),
    }).pipe(Effect.map(({ target, soonest }) => ({ target, soonest, asked, excluded })));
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
      expect(noModel.excluded).toEqual([`${any}-${accountA}`]);

      expect((yield* plan({})).target).toBe(undefined);
    }),
  );

  it.effect("when nothing serves, names the other account that frees up first", () =>
    Effect.gen(function* () {
      const later = Date.parse("2026-12-12T14:00:00.000Z");
      const waits = yield* plan({
        "codex/gpt-5.4": { selection: selection(accountB), soonestOnly: true, availableAt: later },
      });
      expect(waits.target).toBe(undefined);
      expect(waits.soonest).toEqual({
        step: "account",
        selection: selection(accountB),
        availableAt: later,
      });
      // An exhausted window with no reset time gives no time to wait for.
      const unknown = yield* plan({
        "codex/gpt-5.4": {
          selection: selection(accountB),
          soonestOnly: true,
          availableAt: Number.POSITIVE_INFINITY,
        },
      });
      expect(unknown.soonest).toBe(undefined);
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
      const { target, excluded } = yield* plan(
        { "codex/gpt-5.4": { selection: selection(accountB), soonestOnly: false } },
        runs,
      );
      expect(target).toBe(undefined);
      // Every account this attempt failed on stays out of step 1, not only the last one.
      expect(excluded).toEqual([`codex/gpt-5.4-${accountA},${accountB}`]);
    }),
  );

  it.effect("skips a chain entry pinned to the account and model the turn just failed on", () =>
    Effect.gen(function* () {
      // The turn failed under the harness default, an alias of the slug the chain pins.
      const runs = [run(1, { modelSelection: selection(accountA, "codex-default") })];
      const chain = [selection(accountA), selection(accountB, "gpt-5.4-mini")];
      const routes = {
        [`${accountA}/gpt-5.4`]: { selection: selection(accountA), soonestOnly: false },
        [`${accountB}/gpt-5.4-mini`]: {
          selection: selection(accountB, "gpt-5.4-mini"),
          soonestOnly: false,
        },
      };
      const modelOf = (picked: ModelSelection) =>
        picked.model === "codex-default" ? "gpt-5.4" : picked.model;
      const modelScoped = yield* plan(routes, runs, { chain, modelOf });
      expect(modelScoped.target).toEqual({
        step: "model",
        selection: selection(accountB, "gpt-5.4-mini"),
      });
      // A model cooldown leaves the failed account's other models in the chain.
      expect(modelScoped.excluded).toEqual([`codex/codex-default-${accountA}`]);
      // An account-wide failure keeps the account out of every entry, before its cooldown is noted.
      const accountWide = yield* plan(routes, runs, { chain, modelOf, failedAccountOut: true });
      expect(accountWide.excluded).toEqual([
        `codex/codex-default-${accountA}`,
        `${accountA}/gpt-5.4-${accountA}`,
        `${accountB}/gpt-5.4-mini-${accountA}`,
      ]);
    }),
  );

  it.effect(
    "keeps out every account the turn failed on, though an alias names another model on each",
    () =>
      Effect.gen(function* () {
        const accountC = ProviderInstanceId.make("account-c");
        const runs = [
          run(1, { modelSelection: selection(accountA, "codex-default") }),
          run(2, {
            providerInstanceId: accountB,
            modelSelection: selection(accountB, "codex-default"),
            fallback: {
              ofRunId: RunId.make("run:1"),
              reason: "usage_limit",
              step: "account",
              count: 1,
              to: selection(accountB, "codex-default"),
            },
          }),
        ];
        // The harness default is a different model on each account.
        const modelOf = (picked: ModelSelection) =>
          picked.model !== "codex-default"
            ? picked.model
            : picked.instanceId === accountA
              ? "gpt-5.4"
              : "gpt-5.4-mini";
        const { target, excluded } = yield* plan(
          {
            "codex/codex-default": {
              selection: selection(accountC, "codex-default"),
              soonestOnly: false,
            },
          },
          runs,
          { modelOf },
        );
        expect(excluded).toEqual([`codex/codex-default-${accountB},${accountA}`]);
        expect(target).toEqual({
          step: "account",
          selection: selection(accountC, "codex-default"),
        });
      }),
  );

  it.effect("goes back to an account after a run that did work, once it has reset", () =>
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
            mode: "continue",
            stalled: 0,
          },
        }),
      ];
      const { target, excluded } = yield* plan(
        { "codex/gpt-5.4": { selection: selection(accountB), soonestOnly: false } },
        runs,
      );
      expect(target).toEqual({ step: "account", selection: selection(accountB) });
      expect(excluded).toEqual([`codex/gpt-5.4-${accountA}`]);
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

  it("continues a turn that did work without re-sending its prompt", () => {
    const failed = run(1);
    const work = {
      ...failureItem(failed, "usage_limit"),
      id: TurnItemId.make("work"),
      type: "file_change",
    } as unknown as OrchestrationV2TurnItem;
    const attachments = [
      { type: "image", id: "attachment-1", name: "plan.png", mimeType: "image/png", sizeBytes: 4 },
    ] as unknown as OrchestrationV2ConversationMessage["attachments"];
    const source = fallbackSource(
      projection([failed], "usage_limit", {
        turnItems: [work],
        messages: [prompt(failed, { attachments })],
      }),
      ALL_ON,
    )!;
    const command = fallbackCommand(
      threadId,
      source,
      { step: "account", selection: selection(accountB) },
      0,
    );
    expect(command).toMatchObject({
      text: FALLBACK_CONTINUE_TEXT,
      attachments: [],
      modelSelection: selection(accountB),
      fallback: { ofRunId: failed.id, mode: "continue", stalled: 0, count: 1 },
    });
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
