import { store } from "./store.svelte";
import { contextReferenceSource, parseContextReferences, type ContextReference, literalAt } from "@melonsmasher/noli-presentation/composer";

export async function insertContext(reference: ContextReference, originScopeKey = store.composerKey): Promise<void> {
  const draft = store.composerDraft(originScopeKey);
  if (originScopeKey !== store.composerKey || store.closing) throw new Error("The selected conversation changed. Capture this context again.");
  if (!(await store.composerDraftReady(draft))) throw new Error("Draft storage is unavailable; context was not inserted.");
  if (originScopeKey !== store.composerKey || draft !== store.composerDraft(store.composerKey) || store.closing) throw new Error("The selected conversation changed. Capture this context again.");
  const token = contextReferenceSource(reference);
  if (literalAt(draft.text, draft.text.length)) throw new Error("Close the code literal before inserting context.");
  const prefix = `${draft.text}${draft.text && !/\s$/.test(draft.text) ? " " : ""}`;
  const text = `${prefix}${token} `;
  if (!parseContextReferences(text).some(reference => reference.start === prefix.length && reference.source === token)) throw new Error("Close the code literal before inserting context.");
  store.setComposerText(draft, text);
}
