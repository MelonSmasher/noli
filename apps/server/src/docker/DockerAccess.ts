import type { ThreadId } from "@noli/contracts";

import { isBuiltInNetwork, isWithin } from "./DockerPolicy.ts";
import { windowsSource } from "./DockerWindowsPaths.ts";

/**
 * Pure pieces of access to yours and inference (PLAN §1): which thread a stack started by hand
 * points at, which containers a create rebuilds, and what a container uses of someone else's.
 */

export const COMPOSE_PROJECT_LABEL = "com.docker.compose.project";
export const COMPOSE_WORKING_DIR_LABEL = "com.docker.compose.project.working_dir";

type Json = Record<string, unknown>;
const record = (value: unknown): Json =>
  typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Json) : {};
const text = (value: unknown): string => (typeof value === "string" ? value : "");

export interface DockerWorktree {
  readonly threadId: ThreadId;
  readonly path: string;
}

const trimSlash = (path: string) => (path.length > 1 ? path.replace(/\/+$/, "") : path);

/** Evidence is compared as written: on Windows by folder, whatever its spelling and case. */
const foldWindowsPath = (path: string): string | null => {
  const named = windowsSource(path);
  return named.kind === "folder" ? named.path.toLowerCase() : null;
};
const evidenceWithin = (worktree: string, path: string) => {
  if (!/^[A-Za-z]:/.test(worktree)) return isWithin(trimSlash(worktree), trimSlash(path));
  const root = foldWindowsPath(worktree);
  const target = foldWindowsPath(path);
  return root !== null && target !== null && isWithin(root, target);
};

/**
 * The one thread whose worktree holds every piece of evidence that names a worktree at all (a
 * compose `working_dir`, bind sources); none when the evidence points at no thread or several.
 */
export function inferDockerThread(
  paths: ReadonlyArray<string>,
  worktrees: ReadonlyArray<DockerWorktree>,
): ThreadId | undefined {
  const found = new Set<ThreadId>();
  for (const path of paths) {
    for (const worktree of worktrees) {
      if (evidenceWithin(worktree.path, path)) found.add(worktree.threadId);
    }
  }
  return found.size === 1 ? [...found][0] : undefined;
}

/** What a container lists that could point at a worktree, from `/containers/json` or inspect. */
export function dockerContainerEvidence(json: unknown): ReadonlyArray<string> {
  const container = record(json);
  const labels = record(container.Labels ?? record(container.Config).Labels);
  const paths = [text(labels[COMPOSE_WORKING_DIR_LABEL])];
  for (const mount of Array.isArray(container.Mounts) ? container.Mounts.map(record) : []) {
    if (mount.Type === "bind") paths.push(text(mount.Source));
  }
  return [...new Set(paths.filter((path) => /^(?:\/|[A-Za-z]:[\\/])/.test(path)))];
}

/**
 * Compose's recreate names the replacement `<first 12 hex digits of the original's ID>_<name>`
 * while the original still runs. Null for any other name.
 */
export function dockerReplacementName(
  name: string,
): { readonly idPrefix: string; readonly original: string } | null {
  const match = /^([0-9a-f]{12})_(.+)$/.exec(name.replace(/^\//, ""));
  return match === null ? null : { idPrefix: match[1]!, original: match[2]! };
}

const NAMESPACE_MODES = ["NetworkMode", "PidMode", "IpcMode", "UTSMode", "CgroupnsMode"] as const;

/**
 * What a container's inspect says it uses of other resources: volumes it mounts by name, the
 * networks it is on, and containers whose volumes or namespaces it shares.
 */
export function dockerContainerUses(inspect: unknown): {
  readonly volumes: ReadonlyArray<string>;
  readonly networks: ReadonlyArray<{ readonly id: string; readonly name: string }>;
  readonly containers: ReadonlyArray<string>;
} {
  const json = record(inspect);
  const host = record(json.HostConfig);
  const volumes = (Array.isArray(json.Mounts) ? json.Mounts.map(record) : [])
    .filter((mount) => mount.Type === "volume")
    .map((mount) => text(mount.Name))
    .filter((name) => name !== "");
  const networks = Object.entries(record(record(json.NetworkSettings).Networks))
    .filter(([name]) => !isBuiltInNetwork(name, json.Platform === "windows" ? name : ""))
    .map(([name, network]) => ({ id: text(record(network).NetworkID), name }))
    .filter((network) => network.id !== "");
  const containers = new Set<string>();
  for (const field of NAMESPACE_MODES) {
    const mode = text(host[field]);
    if (mode.startsWith("container:")) containers.add(mode.slice("container:".length));
  }
  for (const from of Array.isArray(host.VolumesFrom) ? host.VolumesFrom.map(text) : []) {
    const ref = from.split(":")[0] ?? "";
    if (ref !== "") containers.add(ref);
  }
  return { volumes: [...new Set(volumes)], networks, containers: [...containers] };
}
