import type { Project } from "@melonsmasher/noli-contracts";

type ProjectIdentity = Pick<Project, "id" | "repository">;
type Checkout = { key: string; project: ProjectIdentity };

function repositoryKey(project: ProjectIdentity): string | undefined {
  const repository = project.repository;
  const stable = repository?.stable;
  if (repository?.origin && stable && repository.forge === stable.provider) {
    const id = stable.provider === "github" ? stable.repository_id : stable.project_id;
    return `native:${JSON.stringify([repository.origin, stable.provider, id])}`;
  }
  return repository?.key;
}

/** Badge identity is independent of the execution machine. */
export function projectBadgeKey(project: ProjectIdentity): string {
  return repositoryKey(project) || project.id;
}

/** Without a remote, each checkout remains its own project. */
export function projectGroupKey(checkout: Checkout): string {
  const repository = repositoryKey(checkout.project);
  return repository ? `repository:${repository}` : `checkout:${checkout.key}`;
}

export function groupProjects<T extends Checkout>(checkouts: readonly T[]): { key: string; members: T[] }[] {
  const groups = new Map<string, { key: string; members: T[] }>();
  for (const checkout of checkouts) {
    const key = projectGroupKey(checkout);
    const group = groups.get(key);
    if (group) group.members.push(checkout);
    else groups.set(key, { key, members: [checkout] });
  }
  return [...groups.values()];
}
