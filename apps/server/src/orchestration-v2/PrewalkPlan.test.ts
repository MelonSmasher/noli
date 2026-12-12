import {
  CommandId,
  MessageId,
  type ModelSelection,
  NodeId,
  type OrchestrationV2Command,
  type OrchestrationV2ConversationMessage,
  type OrchestrationV2PlanArtifact,
  type OrchestrationV2Run,
  type OrchestrationV2RunPrewalk,
  type OrchestrationV2ThreadProjection,
  PlanId,
  ProviderInstanceId,
  RunId,
  ThreadId,
} from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import { describe, expect, it } from "@effect/vitest";

import {
  armedPrewalk,
  autoPrewalkRestartCommands,
  decidePrewalk,
  prewalkChecklist,
  prewalkDispatchAllowed,
  prewalkImplementationCommand,
  prewalkImplementationPrompt,
} from "./PrewalkPlan.ts";

type ProposedPlan = Extract<OrchestrationV2PlanArtifact, { readonly kind: "proposed_plan" }>;

const threadId = ThreadId.make("thread:prewalk");
const at = DateTime.makeUnsafe("2026-12-12T12:00:00.000Z");
const planner: ModelSelection = {
  instanceId: ProviderInstanceId.make("account-claude"),
  model: "claude-opus-4-6",
};
const builder: ModelSelection = {
  instanceId: ProviderInstanceId.make("account-claude"),
  model: "claude-sonnet-4-6",
};
const planned: OrchestrationV2RunPrewalk = { phase: "plan", from: planner, into: builder };

const run = (ordinal: number, overrides: Partial<OrchestrationV2Run> = {}): OrchestrationV2Run => ({
  id: RunId.make(`run:${ordinal}`),
  threadId,
  ordinal,
  providerInstanceId: planner.instanceId,
  modelSelection: planner,
  providerThreadId: null,
  userMessageId: MessageId.make(`message:${ordinal}`),
  rootNodeId: NodeId.make(`node:${ordinal}`),
  activeAttemptId: null,
  status: "completed",
  requestedAt: at,
  startedAt: DateTime.add(at, { seconds: ordinal }),
  completedAt: DateTime.add(at, { seconds: ordinal + 1 }),
  checkpointId: null,
  contextHandoffId: null,
  ...overrides,
});

const planRun = (overrides: Partial<OrchestrationV2Run> = {}) =>
  run(1, { prewalk: planned, ...overrides }) as OrchestrationV2Run & {
    readonly prewalk: OrchestrationV2RunPrewalk;
  };

const proposedPlan = (overrides: Partial<ProposedPlan> = {}): ProposedPlan => ({
  id: PlanId.make("plan:1"),
  threadId,
  runId: RunId.make("run:1"),
  nodeId: NodeId.make("node:1"),
  status: "active",
  kind: "proposed_plan",
  markdown: "1. Read the parser\n2. Split the lexer",
  ...overrides,
});

const projection = (
  runs: ReadonlyArray<OrchestrationV2Run>,
  thread: Partial<OrchestrationV2ThreadProjection["thread"]> = {},
): Pick<OrchestrationV2ThreadProjection, "thread" | "runs"> => ({
  thread: {
    id: threadId,
    archivedAt: null,
    deletedAt: null,
    ...thread,
  } as unknown as OrchestrationV2ThreadProjection["thread"],
  runs,
});

describe("armedPrewalk", () => {
  it("plans and implements on the thread's own selection when the policy names neither", () => {
    expect(armedPrewalk({}, builder)).toEqual({ phase: "plan", from: builder, into: builder });
  });

  it("takes each side the policy names", () => {
    expect(armedPrewalk({ from: planner }, builder)).toEqual(planned);
    expect(armedPrewalk({ into: planner }, builder)).toEqual({
      phase: "plan",
      from: builder,
      into: planner,
    });
  });
});

describe("decidePrewalk", () => {
  const decide = (
    source: OrchestrationV2Run,
    options: {
      readonly runs?: ReadonlyArray<OrchestrationV2Run>;
      readonly plan?: ProposedPlan | null;
      readonly fallbackMayMove?: boolean;
    } = {},
  ) =>
    decidePrewalk({
      run: source,
      runs: options.runs ?? [source],
      plan: options.plan === undefined ? proposedPlan() : options.plan,
      fallbackMayMove: options.fallbackMayMove ?? false,
    });

  it("implements a completed plan run's active plan", () => {
    const plan = proposedPlan();
    expect(decide(planRun(), { plan })).toEqual({ type: "implement", plan });
  });

  it("ends a completed plan run that proposed no plan, or only a stale one", () => {
    expect(decide(planRun(), { plan: null })).toEqual({ type: "end", reason: "no_plan" });
    expect(decide(planRun(), { plan: proposedPlan({ status: "superseded" }) })).toEqual({
      type: "end",
      reason: "no_plan",
    });
  });

  it("ends a failed plan run unless a fallback may still move it", () => {
    expect(decide(planRun({ status: "failed" }))).toEqual({ type: "end", reason: "failed" });
    expect(decide(planRun({ status: "failed" }), { fallbackMayMove: true })).toEqual({
      type: "none",
    });
  });

  it("ends a stopped plan run as cancelled", () => {
    expect(decide(planRun({ status: "cancelled" }))).toEqual({ type: "end", reason: "cancelled" });
    expect(decide(planRun({ status: "interrupted" }))).toEqual({
      type: "end",
      reason: "cancelled",
    });
  });

  it("ends a plan run as cancelled once the user sent another turn after it", () => {
    const source = planRun();
    expect(decide(source, { runs: [source, run(2, { status: "running" })] })).toEqual({
      type: "end",
      reason: "cancelled",
    });
    // An undone turn no longer counts.
    expect(decide(source, { runs: [source, run(2, { status: "rolled_back" })] }).type).toBe(
      "implement",
    );
  });

  it("does nothing for a run still running, an ordinary run, or a handoff already settled", () => {
    expect(decide(planRun({ status: "running" }))).toEqual({ type: "none" });
    expect(decide(run(1))).toEqual({ type: "none" });
    expect(decide(planRun({ prewalkEnded: "selection_changed" }))).toEqual({ type: "none" });
    const source = planRun();
    const implementation = run(2, {
      prewalk: { ...planned, phase: "implement", ofRunId: source.id },
    });
    expect(decide(source, { runs: [source, implementation] })).toEqual({ type: "none" });
    const moved = run(2, {
      prewalk: planned,
      fallback: {
        ofRunId: source.id,
        reason: "usage_limit",
        step: "account",
        count: 1,
        to: planner,
      },
    });
    expect(decide(planRun({ status: "failed" }), { runs: [source, moved] })).toEqual({
      type: "none",
    });
  });
});

describe("prewalkChecklist", () => {
  it("lists the plan's items, without checkboxes, capped at twelve", () => {
    const markdown = [
      "# Plan",
      "- [ ] Read the parser",
      "* Split   the lexer",
      ...Array.from({ length: 14 }, (_, index) => `${index + 3}. Step ${index + 3}`),
    ].join("\n");
    const checklist = prewalkChecklist(markdown);
    expect(checklist).toHaveLength(12);
    expect(checklist.slice(0, 3)).toEqual(["Read the parser", "Split the lexer", "Step 3"]);
  });

  it("skips fenced code and falls back to section headings when there is no list", () => {
    const markdown = [
      "# Plan",
      "## Parser",
      "```ts",
      "- not a step",
      "```",
      "## Lexer ##",
      "Some prose.",
    ].join("\n");
    expect(prewalkChecklist(markdown)).toEqual(["Parser", "Lexer"]);
  });

  it("shortens a long item", () => {
    const [item] = prewalkChecklist(`- ${"x".repeat(400)}`);
    expect(item).toHaveLength(160);
    expect(item?.endsWith("…")).toBe(true);
  });

  it("asks for the plan step by step when it has no steps to list", () => {
    expect(prewalkImplementationPrompt("Just do it.")).toBe(
      "Implement the proposed plan above, step by step.",
    );
    expect(prewalkImplementationPrompt("- One\n- Two")).toBe(
      [
        "Implement the proposed plan above. Work through this checklist in order:",
        "- [ ] One",
        "- [ ] Two",
      ].join("\n"),
    );
  });
});

describe("prewalkImplementationCommand", () => {
  it("sends the implementation on `into` from the server, naming its plan and plan run", () => {
    const source = planRun();
    const plan = proposedPlan();
    const command = prewalkImplementationCommand(source, plan, 2);
    expect(command).toMatchObject({
      type: "message.dispatch",
      commandId: CommandId.make("prewalk:run:1:2"),
      messageId: MessageId.make("prewalk:run:1"),
      threadId,
      modelSelection: builder,
      sourcePlanRef: { threadId, planId: plan.id },
      prewalk: { phase: "implement", from: planner, into: builder, ofRunId: source.id },
      dispatchMode: { type: "start_immediately" },
      createdBy: "agent",
      creationSource: "server",
    });
    expect(command.text).toContain("- [ ] Read the parser");
  });
});

describe("prewalkDispatchAllowed", () => {
  type Dispatch = Extract<OrchestrationV2Command, { readonly type: "message.dispatch" }>;
  const userSend: Dispatch = {
    type: "message.dispatch",
    commandId: CommandId.make("command:user"),
    messageId: MessageId.make("message:user"),
    threadId,
    text: "Refactor the parser.",
    attachments: [],
    dispatchMode: { type: "start_immediately" },
    createdBy: "user",
    creationSource: "web",
  };
  const source = planRun();
  const implementation = prewalkImplementationCommand(source, proposedPlan(), 0);

  it("lets through a send without prewalk fields, including a user's Plan first", () => {
    expect(prewalkDispatchAllowed(userSend, projection([]))).toBe(true);
    expect(prewalkDispatchAllowed({ ...userSend, planFirst: true }, projection([]))).toBe(true);
  });

  it("allows the implementation of the latest settled plan run", () => {
    expect(prewalkDispatchAllowed(implementation, projection([source]))).toBe(true);
  });

  it("refuses prewalk fields a client sent", () => {
    expect(
      prewalkDispatchAllowed(
        { ...implementation, createdBy: "user", creationSource: "web" },
        projection([source]),
      ),
    ).toBe(false);
    expect(
      prewalkDispatchAllowed({ ...implementation, planFirst: true }, projection([source])),
    ).toBe(false);
  });

  it("refuses a stale implementation", () => {
    // Already implemented, ended, overtaken by a later turn, or still running.
    const done = run(2, { prewalk: implementation.prewalk! });
    expect(prewalkDispatchAllowed(implementation, projection([source, done]))).toBe(false);
    expect(
      prewalkDispatchAllowed(
        implementation,
        projection([planRun({ prewalkEnded: "selection_changed" })]),
      ),
    ).toBe(false);
    expect(prewalkDispatchAllowed(implementation, projection([source, run(2)]))).toBe(false);
    expect(
      prewalkDispatchAllowed(implementation, projection([planRun({ status: "failed" })])),
    ).toBe(false);
    expect(prewalkDispatchAllowed(implementation, projection([source], { archivedAt: at }))).toBe(
      false,
    );
  });

  it("lets a fallback re-send a plan turn, and nothing else claim the plan phase", () => {
    const { sourcePlanRef: _sourcePlanRef, ...withoutPlan } = implementation;
    const plan: Dispatch = { ...withoutPlan, prewalk: planned };
    expect(prewalkDispatchAllowed(plan, projection([source]))).toBe(false);
    expect(
      prewalkDispatchAllowed(
        {
          ...plan,
          fallback: {
            ofRunId: source.id,
            reason: "usage_limit",
            step: "account",
            count: 1,
            to: planner,
          },
        },
        projection([source]),
      ),
    ).toBe(true);
  });
});

describe("autoPrewalkRestartCommands", () => {
  const message = {
    id: MessageId.make("message:2"),
    text: "Add an export command",
    attachments: [],
  } as unknown as OrchestrationV2ConversationMessage;
  const routed = run(2, {
    status: "running",
    modelSelection: builder,
    prewalkSuggested: { probability: 0.8, restart: true },
  });
  const restartProjection = (
    runs: ReadonlyArray<OrchestrationV2Run>,
    turnItems: ReadonlyArray<unknown> = [],
  ) =>
    ({ runs, turnItems, checkpoints: [] }) as unknown as Pick<
      OrchestrationV2ThreadProjection,
      "runs" | "turnItems" | "checkpoints"
    >;

  it("queues the same prompt as Plan first, then stops the running turn", () => {
    const commands = autoPrewalkRestartCommands({
      run: routed,
      projection: restartProjection([run(1), routed]),
      message,
    });
    expect(commands).toMatchObject([
      {
        type: "message.dispatch",
        text: "Add an export command",
        modelSelection: builder,
        planFirst: true,
        dispatchMode: { type: "queue_after_active" },
      },
      { type: "run.interrupt", runId: routed.id },
    ]);
  });

  it("restarts nothing once the turn changed a file, settled or was followed", () => {
    const edited = restartProjection([run(1), routed], [{ runId: routed.id, type: "file_change" }]);
    expect(
      autoPrewalkRestartCommands({ run: routed, projection: edited, message }),
    ).toBeUndefined();
    const settled = { ...routed, status: "completed" } as const;
    expect(
      autoPrewalkRestartCommands({
        run: settled,
        projection: restartProjection([settled]),
        message,
      }),
    ).toBeUndefined();
    expect(
      autoPrewalkRestartCommands({
        run: routed,
        projection: restartProjection([routed, run(3, { status: "queued" })]),
        message,
      }),
    ).toBeUndefined();
    const suggestOnly = { ...routed, prewalkSuggested: { probability: 0.8 } };
    expect(
      autoPrewalkRestartCommands({
        run: suggestOnly,
        projection: restartProjection([suggestOnly]),
        message,
      }),
    ).toBeUndefined();
  });
});
