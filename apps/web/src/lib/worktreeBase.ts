import type { EnvironmentProject } from "@noli/client-runtime/state/shell";
import type { DraftSessionState } from "../composerDraftStore";
import { useEnvironmentQuery } from "../state/query";
import { readWorktreeBaseBranch, useWorktreeBaseBranch } from "../worktreeRepositoryChoiceStore";
import { runAtomCommand } from "@noli/client-runtime/state/runtime";
import { readRefExists } from "@noli/client-runtime/state/vcs";
import type { EnvironmentId, ThreadId } from "@noli/contracts";
import * as Effect from "effect/Effect";
import { Atom, AtomRegistry } from "effect/reactivity";
import { shallow } from "zustand/shallow";
import { resolveDefaultWorktreeBaseBranch } from "../components/BranchToolbar.logic";
import { vcsEnvironment } from "../state/vcs";

interface WorktreeBaseTarget {
  readonly environmentId: EnvironmentId;
  readonly cwd: string;
  readonly remembered: string;
}

/**
 * The picker may fill an empty base while a send is waiting for refs. A manual pick cancels the
 * send, unless `acceptsPick` says the draft stays on its machine, where the pick is the answer.
 */
export function matchesDraftDuringBaseLookup(
  original: DraftSessionState,
  latest: DraftSessionState | null,
  acceptsPick = false,
) {
  if (latest === original) return true;
  if (original.envMode !== "worktree" || original.branch !== null || latest?.branch == null)
    return false;
  const isPick = acceptsPick && latest.environmentSelection === "manual";
  // A pick writes these routing fields; everything else must still be the draft that was sent.
  const routing = isPick
    ? {
        branchAutomatic: latest.branchAutomatic,
        environmentSelection: latest.environmentSelection,
        loadBalancedEnvironmentId: latest.loadBalancedEnvironmentId,
      }
    : {
        branchAutomatic: true,
        environmentSelection: original.environmentSelection ?? "auto",
        loadBalancedEnvironmentId: original.loadBalancedEnvironmentId ?? null,
      };
  // A key left out and a key set to undefined mean the same here, but not to `shallow`.
  const unset = {
    branchAutomatic: undefined,
    environmentSelection: undefined,
    loadBalancedEnvironmentId: undefined,
  };
  return shallow<object>(
    { ...unset, ...latest },
    { ...unset, ...original, branch: latest.branch, ...routing },
  );
}

/** A failed lookup returns null. A successful listing can have no base, e.g. a plain folder. */
export async function readWorktreeBase(
  registry: AtomRegistry.AtomRegistry,
  { environmentId, cwd, remembered }: WorktreeBaseTarget,
  branch: string | null,
  signal = AbortSignal.timeout(5_000),
) {
  for (const name of new Set([branch, remembered])) {
    if (!name) continue;
    const exists = await readRefExists(
      registry,
      vcsEnvironment.readRefs,
      { environmentId, cwd, name },
      signal,
    );
    if (exists === null) return null;
    if (exists) return { branch: name };
  }
  // The picker's cached first page can still list the branch the fresh lookup just ruled out.
  const result = await runAtomCommand(
    registry,
    vcsEnvironment.readRefs,
    { environmentId, input: { cwd, limit: 2, refresh: true } },
    { signal, reportFailure: false },
  );
  return result._tag === "Success"
    ? { branch: resolveDefaultWorktreeBaseBranch(result.value.refs) }
    : null;
}

// Share the fresh lookup between the toolbar and details panel for this draft only.
const rememberedWorktreeBaseAtom = Atom.family(
  (target: WorktreeBaseTarget & { readonly threadId: ThreadId }) =>
    Atom.make((get) =>
      Effect.promise(async (signal) => {
        const result = await readWorktreeBase(
          get.registry,
          target,
          null,
          AbortSignal.any([signal, AbortSignal.timeout(5_000)]),
        );
        return result?.branch ?? null;
      }),
    ),
);

// Multi-model sends force a worktree without changing the draft's selected workspace.
// The picker and send must use the same base, leaving the local checkout intact on exit.
export function usesCheckoutBranch(draft: DraftSessionState | null) {
  return (
    draft?.envMode === "local" &&
    !draft.worktreePath &&
    !draft.checkoutPullRequest &&
    (!draft.branch || draft.branchAutomatic === true) &&
    !draft.promotedTo
  );
}

function rememberedBaseAtom(project: EnvironmentProject, threadId: ThreadId, remembered: string) {
  return rememberedWorktreeBaseAtom({
    environmentId: project.environmentId,
    threadId,
    cwd: project.workspaceRoot,
    remembered,
  });
}

// Keep the destination's result mounted until the retargeted composer has subscribed to it.
export function prepareRememberedWorktreeBase(
  registry: AtomRegistry.AtomRegistry,
  project: EnvironmentProject | null,
  threadId: ThreadId,
) {
  if (!project) return;
  const remembered = readWorktreeBaseBranch(project);
  if (!remembered) return;
  const atom = rememberedBaseAtom(project, threadId, remembered);
  const release = registry.mount(atom);
  const previous = registry.get(atom);
  if (!previous.waiting && previous._tag === "Success" && previous.value === null) {
    registry.refresh(atom);
  }
  return {
    ready: Effect.runPromise(AtomRegistry.getResult(registry, atom, { suspendOnWaiting: true })),
    [Symbol.dispose]: release,
  };
}

/** Undefined when no preference applies, null until a usable base is confirmed. */
export function useRememberedWorktreeBase(project: EnvironmentProject | null, threadId: ThreadId) {
  const remembered = useWorktreeBaseBranch(project);
  const query = useEnvironmentQuery(
    remembered && project ? rememberedBaseAtom(project, threadId, remembered) : null,
  );
  return remembered ? query.data : undefined;
}
