import type { UsageProject, UsageRow, UsageTotals } from "@melonsmasher/noli-contracts";
import { addTotals } from "@melonsmasher/noli-presentation/metrics";
import { groupProjects } from "./project-identity";
import type { MachineProject } from "./store.svelte";

/** A checkout with its machine's usage-ledger identity (the server ID). */
export type UsageCheckout = MachineProject & { serverId: string; machineLabel: string };

type ProjectRow = UsageRow & { icon?: string };
type ProjectGroup = { key: string; name: string; detail: string; icon?: string };

/** Preserve picker grouping, with the signed usage catalog covering unpaired origins too. */
export function collapseProjectRows(rows: readonly UsageRow[], checkouts: readonly UsageCheckout[], metadata: readonly UsageProject[] = []): ProjectRow[] {
  const groupOf = new Map<string, ProjectGroup>();
  const repositories = new Map<string, ProjectGroup>();
  for (const group of groupProjects(checkouts)) {
    const first = group.members[0]!;
    const identity = { key: group.key, name: first.project.name, detail: first.project.repository?.key || first.machineLabel };
    for (const member of group.members) {
      groupOf.set(JSON.stringify([member.serverId, member.project.id]), identity);
      if (member.project.repository?.key) repositories.set(member.project.repository.key, identity);
    }
  }
  for (const project of metadata) {
    const repository = project.repository_key;
    const group = groupOf.get(project.key) ?? (repository ? repositories.get(repository) : undefined) ?? {
      key: repository ? `repository:${repository}` : `checkout:${project.key}`,
      name: project.name, detail: repository || project.key,
    };
    if (!group.icon && project.icon?.data_url.startsWith("data:image/png;base64,")) group.icon = project.icon.data_url;
    groupOf.set(project.key, group);
    if (repository) repositories.set(repository, group);
  }
  const collapsed = new Map<string, { group: ProjectGroup; totals: [UsageTotals, ...UsageTotals[]] }>();
  const out: (UsageRow | string)[] = [];
  for (const row of rows) {
    const group = groupOf.get(row.key);
    if (!group) { out.push(row); continue; }
    const entry = collapsed.get(group.key);
    if (entry) entry.totals.push(row.totals);
    else { collapsed.set(group.key, { group, totals: [row.totals] }); out.push(group.key); }
  }
  const names = new Map<string, number>();
  for (const { group } of collapsed.values()) names.set(group.name, (names.get(group.name) ?? 0) + 1);
  return out.map(item => {
    if (typeof item !== "string") return item;
    const { group, totals } = collapsed.get(item)!;
    const label = names.get(group.name)! > 1 ? `${group.name} · ${group.detail}` : group.name;
    return { key: item, label, totals: addTotals(totals), icon: group.icon };
  });
}

/** One flight at a time, including across superseded selections; no timer or idle work. */
export class UsageProjectReader {
  #tail: Promise<unknown> = Promise.resolve();

  read(keys: readonly string[], fetch: (keys: string[]) => Promise<UsageProject[]>, live: () => boolean): Promise<UsageProject[] | null> {
    const result = this.#tail.then(async () => {
      if (!live()) return null;
      const wanted = [...new Set(keys)].filter(key => {
        try {
          const value: unknown = JSON.parse(key);
          return Array.isArray(value) && value.length === 2 && value.every(part => typeof part === "string");
        } catch { return false; }
      });
      const projects: UsageProject[] = [];
      for (let offset = 0; offset < wanted.length; offset += 64) {
        if (!live()) return null;
        projects.push(...await fetch(wanted.slice(offset, offset + 64)));
      }
      return live() ? projects : null;
    });
    this.#tail = result.catch(() => {});
    return result;
  }
}
