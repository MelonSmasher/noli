<script lang="ts">
  import type { Project } from "@melonsmasher/noli-contracts";
  import { store } from "$lib/store.svelte";
  import { badgeHue, badgeInitials } from "$lib/badge";
  import { projectBadgeKey } from "$lib/project-identity";
  import { projectIcon, cachedProjectIcon } from "$lib/project-icons";
  import { onProjectIconRefresh, projectIconFleet, synchronizeFleet } from "$lib/project-icon-scheduler.svelte";
  import type { ProjectIconRequest } from "$lib/project-icon-cache";
  import Icon from "./Icon.svelte";
  import { surfaceVisibility } from "$lib/surface";
  const visible = surfaceVisibility();
  let loadedIdentity: string | null = null;

  let { project, machineId, fallbackId = "?", size = "small", dragRegion = false }: {
    project?: Project | null;
    machineId: string;
    fallbackId?: string | null;
    size?: "small" | "compact" | "chip" | "option";
    dragRegion?: boolean;
  } = $props();
  let src = $state<string | null>(null);
  let failed = $state(false);
  let dpr = $state(1);
  const connected = $derived(store.isConnected(machineId));
  const projectless = $derived(!project && fallbackId === null);
  const identity = $derived(project ? projectBadgeKey(project) : fallbackId ?? "temporary");

  $effect(() => {
    const update = () => { dpr = window.devicePixelRatio || 1; };
    update();
    const resolution = window.matchMedia(`(resolution: ${dpr}dppx)`);
    resolution.addEventListener("change", update);
    window.addEventListener("resize", update);
    return () => {
      resolution.removeEventListener("change", update);
      window.removeEventListener("resize", update);
    };
  });

  $effect(() => {
    if (!visible()) return;
    const id = project?.id;
    const path = project?.path;
    const cloning = project?.clone != null;
    // Shared by every badge; it changes only with checkout identities/connectivity.
    const fleet = projectIconFleet.checkouts;
    const request: ProjectIconRequest = {
      machineId, projectId: id ?? "", path: path ?? "",
      repositoryKey: project?.repository?.key ?? null,
      connected, cssSize: size === "option" ? 26 : size === "compact" ? 16 : 18,
      dpr, fleet,
    };
    let cancelled = false;
    const nextIdentity = `${machineId}/${id ?? ""}/${path ?? ""}/${connected}/${cloning}`;
    if (loadedIdentity !== nextIdentity) {
      loadedIdentity = nextIdentity;
      src = null;
      failed = false;
    }
    const show = (value: string | null) => {
      if (!cancelled && src !== value) { src = value; failed = false; }
    };
    const refresh = async () => {
      if (id && path && !cloning && !cancelled) show(await projectIcon(request));
    };
    if (id && path && !cloning) {
      void cachedProjectIcon(request).then(value => { show(value); if (!cancelled) { synchronizeFleet(fleet); void refresh(); } });
    } else synchronizeFleet(fleet);
    const stop = onProjectIconRefresh(() => { void refresh(); });
    return () => { cancelled = true; stop(); };
  });
</script>

<span class="project-badge" class:image={!!src && !failed} class:compact={size === "compact"}
  class:chip={size === "chip"} class:option={size === "option"} class:projectless
  data-tooltip={projectless ? "No project · Temporary workspace" : undefined}
  style={`--h: ${badgeHue(identity)}`} aria-hidden="true" data-tauri-drag-region={dragRegion || undefined}>
  {#if projectless}
    <Icon name="ghost" size={size === "option" ? 16 : 12} />
  {:else if src && !failed}
    <img {src} alt="" onerror={() => { failed = true; }} data-tauri-drag-region={dragRegion || undefined} />
  {:else}
    {badgeInitials(project?.name ?? "?")}
  {/if}
</span>

<style>
  .project-badge { display: inline-flex; align-items: center; justify-content: center; min-width: 18px; height: 15px; padding: 0 3px; border-radius: 4px; background: hsl(var(--h) 45% 50% / .18); color: hsl(var(--h) 60% 70%); font-size: 9px; font-weight: 700; letter-spacing: .02em; flex-shrink: 0; }
  .compact { min-width: 16px; height: 14px; font-size: 8px; }
  .chip { width: 18px; height: 18px; padding: 0; border-radius: 5px; font-size: 8.5px; }
  .option { width: 26px; height: 26px; padding: 0; border-radius: 7px; font-size: 10px; }
  .projectless { background: var(--panel-hover); color: var(--muted); }
  .image { width: 18px; padding: 0; background: transparent; }
  .image.compact { width: 16px; }
  .image.option { width: 26px; }
  img { display: block; width: 100%; height: 100%; object-fit: contain; border-radius: inherit; }
</style>
