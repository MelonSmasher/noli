// oxlint-disable effecttsgo/node-builtin-import -- request and item IDs are random UUIDs.
import {
  CommandId,
  DockerApprovalUnavailable,
  NodeId,
  RuntimeRequestId,
  TurnItemId,
  type DockerApprovalAnswer,
  type DockerApprovalDetail,
  type DockerPolicy,
  type DockerPolicyRule,
  type OrchestrationV2DomainEvent,
  type OrchestrationV2ExecutionNode,
  type OrchestrationV2RuntimeRequest,
  type OrchestrationV2TurnItem,
  type ProjectId,
  type ProviderApprovalDecision,
  type RunId,
  type ThreadId,
} from "@noli/contracts";
import * as IdAllocator from "@noli/provider-core/server/IdAllocator";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as SqlClient from "effect/sql/SqlClient";
import * as NodeCrypto from "node:crypto";

import * as EventSink from "../orchestration-v2/EventSink.ts";
import * as ProjectionStore from "../orchestration-v2/ProjectionStore.ts";
import * as ServerSettings from "../serverSettings.ts";

/** A row whose caller stopped waiting stays open this long; so does a late Allow once. */
export const DOCKER_APPROVAL_OPEN_MS = 10 * 60 * 1000;
/** The same refusal notice is written to a thread at most once in this window. */
const NOTICE_REPEAT_MS = 60 * 1000;

export const DOCKER_APPROVAL_WAITING =
  "Noli: waiting for the person's answer in the thread; run the command again after they answer.";

/** What Always for this project writes into the project's `dockerPolicy` entry. */
export type DockerProjectAllowance =
  | {
      readonly kind: "rules";
      readonly rules: ReadonlyArray<DockerPolicyRule>;
      /** Resolved bind sources, added to `allowedBindRoots` instead of allowing every bind. */
      readonly bindRoots: ReadonlyArray<string>;
    }
  | { readonly kind: "codex" };

/**
 * What an answer other than Allow once records. `access`: Allow for this thread runs `grant`,
 * which reads what to give access to when it runs (the stack as it is at answer time);
 * `covered` says whether the thread now has access to everything the row asks about.
 */
export type DockerApprovalAllowance =
  | DockerProjectAllowance
  | {
      readonly kind: "access";
      readonly grant: Effect.Effect<void>;
      readonly covered: Effect.Effect<boolean>;
    }
  | { readonly kind: "none" };

export interface DockerAskInput {
  readonly threadId: ThreadId;
  readonly projectId: ProjectId;
  readonly detail: Omit<DockerApprovalDetail, "answers" | "source">;
  /** Identifies "the same request again": the call and its body. */
  readonly key: string;
  /** The exceptions it needs, compared when a late Allow once is used. */
  readonly needs: ReadonlyArray<string>;
  readonly allowance: DockerApprovalAllowance;
  /** The answers it takes; a rule's three when not given. */
  readonly answers?: ReadonlyArray<DockerApprovalAnswer>;
  /** The row's question, when the rule's wording doesn't fit (access to yours). */
  readonly prompt?: string;
  /** What a Decline answers the caller, when the rule's wording doesn't fit. */
  readonly declined?: string;
}

export type DockerAskResult =
  | {
      readonly kind: "allowed";
      readonly answer: "allowOnce" | "allowProject" | "allowThread" | "late";
    }
  | { readonly kind: "refused"; readonly message: string };

export class DockerApprovals extends Context.Service<
  DockerApprovals,
  {
    /**
     * Holds a call on a thread's Docker socket while the thread asks. Interrupting it (the client
     * went away) leaves the row open for ten minutes: the same request again is refused at once
     * with no new row, and a late Allow once lets the next identical request through once.
     */
    readonly ask: (input: DockerAskInput) => Effect.Effect<DockerAskResult>;
    /**
     * Codex asking to run a Docker command outside its sandbox. Interrupting it (the turn ended)
     * closes the row.
     */
    readonly askCodex: (input: {
      readonly threadId: ThreadId;
      readonly projectId: ProjectId;
      readonly command: string;
      /** The turn's run: interrupting it closes the row, as it does Codex's own approvals. */
      readonly runId: RunId | null;
    }) => Effect.Effect<"accept" | "decline">;
    readonly answer: (input: {
      readonly threadId: ThreadId;
      readonly requestId: RuntimeRequestId;
      readonly answer: DockerApprovalAnswer;
    }) => Effect.Effect<void, DockerApprovalUnavailable>;
    /** The thread's socket closed: every row it holds closes as cancelled. */
    readonly closeThread: (threadId: ThreadId) => Effect.Effect<void>;
    /** A refused Docker request, shown in the thread; repeats are dropped for a minute. */
    readonly notice: (threadId: ThreadId, message: string) => Effect.Effect<void>;
  }
>()("noli/docker/DockerApprovals") {}

type Answer = DockerApprovalAnswer | "cancelled";

interface Held {
  readonly requestId: RuntimeRequestId;
  readonly threadId: ThreadId;
  readonly projectId: ProjectId;
  readonly key: string;
  readonly needs: ReadonlyArray<string>;
  readonly allowance: DockerApprovalAllowance;
  readonly answers: ReadonlyArray<DockerApprovalAnswer>;
  readonly operation: string;
  readonly answered: Deferred.Deferred<Answer>;
  /** waiting: its caller waits; gone: the caller left, the row is open; late: Allow once came late. */
  state: "waiting" | "gone" | "late";
  /** Set once the caller left: when the row (or the late Allow once) lapses. */
  expiresAtMs: number | null;
}

const DECISIONS: Record<DockerApprovalAnswer, ProviderApprovalDecision> = {
  allowOnce: "accept",
  allowProject: "acceptAlways",
  allowThread: "acceptForSession",
  decline: "decline",
};

const RULE_ANSWERS: ReadonlyArray<DockerApprovalAnswer> = ["allowOnce", "allowProject", "decline"];

/** The project's policy with an Always for this project applied. */
export function withProjectAllowance(
  policy: DockerPolicy,
  projectId: ProjectId,
  allowance: DockerProjectAllowance,
): DockerPolicy {
  const current = policy.projects[projectId] ?? {
    rules: {},
    allowedBindRoots: [],
    agentProjectScope: false,
    codexDockerApprovals: false,
  };
  const next =
    allowance.kind === "codex"
      ? { ...current, codexDockerApprovals: true }
      : {
          ...current,
          rules: {
            ...current.rules,
            ...Object.fromEntries(
              allowance.rules
                .filter((rule) => rule !== "bindMounts")
                .map((rule) => [rule, "allow" as const]),
            ),
          },
          allowedBindRoots: [...new Set([...current.allowedBindRoots, ...allowance.bindRoots])],
        };
  return { ...policy, projects: { ...policy.projects, [projectId]: next } };
}

/** The question the row asks, in the words the proxy uses for its refusals. */
export function dockerApprovalPrompt(detail: Pick<DockerApprovalDetail, "operation" | "breaks">) {
  const operation = detail.operation.charAt(0).toUpperCase() + detail.operation.slice(1);
  const breaks =
    detail.breaks.length <= 1
      ? (detail.breaks[0] ?? "")
      : `${detail.breaks.slice(0, -1).join(", ")} and ${detail.breaks.at(-1)}`;
  return breaks === "" ? `${operation}?` : `${operation} would ${breaks}.`;
}

const make = Effect.gen(function* () {
  const eventSink = yield* EventSink.EventSinkV2;
  const ids = yield* IdAllocator.IdAllocatorV2;
  const projections = yield* ProjectionStore.ProjectionStoreV2;
  const settings = yield* ServerSettings.ServerSettingsService;
  const sql = yield* SqlClient.SqlClient;
  const runFork = Effect.runForkWith(yield* Effect.context<never>());
  const held = new Map<RuntimeRequestId, Held>();
  const recentNotices = new Map<string, number>();
  let timer: Fiber.Fiber<void> | null = null;

  const write = (
    threadId: ThreadId,
    commandId: CommandId,
    events: ReadonlyArray<Omit<OrchestrationV2DomainEvent, "id">>,
    onlyIf?: Effect.Effect<boolean>,
  ) =>
    Effect.forEach(events, (event) =>
      ids.allocate
        .event({ threadId, commandId })
        .pipe(Effect.map((id) => ({ ...event, id }) as OrchestrationV2DomainEvent)),
    ).pipe(
      Effect.flatMap((stored) =>
        eventSink.write({ commandId, events: stored, ...(onlyIf ? { onlyIf } : {}) }),
      ),
    );

  /** Runless items sort before every run, so they take the newest run's place in the timeline. */
  const latestRun = (threadId: ThreadId) =>
    projections.getThreadRecords(threadId, ["runs"]).pipe(
      Effect.map((records) => {
        let latest: (typeof records.runs)[number] | undefined;
        for (const run of records.runs) if (!latest || run.ordinal > latest.ordinal) latest = run;
        return latest ?? null;
      }),
      Effect.orElseSucceed(() => null),
    );

  const notice = Effect.fn("DockerApprovals.notice")(
    function* (threadId: ThreadId, message: string) {
      const now = yield* Clock.currentTimeMillis;
      const key = `${threadId}\u0000${message}`;
      if ((recentNotices.get(key) ?? 0) > now - NOTICE_REPEAT_MS) return;
      for (const [entry, at] of recentNotices) {
        if (at <= now - NOTICE_REPEAT_MS) recentNotices.delete(entry);
      }
      recentNotices.set(key, now);
      const run = yield* latestRun(threadId);
      const at = yield* DateTime.now;
      const id = TurnItemId.make(`turn-item:docker-notice:${NodeCrypto.randomUUID()}`);
      const item: OrchestrationV2TurnItem = {
        id,
        threadId,
        runId: run?.id ?? null,
        nodeId: null,
        providerThreadId: null,
        providerTurnId: null,
        nativeItemRef: null,
        parentItemId: null,
        ordinal: 0,
        status: "completed",
        title: null,
        startedAt: at,
        completedAt: at,
        updatedAt: at,
        type: "system_notice",
        message: message.replace(/^Noli: /, ""),
        level: "warning",
      };
      yield* write(threadId, CommandId.make(`command:docker-notice:${id}`), [
        {
          type: "turn-item.updated",
          threadId,
          ...(run === null ? {} : { runId: run.id }),
          occurredAt: at,
          payload: item,
        },
      ]);
    },
    (effect) =>
      effect.pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("Could not show a Docker notice in the thread.", cause),
        ),
      ),
  );

  /** The row's three records: a node with no run, the request and its item. */
  const raise = Effect.fnUntraced(function* (
    threadId: ThreadId,
    detail: DockerApprovalDetail,
    prompt: string,
    runId: RunId | null = null,
  ) {
    const uuid = NodeCrypto.randomUUID();
    const requestId = RuntimeRequestId.make(`runtime-request:docker:${uuid}`);
    const nodeId = NodeId.make(`node:runtime-request:docker:${uuid}`);
    const placedIn = runId ?? (yield* latestRun(threadId))?.id ?? null;
    const now = yield* DateTime.now;
    const node: OrchestrationV2ExecutionNode = {
      id: nodeId,
      threadId,
      runId,
      parentNodeId: null,
      rootNodeId: nodeId,
      kind: "approval_request",
      status: "waiting",
      countsForRun: false,
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      runtimeRequestId: requestId,
      checkpointScopeId: null,
      startedAt: now,
      completedAt: null,
    };
    const request: OrchestrationV2RuntimeRequest = {
      id: requestId,
      nodeId,
      providerTurnId: null,
      nativeRequestRef: null,
      kind: "docker",
      status: "pending",
      responseCapability: { type: "server" },
      createdAt: now,
      resolvedAt: null,
    };
    const item: OrchestrationV2TurnItem = {
      id: TurnItemId.make(`turn-item:runtime-request:docker:${uuid}`),
      threadId,
      runId: placedIn,
      nodeId,
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 0,
      status: "waiting",
      title: null,
      startedAt: now,
      completedAt: null,
      updatedAt: now,
      type: "approval_request",
      requestId,
      requestKind: "docker",
      prompt,
      docker: detail,
    };
    yield* write(threadId, CommandId.make(`command:docker-approval:${uuid}`), [
      {
        type: "node.updated",
        threadId,
        ...(runId === null ? {} : { runId }),
        nodeId,
        occurredAt: now,
        payload: node,
      },
      {
        type: "runtime-request.updated",
        threadId,
        ...(runId === null ? {} : { runId }),
        nodeId,
        occurredAt: now,
        payload: request,
      },
      {
        type: "turn-item.updated",
        threadId,
        ...(placedIn === null ? {} : { runId: placedIn }),
        nodeId,
        occurredAt: now,
        payload: item,
      },
    ]);
    return requestId;
  });

  /** Closes the row in the thread; only while its request is still pending. */
  const settle = Effect.fnUntraced(function* (
    threadId: ThreadId,
    requestId: RuntimeRequestId,
    answer: Answer,
  ) {
    const context = yield* projections.getRuntimeResponseContext(threadId, requestId);
    const request = context.request;
    if (request === undefined || request.status !== "pending") return false;
    const now = yield* DateTime.now;
    const status = answer === "cancelled" || answer === "decline" ? "cancelled" : "completed";
    const stillPending = projections.getRuntimeRequest(threadId, requestId).pipe(
      Effect.map((current) => current?.status === "pending"),
      Effect.orElseSucceed(() => false),
    );
    const nodeRun = context.node?.runId == null ? {} : { runId: context.node.runId };
    const events: Array<Omit<OrchestrationV2DomainEvent, "id">> = [
      {
        type: "runtime-request.updated",
        threadId,
        ...nodeRun,
        nodeId: request.nodeId,
        occurredAt: now,
        payload: {
          ...request,
          status: answer === "cancelled" ? "cancelled" : "resolved",
          resolvedAt: now,
          ...(answer === "cancelled" ? {} : { decision: DECISIONS[answer] }),
        },
      },
    ];
    if (context.node !== undefined) {
      events.push({
        type: "node.updated",
        threadId,
        ...nodeRun,
        nodeId: context.node.id,
        occurredAt: now,
        payload: { ...context.node, status, completedAt: now },
      });
    }
    if (context.item !== undefined) {
      events.push({
        type: "turn-item.updated",
        threadId,
        ...(context.item.runId === null ? {} : { runId: context.item.runId }),
        nodeId: request.nodeId,
        occurredAt: now,
        payload: { ...context.item, status, completedAt: now, updatedAt: now },
      });
    }
    const stored = yield* write(
      threadId,
      CommandId.make(`command:docker-approval-settle:${requestId}`),
      events,
      stillPending,
    );
    return stored.length > 0;
  });

  const settleQuietly = (threadId: ThreadId, requestId: RuntimeRequestId, answer: Answer) =>
    settle(threadId, requestId, answer).pipe(
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not close a Docker approval in the thread.", cause).pipe(
          Effect.as(false),
        ),
      ),
    );

  const writePolicy = (projectId: ProjectId, allowance: DockerApprovalAllowance) =>
    allowance.kind === "rules" || allowance.kind === "codex"
      ? settings
          .updateDockerPolicy((current) => withProjectAllowance(current, projectId, allowance))
          .pipe(Effect.asVoid)
      : Effect.void;

  /** One timer, for the earliest open row or late Allow once; none while nothing waits. */
  const rearm: Effect.Effect<void> = Effect.gen(function* () {
    if (timer !== null) {
      const previous = timer;
      timer = null;
      yield* Fiber.interrupt(previous);
    }
    let earliest = Infinity;
    for (const entry of held.values()) {
      if (entry.expiresAtMs !== null) earliest = Math.min(earliest, entry.expiresAtMs);
    }
    if (earliest === Infinity) return;
    const now = yield* Clock.currentTimeMillis;
    timer = runFork(
      Effect.sleep(Duration.millis(Math.max(0, earliest - now))).pipe(
        Effect.andThen(Effect.suspend(() => expire)),
      ),
    );
  });

  const expire: Effect.Effect<void> = Effect.gen(function* () {
    timer = null;
    const now = yield* Clock.currentTimeMillis;
    for (const entry of held.values()) {
      if (entry.expiresAtMs === null || entry.expiresAtMs > now) continue;
      held.delete(entry.requestId);
      if (
        entry.state === "gone" &&
        (yield* settleQuietly(entry.threadId, entry.requestId, "cancelled"))
      ) {
        yield* notice(
          entry.threadId,
          `Nobody answered in time, so ${entry.operation} was refused.`,
        );
      }
    }
    yield* rearm;
  });

  const ask = Effect.fn("DockerApprovals.ask")(function* (input: DockerAskInput) {
    const now = yield* Clock.currentTimeMillis;
    for (const entry of held.values()) {
      if (entry.threadId !== input.threadId || entry.key !== input.key) continue;
      if (entry.expiresAtMs !== null && entry.expiresAtMs <= now) continue;
      if (entry.state === "late" && input.needs.every((need) => entry.needs.includes(need))) {
        held.delete(entry.requestId);
        yield* rearm;
        return { kind: "allowed", answer: "late" } satisfies DockerAskResult;
      }
      if (entry.state === "gone") {
        return { kind: "refused", message: DOCKER_APPROVAL_WAITING } satisfies DockerAskResult;
      }
    }
    const answers = input.answers ?? RULE_ANSWERS;
    const detail: DockerApprovalDetail = { ...input.detail, source: "proxy", answers };
    const raised = yield* raise(
      input.threadId,
      detail,
      input.prompt ?? dockerApprovalPrompt(input.detail),
    ).pipe(
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not ask about a Docker request in the thread.", cause).pipe(
          Effect.as(null),
        ),
      ),
    );
    if (raised === null) {
      return {
        kind: "refused",
        message: `Noli: ${input.detail.operation} needs the person's approval, and asking in the thread failed.`,
      } satisfies DockerAskResult;
    }
    const entry: Held = {
      requestId: raised,
      threadId: input.threadId,
      projectId: input.projectId,
      key: input.key,
      needs: input.needs,
      allowance: input.allowance,
      answers,
      operation: input.detail.operation,
      answered: yield* Deferred.make<Answer>(),
      state: "waiting",
      expiresAtMs: null,
    };
    held.set(raised, entry);
    const answer = yield* Deferred.await(entry.answered).pipe(
      Effect.onInterrupt(() =>
        Effect.gen(function* () {
          if (held.get(raised) !== entry || entry.state !== "waiting") return;
          entry.state = "gone";
          entry.expiresAtMs = (yield* Clock.currentTimeMillis) + DOCKER_APPROVAL_OPEN_MS;
          yield* rearm;
        }),
      ),
    );
    held.delete(raised);
    switch (answer) {
      case "allowOnce":
      case "allowProject":
      case "allowThread":
        return { kind: "allowed", answer } satisfies DockerAskResult;
      case "decline":
        return {
          kind: "refused",
          message:
            input.declined ??
            `Noli: you declined ${input.detail.operation}${input.detail.breaks.length > 0 ? `: it would ${input.detail.breaks.join("; ")}` : ""}.`,
        } satisfies DockerAskResult;
      case "cancelled":
        return {
          kind: "refused",
          message: `Noli: ${input.detail.operation} was cancelled: the thread's Docker socket closed.`,
        } satisfies DockerAskResult;
    }
  });

  const askCodex = Effect.fn("DockerApprovals.askCodex")(function* (input: {
    readonly threadId: ThreadId;
    readonly projectId: ProjectId;
    readonly command: string;
    readonly runId: RunId | null;
  }) {
    const detail: DockerApprovalDetail = {
      operation: input.command,
      resource: "docker",
      rule: "codexSandbox",
      breaks: ["run outside Codex's sandbox"],
      source: "codex",
      answers: ["allowOnce", "allowProject", "decline"],
    };
    const prompt = `Codex's sandbox blocks Docker. Run \`${input.command}\` outside it? Noli checks what it sends through this thread's Docker socket, but outside the sandbox it can also write files outside the workspace (\`docker cp\`, \`build -o\`).`;
    const raised = yield* raise(input.threadId, detail, prompt, input.runId).pipe(
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not ask about a Codex Docker command in the thread.", cause).pipe(
          Effect.as(null),
        ),
      ),
    );
    if (raised === null) return "decline" as const;
    const entry: Held = {
      requestId: raised,
      threadId: input.threadId,
      projectId: input.projectId,
      key: `codex\u0000${input.command}`,
      needs: [],
      allowance: { kind: "codex" },
      answers: detail.answers,
      operation: `running ${input.command}`,
      answered: yield* Deferred.make<Answer>(),
      state: "waiting",
      expiresAtMs: null,
    };
    held.set(raised, entry);
    const answer = yield* Deferred.await(entry.answered).pipe(
      Effect.onInterrupt(() =>
        held.get(raised) === entry
          ? Effect.sync(() => held.delete(raised)).pipe(
              Effect.andThen(settleQuietly(input.threadId, raised, "cancelled")),
            )
          : Effect.void,
      ),
    );
    held.delete(raised);
    return answer === "allowOnce" || answer === "allowProject" ? "accept" : "decline";
  });

  const answer = Effect.fn("DockerApprovals.answer")(function* (input: {
    readonly threadId: ThreadId;
    readonly requestId: RuntimeRequestId;
    readonly answer: DockerApprovalAnswer;
  }) {
    const unavailable = (reason: string) =>
      new DockerApprovalUnavailable({ requestId: input.requestId, reason });
    const entry = held.get(input.requestId);
    if (entry === undefined || entry.threadId !== input.threadId) {
      // A row whose holder is gone (a restart, a turn that ended) can't be answered any more.
      const request = yield* projections
        .getRuntimeRequest(input.threadId, input.requestId)
        .pipe(Effect.orElseSucceed(() => undefined));
      if (request?.kind === "docker" && request.status === "pending") {
        yield* settleQuietly(input.threadId, input.requestId, "cancelled");
        return yield* unavailable("Nothing is waiting for this Docker request any more.");
      }
      return yield* unavailable("This Docker request was already answered or closed.");
    }
    if (!entry.answers.includes(input.answer)) {
      return yield* unavailable("This Docker request doesn't take that answer.");
    }
    const settled = yield* settle(input.threadId, input.requestId, input.answer).pipe(
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not record a Docker approval's answer.", cause).pipe(
          Effect.as(false),
        ),
      ),
    );
    if (!settled) {
      held.delete(input.requestId);
      yield* Deferred.succeed(entry.answered, "cancelled");
      yield* rearm;
      return yield* unavailable("This Docker request was already answered or closed.");
    }
    if (input.answer === "allowProject") {
      yield* writePolicy(entry.projectId, entry.allowance).pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("Could not save Always for this project for Docker.", cause),
        ),
      );
    }
    // Recorded whether or not its caller still waits: the next request finds the access.
    if (input.answer === "allowThread" && entry.allowance.kind === "access") {
      yield* entry.allowance.grant.pipe(
        Effect.catchCause((cause) => Effect.logWarning("Could not record Docker access.", cause)),
      );
      yield* settleCovered(entry);
    }
    if (entry.state === "waiting") {
      yield* Deferred.succeed(entry.answered, input.answer);
      return;
    }
    // Its caller already left: a late Allow once lets the next identical request through.
    if (entry.state === "gone" && input.answer === "allowOnce") {
      entry.state = "late";
      return;
    }
    held.delete(input.requestId);
    yield* rearm;
  });

  /**
   * Other access rows the thread raised before this answer (parallel calls on one container or
   * stack) that the access just given now covers: they close as allowed instead of asking again.
   */
  const settleCovered = Effect.fnUntraced(function* (answered: Held) {
    let closed = false;
    for (const other of held.values()) {
      if (
        other === answered ||
        other.threadId !== answered.threadId ||
        other.state === "late" ||
        other.allowance.kind !== "access" ||
        !(yield* other.allowance.covered)
      ) {
        continue;
      }
      if (held.get(other.requestId) !== other) continue;
      held.delete(other.requestId);
      closed = true;
      yield* settleQuietly(other.threadId, other.requestId, "allowThread");
      if (other.state === "waiting") yield* Deferred.succeed(other.answered, "allowThread");
    }
    if (closed) yield* rearm;
  });

  const closeThread = Effect.fn("DockerApprovals.closeThread")(function* (threadId: ThreadId) {
    const closing = [...held.values()].filter((entry) => entry.threadId === threadId);
    for (const entry of closing) {
      held.delete(entry.requestId);
      if (entry.state !== "late") yield* settleQuietly(threadId, entry.requestId, "cancelled");
      yield* Deferred.succeed(entry.answered, "cancelled");
    }
    if (closing.length > 0) yield* rearm;
  });

  // Rows left pending by the previous run of the server: nothing holds them any more.
  yield* Effect.gen(function* () {
    const rows = yield* sql<{ readonly threadId: ThreadId; readonly requestId: RuntimeRequestId }>`
      SELECT thread_id AS "threadId", runtime_request_id AS "requestId"
      FROM orchestration_v2_projection_runtime_requests
      WHERE kind = 'docker' AND status = 'pending'
    `;
    for (const row of rows) yield* settleQuietly(row.threadId, row.requestId, "cancelled");
  }).pipe(
    Effect.catchCause((cause) =>
      Effect.logWarning("Could not close Docker approvals left from before the restart.", cause),
    ),
    Effect.forkScoped,
  );

  yield* Effect.addFinalizer(() =>
    Effect.gen(function* () {
      if (timer !== null) yield* Fiber.interrupt(timer);
      for (const entry of held.values()) yield* Deferred.succeed(entry.answered, "cancelled");
      held.clear();
    }),
  );

  return DockerApprovals.of({ ask, askCodex, answer, closeThread, notice });
});

export const layer = Layer.effect(DockerApprovals, make);
