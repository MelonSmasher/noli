import type { ConversationItem } from "@melonsmasher/noli-presentation/timeline";

export interface ChildCompletion { id: string; status: "completed" | "failed" | "aborted"; report: string | null; createdMs: number; sourceId: string; }
const cachedCompletions = new WeakMap<readonly ConversationItem[], ChildCompletion[]>();
// Items are replaced, never edited: each is parsed once, not on every
// transcript change of a long thread (#326).
const itemCompletions = new WeakMap<ConversationItem, ChildCompletion[]>();
const completionTools: Record<string, true> = { task: true, wait: true, wait_for_completion: true };

/** Progress and lifecycle rosters use different names for the same state. */
export function completionStatus(status: string): string {
  if (["completed", "idle", "parked", "done"].includes(status)) return "completed";
  if (["aborted", "terminated", "stopped"].includes(status)) return "aborted";
  return status;
}

/** Repair cached raw transitions too; active observations keep genuine reruns. */
export function completionTransitions<T extends { status: string }>(events: readonly T[]): T[] {
  const result: T[] = [];
  let previous: string | undefined;
  for (const event of events) {
    const status = completionStatus(event.status);
    if (status !== previous && ["completed", "failed", "aborted"].includes(status)) result.push({ ...event, status });
    previous = status;
  }
  return result;
}
/** Best-effort native task-result envelopes, only in tool results/markers.
 * Never inspect user messages or arbitrary assistant prose for harness metadata.
 */
export function childCompletions(items: readonly ConversationItem[]): ChildCompletion[] {
  const work = deriveChildCompletions(items);
  let step = work.next();
  while (!step.done) step = work.next();
  return step.value;
}

/** Immutable transcript observations are scanned once, cooperatively. */
export function* deriveChildCompletions(items: readonly ConversationItem[]): Generator<void, ChildCompletion[]> {
  const cached = cachedCompletions.get(items);
  if (cached) return cached;
  let processed = 0;
  const completions: ChildCompletion[] = [];
  for (const item of items) {
    if (++processed % 128 === 0) yield;
    let found = itemCompletions.get(item);
    if (!found) {
      found = [];
      const body = item.body;
      const texts = body.kind === "tool_result" && Object.hasOwn(completionTools, body.tool.split(/[.:/]/).at(-1)!) ? [{ text: body.text, sourceId: item.id }]
        : body.kind === "marker" ? [{ text: body.text, sourceId: item.id }]
        : body.kind === "assistant" ? body.blocks.flatMap(block => block.type === "tool_call" && Object.hasOwn(completionTools, block.name.split(/[.:/]/).at(-1)!) && block.result ? [{ text: block.result.text, sourceId: `tool:${block.call_id}` }] : []) : [];
      for (const { text, sourceId } of texts) {
        for (const envelope of text.matchAll(/<task-result\b([^>]*)>\s*([\s\S]*?)\s*<\/task-result>/g)) {
          const id = /\bid="([A-Za-z0-9_.-]+)"/.exec(envelope[1]!)?.[1];
          const status = /\bstatus="(completed|failed|aborted)"/.exec(envelope[1]!)?.[1] as ChildCompletion["status"] | undefined;
          if (!id || !status) continue;
          const report = /<output>\n?([\s\S]*?)\n?<\/output>/.exec(envelope[2]!)?.[1] ?? null;
          found.push({ id, status, report, createdMs: item.created_ms, sourceId });
        }
      }
      itemCompletions.set(item, found);
    }
    completions.push(...found);
  }
  cachedCompletions.set(items, completions);
  return completions;
}
