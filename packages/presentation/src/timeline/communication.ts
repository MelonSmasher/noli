import type { AssistantBlock, TimelineItem, ToolResultInfo } from "@melonsmasher/noli-contracts";

export interface DirectUserSubmission {
  text: string;
  /** Maximum observed native timestamp before the direct send was admitted. */
  afterCreatedMs: number;
  /** Native user span IDs observed before admission, not frontend row keys. */
  existingUserIds: readonly string[];
}

export interface ConversationContext {
  agentId?: string;
  agentName?: string;
  agents?: readonly { id: string; name: string }[];
  parentId?: string | null;
  parentName?: string | null;
  /** Successful direct Noli submissions, matched once beyond their history boundary. */
  userMessages?: readonly DirectUserSubmission[];
}

export interface MessageAnnotation {
  kind: "communication" | "note" | "origin";
  label: string;
  /** Index of the exact direct submission matched by childTimeline. */
  userSubmission?: number;
  receipt?: "sending" | "delivered" | "queued" | "partial" | "failed" | "unknown" | "saved";
  /** Observed result only; never a copy of the outgoing prose. */
  detail?: string;
  /** Explicit native endpoints; @current denotes the displayed conversation. */
  exchange?: { from: string; to: string };
}

/** Local presentation metadata; deliberately not part of the wire protocol. */
export type ConversationItem = TimelineItem & { conversationContext?: ConversationContext; annotation?: MessageAnnotation; presentation?: "brief" | "report" };
type ToolBlock = Extract<AssistantBlock, { type: "tool_call" }>;

function recipientLabel(recipient: string, context?: ConversationContext): string {
  if (recipient === "all") return "Message to all agents";
  if (context?.parentId === recipient || context?.parentName === recipient) return `Message to parent · ${recipient}`;
  return `Message to ${recipient}`;
}

function delivery(result: ToolResultInfo | null | undefined, active: boolean, recipient?: string): Pick<MessageAnnotation, "receipt" | "detail"> {
  if (!result) return { receipt: active ? "sending" : "unknown" };
  const text = result.text.trim();
  // Native bridge spans omit isError. Recognize only the documented receipts,
  // never interpret arbitrary output as successful delivery.
  if (result.is_error || /^Failed:|^Cannot send a message to yourself\.$|^Message delivery failed\./.test(text)) return { receipt: "failed", detail: result.text };
  if (recipient && text === `Delivered to ${recipient}.`) return { receipt: "delivered" };
  if (recipient && text === `Queued for ${recipient} (was parked; revived).`) return { receipt: "queued", detail: result.text };
  if (recipient === "all") {
    const count = /^Broadcast delivered to (\d+) of (\d+) peer\(s\)\.(?:\n|$)/.exec(text);
    if (count) {
      const delivered = Number(count[1]), total = Number(count[2]);
      return { receipt: delivered === total && total > 0 ? "delivered" : delivered > 0 ? "partial" : "failed", detail: result.text };
    }
    if (text === "No live peers to broadcast to.") return { receipt: "failed", detail: result.text };
  }
  return { receipt: "unknown", detail: result.text };
}

/** Only complete, schema-established calls qualify; file writes remain tools. */
export function toolMessage(block: ToolBlock, context?: ConversationContext, active = false): { text: string; annotation: MessageAnnotation } | null {
  let name = block.name;
  let args = block.arguments !== null && typeof block.arguments === "object" && !Array.isArray(block.arguments)
    ? block.arguments as Record<string, unknown> : null;
  if (name === "write" && args?.path === "xd://context_notes" && typeof args.content === "string") {
    try {
      const decoded: unknown = JSON.parse(args.content);
      args = decoded !== null && typeof decoded === "object" && !Array.isArray(decoded) ? decoded as Record<string, unknown> : null;
      name = "context_notes";
    } catch { return null; }
  }
  if (name === "context_notes" && typeof args?.text === "string" && args.text.trim()) {
    const status = block.result?.is_error ? { receipt: "failed" as const, detail: block.result.text }
      : block.result?.text.trim() === "Context notes saved." ? { receipt: "saved" as const }
      : delivery(block.result, active);
    return { text: args.text, annotation: { kind: "note", label: "Internal note", ...status } };
  }
  if (name !== "write" || !args || typeof args.path !== "string" || typeof args.content !== "string" || !args.content.trim()) return null;
  // No selectors, extraction paths, URI credentials, or clipped pseudo-JSON.
  const match = /^agent:\/\/([A-Za-z0-9_][A-Za-z0-9_.-]*)\/?$/.exec(args.path);
  if (!match) return null;
  const recipient = match[1]!;
  // Native messaging rejects sending to oneself. It is not a notebook API.
  return { text: args.content, annotation: { kind: "communication", label: recipientLabel(recipient, context), exchange: { from: context?.agentId ?? "@current", to: recipient }, ...delivery(block.result, active, recipient) } };
}

/** Exact native harness envelopes only. User-authored lookalikes are escaped upstream. */
export function incomingMessage(text: string, context?: ConversationContext): { text: string; annotation: MessageAnnotation } | null {
  // OMP's display-only main-session relay; both endpoints are explicitly
  // present. It is not a new send, so do not invent a delivery receipt.
  const relay = /^\[IRC `([A-Za-z0-9_.-]+)` → `([A-Za-z0-9_.-]+)`\]\n\n([\s\S]+)$/.exec(text);
  if (relay) return { text: relay[3]!, annotation: { kind: "communication", label: `${relay[1]} → ${relay[2]}`, exchange: { from: relay[1]!, to: relay[2]! } } };
  const parent = /^(?:\[Wait interrupted by message\]\s*)?<irc from="parent" agent="([A-Za-z0-9_.-]+)">\n([\s\S]*?)\n<\/irc>\s*$/.exec(text);
  if (parent) return { text: parent[2]!, annotation: { kind: "communication", label: `Message from parent · ${parent[1]}`, exchange: { from: parent[1]!, to: context?.agentId ?? "@current" }, receipt: "delivered" } };
  const incoming = /^<irc>\nIncoming IRC message from agent `([A-Za-z0-9_.-]+)`(?: \(reply to [^\n]+\))?:\n\n([\s\S]*?)\n+(If response expected, reply via `write`[^\n]*)\n<\/irc>\s*$/.exec(text);
  if (!incoming) return null;
  const sender = incoming[1]!;
  // Require the full native footer as well as the opening marker. A partial
  // page or arbitrary '<irc>' text must not acquire a forged origin label.
  const direct = `If response expected, reply via \`write\` (\`path: "agent://${sender}"\`, \`content: "…"\`); may finish current step first. No one replies on your behalf.`;
  const relayed = `If response expected, reply via \`write\` (\`path: "agent://${sender}"\`, \`content: "…"\`), when available; otherwise what you \`yield\` or say last this turn is delivered to \`${sender}\` when you stop.`;
  if (incoming[3] !== direct && incoming[3] !== relayed) return null;
  const parentSender = context?.parentId === sender || context?.parentName === sender;
  const body = incoming[2]!.replace(/\n+Sent while waiting\/working\. Active interruptible wait stopped early for immediate reading\.\s*$/, "");
  return { text: body.trimEnd(), annotation: { kind: "communication", label: `Message from ${parentSender ? "parent · " : ""}${sender}`, exchange: { from: sender, to: context?.agentId ?? "@current" }, receipt: "delivered" } };
}
