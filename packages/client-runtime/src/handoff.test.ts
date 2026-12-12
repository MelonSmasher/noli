import {
  ContextHandoffId,
  MessageId,
  ProviderDriverKind,
  ProviderInstanceId,
  RunId,
  type OrchestrationV2ThreadProjection,
  type ServerProvider,
} from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";
import {
  accountSwitchedRunIds,
  composerRunAccountLabel,
  resolveModelSwitchChange,
  resolvePendingHandoff,
  type HandoffTimelineRun,
  type TimelineSourceRun,
} from "./handoff.ts";

const from = ProviderInstanceId.make("codex_personal");
const to = ProviderInstanceId.make("claudeAgent");
const run = (
  id: string,
  ordinal: number,
  instanceId: ProviderInstanceId,
  model: string,
): HandoffTimelineRun => ({
  id: RunId.make(id),
  ordinal,
  userMessageId: MessageId.make(`${id}-prompt`),
  providerInstanceId: instanceId,
  modelSelection: { instanceId, model },
});

const projection = {
  runs: [
    {
      ...run("source", 1, from, "source"),
      status: "completed",
      contextHandoffId: null,
      startedAt: "2026-10-11T00:00:00Z",
    },
  ],
  visibleTurnItems: [{ item: { type: "user_message" } }],
} as unknown as OrchestrationV2ThreadProjection;

describe("pending context handoff", () => {
  it("appears on selection, updates the destination, and disappears on returning", () => {
    expect(resolvePendingHandoff(projection, { instanceId: to, model: "first" }, [])).toEqual({
      from: [{ instanceId: from, model: "source" }],
      to: { instanceId: to, model: "first" },
    });
    expect(
      resolvePendingHandoff(projection, { instanceId: to, model: "second" }, [])?.to.model,
    ).toBe("second");
    expect(resolvePendingHandoff(projection, { instanceId: from, model: "source" }, [])).toBeNull();
    expect(resolvePendingHandoff(projection, { instanceId: from, model: "other" }, [])).toBeNull();
  });

  it("is none for a fresh session until its run starts", () => {
    const selection = { instanceId: to, model: "first" };
    // Armed by /clear, before the send.
    expect(resolvePendingHandoff(projection, selection, [], true)).toBeNull();
    const fresh = {
      ...run("fresh", 2, to, "first"),
      status: "starting",
      contextHandoffId: null,
      startedAt: null,
      freshContext: true,
    };
    const sent = {
      ...projection,
      runs: [...projection.runs, fresh],
    } as unknown as typeof projection;
    expect(resolvePendingHandoff(sent, selection, [])).toBeNull();
    // Cancelled before it started, it sent nothing, so the old conversation is still handed off.
    const cancelled = {
      ...projection,
      runs: [...projection.runs, { ...fresh, status: "cancelled" }],
    } as unknown as typeof projection;
    expect(resolvePendingHandoff(cancelled, selection, [])?.from).toEqual([
      { instanceId: from, model: "source" },
    ]);
    // A scheduled task's fresh run leaves the thread's conversation to hand off.
    const scheduled = {
      runs: sent.runs,
      visibleTurnItems: [
        ...projection.visibleTurnItems,
        { item: { type: "user_message", runId: fresh.id, scheduledTaskId: "task" } },
      ],
    } as unknown as typeof projection;
    expect(resolvePendingHandoff(scheduled, selection, [])?.from).toEqual([
      { instanceId: from, model: "source" },
    ]);
    // Once it starts, a switch away from it hands its conversation off as usual.
    const started = {
      ...projection,
      runs: [...projection.runs, { ...fresh, startedAt: "2026-10-11T00:01:00Z" }],
    } as unknown as typeof projection;
    expect(resolvePendingHandoff(started, { instanceId: from, model: "source" }, [])?.from).toEqual(
      [{ instanceId: to, model: "first" }],
    );
  });
});

describe("model switch change", () => {
  const selection = (model: string, options?: Record<string, string>) => ({
    instanceId: from,
    model,
    ...(options === undefined
      ? {}
      : { options: Object.entries(options).map(([id, value]) => ({ id, value })) }),
  });
  const providers = [
    {
      instanceId: from,
      models: ["gpt", "mini"].map((slug) => ({
        slug,
        capabilities: {
          optionDescriptors: [
            { id: "serviceTier", type: "select", options: [{ id: "fast", label: "Fast" }] },
            {
              id: "thought_level",
              type: "select",
              role: "reasoning",
              options: [
                { id: "medium", label: "Medium", isDefault: true },
                { id: "high", label: "High" },
              ],
            },
          ],
        },
      })),
    },
  ] as unknown as ServerProvider[];

  it("shows only what changed, reading an unset effort as the default", () => {
    expect(
      resolveModelSwitchChange(
        { from: selection("gpt"), to: selection("gpt", { thought_level: "high" }) },
        providers,
      ),
    ).toEqual({ modelChanged: false, effort: { from: "Medium", to: "High" } });
    expect(
      resolveModelSwitchChange({ from: selection("gpt"), to: selection("mini") }, providers),
    ).toEqual({ modelChanged: true, effort: null });
  });

  it("labels the default variant sentinel when the catalog lacks the model", () => {
    expect(
      resolveModelSwitchChange(
        {
          from: selection("retired", { variant: "noli:default" }),
          to: selection("retired", { variant: "high" }),
        },
        providers,
      ),
    ).toEqual({ modelChanged: false, effort: { from: "Default", to: "high" } });
  });
});

const accountA = ProviderInstanceId.make("account-00000000-0000-4000-8000-00000000000a");
const accountB = ProviderInstanceId.make("account-00000000-0000-4000-8000-00000000000b");
const claudeAccount = ProviderInstanceId.make("account-00000000-0000-4000-8000-00000000000c");

describe("account switches", () => {
  const sourceRun = (
    id: string,
    ordinal: number,
    instanceId: ProviderInstanceId,
    fields: Partial<TimelineSourceRun> = {},
  ): TimelineSourceRun => ({
    ...run(id, ordinal, instanceId, "gpt"),
    status: "completed",
    contextHandoffId: null,
    ...fields,
  });

  it("marks a run on another account than the previous run, not a model change", () => {
    expect(
      accountSwitchedRunIds([
        sourceRun("first", 1, accountA),
        sourceRun("model", 2, accountA, {
          modelSelection: { instanceId: accountA, model: "mini" },
        }),
        sourceRun("moved", 3, accountB),
        sourceRun("stayed", 4, accountB),
      ]),
    ).toEqual(new Set([RunId.make("moved")]));
  });

  it("measures from the last run that was not undone or still queued", () => {
    expect(
      accountSwitchedRunIds([
        sourceRun("first", 1, accountA),
        sourceRun("undone", 2, accountB, { status: "rolled_back" }),
        sourceRun("waiting", 4, accountB, { status: "queued" }),
        sourceRun("after", 3, accountA),
      ]),
    ).toEqual(new Set());
  });

  it("leaves a fallback and a context handoff to their own rows", () => {
    expect(
      accountSwitchedRunIds([
        sourceRun("failed", 1, accountA, { status: "failed" }),
        sourceRun("fallback", 2, accountB, {
          fallback: {
            ofRunId: RunId.make("failed"),
            reason: "usage_limit",
            step: "account",
            count: 1,
            to: { instanceId: accountB, model: "gpt" },
          },
        }),
        sourceRun("handoff", 3, claudeAccount, {
          contextHandoffId: ContextHandoffId.make("handoff"),
        }),
      ]),
    ).toEqual(new Set());
  });
});

describe("composer run account", () => {
  const anyCodexAccount = ProviderInstanceId.make("codex");
  const provider = (instanceId: ProviderInstanceId, driver: string, displayName: string) => ({
    instanceId,
    driver: ProviderDriverKind.make(driver),
    displayName,
  });
  const oneAccount = [
    provider(anyCodexAccount, "codex", "Any Codex account"),
    provider(accountA, "codex", "Work"),
    provider(claudeAccount, "claudeAgent", "Claude"),
  ];
  const twoAccounts = [...oneAccount, provider(accountB, "codex", "Personal")];

  it("names the account on Any account, or when the harness has several", () => {
    expect(
      composerRunAccountLabel({
        selectedInstanceId: anyCodexAccount,
        runInstanceId: accountA,
        providers: oneAccount,
      }),
    ).toBe("Work");
    expect(
      composerRunAccountLabel({
        selectedInstanceId: accountB,
        runInstanceId: accountA,
        providers: twoAccounts,
      }),
    ).toBe("Work");
  });

  it("hides with one account, before a run, or for another harness's run", () => {
    expect(
      composerRunAccountLabel({
        selectedInstanceId: accountA,
        runInstanceId: accountA,
        providers: oneAccount,
      }),
    ).toBeNull();
    expect(
      composerRunAccountLabel({
        selectedInstanceId: anyCodexAccount,
        runInstanceId: null,
        providers: twoAccounts,
      }),
    ).toBeNull();
    expect(
      composerRunAccountLabel({
        selectedInstanceId: anyCodexAccount,
        runInstanceId: claudeAccount,
        providers: twoAccounts,
      }),
    ).toBeNull();
  });
});
