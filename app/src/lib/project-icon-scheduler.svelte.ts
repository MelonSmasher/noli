import { store } from "./store.svelte";
import { synchronizeProjectIcons } from "./project-icons";
import type { ProjectIconCheckout } from "./project-icon-cache";

const REFRESH_MS = 60_000;

/**
 * Every checkout's icon identity, derived once for all badges rather than per
 * badge. The array keeps its identity until a checkout or its connectivity
 * changes, so badge effects (and coalesced synchronization) key on it.
 */
class ProjectIconFleet {
  readonly #key = $derived(JSON.stringify(store.projects.map(({ machineId, project }) => ({
    machineId, projectId: project.id, path: project.path,
    repositoryKey: project.repository?.key ?? null,
    connected: store.isConnected(machineId) && project.clone == null,
  }))));
  readonly checkouts = $derived(JSON.parse(this.#key) as ProjectIconCheckout[]);
}
export const projectIconFleet = new ProjectIconFleet();

const synchronizing = new WeakMap<readonly ProjectIconCheckout[], { again: boolean }>();
/** Many badges asking at once share one fleet pass, plus one trailing pass if asked again meanwhile. */
export function synchronizeFleet(fleet: readonly ProjectIconCheckout[]): void {
  const running = synchronizing.get(fleet);
  if (running) { running.again = true; return; }
  const slot = { again: false };
  synchronizing.set(fleet, slot);
  void (async () => {
    try {
      do { slot.again = false; await synchronizeProjectIcons(fleet); } while (slot.again);
    } finally { synchronizing.delete(fleet); }
  })();
}

const refreshers = new Set<() => void>();
let timer: number | undefined;

/**
 * One timer for every visible badge (not one per badge). Each tick runs one
 * fleet pass and asks badges to refresh; the cache gates each checkout's
 * source read to once a minute. Nothing runs while the window is hidden.
 */
export function onProjectIconRefresh(refresh: () => void): () => void {
  refreshers.add(refresh);
  timer ??= window.setInterval(() => {
    if (document.hidden) return;
    synchronizeFleet(projectIconFleet.checkouts);
    for (const run of refreshers) run();
  }, REFRESH_MS);
  return () => {
    refreshers.delete(refresh);
    if (refreshers.size || timer === undefined) return;
    window.clearInterval(timer);
    timer = undefined;
  };
}
