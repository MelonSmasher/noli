import { clientCall, UiError, type ResultFor } from "./api";
import { contextReferenceSource, parseContextReferences, type ContextReference } from "@melonsmasher/noli-presentation/composer";
import { mapBounded } from "./bounded";

/** Live references prepared at once per send; each is two RPCs (delegate, then activate). */
const REFERENCE_CONCURRENCY = 4;

export interface PreparedThreadReferences { text: string; capturedOnly: string[] }

/** Public chip identifiers are provenance, never credentials. Permission is issued at send time. */
export async function prepareThreadReferences(text: string, machineId: string, threadId: string, current: () => boolean): Promise<PreparedThreadReferences> {
  const references = parseContextReferences(text).filter(item => item.reference.kind === "thread" && item.reference.mode === "live");
  if (!references.length) return { text, capturedOnly: [] };
  const ensureCurrent = () => { if (!current()) throw new Error("The conversation changed. Your message was not sent."); };
  ensureCurrent();
  let destination: ResultFor<"context.reference_prepare">["result"];
  try { destination = (await clientCall(machineId, { command: "context.reference_prepare", thread_id: threadId })).result; }
  catch (error) {
    ensureCurrent();
    if (!(error instanceof UiError) || error.class !== "capability" || references.some(item => !item.reference.text.trim())) throw error;
    let captured = text;
    for (const item of [...references].reverse()) {
      const { referenceId: _oldReference, ...source } = item.reference.source;
      captured = captured.slice(0, item.start) + contextReferenceSource({ ...item.reference, mode: "captured", source }) + captured.slice(item.end);
    }
    return { text: captured, capturedOnly: [...new Set(references.map(item => item.reference.label))] };
  }
  ensureCurrent();
  // Each reference's delegate → activate chain stays ordered; distinct
  // references run concurrently, bounded so a long message cannot flood a machine.
  const unique = [...new Map(references.map(item => [item.source, item])).values()];
  for (const { reference: { source } } of unique) {
    if (!source.machineId || !source.threadId || !source.serverId) throw new Error("This live thread reference has no verified source identity. Select the thread again.");
  }
  const prepared = await mapBounded(unique, REFERENCE_CONCURRENCY, async (item): Promise<{ reference: ContextReference; captured: boolean }> => {
    const reference = item.reference;
    const source = reference.source;
    const sourceMachine = source.machineId!, sourceThread = source.threadId!;
    let issued: string | undefined;
    try {
      const { result: grant } = await clientCall(sourceMachine, { command: "context.reference_delegate", thread_id: sourceThread, destination });
      issued = grant.reference_id;
      ensureCurrent();
      if (grant.source.server_id !== source.serverId || grant.source.thread_id !== source.threadId || grant.destination.server_id !== destination.server_id || grant.destination.machine_id !== destination.machine_id || grant.destination.thread_id !== destination.thread_id || grant.destination.binding_id !== destination.binding_id) throw new Error("The referenced server or owning conversation identity changed. Select the thread again.");
      await clientCall(machineId, { command: "context.reference_activate", thread_id: threadId, source_machine_id: grant.source.machine_id, reference_id: grant.reference_id });
      ensureCurrent();
      return { reference: { ...reference, source: { ...source, referenceId: grant.reference_id } }, captured: false };
    } catch (error) {
      if (issued) {
        try { await clientCall(sourceMachine, { command: "context.reference_revoke", thread_id: sourceThread, reference_id: issued }); }
        catch { /* The source bounds unactivated grants; never treat cleanup failure as authorization success. */ }
      }
      ensureCurrent();
      if (!(error instanceof UiError) || !["transport", "unavailable", "capability"].includes(error.class) || !reference.text.trim()) throw error;
      const { referenceId: _oldReference, ...capturedSource } = source;
      return { reference: { ...reference, mode: "captured", source: capturedSource }, captured: true };
    }
  });
  const replacements = new Map<string, ContextReference>(unique.map((item, index) => [item.source, prepared[index]!.reference]));
  const capturedOnly = unique.flatMap((item, index) => prepared[index]!.captured ? [item.reference.label] : []);
  let result = text;
  for (const item of [...references].reverse()) result = result.slice(0, item.start) + contextReferenceSource(replacements.get(item.source)!) + result.slice(item.end);
  return { text: result, capturedOnly };
}
