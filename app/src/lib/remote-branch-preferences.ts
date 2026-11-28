import type { ProjectBranches, RemoteBranchPreference } from "@melonsmasher/noli-contracts";


/** Remote refs are preferred even when the checkout is on a stale local branch. */
export function preferredBase(list: ProjectBranches, defaultBranch: string | null | undefined, saved?: RemoteBranchPreference): string | null {
  const remote = list.branches.filter(b => b.remote);
  const exact = saved && remote.find(b => b.reference === saved.reference);
  if (exact) return exact.reference;
  // Remote names may differ between machines. Prefer the same branch on that machine's remote.
  const savedName = saved?.reference.replace(/^refs\/remotes\/[^/]+\//, "");
  const equivalent = savedName && remote.filter(b => b.reference.replace(/^refs\/remotes\/[^/]+\//, "") === savedName);
  if (equivalent && equivalent.length === 1) return equivalent[0]?.reference ?? null;
  return remote.find(b => b.reference === `refs/remotes/origin/${defaultBranch}`)?.reference
    ?? remote.find(b => b.reference.endsWith(`/${defaultBranch}`))?.reference
    ?? remote[0]?.reference
    ?? [list.current, defaultBranch && `refs/heads/${defaultBranch}`].find(ref => ref && list.branches.some(b => b.reference === ref))
    ?? list.branches[0]?.reference ?? null;
}

