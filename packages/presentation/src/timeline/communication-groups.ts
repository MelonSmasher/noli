import type { ConversationRow } from "./activity";
import type { ConversationContext } from "./communication";
import type { SubagentIdentity } from "./subagent-rows";
import type { AgentStatus } from "./subagent-model";

export type MessageRow = Extract<ConversationRow, { kind: "message" }>;
export type AgentExchangeRow = {
  id: string;
  kind: "exchange";
  participants: [string, string];
  messages: MessageRow[];
};
/** How a sub-agent's run ended when it woke its parent. */
export type WakeStatus = Extract<AgentStatus, "done" | "failed" | "stopped">;
export type SubagentRow = { id: string; kind: "subagents"; agents: SubagentIdentity[]; createdMs: number; notification?: { status: WakeStatus; createdMs: number; report?: string } };
export type GroupedConversationRow = (ConversationRow | AgentExchangeRow | SubagentRow) & { foldedTurn?: boolean };

/** Keep an exchange together within a user turn, without swallowing other activity. */
export function groupCommunicationRows(rows: ConversationRow[], context: ConversationContext = {}, childView = false): GroupedConversationRow[] {
  const work = deriveCommunicationRows(rows, context, childView);
  let step = work.next();
  while (!step.done) step = work.next();
  return step.value;
}

/** Cooperative equivalent of the canonical root/child exchange grouping. */
export function* deriveCommunicationRows(rows: ConversationRow[], context: ConversationContext = {}, childView = false): Generator<void, GroupedConversationRow[]> {
  let processed = 0;
  const result: GroupedConversationRow[] = [];
  const groups = new Map<string, AgentExchangeRow>();
  const agents = [...(context.agents ?? [])];
  if (context.agentId && !agents.some(agent => agent.id === context.agentId)) agents.push({ id: context.agentId, name: context.agentName ?? context.agentId });
  if (context.parentId && !agents.some(agent => agent.id === context.parentId)) agents.push({ id: context.parentId, name: context.parentName ?? context.parentId });
  const endpoint = (value: string) => {
    if (value === "@current") return context.agentId ?? "@current";
    const byId = agents.find(agent => agent.id === value);
    if (byId) return byId.id;
    const matches = agents.filter(agent => agent.name === value);
    return matches.length === 1 ? matches[0]!.id : value;
  };
  const labels = new Map(agents.map(agent => [agent.id, agent.name]));
  labels.set("all", "All agents");
  labels.set("@current", context.agentName ?? "This agent");
  for (const row of rows) {
    if (++processed % 128 === 0) yield;
    if (row.kind !== "message" || row.annotation?.kind !== "communication" || !row.annotation.exchange) {
      if (childView || (row.kind === "message" && (row.item.body.kind === "prompt" || row.item.body.kind === "user_message"))) groups.clear();
      result.push(row);
      continue;
    }
    const from = endpoint(row.annotation.exchange.from);
    const to = endpoint(row.annotation.exchange.to);
    const pair = [from, to].sort();
    const key = JSON.stringify(pair);
    if (childView && !groups.has(key)) groups.clear();
    const fromLabel = labels.get(from) ?? from;
    const toLabel = labels.get(to) ?? to;
    const message: MessageRow = { ...row, annotation: { ...row.annotation, label: `${fromLabel} → ${toLabel}` } };
    const group = groups.get(key);
    if (group) group.messages.push(message);
    else {
      const created: AgentExchangeRow = { id: `exchange:${row.id}`, kind: "exchange", participants: [fromLabel, toLabel], messages: [message] };
      groups.set(key, created);
      result.push(created);
    }
  }
  if (!childView) return result;
  const inline: GroupedConversationRow[] = [];
  for (const row of result) {
    if (++processed % 128 === 0) yield;
    if (row.kind === "exchange" && row.messages.length <= 3) inline.push(...row.messages);
    else inline.push(row);
  }
  return inline;
}
