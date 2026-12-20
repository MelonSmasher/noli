import type {
  DockerCleanupKind,
  DockerCleanupKindTotal,
  DockerCleanupPreset,
  DockerCleanupSkipped,
  DockerCleanupSkipReason,
  DockerResourceKind,
} from "@noli/contracts";

import { dockerEntryKey, type DockerEntry } from "./DockerInventory.ts";
import { DOCKER_BUILT_IN_NETWORKS } from "./DockerPolicy.ts";
import * as DockerResources from "./DockerResources.ts";

/** A resource the plan may remove: the owners asked about have it and nothing else uses it. */
export interface DockerCleanupCandidate {
  readonly entry: DockerEntry;
  readonly row: DockerResources.DockerResourceRow;
  readonly category: DockerCleanupKind;
  readonly selected: boolean;
  readonly sizeBytes: number | undefined;
}

/** One of yours that would qualify; counted, never included. */
export interface DockerCleanupYours {
  readonly entry: DockerEntry;
  readonly category: DockerCleanupKind;
  readonly sizeBytes: number | undefined;
}

export interface DockerCleanupDraft {
  /** Owner by owner, then containers, networks, volumes, images; newest first. */
  readonly candidates: ReadonlyArray<DockerCleanupCandidate>;
  readonly skipped: ReadonlyArray<DockerCleanupSkipped>;
  readonly yours: ReadonlyArray<DockerCleanupYours> | null;
  readonly project: { readonly count: number; readonly bytes: number } | null;
}

export const DOCKER_CLEANUP_KIND_ORDER: ReadonlyArray<DockerCleanupKind> = [
  "stoppedContainers",
  "unusedNetworks",
  "unusedVolumes",
  "danglingImages",
  "unusedImages",
];

const KIND_ORDER: Record<DockerResourceKind, number> = {
  container: 0,
  network: 1,
  volume: 2,
  image: 3,
};

type Owned = { readonly entry: DockerEntry; readonly row: DockerResources.DockerResourceRow };

/**
 * Prune and Clean up as one plan over the owners `removes` accepts. A container goes only when
 * stopped and ticked; a network, volume or image only when every container using it goes. Prune
 * leaves out waiting removals and shared images; Clean up lists waiting ones unticked.
 */
export function planDockerCleanup(input: {
  readonly entries: Iterable<DockerEntry>;
  readonly rows: ReadonlyMap<string, DockerResources.DockerResourceRow>;
  readonly sizes: ReadonlyMap<string, number>;
  readonly preset: DockerCleanupPreset;
  readonly removes: (entry: DockerEntry) => boolean;
  readonly kinds: ReadonlySet<DockerCleanupKind>;
  /** Entry keys (`kind:id`) whose tick is the opposite of their default. */
  readonly toggled: ReadonlySet<string>;
  readonly yours: boolean;
  /** Prune: the project resources in scope, counted and left out. */
  readonly projectInScope: ((entry: DockerEntry) => boolean) | null;
}): DockerCleanupDraft {
  const skippedCounts = new Map<string, DockerCleanupSkipped>();
  const skip = (reason: DockerCleanupSkipReason, kind: DockerResourceKind) => {
    const key = `${reason}:${kind}`;
    const current = skippedCounts.get(key);
    skippedCounts.set(key, { reason, kind, count: (current?.count ?? 0) + 1 });
  };
  const sizeOf = (entry: DockerEntry) => input.sizes.get(dockerEntryKey(entry.kind, entry.id));
  const ticked = (entry: DockerEntry, category: DockerCleanupKind, waiting: boolean) =>
    (input.kinds.has(category) && !waiting) !==
    input.toggled.has(dockerEntryKey(entry.kind, entry.id));

  const containers: Array<DockerEntry> = [];
  const owned: Array<Owned> = [];
  const yoursEntries: Array<DockerEntry> = [];
  let project: { count: number; bytes: number } | null = input.projectInScope
    ? { count: 0, bytes: 0 }
    : null;
  for (const entry of input.entries) {
    if (entry.kind === "container") containers.push(entry);
    if (entry.owner.kind === "user") {
      // The engine's own networks can't be removed, so they are never offered.
      const builtIn = entry.kind === "network" && DOCKER_BUILT_IN_NETWORKS.has(entry.name);
      if (input.yours && !builtIn) yoursEntries.push(entry);
      continue;
    }
    if (input.removes(entry)) {
      const row = input.rows.get(DockerResources.dockerRowKey(entry.kind, entry.id));
      if (row !== undefined) owned.push({ entry, row });
    } else if (project !== null && entry.owner.kind === "project" && input.projectInScope!(entry)) {
      project = { count: project.count + 1, bytes: project.bytes + (sizeOf(entry) ?? 0) };
    }
  }

  // What may be removed at all, before asking what uses it.
  const removable: Array<Owned> = [];
  for (const item of owned) {
    const { entry, row } = item;
    if (row.keep !== null) skip("kept", entry.kind);
    else if (input.preset === "prune" && row.removeAfterMs !== null) skip("waiting", entry.kind);
    else if (input.preset === "prune" && entry.kind === "image" && row.shared) {
      skip("shared", entry.kind);
    } else if (
      entry.kind === "image" &&
      (entry.tags ?? []).some((tag) => !row.tags.includes(tag))
    ) {
      skip("otherTags", entry.kind);
    } else if (
      entry.kind === "container" &&
      (entry.state === "running" || entry.state === "paused")
    ) {
      skip("inUse", entry.kind);
    } else removable.push(item);
  }

  const candidates: Array<DockerCleanupCandidate> = [];
  const going = new Set<string>();
  for (const { entry, row } of removable) {
    if (entry.kind !== "container") continue;
    const selected = ticked(entry, "stoppedContainers", row.removeAfterMs !== null);
    if (selected) going.add(entry.id);
    candidates.push({
      entry,
      row,
      category: "stoppedContainers",
      selected,
      sizeBytes: sizeOf(entry),
    });
  }

  // Networks, volumes and images held by a container that stays.
  const held = { network: new Set<string>(), volume: new Set<string>(), image: new Set<string>() };
  for (const container of containers) {
    if (going.has(container.id)) continue;
    for (const network of container.networks ?? []) held.network.add(network);
    for (const volume of container.mounts ?? []) held.volume.add(volume);
    if (container.imageId !== undefined) held.image.add(container.imageId);
  }
  const categoryOf = (entry: DockerEntry): DockerCleanupKind | null => {
    switch (entry.kind) {
      case "container":
        return entry.state === "running" || entry.state === "paused" ? null : "stoppedContainers";
      case "network":
        return held.network.has(entry.id) ? null : "unusedNetworks";
      case "volume":
        return held.volume.has(entry.id) ? null : "unusedVolumes";
      case "image":
        if (held.image.has(entry.id)) return null;
        return (entry.tags ?? []).length === 0 ? "danglingImages" : "unusedImages";
    }
  };

  for (const { entry, row } of removable) {
    if (entry.kind === "container") continue;
    const category = categoryOf(entry);
    if (category === null) {
      skip("inUse", entry.kind);
      continue;
    }
    candidates.push({
      entry,
      row,
      category,
      selected: ticked(entry, category, row.removeAfterMs !== null),
      sizeBytes: sizeOf(entry),
    });
  }

  const ownerKey = (entry: DockerEntry) =>
    entry.owner.kind === "thread"
      ? `0:${entry.owner.threadId}`
      : entry.owner.kind === "project"
        ? `1:${entry.owner.projectId}`
        : "2";
  candidates.sort(
    (left, right) =>
      ownerKey(left.entry).localeCompare(ownerKey(right.entry)) ||
      KIND_ORDER[left.entry.kind] - KIND_ORDER[right.entry.kind] ||
      right.entry.createdAtMs - left.entry.createdAtMs ||
      left.entry.id.localeCompare(right.entry.id),
  );

  const yours = input.yours
    ? yoursEntries.flatMap((entry) => {
        const category = categoryOf(entry);
        return category === null ? [] : [{ entry, category, sizeBytes: sizeOf(entry) }];
      })
    : null;
  yours?.sort(
    (left, right) =>
      KIND_ORDER[left.entry.kind] - KIND_ORDER[right.entry.kind] ||
      right.entry.createdAtMs - left.entry.createdAtMs,
  );

  return { candidates, skipped: [...skippedCounts.values()], yours, project };
}

/** Count and bytes per kind, in the dialog's order. */
export function dockerCleanupKindTotals(
  items: ReadonlyArray<{
    readonly category: DockerCleanupKind;
    readonly sizeBytes?: number | undefined;
  }>,
): ReadonlyArray<DockerCleanupKindTotal> {
  return DOCKER_CLEANUP_KIND_ORDER.map((kind) => {
    let count = 0;
    let bytes = 0;
    for (const item of items) {
      if (item.category !== kind) continue;
      count += 1;
      bytes += item.sizeBytes ?? 0;
    }
    return { kind, count, bytes };
  });
}

/** A plan held for its token: the ticked items as their rows stood, for whom it was issued. */
export interface DockerCleanupStoredPlan {
  /** `user`, or `agent:<threadId>`. */
  readonly actor: string;
  readonly engineId: string;
  readonly expiresAtMs: number;
  readonly items: ReadonlyArray<{
    readonly row: DockerResources.DockerResourceRow;
    readonly sizeBytes: number | undefined;
  }>;
}

/** Plans kept at once; the oldest goes first. */
const STORED_PLANS_MAX = 64;

/**
 * Plan tokens: in memory on the machine that issued them, bound to the actor, single use, and
 * gone after their expiry. Expired ones are dropped whenever a plan is issued or taken.
 */
export class DockerCleanupPlans {
  private readonly plans = new Map<string, DockerCleanupStoredPlan>();

  issue(token: string, plan: DockerCleanupStoredPlan, nowMs: number): void {
    this.dropExpired(nowMs);
    this.plans.set(token, plan);
    while (this.plans.size > STORED_PLANS_MAX) {
      const oldest = this.plans.keys().next().value;
      if (oldest === undefined) break;
      this.plans.delete(oldest);
    }
  }

  /** The plan, once: a wrong actor leaves it in place; an unknown or expired one answers why. */
  take(
    token: string,
    actor: string,
    nowMs: number,
  ): DockerCleanupStoredPlan | "unknown" | "expired" | "notYours" {
    const plan = this.plans.get(token);
    if (plan === undefined) {
      this.dropExpired(nowMs);
      return "unknown";
    }
    if (plan.actor !== actor) return "notYours";
    this.plans.delete(token);
    this.dropExpired(nowMs);
    return plan.expiresAtMs <= nowMs ? "expired" : plan;
  }

  private dropExpired(nowMs: number): void {
    for (const [token, plan] of this.plans) if (plan.expiresAtMs <= nowMs) this.plans.delete(token);
  }
}

/** Removal order: containers free their networks and volumes; images go last, in passes. */
export function orderDockerCleanup<T extends { readonly row: DockerResources.DockerResourceRow }>(
  items: ReadonlyArray<T>,
): ReadonlyArray<ReadonlyArray<T>> {
  const groups: Array<Array<T>> = [[], [], [], []];
  for (const item of items) {
    if (item.row.kind === "tag") continue;
    groups[KIND_ORDER[item.row.kind]]!.push(item);
  }
  return groups.filter((group) => group.length > 0);
}
