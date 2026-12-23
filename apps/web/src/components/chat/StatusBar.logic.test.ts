import {
  EnvironmentId,
  ProviderDriverKind,
  ProviderInstanceId,
  RunId,
  type ServerProviderModel,
} from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { deriveProviderInstanceEntries } from "../../providerInstances";
import { deriveStatusBarModel, formatStatusBarClock, type StatusBarInput } from "./StatusBar.logic";
import {
  createTimelineEffortProjector,
  createTimelineEffortStore,
  effortStateLive,
  effortStateRank,
  resolveEffortGlyph,
} from "./runEffort";

const opus: ServerProviderModel = {
  slug: "claude-opus",
  name: "Claude Opus",
  isCustom: false,
  capabilities: {
    optionDescriptors: [
      {
        id: "effort",
        label: "Effort",
        type: "select",
        role: "reasoning",
        options: [
          { id: "auto", label: "Auto" },
          { id: "low", label: "Low" },
          { id: "medium", label: "Medium", isDefault: true },
          { id: "high", label: "High" },
        ],
      },
    ],
  },
};

function entry(instanceId: string) {
  return deriveProviderInstanceEntries([
    {
      driver: ProviderDriverKind.make("claudeAgent"),
      instanceId: ProviderInstanceId.make(instanceId),
      enabled: true,
      installed: true,
      status: "ready",
      auth: { status: "authenticated" },
      version: null,
      checkedAt: "2026-12-14T00:00:00.000Z",
      models: [opus],
      slashCommands: [],
      skills: [],
    },
  ])[0]!;
}

const work = entry("claude_work");
const personal = entry("claude_personal");

function input(overrides: Partial<StatusBarInput> = {}): StatusBarInput {
  return {
    isWorking: false,
    needsUser: false,
    backgroundPending: false,
    workStartedAt: null,
    run: null,
    entries: [work, personal],
    contextWindow: null,
    ...overrides,
  };
}

describe("deriveStatusBarModel", () => {
  it("shows the account a running turn routed to and the level Auto chose, with the turn's start", () => {
    const model = deriveStatusBarModel(
      input({
        isWorking: true,
        workStartedAt: "2026-12-14T10:00:00.000Z",
        run: {
          // An "any account" selection routed to the personal account.
          providerInstanceId: personal.instanceId,
          modelSelection: {
            instanceId: work.instanceId,
            model: "claude-opus",
            options: [{ id: "effort", value: "auto" }],
          },
          autoEffort: { optionId: "effort", level: "high", reason: "judged" },
        },
      }),
    );

    expect(model.activity).toBe("working");
    expect(model.workStartedAt).toBe("2026-12-14T10:00:00.000Z");
    expect(model.model?.entry?.instanceId).toBe(personal.instanceId);
    expect(model.model?.label).toBe("Opus");
    expect(model.effort).toMatchObject({ current: "high", label: "High", auto: true });
    // Two accounts of one provider: the bar names the one that ran.
    expect(model.model?.showAccount).toBe(true);
    // Auto is not a step on the scale, so the level Auto chose draws at its own rank.
    expect(resolveEffortGlyph(model.effort!.descriptor, model.effort!.current)?.rank).toBe(4);
  });

  it("names no account when the only other entry is the any-account router", () => {
    const router = deriveProviderInstanceEntries([
      {
        driver: ProviderDriverKind.make("claudeAgent"),
        instanceId: ProviderInstanceId.make("claudeAgent"),
        enabled: true,
        installed: true,
        status: "ready",
        auth: { status: "authenticated" },
        version: null,
        checkedAt: "2026-12-14T00:00:00.000Z",
        models: [opus],
        slashCommands: [],
        skills: [],
      },
    ])[0]!;
    const model = deriveStatusBarModel(
      input({
        entries: [router, work],
        run: {
          providerInstanceId: work.instanceId,
          modelSelection: { instanceId: router.instanceId, model: "claude-opus" },
        },
      }),
    );
    expect(model.model?.showAccount).toBe(false);
  });

  it("shows a prompt-injected level the picker would map to the default", () => {
    const thinker = entry("claude_thinker");
    const withUltrathink = {
      ...thinker,
      models: [
        {
          ...opus,
          capabilities: {
            optionDescriptors: [
              {
                id: "effort",
                label: "Effort",
                type: "select" as const,
                role: "reasoning" as const,
                options: [
                  { id: "low", label: "Low" },
                  { id: "medium", label: "Medium", isDefault: true },
                  { id: "high", label: "High" },
                  { id: "ultrathink", label: "Ultrathink" },
                ],
                promptInjectedValues: ["ultrathink"],
              },
            ],
          },
        },
      ],
    };
    const model = deriveStatusBarModel(
      input({
        entries: [withUltrathink],
        run: {
          providerInstanceId: withUltrathink.instanceId,
          modelSelection: {
            instanceId: withUltrathink.instanceId,
            model: "claude-opus",
            options: [{ id: "effort", value: "ultrathink" }],
          },
        },
      }),
    );
    expect(model.effort).toMatchObject({ current: "ultrathink", label: "Ultrathink" });
  });

  it("credits Auto only when it chose the level", () => {
    const run = (reason: "judged" | "disabled") => ({
      providerInstanceId: work.instanceId,
      modelSelection: {
        instanceId: work.instanceId,
        model: "claude-opus",
        options: [{ id: "effort", value: "auto" }],
      },
      autoEffort: { optionId: "effort", level: "medium", reason },
    });
    expect(deriveStatusBarModel(input({ run: run("judged") })).effort?.auto).toBe(true);
    // Auto effort off for the harness: the default stood in.
    expect(deriveStatusBarModel(input({ run: run("disabled") })).effort?.auto).toBe(false);
  });

  it("puts a question for the user ahead of work, and drops the clock once idle", () => {
    expect(
      deriveStatusBarModel(input({ isWorking: true, needsUser: true, workStartedAt: "x" }))
        .activity,
    ).toBe("waiting");
    const idle = deriveStatusBarModel(
      input({
        workStartedAt: "2026-12-14T10:00:00.000Z",
        run: {
          providerInstanceId: work.instanceId,
          modelSelection: { instanceId: work.instanceId, model: "claude-opus" },
          // A plan run whose implementation never ran stays the latest run.
          prewalk: {
            phase: "plan",
            from: { instanceId: work.instanceId, model: "claude-opus" },
            into: { instanceId: work.instanceId, model: "claude-opus" },
          },
        },
      }),
    );
    expect(idle.activity).toBe("idle");
    expect(idle.model?.prewalk).toBeNull();
    expect(idle.workStartedAt).toBeNull();
    // The last run still names the model, at its default effort.
    expect(idle.model?.entry?.instanceId).toBe(work.instanceId);
    expect(idle.effort?.current).toBe("medium");
    // Before any run the composer shows the pick, so the bar names none.
    expect(deriveStatusBarModel(input()).model).toBeNull();
  });

  it("reads context with and without a known window", () => {
    expect(
      deriveStatusBarModel(
        input({
          contextWindow: {
            usedTokens: 170_000,
            maxTokens: 200_000,
            usedPercentage: 85,
            autoCompactThreshold: 180_000,
          },
        }),
      ).context,
    ).toEqual({
      usedTokens: 170_000,
      maxTokens: 200_000,
      percent: 85,
      thresholdPercent: 90,
      tone: "warning",
    });
    // Antigravity reports no window: tokens only, no meter.
    expect(
      deriveStatusBarModel(
        input({
          contextWindow: {
            usedTokens: 12_000,
            maxTokens: null,
            usedPercentage: null,
            autoCompactThreshold: null,
          },
        }),
      ).context,
    ).toEqual({
      usedTokens: 12_000,
      maxTokens: null,
      percent: null,
      thresholdPercent: null,
      tone: null,
    });
  });
});

describe("formatStatusBarClock", () => {
  const environmentId = EnvironmentId.make("environment-local");
  const start = "2026-12-14T10:00:00.000Z";
  const at = (seconds: number) => Date.parse(start) + seconds * 1000;

  it("counts minutes, then hours", () => {
    expect(formatStatusBarClock(start, environmentId, at(-5))).toBe("0:00");
    expect(formatStatusBarClock(start, environmentId, at(65))).toBe("1:05");
    expect(formatStatusBarClock(start, environmentId, at(3_725))).toBe("1:02:05");
  });
});

describe("createTimelineEffortProjector", () => {
  const run = (id: string, effort: string | null, auto?: string) => ({
    id: RunId.make(id),
    providerInstanceId: work.instanceId,
    modelSelection: {
      instanceId: work.instanceId,
      model: "claude-opus",
      ...(effort === null ? {} : { options: [{ id: "effort", value: effort }] }),
    },
    ...(auto === undefined
      ? {}
      : { autoEffort: { optionId: "effort", level: auto, reason: "judged" as const } }),
  });

  it("ranks each run's level, Auto's choice included, and keeps its state while efforts hold", () => {
    const project = createTimelineEffortProjector();
    const first = [run("low", "low"), run("default", null), run("judged", "auto", "high")];
    const effort = project(first, [work], null, null);
    expect(Object.fromEntries(effort.ranks)).toEqual({ low: 2, default: 3, judged: 4 });

    // Runs are republished on every stream event; only an effort change makes new state.
    expect(
      project(
        first.map((source) => ({ ...source })),
        [work],
        null,
        null,
      ),
    ).toBe(effort);
    // A parent render that rebuilds the same account list changes nothing.
    expect(project(first, [{ ...work }], null, null)).toBe(effort);
    const second = [...first.slice(0, 2), run("judged", "auto", "low")];
    const rejudged = project(second, [work], null, null);
    expect(rejudged.ranks).not.toBe(effort.ranks);
    expect(rejudged.ranks.get(RunId.make("judged"))).toBe(2);

    // A run going live changes only which meters move.
    const live = project(second, [work], RunId.make("judged"), RunId.make("judged"));
    expect(live.ranks).toBe(rejudged.ranks);
    expect(live.liveRunId).toBe(RunId.make("judged"));

    // Waiting on its children or the user, the run keeps its rank and its meters hold still.
    const waiting = project(second, [work], RunId.make("judged"), null);
    expect(waiting.ranks).toBe(rejudged.ranks);
    expect([waiting.activeRunId, waiting.liveRunId]).toEqual([RunId.make("judged"), null]);
  });

  it("reads a linked environment's runs by level name when it has no account to read them with", () => {
    const ranks = createTimelineEffortProjector()(
      [
        run("high", "high"),
        run("judged", "auto", "xhigh"),
        run("unknown", "turbo"),
        // Pi states its effort as `thinking`.
        {
          ...run("pi", null),
          modelSelection: {
            ...run("pi", null).modelSelection,
            options: [{ id: "thinking", value: "medium" }],
          },
        },
      ],
      [],
      null,
      null,
    ).ranks;
    expect(Object.fromEntries(ranks)).toEqual({ high: 4, judged: 5, pi: 3 });

    // A model its account no longer lists still has its level's name.
    const retired = run("retired", "max");
    const moved = { ...retired, modelSelection: { ...retired.modelSelection, model: "gone" } };
    const project = createTimelineEffortProjector();
    expect(project([moved], [work], null, null).ranks.get(moved.id)).toBe(6);
  });
});

describe("createTimelineEffortStore", () => {
  it("wakes meters only after a change is published, and only rainbow meters go live", () => {
    const effort = createTimelineEffortStore();
    const max = RunId.make("max");
    const low = RunId.make("low");
    const xhigh = RunId.make("xhigh");
    const runs = [max, low, xhigh].map((id) => ({
      id,
      providerInstanceId: work.instanceId,
      modelSelection: {
        instanceId: work.instanceId,
        model: "gone",
        options: [{ id: "effort", value: id }],
      },
    }));
    let wakes = 0;
    effort.store.subscribe(() => wakes++);

    effort.update(runs, [work], max, max);
    expect(wakes).toBe(0);
    effort.publish();
    effort.publish();
    expect(wakes).toBe(1);
    expect(effortStateRank(effort.store.effortState(max))).toBe(6);
    expect(effortStateLive(effort.store.effortState(max))).toBe(true);
    // A low meter reads the same state whichever run is live, so it never re-renders for it.
    expect(effort.store.effortState(low)).toBe(2);
    expect(effort.store.activeRunId()).toBe(max);

    // Extra high fills the cell but has no rainbow, so it holds still even while it runs.
    effort.update(runs, [work], xhigh, xhigh);
    expect(effort.store.effortState(xhigh)).toBe(5);
  });
});
