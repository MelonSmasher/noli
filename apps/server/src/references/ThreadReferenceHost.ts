import {
  isProviderSendTurnSupportedImageMimeType,
  type MessageId,
  OrchestratorMcpThreadTimelineItem,
  type OrchestrationV2ConversationMessage,
  type OrchestrationV2Run,
  PROVIDER_SEND_TURN_MAX_IMAGE_BYTES,
  ThreadId,
  type ThreadReferenceEndpoint,
  ThreadReferenceError,
  TurnItemId,
} from "@noli/contracts";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import { resolveAttachmentPath } from "../attachmentStore.ts";
import { ServerConfig } from "../config.ts";
import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as OrchestratorMcpService from "../mcp/OrchestratorMcpService.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import { MAX_TRANSFER_BYTES } from "./referenceTransfer.ts";

/** An image a user message on the page carried: its base64 `data`, or why it was left out. */
export const ThreadReferenceImage = Schema.Struct({
  itemId: TurnItemId,
  mimeType: Schema.String,
  data: Schema.optional(Schema.String),
  image_error: Schema.optional(Schema.String),
});
export type ThreadReferenceImage = typeof ThreadReferenceImage.Type;

/** A referenced thread's history as the destination's agent reads it: never its paths or runs. */
export const ThreadReferenceReadResult = Schema.Struct({
  thread: Schema.Struct({ threadId: ThreadId, title: Schema.String }),
  items: Schema.Array(OrchestratorMcpThreadTimelineItem),
  /** Pass back as `before` for the next older page; null at the start of the thread. */
  before: Schema.NullOr(Schema.String),
  readOnly: Schema.Literal(true),
  /** Absent from sources that predate images. */
  images: Schema.optional(Schema.Array(ThreadReferenceImage)),
});
export type ThreadReferenceReadResult = typeof ThreadReferenceReadResult.Type;

/**
 * `missing` while no thread has the id yet, as for a draft until its first send creates it;
 * `gone` once it was deleted or archived.
 */
export type ThreadPresence = "live" | "missing" | "gone";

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
    readonly thread: (threadId: ThreadId) => Effect.Effect<ThreadPresence>;
    /**
     * The message in `threadId` carrying `referenceId` for `source`: `messageId` once it was
     * found, else among recent user messages sent or edited while the grant was open, from
     * `sinceMs` until `untilMs`. A message sent after the grant lapsed never revives it.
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
// The JSON around one image's data: its item id, MIME type and keys.
const IMAGE_ENTRY_BYTES = 256;
const UNSUPPORTED_IMAGE = "Invalid or unsupported history image";
const IMAGE_LIMIT = "History image transport limit exceeded; request fewer items";
const IMAGE_UNAVAILABLE = "History image is unavailable";
const encodeReadResult = Schema.encodeEffect(Schema.fromJsonString(ThreadReferenceReadResult));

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

/**
 * Whether the user sent this message, or last edited it while queued, while the grant was open:
 * an edit keeps the message's `createdAt`, so a chip added then is only seen by its `updatedAt`.
 */
export const sentWhileOpen = (
  message: Pick<OrchestrationV2ConversationMessage, "createdAt" | "updatedAt">,
  sinceMs: number,
  untilMs: number,
) =>
  [message.createdAt, message.updatedAt].some((at) => {
    const ms = DateTime.toEpochMillis(at);
    return ms >= sinceMs && ms < untilMs;
  });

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
  const fileSystem = yield* FileSystem.FileSystem;
  const { attachmentsDir } = yield* ServerConfig;
  const environmentId = yield* (yield* ServerEnvironment.ServerEnvironmentIdentity)
    .getEnvironmentId;

  /** The images of the page's user messages, in page order, within `budgetBytes` of base64. */
  const pageImages = Effect.fn("ThreadReferenceHost.pageImages")(function* (
    threadId: ThreadId,
    items: ReadonlyArray<OrchestratorMcpThreadTimelineItem>,
    budgetBytes: number,
  ) {
    const sent = items.flatMap((item) =>
      item.type === "user_message" && item.messageId !== null
        ? [{ itemId: item.itemId, messageId: item.messageId }]
        : [],
    );
    if (sent.length === 0) return [];
    const { messages } = yield* threads.getThreadRecords(threadId, ["messages"], {
      messageIds: sent.map(({ messageId }) => messageId),
    });
    const byId = new Map(messages.map((message) => [message.id, message]));
    let remaining = budgetBytes;
    const images: Array<ThreadReferenceImage> = [];
    for (const { itemId, messageId } of sent) {
      for (const attachment of byId.get(messageId)?.attachments ?? []) {
        if (attachment.type !== "image") continue;
        const entry = { itemId, mimeType: attachment.mimeType };
        if (!isProviderSendTurnSupportedImageMimeType(attachment.mimeType)) {
          images.push({ ...entry, image_error: UNSUPPORTED_IMAGE });
          continue;
        }
        const path = resolveAttachmentPath({ attachmentsDir, attachment });
        const size =
          path === null
            ? null
            : yield* fileSystem.stat(path).pipe(
                Effect.map((info) => (info.type === "File" ? Number(info.size) : null)),
                Effect.orElseSucceed(() => null),
              );
        if (path === null || size === null) {
          images.push({ ...entry, image_error: IMAGE_UNAVAILABLE });
          continue;
        }
        const cost = 4 * Math.ceil(size / 3) + IMAGE_ENTRY_BYTES;
        if (size > PROVIDER_SEND_TURN_MAX_IMAGE_BYTES || cost > remaining) {
          images.push({ ...entry, image_error: IMAGE_LIMIT });
          continue;
        }
        const bytes = yield* fileSystem.readFile(path).pipe(Effect.option);
        if (Option.isNone(bytes) || bytes.value.length !== size) {
          images.push({ ...entry, image_error: IMAGE_UNAVAILABLE });
          continue;
        }
        remaining -= cost;
        images.push({ ...entry, data: Buffer.from(bytes.value).toString("base64") });
      }
    }
    return images;
  });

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
        if (shell === null) return "missing" as const;
        return shell.deletedAt !== null || shell.archivedAt !== null
          ? ("gone" as const)
          : ("live" as const);
      },
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not read a referenced thread", { cause }).pipe(
          Effect.as<ThreadPresence>("gone"),
        ),
      ),
    ),
    submission: Effect.fn("ThreadReferenceHost.submission")(
      function* ({ threadId, referenceId, source, sinceMs, untilMs, messageId }) {
        const pick = Effect.fnUntraced(function* (
          messages: ReadonlyArray<OrchestrationV2ConversationMessage>,
        ) {
          let best: ReferenceSubmission = { state: "none", messageId: null };
          for (const message of messages) {
            if (
              (messageId === null && !sentWhileOpen(message, sinceMs, untilMs)) ||
              !carriesReference(message, referenceId, source)
            ) {
              continue;
            }
            const found = yield* stateOf(threadId, message);
            if (found.state === "active") return found;
            if (found.state === "pending") best = found;
          }
          return best;
        });
        const { messages } = yield* threads.getThreadRecords(
          threadId,
          ["messages"],
          messageId === null
            ? { messageRoles: ["user"], recentMessageLimit: RECENT_USER_MESSAGES }
            : { messageIds: [messageId] },
        );
        const found = yield* pick(messages);
        if (found.state !== "none" || messageId !== null) return found;
        // An edited queued message keeps its place by `createdAt`, so newer ones can push it out;
        // its run may have started since.
        const { runs } = yield* threads.getThreadRecords(threadId, ["runs"], {
          runStatuses: ["queued", "preparing", "starting", "running", "waiting"],
        });
        if (runs.length === 0) return found;
        const queued = yield* threads.getMessagesById(
          threadId,
          runs.map((run) => run.userMessageId),
        );
        return yield* pick([...queued.values()]);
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
        const page = {
          thread: { threadId: result.thread.threadId, title: result.thread.title },
          items: result.items,
          before:
            result.earlierPosition === undefined || result.earlierPosition === null
              ? null
              : String(result.earlierPosition),
          readOnly: true,
        } satisfies ThreadReferenceReadResult;
        // Encoding a value of this exact schema cannot fail.
        const text = yield* encodeReadResult(page).pipe(Effect.orDie);
        const images = yield* pageImages(
          threadId,
          page.items,
          MAX_TRANSFER_BYTES - 128 - Buffer.byteLength(text),
        ).pipe(
          Effect.catch((cause) =>
            Effect.logWarning("Could not read a referenced thread's images", { cause }).pipe(
              Effect.andThen(Effect.fail(new ThreadReferenceError({ reason: "unavailable" }))),
            ),
          ),
        );
        return images.length === 0 ? page : { ...page, images };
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
