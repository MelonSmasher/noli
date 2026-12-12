import {
  AUTO_EFFORT_CHOICE_ID,
  type ModelSelection,
  type OrchestrationV2Run,
  type PrewalkPolicy,
  ProviderInstanceId,
  RunId,
} from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  AUTO_PREWALK_THRESHOLD,
  type AutoPrewalkCandidate,
  autoPrewalkCandidate,
  autoPrewalkOutcome,
  choseSelectionForTurn,
} from "./AutoPrewalk.ts";

const claude: ModelSelection = {
  instanceId: ProviderInstanceId.make("claudeAgent"),
  model: "claude-opus-4-6",
  options: [{ id: "effort", value: AUTO_EFFORT_CHOICE_ID }],
};
const sonnet: ModelSelection = {
  instanceId: ProviderInstanceId.make("claudeAgent"),
  model: "claude-sonnet-4-6",
};

const run = (overrides: Partial<OrchestrationV2Run> = {}) =>
  ({
    id: RunId.make("run-2"),
    ordinal: 2,
    status: "starting",
    modelSelection: claude,
    ...overrides,
  }) as OrchestrationV2Run;

/** The thread's first turn, on the same selection and settled at `high`. */
const earlier = run({
  id: RunId.make("run-1"),
  ordinal: 1,
  status: "completed",
  modelSelection: { ...claude, options: [{ id: "effort", value: "high" }] },
  autoEffort: { optionId: "effort", level: "high", reason: "judged" },
});

const on: PrewalkPolicy = { auto: "on", into: sonnet };

const candidate = (
  overrides: Partial<Parameters<typeof autoPrewalkCandidate>[0]> = {},
): AutoPrewalkCandidate | undefined =>
  autoPrewalkCandidate({
    policy: on,
    run: run(),
    runs: [earlier, run()],
    driver: "claudeAgent",
    newUserTask: true,
    ...overrides,
  });

describe("autoPrewalkCandidate", () => {
  it("plans on the turn's own selection and implements on `into`", () => {
    expect(candidate()).toEqual({
      mode: "on",
      armed: { phase: "plan", from: claude, into: sonnet },
      restart: false,
    });
    expect(candidate({ policy: { auto: "suggest" } })).toEqual({
      mode: "suggest",
      armed: { phase: "plan", from: claude, into: claude },
      restart: false,
    });
  });

  it("never arms Antigravity, which has no plan mode", () => {
    expect(candidate({ driver: "antigravity" })).toBeUndefined();
  });

  it("never arms a turn whose model or effort the user chose", () => {
    const pickedModel = run({ modelSelection: sonnet });
    expect(candidate({ run: pickedModel, runs: [earlier, pickedModel] })).toBeUndefined();
    const pickedEffort = run({
      modelSelection: { ...claude, options: [{ id: "effort", value: "low" }] },
    });
    expect(choseSelectionForTurn([earlier, pickedEffort], pickedEffort)).toBe(true);
    expect(candidate({ run: pickedEffort, runs: [earlier, pickedEffort] })).toBeUndefined();
    // The same `auto` as last time is not a choice, though the earlier run sent a level.
    expect(choseSelectionForTurn([earlier, run()], run())).toBe(false);
  });

  it("never arms a thread on Auto model", () => {
    const autoThread = { ...earlier, autoModel: {} } as OrchestrationV2Run;
    expect(candidate({ runs: [autoThread, run()] })).toBeUndefined();
  });

  it("arms nothing when off, for a turn that is not a new task, or one already armed", () => {
    expect(candidate({ policy: { auto: "off" } })).toBeUndefined();
    expect(candidate({ newUserTask: false })).toBeUndefined();
    const manual = run({ prewalk: { phase: "plan", from: claude, into: sonnet } });
    expect(candidate({ run: manual, runs: [earlier, manual] })).toBeUndefined();
  });

  it("restarts rather than arms in place when the policy plans on another model", () => {
    expect(candidate({ policy: { auto: "on", from: sonnet } })).toEqual({
      mode: "on",
      armed: { phase: "plan", from: sonnet, into: claude },
      restart: true,
    });
  });
});

describe("autoPrewalkOutcome", () => {
  const armed = candidate()!;
  it("arms at the threshold and above, for the prewalk route only", () => {
    expect(autoPrewalkOutcome(armed, "prewalk", AUTO_PREWALK_THRESHOLD)).toEqual({
      ...armed,
      probability: AUTO_PREWALK_THRESHOLD,
    });
    expect(autoPrewalkOutcome(armed, "prewalk", AUTO_PREWALK_THRESHOLD - 0.01)).toBeUndefined();
    expect(autoPrewalkOutcome(armed, "primary", 0.99)).toBeUndefined();
    expect(autoPrewalkOutcome(armed, "direct", 0.99)).toBeUndefined();
    expect(autoPrewalkOutcome(armed, "prewalk", 1.5)).toBeUndefined();
  });
});
