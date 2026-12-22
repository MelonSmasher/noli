/**
 * After a usage limit ends a turn, each subagent or command that ends wakes Claude into the same
 * limit. As a run, that wake would replace the failed one, which waits to move to another account.
 * These rules say what an idle session's frames mean until the account answers again.
 */
import type { SDKMessage } from "@anthropic-ai/claude-agent-sdk";

/**
 * How long a notice may take to reach Claude's transcript, from which the next account resumes.
 * Shorter than the fallback's retries, so a notice that never gets there cannot stop the move.
 */
export const CLAUDE_NOTICE_DELIVERY_MS = 10_000;

export interface ClaudeLimitHold {
  /** When the limit resets, or null when Claude did not say. */
  readonly untilMs: number | null;
  /** The wake under way was refused for the limit. */
  readonly wakeLimited: boolean;
  /** Notices Claude may not have written to its transcript yet, oldest first. */
  readonly notices: ReadonlyArray<{ readonly runId: string | null; readonly expiresAtMs: number }>;
}

export type ClaudeIdleFrame =
  | { readonly type: "notice"; readonly runId: string | null; readonly reachesRoot: boolean }
  | { readonly type: "limit"; readonly blocked: boolean }
  | {
      readonly type: "result";
      readonly outcome: "empty" | "limit" | "error" | "answer";
      readonly runId: string | null;
    }
  | { readonly type: "answer" }
  | { readonly type: "other" };

export type ClaudeLimitHoldAction =
  /** Record how the task ended, and offer no wake for it. */
  | "settle_task"
  | "buffer"
  | "skip"
  /** Drop what this wake buffered. */
  | "discard_wake"
  /** The account answers again: buffer the frame and offer the wake. */
  | "offer_wake";

/** The hold a failed turn leaves. A reset that is not after its end says nothing about the next one. */
export function claudeLimitHold(input: {
  readonly endedAtMs: number;
  readonly resetAt: string | null | undefined;
  /** Notices that arrived in the turn after Claude last read its tool results. */
  readonly unreadNotices: ReadonlyArray<string | null>;
}): ClaudeLimitHold {
  const resetMs = input.resetAt == null ? Number.NaN : Date.parse(input.resetAt);
  return {
    untilMs: resetMs > input.endedAtMs ? resetMs : null,
    wakeLimited: false,
    notices: input.unreadNotices.map((runId) => ({
      runId,
      expiresAtMs: input.endedAtMs + CLAUDE_NOTICE_DELIVERY_MS,
    })),
  };
}

export const claudeLimitHoldStands = (hold: ClaudeLimitHold, nowMs: number) =>
  hold.untilMs === null || nowMs < hold.untilMs;

/** Closing the process now could keep a notice out of the transcript. */
export const claudeNoticesPending = (hold: ClaudeLimitHold, nowMs: number) =>
  hold.notices.some((notice) => nowMs < notice.expiresAtMs);

const stringField = (value: unknown, key: string) => {
  const field = typeof value === "object" && value !== null ? Reflect.get(value, key) : undefined;
  return typeof field === "string" ? field : null;
};

/** The id a notice shares with the result of the wake it caused. */
export const claudeNoticeRunId = (message: SDKMessage) =>
  message.type === "result"
    ? stringField(Reflect.get(message, "origin"), "runId")
    : stringField(message, "run_id");

export function claudeIdleFrame(
  message: SDKMessage,
  facts: {
    /** Claude hands a nested subagent's notice to its parent, so no root wake carries it. */
    readonly nestedNotice: boolean;
    readonly emptyWakeResult: boolean;
    readonly limitResult: boolean;
    readonly blockingRateLimit: boolean;
  },
): ClaudeIdleFrame {
  switch (message.type) {
    case "system":
      return message.subtype === "task_notification"
        ? {
            type: "notice",
            runId: claudeNoticeRunId(message),
            reachesRoot: !facts.nestedNotice && Reflect.get(message, "owned_by_subagent") !== true,
          }
        : { type: "other" };
    case "rate_limit_event":
      return { type: "limit", blocked: facts.blockingRateLimit };
    case "assistant":
      if (message.parent_tool_use_id !== null) return { type: "other" };
      if (message.error === "rate_limit") return { type: "limit", blocked: true };
      // The CLI writes some errors as its own reply; the result after it says what it was.
      return message.message.model === "<synthetic>" ? { type: "other" } : { type: "answer" };
    case "result":
      return {
        type: "result",
        runId: claudeNoticeRunId(message),
        outcome: facts.emptyWakeResult
          ? "empty"
          : facts.limitResult
            ? "limit"
            : message.is_error
              ? "error"
              : "answer",
      };
    default:
      return { type: "other" };
  }
}

/** What an idle frame does while the hold stands, and the hold after it: null once it has ended. */
export function stepClaudeLimitHold(
  hold: ClaudeLimitHold,
  frame: ClaudeIdleFrame,
  nowMs: number,
): { readonly hold: ClaudeLimitHold | null; readonly action: ClaudeLimitHoldAction } {
  switch (frame.type) {
    case "notice":
      return {
        action: "settle_task",
        hold: frame.reachesRoot
          ? {
              ...hold,
              notices: [
                ...hold.notices,
                { runId: frame.runId, expiresAtMs: nowMs + CLAUDE_NOTICE_DELIVERY_MS },
              ],
            }
          : hold,
      };
    case "limit":
      // Claude reports each window by itself, so one that is open does not undo one that is not.
      return {
        action: "skip",
        hold: { ...hold, wakeLimited: hold.wakeLimited || frame.blocked },
      };
    case "result": {
      const refused =
        frame.outcome === "empty" ||
        frame.outcome === "limit" ||
        (frame.outcome === "error" && hold.wakeLimited);
      if (!refused) return { action: "offer_wake", hold: null };
      // Without ids the oldest notice is the one Claude took up first.
      const delivered = hold.notices.findIndex(
        ({ runId }) => frame.runId === null || runId === null || runId === frame.runId,
      );
      return {
        action: "discard_wake",
        hold: {
          ...hold,
          wakeLimited: false,
          notices: hold.notices.filter((_, index) => index !== delivered),
        },
      };
    }
    case "answer":
      return { action: "offer_wake", hold: null };
    case "other":
      return { action: "buffer", hold };
  }
}
