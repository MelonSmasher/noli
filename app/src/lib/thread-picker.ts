import type { HistoryPage, MachineView, ThreadSummary, UiCommand } from "@melonsmasher/noli-contracts";
import { contextReferenceSource, type ContextReference, referenceSearchScore } from "@melonsmasher/noli-presentation/composer";
import { isSnoozed } from "./snooze";
import { watchWake } from "./watch-wake";

export interface ThreadPickerServer {
  threads: Record<string, ThreadSummary>;
  synced: boolean;
  infoReady: boolean;
  info: { server_id: string } | null;
  generation: number;
  loadingError: string | null;
}
export interface ThreadCandidate {
  key: string;
  machineId: string;
  serverId: string;
  device: string;
  generation: number;
  thread: ThreadSummary;
  snoozed: boolean;
  status: string;
}
export const THREAD_SNAPSHOT_BYTES = 16 * 1024;
export const THREAD_HISTORY_LIMIT = 50;

/** Only authenticated, synchronized inbox rows may identify a live source. */
export function threadCandidates(machines: MachineView[], servers: Record<string, ThreadPickerServer>, current: { machineId: string; threadId: string } | null, query: string, now = Date.now()): ThreadCandidate[] {
  const currentMachine = machines.find(machine => machine.machine.id === current?.machineId);
  const currentServer = currentMachine?.state.state === "connected" ? currentMachine.state.server.server_id : null;
  const matches: { candidate: ThreadCandidate; score: number }[] = [];
  for (const { machine, state } of machines) {
    const server = servers[machine.id];
    if (state.state !== "connected" || !server?.synced || !server.infoReady || !server.info?.server_id || server.info.server_id !== state.server.server_id) continue;
    for (const thread of Object.values(server.threads)) {
      if (thread.state !== "active" || thread.settlement.settled || !thread.binding_id || (thread.id === current?.threadId && (machine.id === current.machineId || state.server.server_id === currentServer))) continue;
      const device = machine.label || machine.id;
      const status = thread.activity === "needs_input" ? "Waiting for input" : thread.activity === "idle" ? "Idle" : thread.activity[0]!.toUpperCase() + thread.activity.slice(1);
      const snoozed = isSnoozed(thread, now);
      const score = referenceSearchScore(query, thread.title || "Untitled", `${device} ${status} ${snoozed ? "snoozed" : ""}`);
      if (score > 0) matches.push({ score, candidate: { key: `${machine.id}/${thread.id}`, machineId: machine.id, serverId: state.server.server_id, device, generation: server.generation, thread: { ...thread }, snoozed, status } });
    }
  }
  return matches.sort((a, b) => b.score - a.score || b.candidate.thread.last_activity_ms - a.candidate.thread.last_activity_ms || a.candidate.key.localeCompare(b.candidate.key)).slice(0, 12).map(match => match.candidate);
}

/** Bound both UTF-8 snapshot size and canonical JSON's worst-case escaping. */
function boundedText(text: string, bytes: number): string {
  const encoded = new TextEncoder().encode(text.slice(0, bytes));
  return new TextDecoder().decode(encoded.subarray(0, bytes), { stream: true });
}

export function threadSnapshot(candidate: ThreadCandidate, history: HistoryPage): string {
  const bindingId = candidate.thread.binding_id;
  if (!bindingId) throw new Error("This thread has no recorded conversation.");
  const heading = `Thread: ${candidate.thread.title || "Untitled"}\nDevice: ${candidate.device}\nStatus: ${candidate.status}${candidate.snoozed ? " · Snoozed" : ""}\nBinding: ${bindingId}\n\n`;
  let snapshot = boundedText(heading, 2048);
  let remaining = THREAD_SNAPSHOT_BYTES - new TextEncoder().encode(snapshot).length;
  const entries: string[] = [];
  // Keep the newest readable messages when the bounded history page is large.
  for (const item of [...history.items].reverse()) {
    if (!item.on_path || item.binding_id !== bindingId) continue;
    const body = item.body;
    let text: string;
    // A watch wake's text is its status; Noli, not the user, sent it.
    if (body.kind === "prompt" && watchWake(body)) { if (body.state !== "sent") continue; text = `System: ${body.text}`; }
    else if (body.kind === "user_message" || (body.kind === "prompt" && body.state === "sent")) text = `User: ${body.text}`;
    else if (body.kind === "assistant") text = `Assistant: ${body.blocks.filter(block => block.type === "text").map(block => block.text).join("\n")}`;
    else continue;
    if (!text.slice(text.indexOf(":") + 1).trim()) continue;
    const entry = boundedText(text, Math.max(0, remaining - 2));
    if (!entry) break;
    entries.push(entry);
    remaining -= new TextEncoder().encode(entry).length + 2;
    if (remaining <= 2) break;
  }
  snapshot += entries.reverse().join("\n\n");
  return snapshot;
}

type HistoryRead = (machineId: string, command: Extract<UiCommand, { command: "threads.binding_history" }>) => Promise<HistoryPage>;

/** Selection reads history only. Public provenance grants no read authority. */
export async function captureThreadReference(candidate: ThreadCandidate, readHistory: HistoryRead, current: () => boolean, capturedAt = Date.now()): Promise<string> {
  const ensureCurrent = () => { if (!current()) throw new Error("The conversation or referenced thread changed. Select the thread again."); };
  ensureCurrent();
  const bindingId = candidate.thread.binding_id;
  if (!bindingId) throw new Error("This thread has no recorded conversation.");
  if (!candidate.serverId) throw new Error("The referenced thread has no verified server identity.");
  const history = await readHistory(candidate.machineId, { command: "threads.binding_history", thread_id: candidate.thread.id, binding_id: bindingId, before: null, limit: THREAD_HISTORY_LIMIT });
  ensureCurrent();
  const reference: ContextReference = { version: 1, kind: "thread", label: (candidate.thread.title || "Untitled").slice(0, 512), mode: "live", text: threadSnapshot(candidate, history), capturedAt, source: { machineId: candidate.machineId, serverId: candidate.serverId, threadId: candidate.thread.id } };
  return contextReferenceSource(reference);
}
