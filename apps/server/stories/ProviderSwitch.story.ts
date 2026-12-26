import { assert, describe, it } from "@effect/vitest";
import {
  ChatAttachmentId,
  ChatFileAttachment,
  ProviderDriverKind,
  ProviderInstanceId,
  ScheduledTaskId,
  type ThreadId,
} from "@noli/contracts";
import { Provider, Story, Thread } from "../testkit/story/Story.ts";
import * as ProviderAdapter from "@noli/provider-core/server/ProviderAdapter";
import * as Effect from "effect/Effect";

describe("Spec: Provider Switch & Context Handoff", () => {
  const codexModel = {
    instanceId: ProviderInstanceId.make("codex"),
    model: "gpt-5.4",
  };
  const claudeModel = {
    instanceId: ProviderInstanceId.make("claude"),
    model: "claude-sonnet-4-6",
  };

  const story = Story.make({
    name: "provider-switch",
    defaultModel: codexModel,
    providers: {
      codex: { driver: "codex" },
      claude: { driver: "claudeAgent" },
    },
  });
  const { codex, claude } = story.providers;

  it.effect("keeps the scheduled question through a refused reply until acceptance", () => {
    const t = Thread.ref("scheduled-question");
    return story(
      Story.runningTurn(t, "Check the draft"),
      Story.emit(Provider.assistantMessage(t, "Should I publish the draft?")),
      Story.emit(Provider.turnCompleted(t)),
      Story.when(
        Thread.send(t, "Check the build", {
          freshContext: true,
          scheduledTaskId: ScheduledTaskId.make("task:build"),
        }),
      ),
      Story.turnStarts(t, /Check the build/),
      Story.emit(Provider.assistantMessage(t, "Should I retry the build?")),
      Story.emit(Provider.turnCompleted(t)),
      Story.when(Thread.send(t, "yes")),
      Story.call(codex.startTurn, {
        threadId: t,
        text: /Should I retry the build\?[\s\S]*User message:\nyes$/,
      }),
      Story.fail(
        codex.startTurn,
        Provider.startError("rate limit exceeded", { refusedBeforePrompt: true }),
      ),
      Story.runs(t, ["completed", "completed", "failed"]),
      Story.when(Thread.send(t, "yes")),
      Story.turnStarts(t, /Should I retry the build\?[\s\S]*yes$/),
      Story.emit(Provider.assistantMessage(t, "Which action do you mean?")),
      Story.emit(Provider.turnCompleted(t)),
      Story.when(Thread.send(t, "Retry the build")),
      Story.turnStarts(t, "Retry the build"),
      Story.emit(Provider.turnCompleted(t)),
      Story.projection(t, ({ runs }) => {
        assert.notEqual(runs[0]?.providerThreadId, runs[1]?.providerThreadId);
        assert.equal(runs[0]?.providerThreadId, runs[2]?.providerThreadId);
        assert.equal(runs[0]?.providerThreadId, runs[3]?.providerThreadId);
        assert.equal(runs[0]?.providerThreadId, runs[4]?.providerThreadId);
      }),
    );
  });

  it.effect("hands conversation context to the new provider and back again across switches", () => {
    const t1 = Thread.ref("round-trip-switch");
    return story(
      Story.runningTurn(t1, "investigate memory leak"),
      Story.emit(Provider.assistantMessage(t1, "Found leak in cache.ts")),
      Story.emit(Provider.turnCompleted(t1)),

      // Switch Codex -> Claude: old Codex thread unloads, Claude receives the Codex handoff context.
      Story.when(Thread.switchProvider(t1, claudeModel)),
      Story.when(Thread.send(t1, "patch cache.ts")),
      Story.call(codex.unloadThread, { threadId: t1 }),
      Story.succeed(codex.unloadThread),
      Story.turnStarts(t1, /Found leak in cache\.ts[\s\S]*patch cache\.ts/, {
        provider: claude,
        model: "claude-sonnet-4-6",
      }),
      Story.emit(Provider.assistantMessage(t1, "Patched cache.ts cleanly")),
      Story.emit(Provider.turnCompleted(t1)),

      // Switch Claude -> Codex: Claude unloads, Codex receives Claude's summary.
      Story.when(Thread.switchProvider(t1, codexModel)),
      Story.when(Thread.send(t1, "verify patch")),
      Story.call(claude.unloadThread, { threadId: t1 }),
      Story.succeed(claude.unloadThread),
      Story.turnStarts(t1, /Patched cache\.ts cleanly[\s\S]*verify patch/, {
        provider: codex,
        model: "gpt-5.4",
      }),
      Story.emit(Provider.turnCompleted(t1)),
      Story.runs(t1, ["completed", "completed", "completed"]),
    );
  });

  it.effect(
    "finishes earlier queued turns on the current provider before handing context to a switched queued turn",
    () => {
      const t1 = Thread.ref("queued-before-switch");
      return story(
        Story.runningTurn(t1, "codex turn 1"),
        Story.when(Thread.queue(t1, "codex turn 2")),
        Story.when(Thread.queue(t1, "claude turn 3", { modelSelection: claudeModel })),
        Story.runs(t1, ["running", "queued", "queued"]),

        // Turn 1 completes -> turn 2 still runs on Codex first.
        Story.emit(Provider.assistantMessage(t1, "codex answer 1")),
        Story.emit(Provider.turnCompleted(t1)),
        Story.turnStarts(t1, "codex turn 2", { provider: codex }),
        Story.emit(Provider.assistantMessage(t1, "codex answer 2")),
        Story.emit(Provider.turnCompleted(t1)),

        // Only after Codex finishes both turns does Codex unload and hand full context to Claude.
        Story.call(codex.unloadThread, { threadId: t1 }),
        Story.succeed(codex.unloadThread),
        Story.turnStarts(t1, /codex answer 2[\s\S]*claude turn 3/, {
          provider: claude,
          model: "claude-sonnet-4-6",
        }),
        Story.emit(Provider.turnCompleted(t1)),
        Story.runs(t1, ["completed", "completed", "completed"]),
      );
    },
  );

  describe("moves while the old session still runs background work", () => {
    const perThread = { sessions: { supportsMultipleProviderThreadsPerSession: false } } as const;
    const moving = Story.make({
      name: "provider-switch-busy-session",
      defaultModel: claudeModel,
      providers: {
        claude: {
          driver: "claudeAgent",
          continuationKey: "claude:shared-home",
          capabilities: perThread,
          backgroundTasksEndWithProcess: true,
          hasPendingBackgroundWork: Effect.succeed(true),
        },
        claudeWork: {
          driver: "claudeAgent",
          continuationKey: "claude:shared-home",
          capabilities: perThread,
        },
        codex: { driver: "codex" },
      },
    });
    const workModel = { ...claudeModel, instanceId: ProviderInstanceId.make("claudeWork") };
    const busyTurn = (threadId: ThreadId) => [
      Story.runningTurn(threadId, "build and watch"),
      Story.emit(
        Provider.backgroundTasks(threadId, [
          { taskId: "build", kind: "command", description: "npm run build", awaited: true },
          { taskId: "deploy", kind: "monitor", description: "watch the deploy" },
          {
            taskId: "review",
            kind: "background_task",
            description: "Review the diff",
            finished: { outputFile: "/tmp/tasks/review.output" },
          },
        ]),
      ),
      Story.emit(Provider.turnCompleted(threadId)),
    ];
    const told =
      /moved to another account or model[\s\S]*shell: npm run build[\s\S]*monitor: watch the deploy[\s\S]*had ended by itself[\s\S]*Review the diff \(its output is in \/tmp\/tasks\/review\.output\)[\s\S]*go on/;
    const nothingListed = (threadId: ThreadId) =>
      Story.projection(threadId, (p) => {
        assert.deepEqual(
          p.providerThreads.flatMap((thread) => thread.pendingBackgroundTasks ?? []),
          [],
        );
        assert.equal(p.thread.activeProviderThreadId, p.runs.at(-1)?.providerThreadId);
      });

    it.effect.each([
      { name: "another account", model: workModel, provider: moving.providers.claudeWork },
      { name: "another provider", model: codexModel, provider: moving.providers.codex },
    ])("a send to $name starts at once and hears what it cut off", ({ model, provider }) => {
      const t1 = Thread.ref(`busy-send-${model.instanceId}`);
      return moving(
        ...busyTurn(t1),
        Story.when(Thread.send(t1, "go on", { modelSelection: model })),
        Story.turnStarts(t1, told, { provider }),
        nothingListed(t1),
        Story.emit(Provider.turnCompleted(t1)),
        // Told once.
        Story.when(Thread.send(t1, "next")),
        Story.turnStarts(t1, "next", { provider }),
        Story.emit(Provider.turnCompleted(t1)),
      );
    });

    it.effect("a queued message moves too, instead of holding the queue", () => {
      const t1 = Thread.ref("busy-queue");
      const [start, roster, end] = busyTurn(t1);
      return moving(
        start!,
        Story.when(Thread.queue(t1, "go on", { modelSelection: workModel })),
        roster!,
        end!,
        Story.turnStarts(t1, told, { provider: moving.providers.claudeWork }),
        nothingListed(t1),
        Story.emit(Provider.turnCompleted(t1)),
        Story.runs(t1, ["completed", "completed"]),
      );
    });

    it.effect("a pick alone ends nothing; the send that follows moves", () => {
      const t1 = Thread.ref("busy-pick");
      return moving(
        ...busyTurn(t1),
        Story.when(Thread.switchProvider(t1, workModel)),
        Story.projection(t1, (p) => {
          assert.equal(p.thread.modelSelection.instanceId, workModel.instanceId);
          assert.equal(p.providerThreads[0]?.pendingBackgroundTasks?.length, 3);
        }),
        Story.when(Thread.send(t1, "go on")),
        Story.turnStarts(t1, told, { provider: moving.providers.claudeWork }),
        Story.emit(Provider.turnCompleted(t1)),
      );
    });

    it.effect("a move whose first turn fails tells the turn after it", () => {
      const t1 = Thread.ref("busy-second-move");
      return moving(
        ...busyTurn(t1),
        Story.when(Thread.send(t1, "first try", { modelSelection: workModel })),
        Story.turnStarts(t1, /npm run build[\s\S]*first try/, {
          provider: moving.providers.claudeWork,
        }),
        Story.emit(Provider.turnFailed(t1, { message: "limit" })),
        // A side conversation neither hears of it nor counts as told.
        Story.when(
          Thread.send(t1, "nightly check", {
            freshContext: true,
            scheduledTaskId: ScheduledTaskId.make("task:nightly"),
            modelSelection: codexModel,
          }),
        ),
        Story.turnStarts(t1, /^(?![\s\S]*npm run build)[\s\S]*nightly check/, {
          provider: moving.providers.codex,
        }),
        Story.emit(Provider.turnCompleted(t1)),
        Story.when(Thread.send(t1, "go on", { modelSelection: codexModel })),
        Story.turnStarts(t1, told, { provider: moving.providers.codex }),
        Story.emit(Provider.turnCompleted(t1)),
      );
    });

    it.effect.each([
      { takes: true, name: "keeps its session, work and all" },
      { takes: false, name: "restarts when the process cannot take the account" },
    ])("a spent account's turn moves inside the process: $name", ({ takes }) => {
      const t1 = Thread.ref(`busy-spent-${takes}`);
      const agent = Thread.ref(`busy-spent-agent-${takes}`);
      const keeping = Story.make({
        name: `provider-switch-in-process-${takes}`,
        defaultModel: claudeModel,
        providers: {
          claude: {
            driver: "claudeAgent",
            continuationKey: "claude:shared-home",
            capabilities: perThread,
            backgroundTasksEndWithProcess: true,
            hasPendingBackgroundWork: Effect.succeed(true),
            takesAccount: Effect.succeed(takes),
          },
          claudeWork: {
            driver: "claudeAgent",
            continuationKey: "claude:shared-home",
            capabilities: perThread,
          },
        },
      });
      const [start, roster] = busyTurn(t1);
      let before: string | null | undefined;
      return keeping(
        start!,
        roster!,
        Story.emit(
          Provider.nativeChild(t1, { child: agent, status: "running", nativeTaskId: "agent" }),
        ),
        Story.emit(
          Provider.turnFailed(t1, {
            message: "Usage limit reached.",
            class: "usage_limit",
            reason: "usage_limit",
            childTurnsContinue: true,
          }),
        ),
        Story.projection(t1, (p) => {
          before = p.providerThreads[0]?.providerSessionId;
        }),
        Story.when(Thread.fallback(t1, { step: "account", selection: workModel })),
        Story.turnStarts(t1, takes ? "build and watch" : /npm run build[\s\S]*build and watch/, {
          provider: keeping.providers.claudeWork,
        }),
        Story.projection(t1, (p) => {
          const [thread] = p.providerThreads;
          assert.equal(p.providerThreads.length, 1);
          assert.equal(thread?.providerInstanceId, workModel.instanceId);
          assert.equal(p.runs.at(-1)?.providerInstanceId, workModel.instanceId);
          assert.equal(thread?.pendingBackgroundTasks?.length ?? 0, takes ? 3 : 0);
          assert.equal(thread?.providerSessionId, before);
          const live = p.providerSessions.filter((session) => session.status !== "stopped");
          assert.deepEqual(
            live.map((session) => [session.id, session.providerInstanceId]),
            [[before, workModel.instanceId]],
          );
        }),
        Story.emit(Provider.turnCompleted(t1)),
        Story.runs(t1, ["failed", "completed"]),
        // The agent it started before is still the user's to stop.
        ...(takes
          ? [
              Story.when(Thread.stopSubagent(t1, agent)),
              Story.call(keeping.providers.claudeWork.stopSubagent, { nativeTaskId: "agent" }),
              Story.succeed(keeping.providers.claudeWork.stopSubagent, undefined),
            ]
          : []),
      );
    });

    it.effect("a move Stop cancels ends the session it was to keep, and unlists it", () => {
      const t1 = Thread.ref("busy-spent-stopped");
      const keeping = Story.make({
        name: "provider-switch-in-process-stopped",
        defaultModel: claudeModel,
        providers: {
          claude: {
            driver: "claudeAgent",
            continuationKey: "claude:shared-home",
            capabilities: perThread,
            backgroundTasksEndWithProcess: true,
            hasPendingBackgroundWork: Effect.succeed(true),
            takesAccount: Effect.die("A cancelled move takes no account."),
          },
          claudeWork: {
            driver: "claudeAgent",
            continuationKey: "claude:shared-home",
            capabilities: perThread,
          },
        },
      });
      const [start, roster] = busyTurn(t1);
      return keeping(
        start!,
        roster!,
        Story.emit(
          Provider.turnFailed(t1, {
            message: "Usage limit reached.",
            class: "usage_limit",
            reason: "usage_limit",
          }),
        ),
        // Holds the thread's effects, so Stop arrives before the move runs.
        Story.when(Thread.updateMetadata(t1, { title: "Renamed" })),
        Story.call(keeping.providers.claude.applyThreadTitle, { threadId: t1 }),
        Story.when(Thread.fallback(t1, { step: "account", selection: workModel })),
        Story.when(Thread.stop(t1)),
        Story.succeed(keeping.providers.claude.applyThreadTitle),
        Story.projection(t1, (p) => {
          assert.deepEqual(
            p.providerSessions.filter((session) => session.status !== "stopped"),
            [],
          );
        }),
      );
    });

    const stillLoaded = new ProviderAdapter.ProviderAdapterProtocolError({
      driver: ProviderDriverKind.make("codex"),
      detail: "The thread is still loaded.",
    });

    it.effect("fails the turn when the old session cannot be confirmed gone", () => {
      const t1 = Thread.ref("unconfirmed-release");
      return story(
        Story.runningTurn(t1, "codex turn"),
        Story.emit(Provider.turnCompleted(t1)),
        Story.when(Thread.send(t1, "go on", { modelSelection: claudeModel })),
        Story.call(codex.unloadThread, { threadId: t1 }),
        Story.runs(t1, ["completed", "starting"]),
        Story.fail(codex.unloadThread, stillLoaded),
        // Claude never starts beside it.
        Story.runs(t1, ["completed", "failed"]),
      );
    });

    it.effect("still ends the old session when Stop cancels the move first", () => {
      const t1 = Thread.ref("abandoned-move");
      return story(
        Story.runningTurn(t1, "codex turn"),
        Story.emit(Provider.turnCompleted(t1)),
        // Holds the thread's effects, so Stop arrives before the release runs.
        Story.when(Thread.updateMetadata(t1, { title: "Renamed" })),
        Story.call(codex.applyThreadTitle, { threadId: t1 }),
        Story.when(Thread.send(t1, "go on", { modelSelection: claudeModel })),
        Story.when(Thread.stop(t1)),
        Story.succeed(codex.applyThreadTitle),
        Story.call(codex.unloadThread, { threadId: t1 }),
        // It failing holds up nothing that comes later.
        Story.fail(codex.unloadThread, stillLoaded),
        Story.when(Thread.send(t1, "go on after all", { modelSelection: claudeModel })),
        Story.turnStarts(t1, /go on after all/, { provider: claude }),
        Story.emit(Provider.turnCompleted(t1)),
      );
    });

    it.effect("a fresh session never hears of the work it replaced", () => {
      const t1 = Thread.ref("busy-fresh");
      return moving(
        ...busyTurn(t1),
        Story.when(Thread.send(t1, "clean slate", { freshContext: true })),
        Story.turnStarts(t1, "clean slate", { provider: moving.providers.claude }),
        nothingListed(t1),
        Story.emit(Provider.turnCompleted(t1)),
      );
    });
  });

  it.effect(
    "changes the runtime mode during a run when only another provider's idle session detaches",
    () => {
      let claudeBusy = true;
      const fixedModeClaude = Story.make({
        name: "provider-switch-fixed-mode-claude",
        defaultModel: claudeModel,
        providers: {
          claude: {
            driver: "claudeAgent",
            capabilities: {
              sessions: {
                supportsRuntimeModeSwitchInSession: false,
                supportsMultipleProviderThreadsPerSession: false,
              },
            },
            hasPendingBackgroundWork: Effect.sync(() => claudeBusy),
          },
          codex: { driver: "codex" },
        },
      });
      const t1 = Thread.ref("runtime-mode-other-session");
      return fixedModeClaude(
        Story.runningTurn(t1, "claude turn 1"),
        Story.emit(Provider.turnCompleted(t1)),
        // A scheduled fresh run leaves Claude's session bound while its background work goes on.
        Story.when(
          Thread.send(t1, "codex turn 2", {
            freshContext: true,
            scheduledTaskId: ScheduledTaskId.make("task:codex"),
            modelSelection: codexModel,
          }),
        ),
        Story.turnStarts(t1, /codex turn 2/, { provider: fixedModeClaude.providers.codex }),
        Story.projection(t1, () => {
          claudeBusy = false;
        }),
        Story.when(Thread.setRuntimeMode(t1, "approval-required")),
        Story.projection(t1, (p) => assert.equal(p.thread.runtimeMode, "approval-required")),
        Story.emit(Provider.turnCompleted(t1)),
        Story.runs(t1, ["completed", "completed"]),
      );
    },
  );

  it.effect(
    "starts a clean context boundary on freshContext and never leaks earlier runs to a later provider",
    () => {
      const t1 = Thread.ref("fresh-context-boundary");
      return story(
        Story.runningTurn(t1, "secret earlier turn"),
        Story.emit(Provider.assistantMessage(t1, "TOP_SECRET_EARLIER_CONTEXT")),
        Story.emit(Provider.turnCompleted(t1)),

        // Fresh context starts a clean boundary on Codex.
        Story.when(Thread.send(t1, "clean slate task", { freshContext: true })),
        Story.turnStarts(t1, "clean slate task", { provider: codex }),
        Story.emit(Provider.assistantMessage(t1, "Fresh answer only")),
        Story.emit(Provider.turnCompleted(t1)),

        // Switching to Claude after freshContext unloads both Codex threads and hands only post-boundary context.
        Story.when(Thread.switchProvider(t1, claudeModel)),
        Story.when(Thread.send(t1, "continue after fresh")),
        Story.call(codex.unloadThread, { threadId: t1 }),
        Story.succeed(codex.unloadThread),
        Story.call(codex.unloadThread, { threadId: t1 }),
        Story.succeed(codex.unloadThread),
        Story.turnStarts(t1, /Fresh answer only[\s\S]*continue after fresh/, { provider: claude }),
        Story.emit(Provider.turnCompleted(t1)),
        Story.projection(t1, (p) => {
          const handoff = p.contextHandoffs.at(-1);
          assert.isDefined(handoff);
          assert.notInclude(handoff.summaryText, "TOP_SECRET_EARLIER_CONTEXT");
        }),
      );
    },
  );

  it.effect(
    "applies a same-provider model change on the next turn without unloading the thread",
    () => {
      const t1 = Thread.ref("same-provider-model-change");
      const nextCodexModel = {
        instanceId: ProviderInstanceId.make("codex"),
        model: "gpt-5.4-mini",
      };
      return story(
        Story.runningTurn(t1, "first"),
        Story.emit(Provider.turnCompleted(t1)),

        Story.when(Thread.setModel(t1, nextCodexModel)),
        Story.when(Thread.send(t1, "second on mini")),
        Story.turnStarts(t1, "second on mini", { provider: codex, model: "gpt-5.4-mini" }),
        Story.emit(Provider.turnCompleted(t1)),
        Story.runs(t1, ["completed", "completed"]),
      );
    },
  );
});

describe("Spec: Turn Lifecycle, Runtime Requests & Provider Switch", () => {
  const story = Story.make({
    name: "turn-lifecycle",
    providers: {
      codex: { driver: "codex" },
      claude: { driver: "claudeAgent" },
    },
  });
  const { codex, claude } = story.providers;

  it.effect("routes the next turn to the new provider after provider.switch", () => {
    const t1 = Thread.ref("provider-switch");
    const claudeModel = {
      instanceId: ProviderInstanceId.make("claude"),
      model: "claude-sonnet-4-6",
    };
    return story(
      Story.runningTurn(t1, "start on codex"),
      Story.emit(Provider.assistantMessage(t1, "Codex reply")),
      Story.emit(Provider.turnCompleted(t1)),
      Story.runs(t1, ["completed"]),

      // Switch thread to Claude: old Codex thread unloads, then the next turn routes to Claude.
      Story.when(Thread.switchProvider(t1, claudeModel)),
      Story.when(Thread.send(t1, "continue on claude")),
      Story.call(codex.unloadThread, { threadId: t1 }),
      Story.succeed(codex.unloadThread),

      // Specifically assert Claude (and NOT Codex) receives the new turn with handoff context.
      Story.turnStarts(t1, /continue on claude/, { provider: claude, model: "claude-sonnet-4-6" }),
      Story.emit(Provider.turnCompleted(t1)),
      Story.runs(t1, ["completed", "completed"]),
    );
  });
});

/**
 * High-consequence regression guards migrated from legacy ProviderSwitch & ThreadFork suites.
 */
describe("Regressions: Provider Switch & Fork Recovery", () => {
  const codexModel = {
    instanceId: ProviderInstanceId.make("codex"),
    model: "gpt-5.4",
  };
  const claudeModel = {
    instanceId: ProviderInstanceId.make("claude"),
    model: "claude-sonnet-4-6",
  };

  const story = Story.make({
    name: "provider-switch-fork-regressions",
    defaultModel: codexModel,
    providers: {
      codex: { driver: "codex" },
      claude: { driver: "claudeAgent" },
    },
  });
  const { codex, claude } = story.providers;

  it.effect(
    "[PR #40670] preserves handoff context on the next turn when the first switched turn fails",
    () => {
      const t1 = Thread.ref("failed-first-handoff");
      const screenshot = ChatFileAttachment.make({
        type: "file",
        id: ChatAttachmentId.make("screenshot-12345678-1234-1234-1234-123456789abc"),
        name: "xyz.txt",
        mimeType: "text/plain",
        sizeBytes: 1,
      });
      return story(
        Story.runningTurn(t1, "analyze bug"),
        Story.emit(Provider.assistantMessage(t1, "ROOT_CAUSE_XYZ")),
        Story.emit(Provider.turnCompleted(t1)),

        Story.when(Thread.switchProvider(t1, claudeModel)),
        Story.when(Thread.send(t1, "fix xyz", { attachments: [screenshot] })),
        Story.call(codex.unloadThread, { threadId: t1 }),
        Story.succeed(codex.unloadThread),

        // First Claude turn fails before the provider accepts the prompt.
        Story.call(claude.startTurn, { threadId: t1, text: /ROOT_CAUSE_XYZ[\s\S]*fix xyz/ }),
        Story.fail(
          claude.startTurn,
          Provider.startError("rate limit exceeded", { refusedBeforePrompt: true }),
        ),
        Story.runs(t1, ["completed", "failed"]),

        // A wake sends no prompt, so it leaves the context for the next one that does.
        Story.when(
          Thread.queue(t1, "Subagent finished", {
            createdBy: "agent",
            creationSource: "provider",
            notification: {
              source: { kind: "background_task" },
              outcome: "completed",
              summary: "Subagent finished",
            },
          }),
        ),
        Story.turnStarts(t1, /^(?![\s\S]*ROOT_CAUSE_XYZ)/, { provider: claude }),
        Story.emit(Provider.turnCompleted(t1)),

        // Retry on Claude still receives the Codex handoff context, and what the failed turn attached.
        Story.when(Thread.send(t1, "retry fix xyz")),
        Story.call(claude.startTurn, {
          threadId: t1,
          text: /ROOT_CAUSE_XYZ[\s\S]*retry fix xyz/,
          attachments: ["xyz.txt"],
        }),
        Story.succeed(claude.startTurn),
        Story.emit(Provider.turnRunning(t1)),
        Story.emit(Provider.turnCompleted(t1)),
        Story.runs(t1, ["completed", "failed", "completed", "completed"]),
      );
    },
  );

  it.effect(
    "[#22748] does not corrupt an active run when provider.switch is sent while a turn is running",
    () => {
      const t1 = Thread.ref("switch-while-running");
      return story(
        Story.runningTurn(t1, "still working on codex"),

        // Switching while a run is active is rejected rather than corrupting the live session.
        Story.when(Thread.switchProvider(t1, claudeModel)),
        Story.rejected("OrchestratorProviderSelectionBusyError"),

        Story.emit(Provider.turnCompleted(t1)),
        Story.runs(t1, ["completed"]),
      );
    },
  );

  it.effect(
    "[#58695] a provider another one compacted past starts a new session from the full handoff",
    () => {
      const t1 = Thread.ref("switch-back-after-compaction");
      return story(
        Story.runningTurn(t1, "read the big file"),
        Story.emit(Provider.assistantMessage(t1, "CODEX_FIRST_ANSWER")),
        Story.emit(Provider.turnCompleted(t1)),

        Story.when(Thread.switchProvider(t1, claudeModel)),
        Story.when(Thread.send(t1, "continue on claude")),
        Story.call(codex.unloadThread, { threadId: t1 }),
        Story.succeed(codex.unloadThread),
        Story.turnStarts(t1, /CODEX_FIRST_ANSWER[\s\S]*continue on claude/, { provider: claude }),
        Story.emit(
          Provider.turnItem(t1, {
            id: "compaction-claude",
            type: "compaction",
            driver: ProviderDriverKind.make("claudeAgent"),
            status: "completed",
          }),
        ),
        Story.emit(Provider.assistantMessage(t1, "CLAUDE_AFTER_COMPACTION")),
        Story.emit(Provider.turnCompleted(t1)),

        // Codex's own session still holds what Claude compacted away, so it is not resumed.
        Story.when(Thread.switchProvider(t1, codexModel)),
        Story.when(Thread.send(t1, "back on codex")),
        Story.call(claude.unloadThread, { threadId: t1 }),
        Story.succeed(claude.unloadThread),
        Story.turnStarts(
          t1,
          /CODEX_FIRST_ANSWER[\s\S]*CLAUDE_AFTER_COMPACTION[\s\S]*back on codex/,
          {
            provider: codex,
          },
        ),
        Story.emit(Provider.turnCompleted(t1)),
        Story.projection(t1, (p) => {
          const runs = p.runs.toSorted((left, right) => left.ordinal - right.ordinal);
          assert.notEqual(runs[2]?.providerThreadId, runs[0]?.providerThreadId);
          assert.equal(p.contextHandoffs.at(-1)?.strategy, "full_thread_summary");
        }),
      );
    },
  );

  it.effect(
    "[#58695] a compaction inside a fresh-session schedule run leaves the other provider's session resumable",
    () => {
      const t1 = Thread.ref("scheduled-compaction-switch-back");
      return story(
        Story.runningTurn(t1, "read the big file"),
        Story.emit(Provider.assistantMessage(t1, "CODEX_FIRST_ANSWER")),
        Story.emit(Provider.turnCompleted(t1)),

        Story.when(Thread.switchProvider(t1, claudeModel)),
        Story.when(Thread.send(t1, "continue on claude")),
        Story.call(codex.unloadThread, { threadId: t1 }),
        Story.succeed(codex.unloadThread),
        Story.turnStarts(t1, /CODEX_FIRST_ANSWER[\s\S]*continue on claude/, { provider: claude }),
        Story.emit(Provider.assistantMessage(t1, "CLAUDE_ANSWER")),
        Story.emit(Provider.turnCompleted(t1)),

        // The schedule's side conversation compacts; neither ordinary session did.
        Story.when(
          Thread.send(t1, "Check the build", {
            freshContext: true,
            scheduledTaskId: ScheduledTaskId.make("task:build"),
          }),
        ),
        Story.turnStarts(t1, /Check the build/, { provider: claude }),
        Story.emit(
          Provider.turnItem(t1, {
            id: "compaction-scheduled",
            type: "compaction",
            driver: ProviderDriverKind.make("claudeAgent"),
            status: "completed",
          }),
        ),
        Story.emit(Provider.turnCompleted(t1)),

        Story.when(Thread.switchProvider(t1, codexModel)),
        Story.when(Thread.send(t1, "back on codex")),
        Story.call(claude.unloadThread, { threadId: t1 }),
        Story.succeed(claude.unloadThread),
        Story.call(claude.unloadThread, { threadId: t1 }),
        Story.succeed(claude.unloadThread),
        Story.turnStarts(t1, /back on codex/, { provider: codex }),
        Story.emit(Provider.turnCompleted(t1)),
        Story.projection(t1, (p) => {
          const runs = p.runs.toSorted((left, right) => left.ordinal - right.ordinal);
          assert.equal(runs[3]?.providerThreadId, runs[0]?.providerThreadId);
        }),
      );
    },
  );

  it.effect(
    "[#58695] queued turns reserved before and after another provider's compaction share one new session",
    () => {
      const t1 = Thread.ref("queued-across-compaction");
      return story(
        Story.runningTurn(t1, "first on codex"),
        Story.emit(Provider.assistantMessage(t1, "CODEX_FIRST_ANSWER")),
        Story.emit(Provider.turnCompleted(t1)),

        Story.when(Thread.switchProvider(t1, claudeModel)),
        Story.when(Thread.send(t1, "long claude turn")),
        Story.call(codex.unloadThread, { threadId: t1 }),
        Story.succeed(codex.unloadThread),
        Story.turnStarts(t1, /long claude turn/, { provider: claude }),

        // Reserved on Codex's old session, then Claude compacts, then a second Codex turn queues.
        Story.when(Thread.queue(t1, "remember code 7319", { modelSelection: codexModel })),
        Story.emit(
          Provider.turnItem(t1, {
            id: "compaction-claude",
            type: "compaction",
            driver: ProviderDriverKind.make("claudeAgent"),
            status: "completed",
          }),
        ),
        Story.when(Thread.queue(t1, "what was the code", { modelSelection: codexModel })),
        Story.emit(Provider.assistantMessage(t1, "CLAUDE_AFTER_COMPACTION")),
        Story.emit(Provider.turnCompleted(t1)),

        Story.call(claude.unloadThread, { threadId: t1 }),
        Story.succeed(claude.unloadThread),
        Story.turnStarts(
          t1,
          /CODEX_FIRST_ANSWER[\s\S]*CLAUDE_AFTER_COMPACTION[\s\S]*remember code 7319/,
          {
            provider: codex,
          },
        ),
        Story.emit(Provider.turnCompleted(t1)),
        Story.turnStarts(t1, "what was the code", { provider: codex }),
        Story.emit(Provider.turnCompleted(t1)),
        Story.projection(t1, (p) => {
          const runs = p.runs.toSorted((left, right) => left.ordinal - right.ordinal);
          assert.notEqual(runs[2]?.providerThreadId, runs[0]?.providerThreadId);
          assert.equal(runs[3]?.providerThreadId, runs[2]?.providerThreadId);
          assert.lengthOf(
            p.contextHandoffs.filter((handoff) => handoff.targetRunId === runs[3]?.id),
            0,
          );
        }),
      );
    },
  );

  it.effect(
    "preserves inherited parent history and side-chat context across provider switches, parent rewinds, dropped prompts, forks, and /clear",
    () => {
      const parent = Thread.ref("side-chat-switch-parent");
      const side = Thread.ref("side-chat-switch-child");
      const promoted = Thread.ref("side-chat-switch-promoted");
      return story(
        Story.runningTurn(parent, "gather constraints"),
        Story.emit(Provider.assistantMessage(parent, "PARENT_DECISION_ALPHA")),
        Story.emit(Provider.turnCompleted(parent)),

        Story.when(Thread.send(parent, "second parent step")),
        Story.turnStarts(parent, "second parent step"),
        Story.emit(Provider.assistantMessage(parent, "PARENT_TURN_TWO")),
        Story.emit(Provider.turnCompleted(parent)),

        // Side chat forks natively on Codex and keeps parent rows out of its own timeline.
        Story.when(Thread.fork(parent, side, { sideChat: true })),
        Story.when(Thread.send(side, "check side detail")),
        Story.call(codex.forkThread, { threadId: side }),
        Story.succeed(codex.forkThread),
        Story.turnStarts(
          side,
          /You are in a side chat beside the main thread\.[\s\S]*check side detail/,
        ),
        Story.emit(Provider.assistantMessage(side, "SIDE_ANSWER_BETA")),
        Story.emit(Provider.turnCompleted(side)),
        Story.projection(side, (p) => {
          assert.isFalse(p.visibleTurnItems.some((row) => row.visibility === "inherited"));
        }),

        // Rewinding the parent after the side chat forked must not drop the inherited parent run.
        Story.when(Thread.rollback(parent, 1, { restoreFiles: false })),
        Story.call(codex.rollbackThread, { threadId: parent }),
        Story.succeed(codex.rollbackThread),

        // A scheduled fresh-session run must not act as a /clear boundary or block side-chat
        // handoff redelivery when the side chat later switches providers.
        Story.when(
          Thread.send(side, "scheduled side check", {
            freshContext: true,
            scheduledTaskId: ScheduledTaskId.make("task:side-check"),
          }),
        ),
        Story.turnStarts(side, /scheduled side check/),
        Story.emit(Provider.assistantMessage(side, "SCHEDULED_SIDE_OK")),
        Story.emit(Provider.turnCompleted(side)),

        // Switching the side chat to Claude defers side-chat framing across a leading slash command
        // and hands over parent history, side chat turns, and framing on the first real prompt.
        Story.when(Thread.switchProvider(side, claudeModel)),
        Story.when(Thread.send(side, "/status")),
        Story.call(codex.unloadThread, { threadId: side }),
        Story.succeed(codex.unloadThread),
        Story.call(codex.unloadThread, { threadId: side }),
        Story.succeed(codex.unloadThread),
        Story.turnStarts(side, "/status", { provider: claude }),
        Story.emit(Provider.turnCompleted(side)),
        Story.projection(side, (p) => {
          const manual = p.contextHandoffs.find((h) => h.strategy === "manual_context");
          assert.isDefined(manual);
          assert.isUndefined(manual!.delivery);
        }),

        Story.when(Thread.send(side, "follow up on claude")),
        Story.turnStarts(
          side,
          /PARENT_DECISION_ALPHA[\s\S]*PARENT_TURN_TWO[\s\S]*SIDE_ANSWER_BETA[\s\S]*You are in a side chat beside the main thread\.[\s\S]*follow up on claude/,
          { provider: claude },
        ),
        // Dropping the switched prompt restores the side-chat context as pending for the next turn.
        Story.emit(Provider.turnInterrupted(side, { promptDropped: true })),
        Story.projection(side, (p) => {
          const manual = p.contextHandoffs.find((h) => h.strategy === "manual_context");
          assert.isDefined(manual);
          assert.isUndefined(manual!.delivery);
        }),

        Story.when(Thread.send(side, "retry on claude")),
        Story.turnStarts(
          side,
          /PARENT_DECISION_ALPHA[\s\S]*PARENT_TURN_TWO[\s\S]*SIDE_ANSWER_BETA[\s\S]*You are in a side chat beside the main thread\.[\s\S]*retry on claude/,
          { provider: claude },
        ),
        Story.emit(Provider.turnCompleted(side)),

        // Forking the side chat into a regular thread on another provider also keeps parent history.
        Story.when(Thread.fork(side, promoted, { title: "Promoted side chat" })),
        Story.when(Thread.switchProvider(promoted, codexModel)),
        Story.when(Thread.send(promoted, "continue as main thread")),
        Story.turnStarts(
          promoted,
          /PARENT_DECISION_ALPHA[\s\S]*PARENT_TURN_TWO[\s\S]*SIDE_ANSWER_BETA[\s\S]*continue as main thread/,
          { provider: codex },
        ),
        Story.emit(Provider.turnCompleted(promoted)),

        // /clear retires the active side-chat handoff so fresh context starts cleanly.
        Story.when(Thread.send(side, "fresh start", { freshContext: true })),
        Story.turnStarts(side, "fresh start", { provider: claude }),
        Story.emit(Provider.turnCompleted(side)),
        Story.projection(side, (p) => {
          const manual = p.contextHandoffs.find((h) => h.strategy === "manual_context");
          assert.equal(manual?.status, "superseded");
        }),
      );
    },
  );

  it.effect(
    "preserves inherited parent history when a natively forked side chat rewinds all local turns before switching providers",
    () => {
      const parent = Thread.ref("side-chat-rewind-switch-parent");
      const side = Thread.ref("side-chat-rewind-switch-child");
      return story(
        Story.runningTurn(parent, "gather constraints"),
        Story.emit(Provider.assistantMessage(parent, "PARENT_DECISION_ALPHA")),
        Story.emit(Provider.turnCompleted(parent)),

        Story.when(Thread.fork(parent, side, { sideChat: true })),
        Story.when(Thread.send(side, "first side question")),
        Story.call(codex.forkThread, { threadId: side }),
        Story.succeed(codex.forkThread),
        Story.turnStarts(
          side,
          /You are in a side chat beside the main thread\.[\s\S]*first side question/,
        ),
        Story.emit(Provider.assistantMessage(side, "SIDE_ANSWER_ROLLED_BACK")),
        Story.emit(Provider.turnCompleted(side)),

        // Rewinding the first side-chat message leaves zero non-rolled-back local runs.
        Story.when(Thread.rollback(side, 0, { restoreFiles: false })),
        Story.call(codex.rollbackThread, { threadId: side }),
        Story.succeed(codex.rollbackThread),

        // Switching providers before re-sending must still hand over parent history and side-chat
        // framing without replaying the rolled-back local turn.
        Story.when(Thread.switchProvider(side, claudeModel)),
        Story.when(Thread.send(side, "edited first question on claude")),
        Story.call(codex.unloadThread, { threadId: side }),
        Story.succeed(codex.unloadThread),
        Story.turnStarts(
          side,
          /^(?![\s\S]*SIDE_ANSWER_ROLLED_BACK)[\s\S]*PARENT_DECISION_ALPHA[\s\S]*You are in a side chat beside the main thread\.[\s\S]*edited first question on claude/,
          { provider: claude },
        ),
        Story.emit(Provider.turnCompleted(side)),
      );
    },
  );

  it.effect(
    "preserves inherited parent history when a queued explicit-model provider switch starts after rewinding all local side-chat turns",
    () => {
      const parent = Thread.ref("side-chat-queued-rewind-parent");
      const side = Thread.ref("side-chat-queued-rewind-child");
      return story(
        Story.runningTurn(parent, "gather constraints"),
        Story.emit(Provider.assistantMessage(parent, "PARENT_DECISION_ALPHA")),
        Story.emit(Provider.turnCompleted(parent)),

        Story.when(Thread.fork(parent, side, { sideChat: true })),
        Story.when(Thread.send(side, "first side question")),
        Story.call(codex.forkThread, { threadId: side }),
        Story.succeed(codex.forkThread),
        Story.turnStarts(
          side,
          /You are in a side chat beside the main thread\.[\s\S]*first side question/,
        ),

        // Queue a follow-up with an explicit Claude model selection while Codex is still running.
        Story.when(
          Thread.queue(side, "queued explicit claude question", { modelSelection: claudeModel }),
        ),

        // Stop Codex (holding the queue) and rewind all local turns, leaving the explicit-model
        // queued run intact.
        Story.when(Thread.stop(side)),
        Story.call(codex.interruptTurn, { threadId: side }),
        Story.succeed(codex.interruptTurn),
        Story.emit(Provider.turnInterrupted(side)),
        Story.when(Thread.rollback(side, 0, { restoreFiles: false })),
        Story.call(codex.rollbackThread, { threadId: side }),
        Story.succeed(codex.rollbackThread),

        // Starting the held explicit-model queued run must still hand over inherited parent history
        // and side-chat framing.
        Story.when(Thread.startQueued(side)),
        Story.call(codex.unloadThread, { threadId: side }),
        Story.succeed(codex.unloadThread),
        Story.turnStarts(
          side,
          /PARENT_DECISION_ALPHA[\s\S]*You are in a side chat beside the main thread\.[\s\S]*queued explicit claude question/,
          { provider: claude },
        ),
        Story.emit(Provider.turnCompleted(side)),
      );
    },
  );
});
