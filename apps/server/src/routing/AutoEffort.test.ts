import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import { it } from "@effect/vitest";
import {
  AUTO_EFFORT_CHOICE_ID,
  effortRank,
  MessageId,
  type ModelSelection,
  type OrchestrationV2DomainEvent,
  type OrchestrationV2Run,
  type OrchestrationV2ThreadProjection,
  ProjectId,
  ProviderDriverKind,
  ProviderInstanceId,
  RunAttemptId,
  RunId,
  type ServerProvider,
  ThreadId,
  withAutoEffortChoice,
} from "@noli/contracts";
import { DEFAULT_VARIANT_CHOICE_ID } from "@noli/shared/model";
import type { ProviderInstance } from "@noli/provider-core/server/driver";
import * as IdAllocator from "@noli/provider-core/server/IdAllocator";
import * as TextGenerationOperations from "@noli/provider-core/server/textGenerationOperations";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as TestClock from "effect/testing/TestClock";
import { describe, expect } from "vite-plus/test";

import * as EventSink from "../orchestration-v2/EventSink.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as TextGeneration from "../textGeneration/TextGeneration.ts";
import * as JudgeUsage from "../usage/JudgeUsage.ts";
import * as AccountResolver from "./AccountResolver.ts";
import {
  AUTO_EFFORT_AND_ROUTE_SYSTEM,
  AUTO_EFFORT_MIN_CONFIDENCE,
  AUTO_ROUTE_SYSTEM,
  AutoEffort,
  type AutoEffortInput,
  heldEffort,
  layer as layerAutoEffort,
  newUserTask,
  carriedAutoEffort,
  previousAutoLevel,
  resolveAutoEffort,
} from "./AutoEffort.ts";
import { AUTO_PREWALK_THRESHOLD } from "./AutoPrewalk.ts";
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
  previousLevel: undefined,
  projectId: null,
  ...overrides,
});

const judging = (verdict: Judge.JudgeVerdict<object> | null) => {
  const asked: Array<string> = [];
  const systems: Array<string> = [];
  const layer = Effect.provideService(
    Judge.Judge,
    Judge.Judge.of({
      ask: <A, I>(request: Judge.JudgeAskInput<A, I>) =>
        Effect.sync(() => {
          asked.push(request.prompt);
          systems.push(request.system);
          return (verdict ?? {
            _tag: "NoOpinion",
            reason: "late",
            latencyMs: 4000,
          }) as Judge.JudgeVerdict<A>;
        }),
    }),
  );
  return { asked, systems, layer };
};

const opinion = (effort: string, confidence: number) =>
  ({
    _tag: "Opinion",
    opinion: { effort, confidence },
    source: autoSelection(codexInstance, "reasoningEffort"),
    latencyMs: 10,
  }) as const;

/** A combined answer: the effort and the route, from one call. */
const routed = (effort: string, confidence: number, route: string, probability: number) =>
  ({
    _tag: "Opinion",
    opinion: { effort, confidence, route, route_probability: probability },
    source: autoSelection(codexInstance, "reasoningEffort"),
    latencyMs: 10,
  }) as const;

const candidate = {
  mode: "on",
  armed: {
    phase: "plan",
    from: autoSelection(codexInstance, "reasoningEffort"),
    into: autoSelection(codexInstance, "reasoningEffort"),
  },
  restart: false,
} as const;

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

  it.effect("ranks Codex's Persistent as its top level and sends it only under a Max cap", () =>
    Effect.gen(function* () {
      expect(effortRank("persistent")).toBe(effortRank("max"));
      const astra = [
        provider(codexInstance, "codex", "reasoningEffort", [
          { id: "persistent" },
          { id: "low" },
          { id: "medium", isDefault: true },
          { id: "high" },
          { id: "xhigh" },
        ]),
      ];
      const { asked, layer } = judging(opinion("persistent", 0.9));
      const capped = yield* resolveAutoEffort(input(), astra, enabled).pipe(layer);
      expect(JSON.parse(asked[0]!)).toMatchObject({
        levels: ["low", "medium", "high", "xhigh", "persistent"],
      });
      expect(sent(capped.selection, "reasoningEffort")).toBe("xhigh");
      expect(capped.record).toMatchObject({ level: "xhigh", reason: "capped" });

      const uncapped = yield* resolveAutoEffort(input(), astra, {
        enabled: true,
        maxEffort: "max",
      }).pipe(layer);
      expect(sent(uncapped.selection, "reasoningEffort")).toBe("persistent");
      expect(uncapped.record).toMatchObject({ level: "persistent", reason: "judged" });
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

  it.effect("rates only new user tasks", () =>
    Effect.gen(function* () {
      const { asked, layer } = judging(opinion("xhigh", 1));
      const automatic = yield* resolveAutoEffort(
        input({ task: undefined }),
        providers,
        enabled,
      ).pipe(layer);
      expect(asked).toEqual([]);
      expect(automatic.record).toMatchObject({ level: "medium", reason: "not_a_new_task" });
    }),
  );

  // regression: "Yes, go ahead." after a hard plan rates low without confidence, and ran at the default.
  it.effect("keeps the thread's last level when nothing rated the turn", () =>
    Effect.gen(function* () {
      const levelAfter = (
        overrides: Partial<AutoEffortInput>,
        verdict: Judge.JudgeVerdict<object> | null,
      ) =>
        resolveAutoEffort(input({ previousLevel: "xhigh", ...overrides }), providers, enabled).pipe(
          judging(verdict).layer,
          Effect.map((result) => sent(result.selection, "reasoningEffort")),
        );
      expect(yield* levelAfter({}, opinion("low", 0.3))).toBe("xhigh");
      expect(yield* levelAfter({}, null)).toBe("xhigh");
      expect(yield* levelAfter({ task: undefined }, null)).toBe("xhigh");
      // A rated new task moves down as well as up.
      expect(yield* levelAfter({}, opinion("low", 0.95))).toBe("low");
      // A level the model no longer offers is not kept.
      expect(yield* levelAfter({ previousLevel: "max" }, null)).toBe("medium");
      // While no judge answers, an easy first task must not hold later ones on a low level.
      expect(yield* levelAfter({ previousLevel: "low" }, null)).toBe("medium");
      expect(yield* levelAfter({ previousLevel: "low" }, opinion("low", 0.3))).toBe("low");

      const lowered = yield* resolveAutoEffort(input({ previousLevel: "xhigh" }), providers, {
        enabled: true,
        maxEffort: "medium",
      }).pipe(judging(opinion("low", 0.3)).layer);
      expect(lowered.record).toMatchObject({ level: "medium", kept: true });
      // Neither does the model's default pass the cap.
      const belowDefault = yield* resolveAutoEffort(input({ previousLevel: "low" }), providers, {
        enabled: true,
        maxEffort: "low",
      }).pipe(judging(null).layer);
      expect(sent(belowDefault.selection, "reasoningEffort")).toBe("low");
      // Claude's unnamed default counts as medium: over a Low cap, under any other.
      const onClaude = (maxEffort: "low" | "high") =>
        resolveAutoEffort(
          input({ selection: autoSelection(claudeInstance, "effort"), previousLevel: "low" }),
          providers,
          { enabled: true, maxEffort },
        ).pipe(
          judging(null).layer,
          Effect.map((result) => sent(result.selection, "effort")),
        );
      expect(yield* onClaude("low")).toBe("low");
      expect(yield* onClaude("high")).toBe("default");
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

  it.effect("falls back to OpenCode's own default, not the variant marked as a guess", () =>
    Effect.gen(function* () {
      const instance = ProviderInstanceId.make("opencode");
      const openCode = [
        provider(instance, "opencode", "variant", [
          { id: DEFAULT_VARIANT_CHOICE_ID },
          { id: "low" },
          { id: "high", isDefault: true },
        ]),
      ];
      const selection = autoSelection(instance, "variant");
      const unsure = yield* resolveAutoEffort(input({ selection }), openCode, enabled).pipe(
        judging(null).layer,
      );
      expect(sent(unsure.selection, "variant")).toBe(DEFAULT_VARIANT_CHOICE_ID);

      // A folder's config can redefine the model, and the turn offers that folder's levels.
      const folder = (cwd: string, levels: ReadonlyArray<string>) => ({
        cwd,
        checkedAt: "2026-12-22T00:00:00.000Z",
        slashCommands: [],
        skills: [],
        models: provider(
          instance,
          "opencode",
          "variant",
          [DEFAULT_VARIANT_CHOICE_ID, ...levels].map((id) => ({ id })),
        ).models,
      });
      const inFolders = openCode.map((entry) => ({
        ...entry,
        workspaceSnapshots: [
          folder("/other", ["low", "max"]),
          folder("/project", ["medium", "xhigh"]),
        ],
      }));
      for (const [cwd, levels] of [
        [undefined, ["low", "high"]],
        ["/project", ["medium", "xhigh"]],
        ["/unscanned", ["low", "high"]],
      ] as const) {
        const { asked, layer } = judging(null);
        yield* resolveAutoEffort(input({ selection, cwd }), inFolders, enabled).pipe(layer);
        expect(JSON.parse(asked[0]!)).toMatchObject({ levels });
      }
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

describe("resolveAutoEffort on a thread that already sent a level", () => {
  const keepsCache = providers.map((entry) => ({
    ...entry,
    models: entry.models.map((model) => ({
      ...model,
      capabilities: {
        optionDescriptors: model.capabilities!.optionDescriptors!.map((descriptor) =>
          descriptor.type === "select"
            ? { ...descriptor, effortChangeKeepsCache: true }
            : descriptor,
        ),
      },
    })),
  }));
  const resolve = (
    held: AutoEffortInput["held"],
    overrides: Partial<AutoEffortInput> = {},
    options: {
      readonly on?: ReadonlyArray<ServerProvider>;
      readonly maxEffort?: "low" | "medium" | "xhigh";
    } = {},
  ) => {
    const { asked, layer } = judging(opinion("xhigh", 0.95));
    return resolveAutoEffort(input({ held, ...overrides }), options.on ?? providers, {
      enabled: true,
      maxEffort: options.maxEffort ?? "xhigh",
    }).pipe(
      layer,
      Effect.map(({ selection, record }) => ({
        asked: asked.length,
        level: sent(selection, record!.optionId),
        record,
      })),
    );
  };
  const onClaude = { selection: autoSelection(claudeInstance, "effort") };

  it.effect("holds that level without asking the judge, a default that stood in included", () =>
    Effect.gen(function* () {
      expect(yield* resolve({ level: "low", chosen: true })).toEqual({
        asked: 0,
        level: "low",
        record: {
          optionId: "reasoningEffort",
          level: "low",
          reason: "not_a_new_task",
          kept: true,
        },
      });
      const stoodIn = yield* resolve({ level: "default", chosen: false }, onClaude);
      expect(stoodIn).toMatchObject({ asked: 0, level: "default" });
      expect(stoodIn.record).not.toHaveProperty("kept");
      expect(yield* resolve({ chosen: false })).toMatchObject({ asked: 0, level: undefined });
      // A model missing from the catalog for a moment keeps its level.
      const unlisted = { ...autoSelection(codexInstance, "reasoningEffort"), model: "unlisted" };
      expect(
        yield* resolve({ level: "high", chosen: true }, { selection: unlisted }),
      ).toMatchObject({ asked: 0, level: "high" });
    }),
  );

  it.effect("still rates each new task on a model whose cache survives a new level", () =>
    Effect.gen(function* () {
      expect(yield* resolve({ level: "low", chosen: true }, {}, { on: keepsCache })).toMatchObject({
        asked: 1,
        level: "xhigh",
      });
    }),
  );

  it.effect("moves off a held level only for the cap, or when the model dropped it", () =>
    Effect.gen(function* () {
      const capped = yield* resolve({ level: "xhigh", chosen: true }, {}, { maxEffort: "medium" });
      expect(capped).toMatchObject({ asked: 0, level: "medium" });
      const overLow = yield* resolve({ level: "default", chosen: false }, onClaude, {
        maxEffort: "low",
      });
      expect(overLow).toMatchObject({ asked: 0, level: "low" });
      expect(yield* resolve({ level: "gone", chosen: true })).toMatchObject({
        asked: 1,
        level: "xhigh",
      });
    }),
  );
});

describe("resolveAutoEffort with automatic prewalk", () => {
  it.effect("rates and routes the task in one judge call", () =>
    Effect.gen(function* () {
      const { asked, systems, layer } = judging(routed("high", 0.9, "prewalk", 0.8));
      const result = yield* resolveAutoEffort(
        input({ prewalk: candidate }),
        providers,
        enabled,
      ).pipe(layer);
      expect(asked).toHaveLength(1);
      expect(systems).toEqual([AUTO_EFFORT_AND_ROUTE_SYSTEM]);
      expect(sent(result.selection, "reasoningEffort")).toBe("high");
      expect(result.record).toMatchObject({ level: "high", reason: "judged" });
      expect(result.prewalk).toEqual({ ...candidate, probability: 0.8 });
    }),
  );

  it.effect("routes a turn whose effort is not automatic with the same single call", () =>
    Effect.gen(function* () {
      const selection = { ...autoSelection(codexInstance, "reasoningEffort"), options: [] };
      const { asked, systems, layer } = judging({
        _tag: "Opinion",
        opinion: { route: "prewalk", route_probability: AUTO_PREWALK_THRESHOLD },
        source: selection,
        latencyMs: 10,
      });
      const result = yield* resolveAutoEffort(
        input({ selection, prewalk: candidate }),
        providers,
        enabled,
      ).pipe(layer);
      expect(asked).toHaveLength(1);
      expect(systems).toEqual([AUTO_ROUTE_SYSTEM]);
      expect(JSON.parse(asked[0]!)).not.toHaveProperty("levels");
      expect(result).toEqual({
        selection,
        prewalk: { ...candidate, probability: AUTO_PREWALK_THRESHOLD },
      });
    }),
  );

  it.effect("arms nothing below the threshold, on another route or with no opinion", () =>
    Effect.gen(function* () {
      for (const verdict of [
        routed("high", 0.9, "prewalk", AUTO_PREWALK_THRESHOLD - 0.01),
        routed("high", 0.9, "primary", 0.95),
        routed("high", 0.9, "prewalk", Number.NaN),
        null,
      ]) {
        const result = yield* resolveAutoEffort(
          input({ prewalk: candidate }),
          providers,
          enabled,
        ).pipe(judging(verdict).layer);
        expect(result.prewalk).toBeUndefined();
      }
      // No opinion fails open on both: the default level, and no prewalk.
      const none = yield* resolveAutoEffort(input({ prewalk: candidate }), providers, enabled).pipe(
        judging(null).layer,
      );
      expect(sent(none.selection, "reasoningEffort")).toBe("medium");
      expect(none.record?.reason).toBe("no_opinion");
    }),
  );

  it.effect("never asks for a turn that is not a new user task", () =>
    Effect.gen(function* () {
      const { asked, layer } = judging(routed("high", 0.9, "prewalk", 0.9));
      const result = yield* resolveAutoEffort(
        input({ task: undefined, prewalk: candidate }),
        providers,
        enabled,
      ).pipe(layer);
      expect(asked).toEqual([]);
      expect(result.prewalk).toBeUndefined();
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
    // Another account serves the same model.
    const elsewhere = { ...run().modelSelection, instanceId: claudeInstance };
    expect(previousAutoLevel([previous], run({ modelSelection: elsewhere }))).toBe("high");
    const otherModel = { ...run().modelSelection, model: "other" };
    expect(previousAutoLevel([previous], run({ modelSelection: otherModel }))).toBeUndefined();
    expect(previousAutoLevel([previous], run({ freshContext: true }))).toBeUndefined();
    // Neither a run stopped before its level settled nor a fallback elsewhere ends the search.
    const later = run({ ordinal: 3 });
    const stopped = run({ ordinal: 2, status: "cancelled" });
    const fallback = { ofRunId: previous.id } as OrchestrationV2Run["fallback"];
    expect(previousAutoLevel([previous, stopped], later)).toBe("high");
    const elsewhereRun = run({
      ordinal: 2,
      modelSelection: { ...otherModel, options: [{ id: "reasoningEffort", value: "low" }] },
      autoEffort: { optionId: "reasoningEffort", level: "low", reason: "judged" },
    });
    const moved = { ...elsewhereRun, fallback } as OrchestrationV2Run;
    expect(previousAutoLevel([previous, moved], later)).toBe("high");
    expect(previousAutoLevel([previous, elsewhereRun], later)).toBeUndefined();
    // A wake after the move repeats the moved run's selection, there or on the thread's own model.
    const wake = { ...elsewhereRun, autoEffort: carriedAutoEffort(elsewhereRun) };
    expect(wake.autoEffort).toEqual({
      optionId: "reasoningEffort",
      level: "low",
      reason: "not_a_new_task",
      kept: true,
    });
    expect(previousAutoLevel([previous, wake as OrchestrationV2Run], later)).toBe("high");
    const sameModelWake = { ...previous, ordinal: 2, autoEffort: carriedAutoEffort(previous) };
    expect(previousAutoLevel([previous, sameModelWake as OrchestrationV2Run], later)).toBe("high");
    // A default that stood in was not Auto's choice.
    const stoodIn = {
      ...previous,
      autoEffort: { optionId: "reasoningEffort", level: "high", reason: "no_opinion" as const },
    } as OrchestrationV2Run;
    expect(previousAutoLevel([stoodIn], run())).toBeUndefined();
    const picked = { ...previous, ordinal: 2, autoEffort: undefined } as OrchestrationV2Run;
    expect(previousAutoLevel([previous, picked], later)).toBeUndefined();
    expect(
      previousAutoLevel([{ ...previous, autoEffort: undefined } as OrchestrationV2Run], run()),
    ).toBeUndefined();
  });
});

describe("heldEffort", () => {
  const optionId = "reasoningEffort";
  type Run = Partial<OrchestrationV2Run> & { readonly level?: string; readonly on?: string };
  const auto = (level: string, reason = "judged") =>
    ({ autoEffort: { optionId, level, reason }, level }) as Run;
  /** What the last of `runs` holds, each run one ordinal after the one before. */
  const heldAfter = (...runs: ReadonlyArray<Run>) => {
    const all = [...runs, {}].map(({ level, on = "model", ...overrides }: Run, index) => ({
      id: RunId.make(`run-${index}`),
      ordinal: index + 1,
      userMessageId: MessageId.make(`message-${index}`),
      status: "completed",
      modelSelection: {
        instanceId: codexInstance,
        model: on,
        options: level === undefined ? [] : [{ id: optionId, value: level }],
      },
      ...overrides,
    })) as unknown as ReadonlyArray<OrchestrationV2Run>;
    const turnItems = all.map((run) => ({
      type: "user_message",
      runId: run.id,
      messageId: run.userMessageId,
      ordinal: run.ordinal,
      ...(run.userMessageId === "scheduled" ? { scheduledTaskId: "task" } : {}),
    })) as unknown as OrchestrationV2ThreadProjection["turnItems"];
    return heldEffort({ runs: all, turnItems }, all.at(-1)!, optionId);
  };
  const scheduled = { userMessageId: MessageId.make("scheduled"), freshContext: true };

  it("reads the level the model's cache was built at", () => {
    expect(heldAfter()).toBeUndefined();
    expect(heldAfter(auto("high"))).toEqual({ level: "high", chosen: true });
    expect(heldAfter(auto("medium", "no_opinion"))).toEqual({ level: "medium", chosen: false });
    // No level was sent, so none is held.
    expect(heldAfter({ autoEffort: { optionId, reason: "no_opinion" } } as Run)).toEqual({
      chosen: false,
    });
    // A steering restart changed the level and left the record.
    expect(heldAfter({ ...auto("high"), level: "low" })).toEqual({ level: "low", chosen: false });
  });

  it("passes other models and scheduled side conversations", () => {
    const high = { level: "high", chosen: true };
    expect(heldAfter(auto("high"), { level: "low", on: "other" })).toEqual(high);
    expect(heldAfter(auto("high"), { ...auto("low"), ...scheduled })).toEqual(high);
    const stopped = {
      status: "cancelled",
      modelSelection: autoSelection(codexInstance, optionId),
    } as Run;
    expect(heldAfter(auto("high"), stopped)).toEqual(high);
    // A queued message removed before it ran sent nothing.
    const removed = { level: "low", status: "cancelled", startedAt: null } as Run;
    expect(heldAfter(auto("high"), removed)).toEqual(high);
  });

  it("starts a new pick on a fresh context, after a level picked by hand, or after Labs was off", () => {
    expect(heldAfter(auto("high"), { ...auto("low"), freshContext: true })).toMatchObject({
      level: "low",
    });
    expect(
      heldAfter(auto("high"), { level: "low", on: "other", freshContext: true }),
    ).toBeUndefined();
    expect(heldAfter(auto("high"), { level: "low" })).toBeUndefined();
    expect(heldAfter(auto("medium", "disabled"))).toBeUndefined();
    const run = {
      ordinal: 2,
      freshContext: true,
      modelSelection: autoSelection(codexInstance, optionId),
    };
    const earlier = {
      ordinal: 1,
      status: "completed",
      modelSelection: { ...run.modelSelection, options: [{ id: optionId, value: "high" }] },
      autoEffort: { optionId, level: "high", reason: "judged" },
    } as unknown as OrchestrationV2Run;
    expect(heldEffort({ runs: [earlier], turnItems: [] }, run, optionId)).toBeUndefined();
  });
});

describe("AutoEffort.beginStartingRun", () => {
  const threadId = ThreadId.make("thread-start");
  const messageId = MessageId.make("message-start");
  const run = {
    id: RunId.make("run-start"),
    threadId,
    ordinal: 1,
    userMessageId: messageId,
    status: "starting",
    activeAttemptId: RunAttemptId.make("attempt-start"),
    rootNodeId: null,
    providerInstanceId: codexInstance,
    modelSelection: autoSelection(codexInstance, "reasoningEffort"),
  } as unknown as OrchestrationV2Run;
  const projection = {
    thread: { id: threadId, projectId: ProjectId.make("project-start") },
    runs: [run],
    messages: [
      {
        id: messageId,
        threadId,
        role: "user",
        text: "Fix the race in the session cache.",
        attachments: [],
        createdBy: "user",
        creationSource: "web",
      },
    ],
    turnItems: [{ type: "user_message", messageId, inputIntent: "turn_start" }],
  } as unknown as Parameters<AutoEffort["Service"]["beginStartingRun"]>[0];

  /** A Codex judge source, whose deadline is 2.5 s. */
  const codexSource: ProviderInstance = {
    instanceId: ProviderInstanceId.make("codex"),
    driverKind: ProviderDriverKind.make("codex"),
    displayName: undefined,
    enabled: true,
    continuationIdentity: {
      driverKind: ProviderDriverKind.make("codex"),
      continuationKey: "codex",
    },
    get snapshot(): never {
      throw new Error("The judge must not read a provider snapshot.");
    },
    get orchestrationAdapter(): never {
      throw new Error("The judge must not start an adapter session.");
    },
    get textGeneration(): never {
      throw new Error("The judge asks through text generation.");
    },
  };

  /**
   * Auto effort on, and automatic prewalk in `prewalkAuto`; the real judge asks a
   * source that gives `answer` after `answerAfter`.
   */
  const layer = (
    written: Array<OrchestrationV2DomainEvent>,
    answerAfter: Duration.Input,
    options: {
      readonly answer?: string;
      readonly prewalkAuto?: "on" | "suggest";
      readonly prewalkFrom?: ModelSelection;
      readonly autoEffortEnabled?: boolean;
    } = {},
  ) =>
    layerAutoEffort.pipe(
      Layer.provide(
        Layer.mergeAll(
          // oxlint-disable-next-line noli/no-mock-soup-in-tests -- auto effort writes only through writeIfRunCurrent; a SQLite event store would test projection writes, not the timing.
          Layer.mock(EventSink.EventSinkV2)({
            writeIfRunCurrent: (input) =>
              Effect.sync(() => {
                written.push(...input.events);
                return { committed: true, storedEvents: [] };
              }),
          }),
          IdAllocator.layer.pipe(Layer.provide(NodeCrypto.layer)),
          // oxlint-disable-next-line noli/no-mock-soup-in-tests -- auto effort reads only the provider snapshots it is given here.
          Layer.mock(ProviderRegistry.ProviderRegistry)({
            getProviders: Effect.succeed(providers),
          }),
          Judge.layer.pipe(
            Layer.provide(
              Layer.mergeAll(
                Layer.succeed(
                  TextGeneration.TextGeneration,
                  TextGenerationOperations.fromRunner("FakeJudge", (request) =>
                    Effect.sleep(answerAfter).pipe(
                      Effect.andThen(
                        TextGenerationOperations.decodeJsonReply(
                          request,
                          "FakeJudge",
                          options.answer ?? '{"effort": "high", "confidence": 0.9}',
                        ),
                      ),
                    ),
                  ),
                ),
                Layer.succeed(
                  AccountResolver.AccountResolver,
                  AccountResolver.AccountResolver.of({
                    resolve: ({ selection }) => Effect.succeed({ selection }),
                  }),
                ),
                // oxlint-disable-next-line noli/no-mock-soup-in-tests -- the judge reads only its source's driver.
                Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
                  getInstance: () => Effect.succeed(codexSource),
                }),
                JudgeUsage.layerTest(),
              ),
            ),
          ),
        ),
      ),
      Layer.provide(
        ServerSettings.layerTest({
          autoEffortEnabled: options.autoEffortEnabled ?? true,
          accountRouting:
            options.prewalkAuto === undefined
              ? {}
              : {
                  prewalk: {
                    auto: options.prewalkAuto,
                    ...(options.prewalkFrom === undefined ? {} : { from: options.prewalkFrom }),
                  },
                },
        }),
      ),
    );

  /** The session is ready 100 ms after the judge starts; the turn then waits for the judge. */
  const settleAfterSessionOpens = (waitAfterReady: Duration.Input) =>
    Effect.gen(function* () {
      const starting = yield* (yield* AutoEffort).beginStartingRun(projection, run, undefined);
      // The session opens at the default level, never at `auto`.
      expect(sent(starting!.provisional.modelSelection, "reasoningEffort")).toBe("medium");
      yield* TestClock.adjust("100 millis");
      const settling = yield* starting!.settle(starting!.provisional).pipe(Effect.forkChild);
      yield* TestClock.adjust(waitAfterReady);
      return yield* Fiber.join(settling);
    });

  it.effect("applies a judge that answers after the session is ready, within its deadline", () => {
    const written: Array<OrchestrationV2DomainEvent> = [];
    return Effect.gen(function* () {
      const settled = yield* settleAfterSessionOpens("1900 millis");
      expect(sent(settled!.modelSelection, "reasoningEffort")).toBe("high");
      expect(settled?.autoEffort).toMatchObject({ level: "high", reason: "judged" });
      expect(written).toMatchObject([{ type: "run.updated", payload: settled }]);
    }).pipe(Effect.provide(layer(written, "2 seconds")));
  });

  it.effect("keeps the default level when the judge passes its deadline", () => {
    const written: Array<OrchestrationV2DomainEvent> = [];
    return Effect.gen(function* () {
      // Codex's 2.5 s deadline ends the wait, not the source's 3 s answer.
      const settled = yield* settleAfterSessionOpens("2400 millis");
      expect(sent(settled!.modelSelection, "reasoningEffort")).toBe("medium");
      expect(settled?.autoEffort).toMatchObject({ level: "medium", reason: "no_opinion" });
      expect(written).toMatchObject([{ type: "run.updated", payload: settled }]);
    }).pipe(Effect.provide(layer(written, "3 seconds")));
  });

  const routedAnswer = (probability: number) =>
    JSON.stringify({
      effort: "high",
      confidence: 0.9,
      route: "prewalk",
      route_probability: probability,
    });

  it.effect("arms the turn as Plan first when the judge routes it to prewalk", () => {
    const written: Array<OrchestrationV2DomainEvent> = [];
    return Effect.gen(function* () {
      const settled = yield* settleAfterSessionOpens("1900 millis");
      expect(sent(settled!.modelSelection, "reasoningEffort")).toBe("high");
      expect(settled?.prewalk).toEqual({
        phase: "plan",
        from: run.modelSelection,
        into: run.modelSelection,
      });
      expect(settled?.prewalkSuggested).toBeUndefined();
      expect(written).toMatchObject([{ type: "run.updated", payload: settled }]);
    }).pipe(
      Effect.provide(layer(written, "2 seconds", { answer: routedAnswer(0.8), prewalkAuto: "on" })),
    );
  });

  it.effect("only offers Plan first in suggest", () => {
    const written: Array<OrchestrationV2DomainEvent> = [];
    return Effect.gen(function* () {
      const settled = yield* settleAfterSessionOpens("1900 millis");
      expect(settled?.prewalk).toBeUndefined();
      expect(settled?.prewalkSuggested).toEqual({ probability: 0.8 });
    }).pipe(
      Effect.provide(
        layer(written, "2 seconds", { answer: routedAnswer(0.8), prewalkAuto: "suggest" }),
      ),
    );
  });

  it.effect("marks the turn for a Plan first restart when the plan runs on another model", () => {
    const written: Array<OrchestrationV2DomainEvent> = [];
    const stronger = { instanceId: claudeInstance, model: "model" };
    return Effect.gen(function* () {
      const settled = yield* settleAfterSessionOpens("1900 millis");
      expect(settled?.prewalk).toBeUndefined();
      expect(settled?.prewalkSuggested).toEqual({ probability: 0.8, restart: true });
    }).pipe(
      Effect.provide(
        layer(written, "2 seconds", {
          answer: routedAnswer(0.8),
          prewalkAuto: "on",
          prewalkFrom: stronger,
        }),
      ),
    );
  });

  it.effect("arms nothing below the threshold", () => {
    const written: Array<OrchestrationV2DomainEvent> = [];
    return Effect.gen(function* () {
      const settled = yield* settleAfterSessionOpens("1900 millis");
      expect(settled?.prewalk).toBeUndefined();
      expect(settled?.prewalkSuggested).toBeUndefined();
    }).pipe(
      Effect.provide(
        layer(written, "2 seconds", { answer: routedAnswer(0.69), prewalkAuto: "on" }),
      ),
    );
  });

  it.effect("asks nothing while the Labs setting is off, automatic prewalk included", () => {
    const written: Array<OrchestrationV2DomainEvent> = [];
    return Effect.gen(function* () {
      const settled = yield* settleAfterSessionOpens("0 millis");
      expect(settled?.autoEffort).toMatchObject({ level: "medium", reason: "disabled" });
      expect(settled?.prewalk).toBeUndefined();
    }).pipe(
      Effect.provide(
        layer(written, "1 second", {
          answer: routedAnswer(0.9),
          prewalkAuto: "on",
          autoEffortEnabled: false,
        }),
      ),
    );
  });

  // regression: with switch back "never", a fallback left the thread on one fixed level.
  it.effect("keeps Auto effort through a fallback to a model that offers it", () =>
    Effect.gen(function* () {
      const autoEffort = yield* AutoEffort;
      const thread = autoSelection(codexInstance, "reasoningEffort");
      const ranOn = {
        instanceId: claudeInstance,
        model: "model",
        options: [
          { id: "effort", value: "high" },
          { id: "fastMode", value: true },
        ],
      };
      const failed = {
        modelSelection: { ...ranOn, instanceId: codexInstance },
        autoEffort: { optionId: "effort", level: "high", reason: "judged" },
      } as unknown as OrchestrationV2Run;
      const otherModel = { ...failed, modelSelection: { ...thread, model: "other" } };
      expect(
        (yield* autoEffort.keepThroughFallback({
          thread,
          ranOn,
          failed: otherModel,
          cwd: undefined,
        }))?.record,
      ).not.toHaveProperty("kept");
      expect(
        yield* autoEffort.keepThroughFallback({ thread, ranOn, failed, cwd: undefined }),
      ).toEqual({
        record: { optionId: "effort", level: "high", reason: "not_a_new_task", kept: true },
        picked: {
          ...ranOn,
          options: [
            { id: "fastMode", value: true },
            { id: "effort", value: AUTO_EFFORT_CHOICE_ID },
          ],
        },
      });
      const without = { ...ranOn, model: "no-levels" };
      expect(
        yield* autoEffort.keepThroughFallback({ thread, ranOn: without, failed, cwd: undefined }),
      ).toBeUndefined();
      expect(
        yield* autoEffort.keepThroughFallback({ thread: ranOn, ranOn, failed, cwd: undefined }),
      ).toBeUndefined();
    }).pipe(Effect.provide(layer([], "1 second"))),
  );

  it.effect("a steer sends what its run or its model's cache already has, not the default", () =>
    Effect.gen(function* () {
      const autoEffort = yield* AutoEffort;
      const selection = autoSelection(codexInstance, "reasoningEffort");
      const ran = (ordinal: number, model: string, level: string | undefined, record: boolean) =>
        ({
          id: RunId.make(`run-${ordinal}`),
          ordinal,
          status: "running",
          modelSelection: {
            instanceId: claudeInstance,
            model,
            options: level === undefined ? [] : [{ id: "reasoningEffort", value: level }],
          },
          ...(record
            ? { autoEffort: { optionId: "reasoningEffort", level, reason: "judged" } }
            : {}),
        }) as unknown as OrchestrationV2Run;
      const steer = (selected: ModelSelection, ...runs: ReadonlyArray<OrchestrationV2Run>) =>
        autoEffort
          .resolveSteer({
            projection: { runs, turnItems: [] },
            selection: selected,
            targetRun: runs.at(-1),
          })
          .pipe(
            Effect.map((result) => ({
              level: sent(result.selection, "reasoningEffort"),
              record: result.record,
            })),
          );
      const judged = { optionId: "reasoningEffort", level: "high", reason: "judged" };
      const repeated = { optionId: "reasoningEffort", reason: "not_a_new_task" };
      // The run's own level, on any account, picked by hand or not.
      expect(yield* steer(selection, ran(1, "model", "high", true))).toEqual({
        level: "high",
        record: judged,
      });
      expect(yield* steer(selection, ran(1, "model", "high", false))).toEqual({
        level: "high",
        record: { ...repeated, level: "high" },
      });
      expect((yield* steer(selection, ran(1, "model", undefined, true))).level).toBeUndefined();
      // Back to a model this thread already ran, else the model's default; the record follows.
      expect(
        yield* steer(selection, ran(1, "model", "high", true), ran(2, "other", "low", true)),
      ).toEqual({ level: "high", record: { ...repeated, level: "high", kept: true } });
      expect(yield* steer(selection, ran(1, "other", "low", true))).toEqual({
        level: "medium",
        record: { ...repeated, level: "medium" },
      });
      // A wake repeats its run's level; another level is a pick by hand, which ends the hold.
      const picked = (level: string) => ({
        ...selection,
        options: [{ id: "reasoningEffort", value: level }],
      });
      expect((yield* steer(picked("high"), ran(1, "model", "high", true))).record).toEqual(judged);
      expect((yield* steer(picked("low"), ran(1, "model", "high", true))).record).toBeUndefined();
    }).pipe(Effect.provide(layer([], "1 second"))),
  );
});
