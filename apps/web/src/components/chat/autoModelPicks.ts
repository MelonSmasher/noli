import { useAtomValue } from "@effect/atom-react";
import { Atom } from "effect/reactivity";

import { appAtomRegistry } from "../../rpc/atomRegistry";

/**
 * New threads whose first message asks the server to choose the model (Auto), keyed by thread.
 * Kept beside the draft's own selection, which stays the fallback and the picker's open tab.
 */
const autoModelPicksAtom = Atom.make<ReadonlySet<string>>(new Set<string>()).pipe(Atom.keepAlive);

export function pickAutoModel(threadKey: string): void {
  const current = appAtomRegistry.get(autoModelPicksAtom);
  if (current.has(threadKey)) return;
  appAtomRegistry.set(autoModelPicksAtom, new Set(current).add(threadKey));
}

export function clearAutoModel(threadKey: string): void {
  const current = appAtomRegistry.get(autoModelPicksAtom);
  if (!current.has(threadKey)) return;
  const next = new Set(current);
  next.delete(threadKey);
  appAtomRegistry.set(autoModelPicksAtom, next);
}

export function readAutoModelPick(threadKey: string): boolean {
  return appAtomRegistry.get(autoModelPicksAtom).has(threadKey);
}

export function useAutoModelPicked(threadKey: string): boolean {
  return useAtomValue(autoModelPicksAtom).has(threadKey);
}
