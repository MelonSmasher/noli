import type { ContextReference } from "@melonsmasher/noli-presentation/composer";
export const CONTEXT_FILE_EVENT = "noli-context-file";
export const CONTEXT_SOURCE_EVENT = "noli-context-source";
export function revealContextFile(reference: ContextReference) {
  window.dispatchEvent(new CustomEvent(CONTEXT_FILE_EVENT, { detail: reference }));
}
export function revealContextSource(reference: ContextReference) {
  window.dispatchEvent(new CustomEvent(CONTEXT_SOURCE_EVENT, { detail: reference }));
}
