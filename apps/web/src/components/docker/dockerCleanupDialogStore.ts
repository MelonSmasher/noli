import type { DockerCleanupPreset, DockerResourceScope, EnvironmentId } from "@noli/contracts";
import { Atom } from "effect/reactivity";

import { appAtomRegistry } from "~/rpc/atomRegistry";

export interface DockerCleanupRequest {
  readonly environmentId: EnvironmentId;
  readonly scope: DockerResourceScope;
  readonly preset: DockerCleanupPreset;
}

/** Hosted once at the root, so the map, a lane, the thread block and Cmd-K can open it. */
export const dockerCleanupRequestAtom = Atom.make<DockerCleanupRequest | null>(null).pipe(
  Atom.keepAlive,
  Atom.withLabel("docker:cleanup-dialog"),
);

export function openDockerCleanup(request: DockerCleanupRequest): void {
  appAtomRegistry.set(dockerCleanupRequestAtom, request);
}

export function closeDockerCleanup(): void {
  appAtomRegistry.set(dockerCleanupRequestAtom, null);
}
