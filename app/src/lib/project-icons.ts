import { clientCall } from "./api";
import { ProjectIconCache, projectIconPersistence, type ProjectIconCheckout, type ProjectIconRequest } from "./project-icon-cache";

const cache = new ProjectIconCache(
  projectIconPersistence,
  async checkout => (await clientCall(checkout.machineId, { command: "projects.icon", project_id: checkout.projectId })).result,
  async (checkout, asset, replaces_source_hash, removed) => (await clientCall(checkout.machineId, { command: "projects.icon_cache", project_id: checkout.projectId, asset, replaces_source_hash, removed })).result,
);

/** Check source hashes at most once a minute per physical checkout, independent of badge size. */
export const projectIcon = (request: ProjectIconRequest): Promise<string | null> => cache.icon(request);
/** Display the last persisted image immediately, including while the source machine is offline. */
export const cachedProjectIcon = (request: ProjectIconRequest): Promise<string | null> => cache.cached(request);
/** Fleet topology changes retry failed or disconnected imports without requesting originals. */
export const synchronizeProjectIcons = (fleet: readonly ProjectIconCheckout[]): Promise<void> => cache.synchronize(fleet);
