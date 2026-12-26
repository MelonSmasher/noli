import type { DockerCleanupRules } from "@noli/contracts";

/** The four kinds a deletion rule covers. */
export type DockerFateKind = "containers" | "networks" | "volumes" | "images";

/**
 * What a thread's deletion does to one kind of its resources: removed with it, removed after a
 * wait, or left to the project. Anything marked Keep is left to the project whatever the rule.
 */
export type DockerFate =
  | { readonly kind: "with-thread" }
  | { readonly kind: "after"; readonly days: number }
  | { readonly kind: "project" };

const fateOfDelay = (days: number | null): DockerFate =>
  days === null
    ? { kind: "project" }
    : days === 0
      ? { kind: "with-thread" }
      : { kind: "after", days };

export function dockerDeletionFate(rules: DockerCleanupRules, kind: DockerFateKind): DockerFate {
  switch (kind) {
    case "containers":
      return rules.containersOnDelete ? { kind: "with-thread" } : { kind: "project" };
    case "networks":
      return rules.networksOnDelete ? { kind: "with-thread" } : { kind: "project" };
    case "volumes":
      return fateOfDelay(rules.volumesOnDelete);
    case "images":
      return fateOfDelay(rules.imagesOnDelete);
  }
}

/** The rule change that gives `kind` this fate; containers and networks never wait. */
export function dockerFateRules(
  kind: DockerFateKind,
  fate: DockerFate,
): Partial<DockerCleanupRules> {
  const days = fate.kind === "project" ? null : fate.kind === "with-thread" ? 0 : fate.days;
  switch (kind) {
    case "containers":
      return { containersOnDelete: days !== null };
    case "networks":
      return { networksOnDelete: days !== null };
    case "volumes":
      return { volumesOnDelete: days };
    case "images":
      return { imagesOnDelete: days };
  }
}

/** A select's value for a fate, and back. */
export const dockerFateKey = (fate: DockerFate): string =>
  fate.kind === "after" ? `after:${fate.days}` : fate.kind;

export function parseDockerFateKey(key: string): DockerFate | null {
  if (key === "with-thread" || key === "project") return { kind: key };
  const days = /^after:(\d+)$/.exec(key)?.[1];
  return days === undefined ? null : { kind: "after", days: Number(days) };
}
