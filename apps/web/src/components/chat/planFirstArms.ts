import { useAtomValue } from "@effect/atom-react";
import { Atom } from "effect/reactivity";

import { appAtomRegistry } from "../../rpc/atomRegistry";

/** Threads whose next message plans first, keyed by thread, valued by when it was armed. */
const planFirstArmsAtom = Atom.make<Readonly<Record<string, number>>>({}).pipe(Atom.keepAlive);

export function armPlanFirst(threadKey: string): void {
  appAtomRegistry.set(planFirstArmsAtom, {
    ...appAtomRegistry.get(planFirstArmsAtom),
    [threadKey]: Date.now(),
  });
}

/** With `arm`, clears only that arm, so a send never consumes one made while it was in flight. */
export function disarmPlanFirst(threadKey: string, arm?: number): void {
  const current = appAtomRegistry.get(planFirstArmsAtom);
  if (current[threadKey] === undefined || (arm !== undefined && current[threadKey] !== arm)) return;
  const { [threadKey]: _removed, ...rest } = current;
  appAtomRegistry.set(planFirstArmsAtom, rest);
}

export function readPlanFirstArm(threadKey: string): number | undefined {
  return appAtomRegistry.get(planFirstArmsAtom)[threadKey];
}

export function usePlanFirstArmed(threadKey: string): boolean {
  return useAtomValue(planFirstArmsAtom)[threadKey] !== undefined;
}
