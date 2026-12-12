import {
  type MessageId,
  OrchestratorMcpThreadTimelineItem,
  type OrchestrationV2ConversationMessage,
  type OrchestrationV2Run,
  ThreadId,
  type ThreadReferenceEndpoint,
  ThreadReferenceError,
} from "@noli/contracts";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as OrchestratorMcpService from "../mcp/OrchestratorMcpService.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";

/** A referenced thread's history as the destination's agent reads it: never its paths or runs. */
export const ThreadReferenceReadResult = Schema.Struct({
  thread: Schema.Struct({ threadId: ThreadId, title: Schema.String }),
  items: Schema.Array(OrchestratorMcpThreadTimelineItem),
  /** Pass back as `before` for the next older page; null at the start of the thread. */
  before: Schema.NullOr(Schema.String),
  readOnly: Schema.Literal(true),
});
export type ThreadReferenceReadResult = typeof ThreadReferenceReadResult.Type;

/**
 * Whether a message in the destination thread carries the reference: `active` once its run
 * reached the agent, `pending` while it waits to start, `none` otherwise.
 */
export interface ReferenceSubmission {
  readonly state: "active" | "pending" | "none";
  readonly messageId: MessageId | null;
}

/** What the grant service needs from this server's threads. */
export class ThreadReferenceHost extends Context.Service<
  ThreadReferenceHost,
  {
    /** The thread's title, or null when it is missing, deleted or archived. */
    readonly thread: (threadId: ThreadId) => Effect.Effect<{ readonly title: string } | null>;
    /**
     * The message in `threadId` carrying `referenceId` for `source`: `messageId` once it was
     * found, else among recent user messages sent while the grant was open, from `sinceMs` until
     * `untilMs`. A message sent after the grant lapsed never revives it.
     */
    readonly submission: (input: {
      readonly threadId: ThreadId;
      readonly referenceId: string;
      readonly source: ThreadReferenceEndpoint;
      readonly sinceMs: number;
      readonly untilMs: number;
      readonly messageId: MessageId | null;
    }) => Effect.Effect<ReferenceSubmission>;
    readonly read: (input: {
      readonly threadId: ThreadId;
      readonly before: string | null;
      readonly limit: number;
    }) => Effect.Effect<ThreadReferenceReadResult, ThreadReferenceError>;
  }
>()("noli/references/ThreadReferenceHost") {}

const RECENT_USER_MESSAGES = 50;

/** Only the structured records the user sent carry authority, never the message text. */
export const carriesReference = (
  message: Pick<OrchestrationV2ConversationMessage, "role" | "context">,
  referenceId: string,
  source: ThreadReferenceEndpoint,
) =>
  message.role === "user" &&
  (message.context?.records ?? []).some((record) =>
    record.kind === "thread"
      ? "referenceId" in record &&
        record.referenceId === referenceId &&
        record.environmentId === source.environmentId &&
        record.threadId === source.threadId
      : record.kind === "response" &&
        "citation" in record &&
        record.referenceId === referenceId &&
        record.citation.environmentId === source.environmentId &&
        record.citation.threadId === source.threadId,
  );

/** A run that started reached the agent; one rolled back is off the conversation's path. */
export const runState = (
  run: Pick<OrchestrationV2Run, "status" | "startedAt"> | undefined,
): ReferenceSubmission["state"] => {
  if (run === undefined) return "pending";
  if (run.status === "rolled_back" || run.status === "cancelled") return "none";
  if (run.startedAt !== null) return "active";
  return run.status === "preparing" || run.status === "queued" || run.status === "starting"
    ? "pending"
    : "none";
};

const make = Effect.gen(function* () {
  const threads = yield* ThreadManagementService.ThreadManagementService;
  const orchestrator = yield* OrchestratorMcpService.OrchestratorMcpService;
  const environmentId = yield* (yield* ServerEnvironment.ServerEnvironmentIdentity)
    .getEnvironmentId;

  const stateOf = (threadId: ThreadId, message: OrchestrationV2ConversationMessage) =>
    message.runId === null
      ? Effect.succeed<ReferenceSubmission>({ state: "pending", messageId: message.id })
      : threads.getThreadRecords(threadId, ["runs"], { runIds: [message.runId] }).pipe(
          Effect.map(({ runs }): ReferenceSubmission => ({
            state: runState(runs[0]),
            messageId: message.id,
          })),
        );

  return ThreadReferenceHost.of({
    thread: Effect.fn("ThreadReferenceHost.thread")(
      function* (threadId) {
        const shell = yield* threads.getThreadShell(threadId);
        return shell === null || shell.deletedAt !== null || shell.archivedAt !== null
          ? null
          : { title: shell.title };
      },
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not read a referenced thread", { cause }).pipe(Effect.as(null)),
      ),
    ),
    submission: Effect.fn("ThreadReferenceHost.submission")(
      function* ({ threadId, referenceId, source, sinceMs, untilMs, messageId }) {
        const { messages } = yield* threads.getThreadRecords(
          threadId,
          ["messages"],
          messageId === null
            ? { messageRoles: ["user"], recentMessageLimit: RECENT_USER_MESSAGES }
            : { messageIds: [messageId] },
        );
        let best: ReferenceSubmission = { state: "none", messageId: null };
        for (const message of messages) {
          const sentAt = DateTime.toEpochMillis(message.createdAt);
          if (
            (messageId === null && (sentAt < sinceMs || sentAt >= untilMs)) ||
            !carriesReference(message, referenceId, source)
          ) {
            continue;
          }
          const found = yield* stateOf(threadId, message);
          if (found.state === "active") return found;
          if (found.state === "pending") best = found;
        }
        return best;
      },
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not check a thread reference's message", { cause }).pipe(
          Effect.as<ReferenceSubmission>({ state: "none", messageId: null }),
        ),
      ),
    ),
    read: Effect.fn("ThreadReferenceHost.read")(
      function* ({ threadId, before, limit }) {
        const position = before === null ? undefined : Number(before);
        if (position !== undefined && (!Number.isSafeInteger(position) || position < 0)) {
          return yield* new ThreadReferenceError({ reason: "limit" });
        }
        // Read-only and scoped to this one thread by the grant; no thread caller exists here.
        const result = yield* orchestrator.readThread(
          {
            environmentId,
            capabilities: new Set(["orchestration"]),
            issuedAt: 0,
            requestNamespace: "thread-reference",
            thread: undefined,
            client: undefined,
          },
          {
            threadId,
            limit,
            ...(position === undefined ? {} : { beforePosition: position }),
          },
        );
        return {
          thread: { threadId: result.thread.threadId, title: result.thread.title },
          items: result.items,
          before:
            result.earlierPosition === undefined || result.earlierPosition === null
              ? null
              : String(result.earlierPosition),
          readOnly: true,
        } satisfies ThreadReferenceReadResult;
      },
      Effect.catchTags({
        OrchestratorMcpFailure: (cause) =>
          Effect.logWarning("Could not read a referenced thread", { cause }).pipe(
            Effect.andThen(Effect.fail(new ThreadReferenceError({ reason: "unavailable" }))),
          ),
      }),
    ),
  });
});

export const layer = Layer.effect(ThreadReferenceHost, make);
