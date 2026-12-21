import { it } from "@effect/vitest";
import {
  AccountId,
  accountInstanceId,
  anyAccountInstanceId,
  AUTO_MODEL_SELECTION,
  CommandId,
  DEFAULT_SERVER_SETTINGS,
  MessageId,
  type ModelSelection,
  type OrchestrationV2Command,
  ProjectId,
  ProviderDriverKind,
  type ServerProvider,
  ThreadId,
} from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import { describe, expect } from "vite-plus/test";

import * as ProjectionStore from "../orchestration-v2/ProjectionStore.ts";
import * as ProviderRegistryMock from "../provider/testUtils/providerRegistryMock.ts";
import * as ServerSettings from "../serverSettings.ts";
import {
  AutoModel,
  type AutoModelCandidate,
  benchmarkIdentityOf,
  defaultSelectionFor,
  eligibility,
  frontier,
  judgeRepresentation,
  layer as autoModelLayer,
  MAX_FRONTIER,
  parseJudgment,
  validateSaved,
} from "./AutoModel.ts";
import * as Benchmarks from "./benchmarks.ts";
import * as Judge from "./Judge.ts";

const NOW = Date.parse("2026-12-12T12:00:00Z");
const claude = ProviderDriverKind.make("claudeAgent");
const codex = ProviderDriverKind.make("codex");

const candidate = (
  model: string,
  costPerTaskMicros: number,
  intelligenceMilli: number,
  effort = "high",
): AutoModelCandidate => ({
  selection: { instanceId: anyAccountInstanceId(codex), model },
  effort,
  recordId: `${model}-${effort}`,
  intelligenceMilli,
  costPerTaskMicros,
});

const efforts = (ids: ReadonlyArray<string>) => ({
  optionDescriptors: [
    {
      id: "effort",
      label: "Reasoning",
      type: "select" as const,
      options: [{ id: "auto", label: "Auto" }, ...ids.map((id) => ({ id, label: id }))],
    },
  ],
});

const accountProvider = (
  n: number,
  driver: ProviderDriverKind,
  models: ServerProvider["models"],
  overrides: Partial<ServerProvider> = {},
) =>
  ({
    instanceId: accountInstanceId(AccountId.make(`00000000-0000-4000-8000-00000000000${n}`)),
    driver,
    enabled: true,
    installed: true,
    status: "ready",
    auth: { status: "authenticated" },
    models,
    ...overrides,
  }) as unknown as ServerProvider;

const record = (
  model: string,
  effort: Benchmarks.BenchmarkEffort | null,
  intelligenceMilli: number,
  costPerTaskMicros: number,
  family: Benchmarks.BenchmarkFamily = "anthropic",
): Benchmarks.BenchmarkRecord => ({
  id: `${model}-${effort ?? "none"}`,
  family,
  upstreamModels: [model],
  effort,
  intelligenceMilli,
  costPerTaskMicros,
  estimated: false,
  deprecated: false,
});

/** Synthetic measurements, so the frontier is under the test's control. */
const snapshot: Benchmarks.BenchmarkSnapshot = {
  snapshotId: "synthetic",
  exclusions: [],
  prices: [],
  records: [
    record("claude-small-1", "low", 30_000, 10),
    record("claude-small-1", "high", 45_000, 40),
    record("claude-large-2", "low", 50_000, 50),
    record("claude-large-2", "high", 70_000, 200),
    { ...record("claude-large-2", "medium", 60_000, 100), estimated: true },
    record("gpt-plain", null, 20_000, 5, "openai"),
  ],
};

const claudeModels: ServerProvider["models"] = [
  {
    slug: "claude-small-1",
    name: "Small",
    isCustom: false,
    capabilities: efforts(["low", "high"]),
  },
  {
    slug: "claude-large-2[1m]",
    name: "Large",
    isCustom: false,
    capabilities: efforts(["low", "medium", "high", "max"]),
  },
  { slug: "opus", name: "Opus", isCustom: false, capabilities: efforts(["low", "high"]) },
];

describe("Auto model selection logic", () => {
  it("keeps only pairs no cheaper pair beats, and both of two equal ones", () => {
    const kept = frontier([
      candidate("a", 10, 40),
      candidate("b", 30, 60),
      candidate("twin", 30, 60),
      candidate("weaker-same-cost", 30, 50),
      candidate("dominated", 50, 55),
      candidate("c", 100, 80),
    ]);
    expect(kept.map((entry) => entry.selection.model)).toEqual(["a", "b", "twin", "c"]);
  });

  it("shows the judge at most 24 pairs, spread by cost and keeping both ends", () => {
    const small = Array.from({ length: 5 }, (_, index) => candidate(`m${index}`, index, index));
    expect(judgeRepresentation(small)).toMatchObject({ total: 5, strategy: "complete" });
    const full = Array.from({ length: 50 }, (_, index) => candidate(`m${index}`, index, index));
    const represented = judgeRepresentation(full);
    expect(represented.shown).toHaveLength(MAX_FRONTIER);
    expect(represented.total).toBe(50);
    expect(represented.strategy).toBe("evenly_spaced_cost_rank_including_extremes");
    expect(represented.shown[0]).toBe(full[0]);
    expect(represented.shown.at(-1)).toBe(full[49]);
    expect(new Set(represented.shown).size).toBe(MAX_FRONTIER);
  });

  it("offers exact measured pairs for signed-in models with quota left", () => {
    const limited = accountProvider(
      2,
      codex,
      [{ slug: "gpt-plain", name: "Plain", isCustom: false, capabilities: null }],
      {
        usageLimits: {
          checkedAt: "2026-12-12T12:00:00.000Z",
          windows: [
            {
              id: "primary",
              kind: "session",
              label: "5h",
              usedPercent: 100,
              resetsAt: "2026-12-12T15:00:00.000Z",
            },
          ],
        },
      } as Partial<ServerProvider>,
    );
    const result = eligibility({
      providers: [accountProvider(1, claude, claudeModels), limited],
      snapshot,
      now: NOW,
    });
    expect(
      result.candidates.map((entry) => [entry.selection.model, entry.effort, entry.selection]),
    ).toEqual([
      [
        "claude-small-1",
        "low",
        {
          instanceId: anyAccountInstanceId(claude),
          model: "claude-small-1",
          options: [{ id: "effort", value: "low" }],
        },
      ],
      ["claude-small-1", "high", expect.anything()],
      ["claude-large-2[1m]", "low", expect.anything()],
      ["claude-large-2[1m]", "high", expect.anything()],
    ]);
    // The Opus shortcut, the estimated medium pair and the limited account's model are out.
    expect(result.candidates.some((entry) => entry.selection.model === "opus")).toBe(false);
    expect(result.exclusions).toContainEqual({
      model: "claudeAgent/claude-large-2[1m]",
      effort: "medium",
      reason: "Estimated or deprecated.",
    });

    const unlimited = eligibility({
      providers: [accountProvider(2, codex, limited.models)],
      snapshot,
      now: NOW,
    });
    expect(unlimited.candidates).toMatchObject([
      { effort: "off", selection: { instanceId: anyAccountInstanceId(codex), model: "gpt-plain" } },
    ]);
  });

  it("never offers a custom endpoint account's models", () => {
    const opencode = ProviderDriverKind.make("opencode");
    const result = eligibility({
      providers: [
        accountProvider(3, opencode, [
          { slug: "gpt-plain", name: "Plain", isCustom: false, capabilities: null },
        ]),
      ],
      snapshot,
      now: NOW,
    });
    expect(result).toEqual({ candidates: [], exclusions: [] });
  });

  it("starts on a custom endpoint account when no harness account can take the thread", () => {
    const opencode = ProviderDriverKind.make("opencode");
    const endpoint = accountProvider(3, opencode, [
      { slug: "qwen-coder", name: "Qwen", isCustom: false, capabilities: null },
    ]);
    const settings = { ...DEFAULT_SERVER_SETTINGS, defaultModelSelection: AUTO_MODEL_SELECTION };
    expect(defaultSelectionFor(settings, [endpoint], null)).toEqual({
      instanceId: endpoint.instanceId,
      model: "qwen-coder",
    });
    const anyCodex = accountProvider(1, codex, [
      { slug: "gpt-plain", name: "Plain", isCustom: false, capabilities: null },
    ]);
    const anyCodexInstance = { ...anyCodex, instanceId: anyAccountInstanceId(codex) };
    expect(defaultSelectionFor(settings, [endpoint, anyCodexInstance], null)).toEqual({
      instanceId: anyAccountInstanceId(codex),
      model: "gpt-plain",
    });
  });

  it("maps harness slugs to the benchmark's labs and ids", () => {
    expect(benchmarkIdentityOf(claude, "claude-opus-4-5-20251101")).toEqual({
      family: "anthropic",
      model: "claude-opus-4-5",
    });
    expect(benchmarkIdentityOf(codex, "gpt-5.4")).toEqual({ family: "openai", model: "gpt-5.4" });
    const antigravity = ProviderDriverKind.make("antigravity");
    expect(benchmarkIdentityOf(antigravity, "gemini-3-pro")?.family).toBe("gemini");
    expect(benchmarkIdentityOf(antigravity, "claude-sonnet-4-5")?.family).toBe("anthropic");
    expect(benchmarkIdentityOf(antigravity, "other")).toBeUndefined();
  });

  it("accepts only a listed index with a short plain reason", () => {
    expect(parseJudgment({ candidate: 1, reason: " high: open design " }, 3)).toEqual({
      candidate: 1,
      reason: "high: open design",
    });
    expect(parseJudgment({ candidate: 3, reason: "low" }, 3)).toBeUndefined();
    expect(parseJudgment({ candidate: -1, reason: "low" }, 3)).toBeUndefined();
    expect(parseJudgment({ candidate: 0.5, reason: "low" }, 3)).toBeUndefined();
    expect(parseJudgment({ candidate: 0, reason: "  " }, 3)).toBeUndefined();
    expect(parseJudgment({ candidate: 0, reason: "low\u0007" }, 3)).toBeUndefined();
    expect(parseJudgment({ candidate: 0, reason: "x".repeat(1025) }, 3)).toBeUndefined();
  });

  it("validates a choice against what is offered after the judge answered", () => {
    const before = eligibility({
      providers: [accountProvider(1, claude, claudeModels)],
      snapshot,
      now: NOW,
    });
    const chosen = before.candidates[0]!;
    expect(validateSaved(chosen, before)).toBe(true);
    const signedOut = eligibility({
      providers: [
        accountProvider(1, claude, claudeModels, {
          auth: { status: "unauthenticated" },
        } as Partial<ServerProvider>),
      ],
      snapshot,
      now: NOW,
    });
    expect(validateSaved(chosen, signedOut)).toBe(false);
  });
});

const threadId = ThreadId.make("thread-auto");
const projectId = ProjectId.make("project-auto");
const defaultSelection: ModelSelection = {
  instanceId: anyAccountInstanceId(codex),
  model: "gpt-default",
};

const message = (
  modelSelection?: ModelSelection,
): Extract<OrchestrationV2Command, { readonly type: "message.dispatch" }> =>
  ({
    type: "message.dispatch",
    commandId: CommandId.make("command-auto"),
    threadId,
    messageId: MessageId.make("message-auto"),
    text: "Make the cache safe under concurrent writers.",
    attachments: [],
    dispatchMode: { type: "start_immediately" },
    createdBy: "user",
    creationSource: "web",
    ...(modelSelection === undefined ? {} : { modelSelection }),
  }) as Extract<OrchestrationV2Command, { readonly type: "message.dispatch" }>;

const layerAutoModel = (input: {
  readonly snapshot: Benchmarks.BenchmarkSnapshot;
  readonly verdict: Judge.JudgeVerdict<{ candidate: number; reason: string }> | "never";
  readonly runs?: ReadonlyArray<unknown>;
  readonly asked: Array<string>;
  readonly requests?: Array<Judge.JudgeAskInput<unknown, unknown>>;
  /** The thread's stored pick, read again after the judge; Auto unless the user picked. */
  readonly threadSelection?: () => ModelSelection;
}) =>
  autoModelLayer.pipe(
    Layer.provide(
      Layer.mergeAll(
        ProviderRegistryMock.layer([accountProvider(1, claude, claudeModels)]),
        ServerSettings.layerTest({ defaultModelSelection: defaultSelection }),
        Benchmarks.layerSnapshot(input.snapshot),
        Layer.succeed(
          Judge.Judge,
          Judge.Judge.of({
            ask: <A, I>(request: Judge.JudgeAskInput<A, I>) =>
              Effect.suspend(() => {
                input.asked.push(request.prompt);
                input.requests?.push(request as Judge.JudgeAskInput<unknown, unknown>);
                return input.verdict === "never"
                  ? Effect.never
                  : Effect.succeed(input.verdict as Judge.JudgeVerdict<A>);
              }),
          }),
        ),
        // oxlint-disable-next-line noli/no-mock-soup-in-tests -- AutoModel reads only getThreadRecords of the 41-method projection store; seeding SQLite with runs would test projection writes, not the model choice.
        Layer.mock(ProjectionStore.ProjectionStoreV2)({
          getThreadRecords: (() =>
            Effect.succeed({
              thread: {
                projectId,
                modelSelection: input.threadSelection?.() ?? AUTO_MODEL_SELECTION,
              },
              runs: input.runs ?? [],
            })) as unknown as ProjectionStore.ProjectionStoreV2["Service"]["getThreadRecords"],
        }),
      ),
    ),
  );

const prepare = (input: Parameters<typeof layerAutoModel>[0], selection?: ModelSelection) =>
  Effect.gen(function* () {
    const autoModel = yield* AutoModel;
    return yield* autoModel.prepareChoice(message(selection));
  }).pipe(Effect.provide(layerAutoModel(input)));

describe("AutoModel.prepareMessage", () => {
  // The judge runs after the receipt, so intake never waits on it (Noli rule 1).
  it.effect("leaves a first message on Auto, without asking the judge", () => {
    const asked: Array<string> = [];
    return Effect.gen(function* () {
      const autoModel = yield* AutoModel;
      expect(yield* autoModel.prepareMessage(message())).toEqual(message());
      // One Auto cannot hold, such as a notification, runs on the default without a judge.
      expect(
        (yield* autoModel.prepareMessage(message(), { holdable: false })).modelSelection,
      ).toEqual(defaultSelection);
      expect(asked).toEqual([]);
    }).pipe(Effect.provide(layerAutoModel({ snapshot, asked, verdict: "never" })));
  });
});

describe("AutoModel.prepareChoice", () => {
  const noOpinion = { _tag: "NoOpinion", reason: "late", latencyMs: 20_000 } as const;

  it.effect("stores the judge's pair as the concrete selection, with its reason", () =>
    Effect.gen(function* () {
      const asked: Array<string> = [];
      const requests: Array<Judge.JudgeAskInput<unknown, unknown>> = [];
      const prepared = yield* prepare({
        snapshot,
        asked,
        requests,
        verdict: {
          _tag: "Opinion",
          opinion: { candidate: 1, reason: "xhigh: concurrent writers" },
          source: defaultSelection,
          latencyMs: 10,
        },
      });
      expect(asked).toHaveLength(1);
      expect(requests[0]).toMatchObject({ deadlinePolicy: "budget" });
      // Identities are withheld from the judge.
      expect(asked[0]).not.toContain("claude");
      expect(prepared.modelSelection).toEqual({
        instanceId: anyAccountInstanceId(claude),
        model: "claude-small-1",
        options: [{ id: "effort", value: "high" }],
      });
      expect(prepared.autoModel).toEqual({
        selection: prepared.modelSelection,
        outcome: "selected",
        reason: "xhigh: concurrent writers",
      });
    }),
  );

  it.effect("uses the default selection, and says why, whenever Auto cannot choose", () =>
    Effect.gen(function* () {
      const cases = [
        { input: { snapshot, verdict: noOpinion }, reason: "judge_no_opinion" },
        {
          input: {
            snapshot,
            verdict: {
              _tag: "Opinion",
              opinion: { candidate: 99, reason: "high" },
              source: defaultSelection,
              latencyMs: 10,
            },
          },
          reason: "judge_invalid",
        },
        {
          input: { snapshot: { ...snapshot, records: [] }, verdict: noOpinion },
          reason: "no_candidates",
        },
      ] as const;
      for (const { input, reason } of cases) {
        const prepared = yield* prepare({ ...input, asked: [] });
        expect(prepared.modelSelection).toEqual(defaultSelection);
        expect(prepared.autoModel).toEqual({
          selection: defaultSelection,
          outcome: "default",
          fallbackReason: reason,
        });
      }
    }),
  );

  it.effect("chooses only before the thread's first run, and never for a concrete pick", () =>
    Effect.gen(function* () {
      const asked: Array<string> = [];
      const verdict = {
        _tag: "Opinion",
        opinion: { candidate: 0, reason: "low" },
        source: defaultSelection,
        latencyMs: 10,
      } as const;
      const started = yield* prepare({ snapshot, asked, verdict, runs: [{ id: "run-1" }] });
      expect(asked).toEqual([]);
      expect(started.autoModel).toMatchObject({
        outcome: "default",
        fallbackReason: "already_started",
      });

      const concrete = { instanceId: anyAccountInstanceId(claude), model: "claude-small-1" };
      const picked = yield* prepare({ snapshot, asked, verdict }, concrete);
      expect(asked).toEqual([]);
      expect(picked).toEqual(message(concrete));
    }),
  );

  it.effect("runs a late message on Auto on the model a started thread holds", () =>
    Effect.gen(function* () {
      // Auto chose for the first run; a client that hadn't heard that yet still sends on Auto.
      const chosen = { instanceId: anyAccountInstanceId(claude), model: "claude-small-1" };
      const asked: Array<string> = [];
      const input = {
        snapshot,
        asked,
        verdict: "never",
        runs: [{ id: "run-1" }],
        threadSelection: () => chosen,
      } as const;
      const late = message(AUTO_MODEL_SELECTION);
      expect(yield* prepare(input, AUTO_MODEL_SELECTION)).toEqual({
        ...late,
        modelSelection: chosen,
      });
      const received = yield* Effect.gen(function* () {
        const autoModel = yield* AutoModel;
        return yield* autoModel.prepareMessage(late);
      }).pipe(Effect.provide(layerAutoModel(input)));
      expect(received).toEqual({ ...late, modelSelection: chosen });
      expect(asked).toEqual([]);
    }),
  );

  it.effect("runs the message on the user's pick when the pick stops the judge", () =>
    Effect.gen(function* () {
      const picked = { instanceId: anyAccountInstanceId(claude), model: "claude-small-1" };
      let threadSelection: ModelSelection = AUTO_MODEL_SELECTION;
      const asked: Array<string> = [];
      yield* Effect.gen(function* () {
        const autoModel = yield* AutoModel;
        const choosing = yield* autoModel.prepareChoice(message()).pipe(Effect.forkChild);
        yield* Effect.yieldNow;
        expect(asked).toHaveLength(1);
        threadSelection = picked;
        yield* autoModel.stopChoosing(threadId);
        const prepared = yield* Fiber.join(choosing);
        expect(prepared.modelSelection).toBeUndefined();
        expect(prepared.autoModel).toBeUndefined();
      }).pipe(
        Effect.provide(
          layerAutoModel({
            snapshot,
            asked,
            verdict: "never",
            threadSelection: () => threadSelection,
          }),
        ),
      );
    }),
  );
});
