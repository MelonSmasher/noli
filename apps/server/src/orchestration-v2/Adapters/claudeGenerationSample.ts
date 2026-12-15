/**
 * Times one root Claude response from the stream as the adapter receives it: from its first
 * content block, so the wait for the request and the prefill stay out, to `message_stop`, paired
 * with the message's own output count, which includes thinking, hidden or not. Client tools run
 * between responses; a response in which a server tool ran is not measured.
 */
import * as Clock from "effect/Clock";
import * as Effect from "effect/Effect";

/** SDK messages read ahead of their handling, so each is stamped as it arrives. */
export const CLAUDE_INGRESS_BUFFER = 64;

// When each SDK message reached the adapter, keyed by the message, so it is gone with it.
const ingress = new WeakMap<object, bigint>();

export const stampClaudeIngress = (message: object) =>
  Clock.monotonicTimeNanos.pipe(Effect.map((nanos) => void ingress.set(message, nanos)));

export const claudeIngressNanos = (message: object): bigint | undefined => ingress.get(message);

export interface ClaudeGeneration {
  readonly messageId: string;
  readonly model: string;
  firstOutputNanos: bigint | null;
  /** A server tool (web search, fetch) ran inside the response, so its time is not generation. */
  usedServerTool?: boolean;
}

export interface ClaudeGenerationSample {
  readonly model: string;
  readonly outputTokens: number;
  readonly durationMs: number;
}

type StreamEvent =
  | {
      readonly type: "message_start";
      readonly message: { readonly id: string; readonly model: string };
    }
  | {
      readonly type: "content_block_start";
      readonly content_block?: { readonly type: string };
    }
  | { readonly type: "message_stop" }
  | { readonly type: string };

export function observeClaudeGeneration(
  current: ClaudeGeneration | null,
  event: StreamEvent,
  nowNanos: bigint,
  /** The message's output tokens so far, from its merged stream usage. */
  outputTokens: number | undefined,
): {
  readonly generation: ClaudeGeneration | null;
  readonly sample: ClaudeGenerationSample | null;
} {
  if (event.type === "message_start" && "message" in event) {
    // Optional instrumentation: a start without a model (seen in recorded streams) is not timed.
    if (typeof event.message.model !== "string" || event.message.model === "") {
      return { generation: null, sample: null };
    }
    return {
      generation: {
        messageId: event.message.id,
        model: event.message.model,
        firstOutputNanos: null,
      },
      sample: null,
    };
  }
  if (current === null) return { generation: null, sample: null };
  if (event.type === "content_block_start") {
    if (current.firstOutputNanos === null) current.firstOutputNanos = nowNanos;
    if ("content_block" in event && event.content_block?.type === "server_tool_use") {
      current.usedServerTool = true;
    }
    return { generation: current, sample: null };
  }
  if (event.type !== "message_stop") return { generation: current, sample: null };
  if (
    current.firstOutputNanos === null ||
    outputTokens === undefined ||
    current.usedServerTool === true
  ) {
    return { generation: null, sample: null };
  }
  return {
    generation: null,
    sample: {
      model: current.model,
      outputTokens,
      durationMs: Number(nowNanos - current.firstOutputNanos) / 1_000_000,
    },
  };
}
