import { it } from "@effect/vitest";
import {
  AUTO_EFFORT_CHOICE_ID,
  MessageId,
  type ModelSelection,
  type OrchestrationV2Run,
  type OrchestrationV2ThreadProjection,
  ProviderDriverKind,
  ProviderInstanceId,
  RunId,
  type ServerProvider,
  ThreadId,
  withAutoEffortChoice,
} from "@noli/contracts";
import * as Effect from "effect/Effect";
import { describe, expect } from "vite-plus/test";

import {
  AUTO_EFFORT_MIN_CONFIDENCE,
  type AutoEffortInput,
  newUserTask,
  previousAutoLevel,
  resolveAutoEffort,
} from "./AutoEffort.ts";
import { withModelDefaultEffort } from "./effortDefaults.ts";
import * as Judge from "./Judge.ts";

const codexInstance = ProviderInstanceId.make("account-codex");
const claudeInstance = ProviderInstanceId.make("account-claude");

const provider = (
  instanceId: ProviderInstanceId,
  driver: string,
  optionId: string,
  options: ReadonlyArray<{ id: string; isDefault?: boolean }>,
) =>
  ({
    instanceId,
    driver: ProviderDriverKind.make(driver),
    enabled: true,
    installed: true,
    status: "ready",
    auth: { status: "authenticated" },
    models: [
      {
        slug: "model",
        name: "Model",
        isCustom: false,
        capabilities: {
          optionDescriptors: [
            withAutoEffortChoice({
              id: optionId,
              label: "Reasoning",
              type: "select",
              options: options.map((option) => ({ label: option.id, ...option })),
            }),
          ],
        },
      },
    ],
  }) as unknown as ServerProvider;

const providers = [
  provider(codexInstance, "codex", "reasoningEffort", [
    { id: "minimal" },
    { id: "low" },
    { id: "medium", isDefault: true },
    { id: "high" },
    { id: "xhigh" },
  ]),
  // Claude's default sends no effort, so it is not a level on the scale.
  provider(claudeInstance, "claudeAgent", "effort", [
    { id: "default", isDefault: true },
    { id: "low" },
    { id: "high" },
    { id: "max" },
  ]),
];

const autoSelection = (instanceId: ProviderInstanceId, optionId: string): ModelSelection => ({
  instanceId,
  model: "model",
  options: [{ id: optionId, value: AUTO_EFFORT_CHOICE_ID }],
});

const input = (overrides: Partial<AutoEffortInput> = {}): AutoEffortInput => ({
  selection: autoSelection(codexInstance, "reasoningEffort"),
  task: { text: "Fix the race in the session cache.", imageCount: 0 },
  autoModelTurn: false,
  previousLevel: undefined,
  projectId: null,
  ...overrides,
});

const judging = (verdict: Judge.JudgeVerdict<{ effort: string; confidence: number }> | null) => {
  const asked: Array<string> = [];
  const layer = Effect.provideService(
    Judge.Judge,
    Judge.Judge.of({
      ask: <A, I>(request: Judge.JudgeAskInput<A, I>) =>
        Effect.sync(() => {
          asked.push(request.prompt);
          return (verdict ?? {
            _tag: "NoOpinion",
            reason: "late",
            latencyMs: 4000,
          }) as Judge.JudgeVerdict<A>;
        }),
    }),
  );
  return { asked, layer };
};

const opinion = (effort: string, confidence: number) =>
  ({
    _tag: "Opinion",
    opinion: { effort, confidence },
    source: autoSelection(codexInstance, "reasoningEffort"),
    latencyMs: 10,
  }) as const;

const sent = (selection: ModelSelection, optionId: string) =>
  selection.options?.find((option) => option.id === optionId)?.value;

const enabled = { enabled: true, maxEffort: "xhigh" } as const;

describe("resolveAutoEffort", () => {
  it.effect("uses the model's default with no judge call while auto effort is off", () =>
    Effect.gen(function* () {
      const { asked, layer } = judging(opinion("xhigh", 1));
      const result = yield* resolveAutoEffort(input(), providers, {
        enabled: false,
        maxEffort: "xhigh",
      }).pipe(layer);
      expect(asked).toEqual([]);
      expect(sent(result.selection, "reasoningEffort")).toBe("medium");
      expect(result.record).toEqual({
        optionId: "reasoningEffort",
        level: "medium",
        reason: "disabled",
      });
    }),
  );

  it.effect("sends the judge's level for a new user task", () =>
    Effect.gen(function* () {
      const { asked, layer } = judging(opinion("high", 0.9));
      const result = yield* resolveAutoEffort(input(), providers, enabled).pipe(layer);
      expect(asked).toHaveLength(1);
      expect(JSON.parse(asked[0]!)).toMatchObject({
        levels: ["minimal", "low", "medium", "high", "xhigh"],
        task: "Fix the race in the session cache.",
      });
      expect(sent(result.selection, "reasoningEffort")).toBe("high");
      expect(result.record).toMatchObject({ level: "high", reason: "judged", confidence: 0.9 });
    }),
  );

  it.effect("caps a level above the highest automatic effort", () =>
    Effect.gen(function* () {
      const { layer } = judging(opinion("xhigh", 0.9));
      const result = yield* resolveAutoEffort(input(), providers, {
        enabled: true,
        maxEffort: "high",
      }).pipe(layer);
      expect(sent(result.selection, "reasoningEffort")).toBe("high");
      expect(result.record).toMatchObject({ level: "high", reason: "capped" });
    }),
  );

  it.effect("fails open to the default on low confidence or no opinion", () =>
    Effect.gen(function* () {
      const low = yield* resolveAutoEffort(input(), providers, enabled).pipe(
        judging(opinion("xhigh", AUTO_EFFORT_MIN_CONFIDENCE - 0.01)).layer,
      );
      expect(sent(low.selection, "reasoningEffort")).toBe("medium");
      expect(low.record?.reason).toBe("low_confidence");

      const none = yield* resolveAutoEffort(input(), providers, enabled).pipe(judging(null).layer);
      expect(sent(none.selection, "reasoningEffort")).toBe("medium");
      expect(none.record?.reason).toBe("no_opinion");

      const unknown = yield* resolveAutoEffort(input(), providers, enabled).pipe(
        judging(opinion("ludicrous", 1)).layer,
      );
      expect(unknown.record?.reason).toBe("no_opinion");
    }),
  );

  it.effect("rates only new user tasks and never Auto model's first turn", () =>
    Effect.gen(function* () {
      const { asked, layer } = judging(opinion("xhigh", 1));
      const automatic = yield* resolveAutoEffort(
        input({ task: undefined }),
        providers,
        enabled,
      ).pipe(layer);
      const firstTurn = yield* resolveAutoEffort(
        input({ autoModelTurn: true }),
        providers,
        enabled,
      ).pipe(layer);
      expect(asked).toEqual([]);
      expect(automatic.record?.reason).toBe("not_a_new_task");
      expect(firstTurn.record?.reason).toBe("auto_model_first_turn");
      expect(sent(firstTurn.selection, "reasoningEffort")).toBe("medium");
    }),
  );

  it.effect("never leaves `auto` in the selection an adapter receives", () =>
    Effect.gen(function* () {
      const cases = [
        { verdict: opinion("high", 0.9), policy: enabled },
        { verdict: opinion("high", 0.1), policy: enabled },
        { verdict: null, policy: enabled },
        { verdict: opinion("high", 0.9), policy: { enabled: false, maxEffort: "xhigh" } as const },
      ];
      for (const { verdict, policy } of cases) {
        for (const selection of [
          autoSelection(codexInstance, "reasoningEffort"),
          autoSelection(claudeInstance, "effort"),
          // A model the snapshot does not know: no level is sent and the harness chooses.
          { ...autoSelection(codexInstance, "reasoningEffort"), model: "unknown" },
        ]) {
          const result = yield* resolveAutoEffort(input({ selection }), providers, policy).pipe(
            judging(verdict).layer,
          );
          expect(
            result.selection.options?.some((option) => option.value === AUTO_EFFORT_CHOICE_ID),
          ).toBe(false);
        }
      }
      expect(
        withModelDefaultEffort(autoSelection(codexInstance, "reasoningEffort"), providers).options,
      ).toEqual([{ id: "reasoningEffort", value: "medium" }]);
    }),
  );

  it.effect("keeps a Claude thread's last automatic level rather than clearing its effort", () =>
    Effect.gen(function* () {
      const result = yield* resolveAutoEffort(
        input({ selection: autoSelection(claudeInstance, "effort"), previousLevel: "high" }),
        providers,
        enabled,
      ).pipe(judging(null).layer);
      expect(sent(result.selection, "effort")).toBe("high");
      expect(result.record?.reason).toBe("no_opinion");
    }),
  );

  it.effect("leaves a selection without `auto` as it is", () =>
    Effect.gen(function* () {
      const selection = { ...autoSelection(codexInstance, "reasoningEffort"), options: [] };
      const { asked, layer } = judging(opinion("high", 1));
      const result = yield* resolveAutoEffort(input({ selection }), providers, enabled).pipe(layer);
      expect(result).toEqual({ selection });
      expect(asked).toEqual([]);
    }),
  );
});

describe("newUserTask", () => {
  const threadId = ThreadId.make("thread-1");
  const messageId = MessageId.make("message-1");
  const run = (overrides: Partial<OrchestrationV2Run> = {}) =>
    ({
      id: RunId.make("run-1"),
      threadId,
      ordinal: 2,
      userMessageId: messageId,
      status: "starting",
      modelSelection: autoSelection(codexInstance, "reasoningEffort"),
      ...overrides,
    }) as OrchestrationV2Run;
  const projection = (
    message: Record<string, unknown> = {},
    inputIntent = "turn_start",
  ): Pick<OrchestrationV2ThreadProjection, "runs" | "messages" | "turnItems"> =>
    ({
      runs: [],
      messages: [
        {
          id: messageId,
          threadId,
          role: "user",
          text: "Add a retry",
          attachments: [{ type: "image" }],
          createdBy: "user",
          creationSource: "web",
          ...message,
        },
      ],
      turnItems: [{ type: "user_message", messageId, inputIntent }],
    }) as unknown as Pick<OrchestrationV2ThreadProjection, "runs" | "messages" | "turnItems">;

  it("classifies a message the user wrote to start a turn", () => {
    expect(newUserTask(projection(), run())).toEqual({ text: "Add a retry", imageCount: 1 });
    expect(newUserTask(projection({}, "queued_turn"), run())).toBeDefined();
  });

  it("skips steering, automatic sends and delegated wakes", () => {
    expect(newUserTask(projection({}, "steer"), run())).toBeUndefined();
    expect(newUserTask(projection({ createdBy: "agent" }), run())).toBeUndefined();
    expect(newUserTask(projection({ scheduledTaskId: "task" }), run())).toBeUndefined();
    expect(newUserTask(projection({ notification: {} }), run())).toBeUndefined();
    expect(
      newUserTask(projection({ delegatedCompletion: { parentRunId: "run-0" } }), run()),
    ).toBeUndefined();
    expect(
      newUserTask(projection(), run({ usageLimitContinuationOfRunId: RunId.make("run-0") })),
    ).toBeUndefined();
    expect(
      newUserTask(projection(), run({ steerWhenReadyRunId: RunId.make("run-0") })),
    ).toBeUndefined();
  });

  it("reads the level `auto` last became on the same model", () => {
    const previous = run({
      id: RunId.make("run-0"),
      ordinal: 1,
      status: "completed",
      modelSelection: {
        instanceId: codexInstance,
        model: "model",
        options: [{ id: "reasoningEffort", value: "high" }],
      },
      autoEffort: { optionId: "reasoningEffort", level: "high", reason: "judged" },
    });
    expect(previousAutoLevel([previous], run())).toBe("high");
    expect(
      previousAutoLevel([{ ...previous, autoEffort: undefined } as OrchestrationV2Run], run()),
    ).toBeUndefined();
  });
});
