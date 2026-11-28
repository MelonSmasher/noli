import type { ForgeRepositoryRef, TaskCoordinationObservation, TaskCoordinationSnapshot, TaskCoordinatorSelection } from "@melonsmasher/noli-contracts";

export function repositoryKey(repository: ForgeRepositoryRef): string {
  return JSON.stringify([repository.origin, repository.id.provider,
    repository.id.provider === "github" ? repository.id.repository_id : repository.id.project_id]);
}

export function selectionKey(selection: TaskCoordinatorSelection): string {
  return JSON.stringify([selection.coordinator_id, selection.domain_id]);
}

export function canTakeOver(observation: TaskCoordinationObservation | undefined): boolean {
  return !!observation?.reachable && observation.status.domain.stopped_ms !== null && observation.status.writer === null;
}

export function domainState(observation: TaskCoordinationObservation): string {
  if (!observation.reachable) return "Unreachable. Last observed state, not admission authority.";
  if (observation.status.domain.stopped_ms !== null) return observation.status.writer
    ? "Admissions stopped. The previous writer still needs a verified stop."
    : "Admissions and writer stopped.";
  return observation.status.writer ? "Default writer reserved" : "Ready for one default writer";
}

export function concurrentDomains(snapshot: TaskCoordinationSnapshot): boolean {
  const possible = new Set(snapshot.unavailable_domains.map(selectionKey));
  for (const observation of snapshot.domains) {
    if (!observation.reachable || observation.status.writer || observation.status.domain.stopped_ms === null) {
      possible.add(selectionKey(observation.status.domain.selection));
    }
  }
  if (snapshot.selected) possible.add(selectionKey(snapshot.selected));
  return possible.size > 1;
}
