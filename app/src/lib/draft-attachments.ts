import { mergeDraftFiles, readDraftFiles } from "@melonsmasher/noli-presentation/composer";
import { readImage } from "./images";
import { store } from "./store.svelte";
import type { ComposerDraft } from "./composer-drafts";

/** Capture the destination before asynchronous file reads or navigation. */
export function attachDraftFiles(draft: ComposerDraft, source: File[] | (() => Promise<File[]>)): void {
  if (draft.reading || store.closing || (Array.isArray(source) && source.length === 0)) return;
  draft.attachmentError = "";
  draft.reading++;
  const read = (async () => {
    try {
      // Start the clipboard read at paste time, not after saved-input hydration.
      const [ready, files] = await Promise.all([
        store.composerDraftReady(draft),
        typeof source === "function" ? source() : source,
      ]);
      if (!ready) {
        throw new Error("Could not read the saved draft. Retry draft storage before attaching files.");
      }
      if (files.length === 0) return;
      const additions = await readDraftFiles(files, draft.images.length, readImage);
      const merged = mergeDraftFiles(draft.text, draft.images, additions);
      // No draft mutation until every file and aggregate delivery limit passes.
      if (additions.references.length) store.setComposerText(draft, merged.text);
      if (additions.images.length) store.setComposerImages(draft, merged.images);
    } catch (err) {
      draft.attachmentError = err instanceof Error ? err.message : typeof err === "string" ? err : "Could not attach file.";
    } finally {
      draft.reading--;
    }
  })();
  store.trackComposerAttachment(draft, read);
}
