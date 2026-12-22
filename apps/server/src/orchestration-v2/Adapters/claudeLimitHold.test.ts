import type { SDKMessage } from "@anthropic-ai/claude-agent-sdk";
import * as DateTime from "effect/DateTime";
import { describe, expect, it } from "vite-plus/test";

import {
  CLAUDE_NOTICE_DELIVERY_MS,
  claudeIdleFrame,
  claudeLimitHold,
  claudeLimitHoldStands,
  claudeNoticesPending,
  type ClaudeLimitHold,
  stepClaudeLimitHold,
} from "./claudeLimitHold.ts";

const NOW = 1_800_000_000_000;
const isoAt = (ms: number) => DateTime.formatIso(DateTime.makeUnsafe(ms));
const RESET = isoAt(NOW + 60_000);
const held = (unreadNotices: ReadonlyArray<string | null> = []) =>
  claudeLimitHold({ endedAtMs: NOW, resetAt: RESET, unreadNotices });

const message = (frame: object) => frame as unknown as SDKMessage;
const init = message({ type: "system", subtype: "init" });
const notice = (run_id: string, extra: object = {}) =>
  message({ type: "system", subtype: "task_notification", task_id: run_id, run_id, ...extra });
const assistant = (extra: { model?: string; error?: string; parent?: string } = {}) =>
  message({
    type: "assistant",
    parent_tool_use_id: extra.parent ?? null,
    error: extra.error,
    message: { model: extra.model ?? "claude-opus-5-6", content: [] },
  });
const result = (runId: string | null, is_error: boolean) =>
  message({
    type: "result",
    subtype: "success",
    is_error,
    ...(runId === null ? {} : { origin: { kind: "task-notification", runId } }),
  });

const NO_FACTS = {
  nestedNotice: false,
  emptyWakeResult: false,
  limitResult: false,
  blockingRateLimit: false,
};
const play = (
  hold: ClaudeLimitHold,
  frames: ReadonlyArray<readonly [SDKMessage, Partial<typeof NO_FACTS>?]>,
  nowMs = NOW,
) => {
  const actions: Array<string> = [];
  let current: ClaudeLimitHold | null = hold;
  for (const [frame, facts] of frames) {
    if (current === null) break;
    const step = stepClaudeLimitHold(
      current,
      claudeIdleFrame(frame, { ...NO_FACTS, ...facts }),
      nowMs,
    );
    actions.push(step.action);
    current = step.hold;
  }
  return { actions, hold: current };
};

describe("while a usage limit holds an idle Claude session", () => {
  it("a wake that is only refused becomes no run, in both forms Claude sends", () => {
    const refused = play(held(), [
      [notice("a")],
      [init],
      [assistant({ error: "rate_limit" })],
      [result("a", true)],
      [notice("b")],
      [init],
      [result("b", false), { emptyWakeResult: true }],
    ]);
    expect(refused.actions).toEqual([
      "settle_task",
      "buffer",
      "skip",
      "discard_wake",
      "settle_task",
      "buffer",
      "discard_wake",
    ]);
    expect(refused.hold).toEqual(held());
  });

  it.each([
    ["a reply", assistant()],
    ["another error", assistant({ error: "authentication_failed" })],
    ["a result with work in it", result(null, false)],
    ["an error result that is no limit", result(null, true)],
  ])("%s ends the hold and offers the wake", (_name, frame) => {
    expect(play(held(), [[init], [frame]])).toEqual({
      actions: ["buffer", "offer_wake"],
      hold: null,
    });
  });

  it.each([
    ["Claude's own error text", assistant({ model: "<synthetic>" }), {}],
    ["a subagent's refusal", assistant({ error: "rate_limit", parent: "toolu" }), {}],
    ["a limit that overage covers", message({ type: "rate_limit_event" }), {}],
  ])("%s does not decide the wake", (_name, frame, facts) => {
    const { hold } = play(held(), [[frame, facts]]);
    expect(hold?.wakeLimited).toBe(false);
  });

  it("an error result counts as refused after a blocking limit event, or by its own status", () => {
    const event = message({ type: "rate_limit_event" });
    expect(
      play(held(), [[event, { blockingRateLimit: true }], [result(null, true)]]).actions,
    ).toEqual(["skip", "discard_wake"]);
    expect(
      play(held(), [[event, { blockingRateLimit: true }], [event], [result(null, true)]]).actions,
    ).toEqual(["skip", "skip", "discard_wake"]);
    expect(play(held(), [[result(null, true), { limitResult: true }]]).actions).toEqual([
      "discard_wake",
    ]);
  });
});

describe("notices on their way to the transcript", () => {
  it("each waits for its own wake, even when two tasks end together", () => {
    const both = play(held(), [[notice("a")], [notice("b")], [init]]);
    const second = play(both.hold!, [[result("b", false), { emptyWakeResult: true }]]);
    expect(second.hold?.notices.map((entry) => entry.runId)).toEqual(["a"]);
    const unnamed = play(both.hold!, [[result(null, false), { emptyWakeResult: true }]]);
    expect(unnamed.hold?.notices.map((entry) => entry.runId)).toEqual(["b"]);
    const unknown = play(both.hold!, [[result("c", false), { emptyWakeResult: true }]]);
    expect(unknown.hold?.notices.map((entry) => entry.runId)).toEqual(["a", "b"]);
  });

  it("one that no wake takes up stops counting after a while", () => {
    const { hold } = play(held(["during-the-turn"]), [[notice("a")]]);
    expect(claudeNoticesPending(hold!, NOW + CLAUDE_NOTICE_DELIVERY_MS - 1)).toBe(true);
    expect(claudeNoticesPending(hold!, NOW + CLAUDE_NOTICE_DELIVERY_MS)).toBe(false);
  });

  it("one that goes to a subagent never counts", () => {
    const frames = [
      [notice("a", { owned_by_subagent: true })],
      [notice("b"), { nestedNotice: true }],
    ] as const;
    expect(play(held(), frames).hold?.notices).toEqual([]);
  });
});

it("stands until the reset, and without a usable reset until the account answers", () => {
  expect(claudeLimitHoldStands(held(), NOW + 59_999)).toBe(true);
  expect(claudeLimitHoldStands(held(), NOW + 60_000)).toBe(false);
  for (const resetAt of [null, "soon", isoAt(NOW)]) {
    const hold = claudeLimitHold({ endedAtMs: NOW, resetAt, unreadNotices: [] });
    expect(claudeLimitHoldStands(hold, NOW + 365 * 86_400_000)).toBe(true);
  }
});
