import type { AgentOutput, SubagentInfo } from "@melonsmasher/noli-contracts";
import { type ConversationContext, type ConversationItem, type DirectUserSubmission, incomingMessage, toolMessage } from "@melonsmasher/noli-presentation/timeline";
import { childTimeline } from "./child-conversation";

/** Transport-neutral observations. Missing native kinds are not invented. */
export type ChildMessage = {
  id: string;
  createdMs: number;
  item: ConversationItem;
} & (
  | { kind: "brief" | "assistant" | "thinking" | "report" | "unknown_user" | "note"; text: string }
  | { kind: "user_steer"; text: string; delivery: "steer" | "follow_up" | "turn"; queued: boolean }
  | { kind: "parent_message" | "peer_message"; text: string; from: string; to: string }
  | { kind: "tool_call"; tool: string; callId: string; intent: string | null; arguments: unknown }
  | { kind: "tool_result"; tool: string; callId: string; text: string }
  | { kind: "status"; status: string; text: string }
);
export interface ChildSubmission extends DirectUserSubmission {
  id: string;
  createdMs: number;
  delivery: "steer" | "follow_up" | "turn";
}

function textItem(id: string, text: string, createdMs: number, agentId: string, context: ConversationContext): ConversationItem {
  return { id, binding_id: agentId, created_ms: createdMs, entry_id: null, turn_id: null, on_path: true,
    conversationContext: context, body: { kind: "assistant", blocks: [{ type: "text", text }], model: null, error: null, aborted: false } };
}
/** A successful explicit yield outranks final prose. Incomplete tool spans stay tools. */
export function childReport(items: readonly ConversationItem[], agent: SubagentInfo): { text: string; itemId: string } | null {
  let result: { text: string; itemId: string } | null = null;
  const failures = new Set(items.flatMap(item => item.body.kind === "tool_result" && item.body.is_error ? [item.body.call_id] : []));
  for (const item of items) {
    if (item.body.kind !== "assistant") continue;
    for (const block of item.body.blocks) {
      if (block.type !== "tool_call" || block.name.split(/[.:/]/).at(-1) !== "yield" || failures.has(block.call_id) || block.result?.is_error) continue;
      const args = block.arguments;
      if (!args || typeof args !== "object" || Array.isArray(args) || !("data" in args) || ("type" in args && Array.isArray(args.type))) continue;
      result = { text: typeof args.data === "string" ? args.data : JSON.stringify(args.data, null, 2) ?? "", itemId: item.id };
    }
  }
  if (result || agent.status !== "completed") return result;
  for (let index = items.length - 1; index >= 0; index--) {
    const item = items[index]!;
    if (item.body.kind !== "assistant") continue;
    const text = item.body.blocks.flatMap(block => block.type === "text" ? [block.text] : []).join("\n\n").trim();
    if (text) return { text, itemId: item.id };
  }
  return null;
}

export function childMessages(pages: AgentOutput[], agent: SubagentInfo, context: ConversationContext, submissions: readonly ChildSubmission[] = [], returnedReport?: string): ChildMessage[] {
  const items = childTimeline(pages, agent.id, { ...context, userMessages: submissions }, agent.effort);
  const report = returnedReport ? { text: returnedReport, itemId: "returned-report" } : childReport(items, agent);
  const messages: ChildMessage[] = [];
  const brief = agent.task?.trim();
  if (brief) {
    const item = textItem(`brief:${agent.id}`, brief, agent.created_at ?? 0, agent.id, context);
    item.presentation = "brief";
    messages.push({ kind: "brief", id: item.id, createdMs: item.created_ms, item, text: brief });
  }
  const matched = new Set<string>();
  for (const item of items) {
    const base = { id: item.id, createdMs: item.created_ms, item };
    const body = item.body;
    if (body.kind === "user_message" || body.kind === "marker") {
      const incoming = incomingMessage(body.text, context);
      if (incoming?.annotation.exchange) {
        const { from, to } = incoming.annotation.exchange;
        messages.push({ ...base, kind: from === context.parentId || from === context.parentName || to === context.parentId || to === context.parentName ? "parent_message" : "peer_message", text: incoming.text, from, to });
      } else if (item.annotation?.label.startsWith("You →")) {
        const submission = item.annotation.userSubmission === undefined ? undefined : submissions[item.annotation.userSubmission];
        if (submission) matched.add(submission.id);
        item.annotation = { ...item.annotation, receipt: "delivered" };
        messages.push({ ...base, kind: "user_steer", text: body.text, delivery: submission?.delivery ?? "steer", queued: false });
      } else if (!(brief && body.kind === "user_message" && body.text.trim() === brief)) {
        messages.push({ ...base, kind: body.kind === "user_message" ? "unknown_user" : "note", text: body.text });
      }
    } else if (body.kind === "tool_result") {
      messages.push({ ...base, kind: "tool_result", tool: body.tool, callId: body.call_id, text: body.text });
    } else if (body.kind === "assistant") {
      for (const block of body.blocks) {
        if (block.type === "text" && item.id !== report?.itemId) messages.push({ ...base, kind: "assistant", text: block.text });
        else if (block.type === "thinking") messages.push({ ...base, kind: "thinking", text: block.text });
        else if (block.type === "tool_call") {
          const communication = toolMessage(block, context);
          if (communication?.annotation.exchange) {
            const { from, to } = communication.annotation.exchange;
            messages.push({ ...base, kind: to === context.parentId || to === context.parentName ? "parent_message" : "peer_message", text: communication.text, from, to });
          } else messages.push({ ...base, kind: "tool_call", tool: block.name, callId: block.call_id, intent: block.intent ?? (block.arguments && typeof block.arguments === "object" && !Array.isArray(block.arguments) && typeof block.arguments.i === "string" ? block.arguments.i : null), arguments: block.arguments });
        }
      }
    }
  }
  // Admission is visible immediately, without claiming consumption or relabelling a parent message.
  for (const sent of submissions) {
    if (matched.has(sent.id)) continue;
    const item: ConversationItem = { ...textItem(sent.id, sent.text, sent.createdMs, agent.id, context), body: { kind: "user_message", text: sent.text }, annotation: { kind: "origin", label: `You → ${agent.agent} · ${sent.delivery === "follow_up" ? "Follow-up" : sent.delivery === "turn" ? "Turn" : "Steer"}`, receipt: "queued" } };
    messages.push({ kind: "user_steer", id: item.id, createdMs: item.created_ms, item, text: sent.text, delivery: sent.delivery, queued: true });
  }
  if (report) {
    const item = textItem(`report:${agent.id}:${report.itemId}`, report.text, items.at(-1)?.created_ms ?? 0, agent.id, context);
    item.presentation = "report";
    messages.push({ kind: "report", id: item.id, createdMs: item.created_ms, item, text: report.text });
  }
  return messages;
}

export interface ChildReadState { rootLive: boolean; connected: boolean; readOnly: boolean; superseded: boolean; closing: boolean; }
export function childReadReason(state: ChildReadState): string | null {
  if (state.closing) return "The application is closing.";
  if (state.superseded) return "Earlier conversations are read-only; current agents are not shown.";
  if (!state.connected) return "Machine offline. Showing saved observations; child controls are read-only.";
  if (!state.rootLive) return "Root process stopped. Showing saved observations; opening a child never starts it.";
  if (state.readOnly) return "Archived threads are read-only.";
  return null;
}
