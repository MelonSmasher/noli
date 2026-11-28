<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import { tick } from "svelte";
  import { pickFolder } from "$lib/api";
  import { THIS_DEVICE, store } from "$lib/store.svelte";
  import { settingsScope } from "$lib/settings-scope.svelte";
  import { toasts } from "$lib/toasts.svelte";
  import { relativeTime } from "$lib/format";
  import { workspaceDialog } from "$lib/workspace-dialog";
  import { forgeAccessLinks } from "$lib/forge-connections";
  import { APPROVAL_LABEL, APPROVAL_MODES } from "$lib/labels";
  import { NativeSettingsController } from "$lib/native-settings.svelte";
  import { resolveApprovalMode, type ConcreteApprovalMode } from "$lib/native-settings";
  import {
    FORGE_LABEL,
    FORGE_PLACEHOLDER,
    connectionText,
    connectionTone,
    joinPath,
    machineIcon,
    repoNameFrom,
    transportText,
  } from "$lib/sources";
  import type {
    CloneProtocol,
    FolderListing,
    ForgeKind,
    ProjectSource,
    RepositoryInfo,
  } from "@melonsmasher/noli-contracts";
  import type { IconName } from "@melonsmasher/noli-presentation/brand";
  import Icon from "./Icon.svelte";

  let { onclose }: { onclose: () => void } = $props();

  type Step =
    | { kind: "machine"; query: string }
    | { kind: "source"; machineId: string; query: string }
    | { kind: "folder"; machineId: string; purpose: "project" | "destination"; query: string }
    | { kind: "git_url"; machineId: string; query: string }
    | { kind: "forge"; machineId: string; forge: ForgeKind; origin: string; account: string; login: string; query: string }
    | { kind: "confirm"; machineId: string; info: RepositoryInfo; query: string };

  interface Row {
    key: string;
    icon: IconName;
    label: string;
    sub?: string | null;
    meta?: string | null;
    metaTone?: "ok" | "warn" | "bad" | "muted";
    badge?: string | null;
    badgeTitle?: string | null;
    badgeTone?: "warn" | "ok" | "muted";
    disabled?: boolean;
    mono?: boolean;
    run: () => void;
    action?: { icon: IconName; label: string; run: () => void };
  }

  let stack = $state<Step[]>([{ kind: "machine", query: "" }]);
  const current = $derived(stack[stack.length - 1] as Step);
  let highlight = $state(0);
  let busy = $state(false);
  let error = $state<string | null>(null);
  /** Lookup errors may end with GitHub App install/configure links for this deployment. */
  const errorAccess = $derived.by(() => {
    const step = current;
    const webBase = step.kind === "forge" ? store.servers[step.machineId]?.info?.forges.find(connection => connection.origin.id === step.origin)?.origin.web_base : null;
    return forgeAccessLinks(error ?? "", webBase);
  });
  let dialog = $state<HTMLDialogElement | null>(null);
  let input = $state<HTMLInputElement | null>(null);
  let listEl = $state<HTMLUListElement | null>(null);
  let approvalChoice = $state<ConcreteApprovalMode | null>(null);

  const machineId = $derived("machineId" in current ? current.machineId : null);
  /** Native accounts and local Git belong to the selected machine. */
  const info = $derived(machineId ? (store.servers[machineId]?.info ?? null) : null);
  // No choice inherits the machine's OMP approval setting; the picker shows that resolved mode.
  const approvalController = new NativeSettingsController();
  const approvalProfile = $derived(machineId ? (store.settings[machineId]?.omp?.default_profile ?? "default") : null);
  const approvalSetting = $derived(approvalController.snapshot?.settings.find(setting => setting.key === "tools.approvalMode"));
  const approval = $derived(resolveApprovalMode(approvalChoice ?? undefined, approvalSetting));
  $effect(() => {
    if (!machineId || !approvalProfile) return;
    approvalController.machineId = machineId;
    approvalController.profile = approvalProfile;
    if (store.isConnected(machineId)) void approvalController.load(machineId, approvalProfile);
  });
  $effect(() => {
    if (machineId) return store.watchSettings(machineId);
  });
  $effect(() => {
    void machineId;
    approvalChoice = null;
  });

  $effect(() => {
    if (dialog && !dialog.open) {
      dialog.showModal();
      input?.focus();
    }
  });

  async function push(step: Step) {
    stack.push(step);
    error = null;
    highlight = 0;
    await tick();
    input?.focus();
  }

  async function back() {
    if (stack.length <= 1) return;
    stack.pop();
    error = null;
    highlight = 0;
    await tick();
    input?.focus();
  }

  // Machines -------------------------------------------------------------------

  function machineRows(q: string): Row[] {
    const needle = q.trim().toLowerCase();
    const rows: Row[] = store.machines
      .filter((m) => !needle || `${m.machine.label} ${transportText(m.machine)}`.toLowerCase().includes(needle))
      .map((m) => {
        const id = m.machine.id;
        const serverInfo = store.servers[id]?.info;
        const state = m.state.state;
        return {
          key: id,
          icon: machineIcon(m.machine, serverInfo),
          label: m.machine.label,
          sub: m.machine.transport.kind === "local" ? (serverInfo?.hostname ?? null) : transportText(m.machine),
          meta: connectionText(m),
          metaTone: connectionTone(m),
          disabled: state !== "connected",
          run: () => void push({ kind: "source", machineId: id, query: "" }),
          action:
            state === "failed" || state === "reconnecting"
              ? { icon: "refresh", label: `Retry ${m.machine.label}`, run: () => void store.reconnectMachine(id) }
              : undefined,
        };
      });
    if (!needle || "add machine".includes(needle)) {
      rows.push({
        key: "add",
        icon: "plus",
        label: "Add machine…",
        sub: "Pair through Tailscale in Settings → Machines",
        run: () => { onclose(); store.settingsSection = "machines"; store.view = "settings"; },
      });
    }
    return rows;
  }

  // Sources --------------------------------------------------------------------

  const FORGE_ROW_ICON: Record<ForgeKind, IconName> = {
    github: "github",
    gitlab: "gitlab",
  };

  function sourceRows(id: string, q: string): Row[] {
    const rows: Row[] = [
      {
        key: "local",
        icon: "folder",
        label: "Local folder",
        sub: `A folder on ${store.machineLabel(id)}`,
        run: () => void openFolderStep(id, "project"),
      },
      {
        key: "git_url",
        icon: "link",
        label: "Git URL",
        sub: "Clone any repository by URL",
        disabled: info !== null && !info.git_version,
        badge: info && !info.git_version ? "Git not found" : null,
        badgeTone: "warn",
        run: () => void openCloneStep({ kind: "git_url", machineId: id, query: "" }),
      },
    ];
    for (const connection of info?.forges ?? []) {
      for (const account of connection.accounts) {
        const kind = connection.origin.provider;
        const ready = account.state === "ready";
        rows.push({
          key: account.id,
          icon: FORGE_ROW_ICON[kind],
          label: `${FORGE_LABEL[kind]} · ${account.login}`,
          sub: connection.origin.web_base,
          disabled: !ready,
          badge: ready ? null : "Reconnect required",
          badgeTone: "warn",
          run: () => void openCloneStep({ kind: "forge", machineId: id, forge: kind, origin: connection.origin.id, account: account.id, login: account.login, query: "" }),
        });
      }
    }
    rows.push({
      key: "connect_account",
      icon: "link",
      label: "Connect account",
      sub: "GitHub, GitHub Enterprise or GitLab",
      run: () => {
        if (!store.isConnected(id)) return;
        settingsScope.select(id);
        store.settingsSection = "source_control";
        store.view = "settings";
        onclose();
      },
    });
    const checked = info ? relativeTime(info.checked_ms) : null;
    rows.push({
      key: "rescan",
      icon: "refresh",
      label: rescanning ? "Checking…" : "Rescan",
      sub: checked ? `Checked ${checked === "now" ? "just now" : `${checked} ago`}` : "Refresh Git and native accounts",
      disabled: rescanning,
      run: () => void rescan(id),
    });
    const needle = q.trim().toLowerCase();
    return needle ? rows.filter((r) => r.label.toLowerCase().includes(needle)) : rows;
  }

  let rescanning = $state(false);

  async function rescan(id: string) {
    rescanning = true;
    await store.rescan(id);
    rescanning = false;
  }

  // Folder browser -------------------------------------------------------------

  let listing = $state<FolderListing | null>(null);
  let listingError = $state<string | null>(null);
  let listingLoading = $state(false);
  let createFolder = $state(false);
  let newFolderName = $state("");
  let listToken = 0;

  /** `~/x` for paths under the machine's home, for display and typing. */
  function tilde(path: string): string {
    const home = info?.home;
    if (home && (path === home || path.startsWith(`${home}/`))) return `~${path.slice(home.length)}`;
    return path;
  }

  async function openFolderStep(machineId: string, purpose: "project" | "destination", start?: string) {
    createFolder = false;
    newFolderName = "";
    listing = null;
    const base = start ?? (await baseDir(machineId));
    await push({ kind: "folder", machineId, purpose, query: base.endsWith("/") ? base : `${base}/` });
  }

  /** Splits the typed path into the folder to list and the filter on its children. */
  const folderParts = $derived.by(() => {
    if (current.kind !== "folder") return null;
    const q = current.query;
    const slash = q.lastIndexOf("/");
    if (slash < 0) return { dir: q || "~", filter: "" };
    const dir = q.slice(0, slash) || "/";
    return { dir, filter: q.slice(slash + 1) };
  });

  $effect(() => {
    const parts = folderParts;
    const machineId = current.kind === "folder" ? current.machineId : null;
    if (!parts || !machineId) return;
    const token = ++listToken;
    listingLoading = true;
    const timer = window.setTimeout(async () => {
      try {
        const result = await store.listFolders(machineId, parts.dir);
        if (token !== listToken) return;
        listing = result;
        listingError = null;
      } catch (err) {
        if (token !== listToken) return;
        listing = null;
        listingError = err instanceof Error ? err.message : String(err);
      } finally {
        if (token === listToken) listingLoading = false;
      }
    }, 120);
    return () => clearTimeout(timer);
  });

  const folderEntries = $derived.by(() => {
    if (!listing || !folderParts) return [];
    const f = folderParts.filter.toLowerCase();
    if (!f) return listing.entries;
    const starts = listing.entries.filter((e) => e.name.toLowerCase().startsWith(f));
    const contains = listing.entries.filter((e) => !e.name.toLowerCase().startsWith(f) && e.name.toLowerCase().includes(f));
    return [...starts, ...contains];
  });

  function descend(path: string) {
    if (current.kind !== "folder") return;
    current.query = `${tilde(path)}/`.replace(/\/\/$/, "/");
    highlight = 0;
  }

  function folderRows(): Row[] {
    const rows: Row[] = [];
    if (listing?.parent && !folderParts?.filter) {
      const parent = listing.parent;
      rows.push({ key: "..", icon: "up", label: "..", sub: tilde(parent), mono: true, run: () => descend(parent) });
    }
    for (const entry of folderEntries) {
      rows.push({
        key: entry.path,
        icon: entry.is_git ? "folder-git" : "folder",
        label: entry.name,
        badge: entry.is_git ? "Git" : null,
        badgeTone: "ok",
        run: () => descend(entry.path),
      });
    }
    return rows;
  }

  /** The folder "Add" uses: the highlighted match while filtering, else the listed folder. */
  const folderTarget = $derived.by(() => {
    if (current.kind !== "folder" || !listing) return null;
    if (createFolder) {
      const name = newFolderName.trim();
      return name ? joinPath(listing.path, name) : null;
    }
    if (folderParts?.filter) {
      const row = rows[highlight];
      const entry = folderEntries.find((e) => e.path === row?.key);
      return entry?.path ?? null;
    }
    return listing.path;
  });

  async function submitFolder() {
    if (current.kind !== "folder" || !folderTarget || busy) return;
    if (current.purpose === "destination") {
      destinationOverride = joinPath(tilde(folderTarget), cloneRepoName);
      await back();
      return;
    }
    await addProject(current.machineId, { kind: "local_folder", path: folderTarget, create: createFolder });
  }

  async function pickNative() {
    if (current.kind !== "folder" || busy) return;
    const purpose = current.purpose;
    busy = true;
    try {
      const result = await pickFolder(purpose === "destination" || createFolder);
      busy = false;
      if (!result) return;
      if (purpose === "destination") {
        destinationOverride = result;
        await back();
      } else {
        await addProject(THIS_DEVICE, { kind: "local_folder", path: result, create: createFolder });
      }
    } catch (err) {
      busy = false;
      toasts.error(err, "Choose folder");
    }
  }

  // Clone sources ----------------------------------------------------------------

  /** Default parent folder for new projects, per machine, resolved once. */
  let baseDirs = $state<Record<string, string>>({});
  let destinationOverride = $state<string | null>(null);
  let protocol = $state<CloneProtocol>("ssh");

  /** The machine's `project_base_dir` setting; its home when unset or unreadable. */
  async function baseDir(id: string): Promise<string> {
    const known = baseDirs[id];
    if (known) return known;
    let dir = "~";
    try {
      dir = (await store.readSettings(id)).project_base_dir ?? "~";
    } catch {
      // Settings unreadable: fall back to the home folder, as the server would.
    }
    baseDirs[id] = dir;
    return dir;
  }

  async function openCloneStep(step: Step & { kind: "git_url" | "forge" }) {
    destinationOverride = null;
    void baseDir(step.machineId);
    await push(step);
  }

  const cloneRepoName = $derived.by(() => {
    for (let i = stack.length - 1; i >= 0; i--) {
      const s = stack[i];
      if (s?.kind === "confirm") return repoNameFrom(s.info.name_with_owner);
      if (s?.kind === "git_url") return repoNameFrom(s.query);
    }
    return "";
  });

  const destination = $derived.by(() => {
    if (destinationOverride !== null) return destinationOverride;
    const base = (machineId && baseDirs[machineId]) ?? "~";
    return cloneRepoName ? joinPath(base, cloneRepoName) : "";
  });


  async function lookup() {
    if (current.kind !== "forge" || busy) return;
    const step = current;
    const repository = current.query.trim().replace(/^\/+|\/+$/g, "");
    if (!repository.includes("/")) {
      error = `Enter the repository as ${FORGE_PLACEHOLDER[current.forge]}.`;
      return;
    }
    busy = true;
    error = null;
    try {
      const info = await store.lookupSource(step.machineId, step.origin, step.account, repository);
      if (current !== step) { busy = false; return; }
      busy = false;
      protocol = info.forge === "github" ? "https" : "ssh";
      if (protocol === "ssh" && !info.ssh_url && info.https_url) protocol = "https";
      if (protocol === "https" && !info.https_url && info.ssh_url) protocol = "ssh";
      destinationOverride = null;
      await push({ kind: "confirm", machineId: step.machineId, info, query: info.name_with_owner });
    } catch (err) {
      busy = false;
      error = err instanceof Error ? err.message : String(err);
    }
  }

  async function submitClone() {
    if (busy || !destination.trim()) return;
    if (current.kind === "git_url") {
      const url = current.query.trim();
      if (!url) {
        error = "Enter a Git URL.";
        return;
      }
      await addProject(current.machineId, { kind: "git_url", url, destination: destination.trim() });
    } else if (current.kind === "confirm") {
      await addProject(current.machineId, {
        kind: "forge",
        repository: current.info.repository,
        account: current.info.actor.account,
        protocol,
        destination: destination.trim(),
      });
    }
  }

  /** The sidebar shows the project as pending at once; a refusal removes it and reports why. */
  async function addProject(machineId: string, source: ProjectSource) {
    error = null;
    void store.addProject(machineId, source, {
      approval: approvalChoice ?? "agent_default",
      model: null, thinking: null, profile: null,
    });
    onclose();
  }

  // Shared list + keyboard ---------------------------------------------------------

  const rows = $derived.by((): Row[] => {
    switch (current.kind) {
      case "machine":
        return machineRows(current.query);
      case "source":
        return sourceRows(current.machineId, current.query);
      case "folder":
        return folderRows();
      default:
        return [];
    }
  });

  $effect(() => {
    // Keep the highlight on an enabled row as the list changes.
    if (rows.length === 0) return;
    if (highlight >= rows.length || rows[highlight]?.disabled) {
      const first = rows.findIndex((r) => !r.disabled);
      highlight = first < 0 ? 0 : first;
    }
  });

  $effect(() => {
    highlight;
    listEl?.querySelector<HTMLElement>(".row.hl")?.scrollIntoView({ block: "nearest" });
  });

  function move(delta: number) {
    const n = rows.length;
    if (n === 0) return;
    for (let i = 1; i <= n; i++) {
      const next = (highlight + delta * i + n * n) % n;
      if (!rows[next]?.disabled) {
        highlight = next;
        return;
      }
    }
  }

  function submit(mod: boolean) {
    switch (current.kind) {
      case "machine":
      case "source": {
        const row = rows[highlight];
        if (row && !row.disabled) row.run();
        return;
      }
      case "folder": {
        if (mod || createFolder) {
          void submitFolder();
          return;
        }
        const row = rows[highlight];
        if (row) row.run();
        else void submitFolder();
        return;
      }
      case "forge":
        void lookup();
        return;
      case "git_url":
      case "confirm":
        void submitClone();
        return;
    }
  }

  function onkeydown(event: KeyboardEvent) {
    if (event.isComposing) return;
    const target = event.target as HTMLElement;
    const inTop = target === input;
    const inField = target instanceof HTMLInputElement || target instanceof HTMLSelectElement;
    if (event.key === "ArrowDown" && (inTop || !inField)) {
      event.preventDefault();
      move(1);
    } else if (event.key === "ArrowUp" && (inTop || !inField)) {
      event.preventDefault();
      move(-1);
    } else if (event.key === "Enter" && !(target instanceof HTMLButtonElement) && !(target instanceof HTMLSelectElement)) {
      event.preventDefault();
      submit(event.metaKey || event.ctrlKey);
    } else if (event.key === "Backspace" && stack.length > 1) {
      const emptyTop = inTop && (input?.value === "" || input?.readOnly);
      if (emptyTop || !inField) {
        event.preventDefault();
        void back();
      }
    }
  }

  const crumbs = $derived(
    stack.map((s) => {
      switch (s.kind) {
        case "machine":
          return "New project";
        case "source":
          return store.machineLabel(s.machineId);
        case "folder":
          return s.purpose === "destination" ? "Destination" : "Local folder";
        case "git_url":
          return "Git URL";
        case "forge":
          return FORGE_LABEL[s.forge];
        case "confirm":
          return repoNameFrom(s.info.name_with_owner);
      }
    }),
  );

  const placeholder = $derived.by(() => {
    switch (current.kind) {
      case "machine":
        return "Where should the project live?";
      case "source":
        return "Search sources…";
      case "folder":
        return "~/path/to/folder";
      case "git_url":
        return "https://host/owner/repo.git or git@host:owner/repo.git";
      case "forge":
        return FORGE_PLACEHOLDER[current.forge];
      case "confirm":
        return "";
    }
  });

  const isFinalStep = $derived(
    current.kind === "git_url" || current.kind === "confirm" || (current.kind === "folder" && current.purpose === "project"),
  );
  const enterHint = $derived.by(() => {
    switch (current.kind) {
      case "folder":
        return createFolder ? "Create" : "Open";
      case "forge":
        return "Look up";
      case "git_url":
      case "confirm":
        return "Clone";
      default:
        return "Select";
    }
  });
</script>

{#snippet destinationField(machineId: string)}
  <label class="field">
    Destination
    <span class="dest">
      <input
        class="input mono"
        value={destination}
        oninput={(e) => (destinationOverride = e.currentTarget.value)}
        placeholder="~/Developer/repo"
        spellcheck="false"
        aria-label="Destination folder"
      />
      <button
        class="btn sm"
        type="button"
        onclick={() => {
          const slash = destination.lastIndexOf("/");
          void openFolderStep(machineId, "destination", slash > 0 ? destination.slice(0, slash) : undefined);
        }}>Browse…</button
      >
    </span>
    <small class="muted">Must not exist yet, or be empty.</small>
  </label>
{/snippet}

<dialog bind:this={dialog} use:workspaceDialog class="palette workspace-dialog" aria-label="New project" {onkeydown} oncancel={onclose} onclose={onclose}>
  <div class="crumbs" aria-label="Steps">
    {#each crumbs as c, i (i)}
      {#if i > 0}<span class="sep">›</span>{/if}
      <span class:last={i === crumbs.length - 1}>{c}</span>
    {/each}
    {#if busy || (current.kind === "folder" && listingLoading)}<span class="spinner sm"></span>{/if}
  </div>
  <div class="search">
    {#if current.kind === "forge"}
      <Icon name={FORGE_ROW_ICON[current.forge]} />
    {:else if current.kind === "folder"}
      <Icon name="folder" />
    {:else if current.kind === "git_url"}
      <Icon name="link" />
    {:else}
      <svg viewBox="0 0 16 16" class="search-icon" aria-hidden="true"><circle cx="7" cy="7" r="4.5" /><path d="M10.5 10.5 14 14" /></svg>
    {/if}
    <input
      bind:this={input}
      bind:value={current.query}
      class:mono={current.kind === "folder" || current.kind === "git_url" || current.kind === "forge"}
      readonly={current.kind === "confirm"}
      {placeholder}
      spellcheck="false"
      autocomplete="off"
      aria-label={placeholder || "Repository"}
      oninput={() => {
        error = null;
        if (current.kind !== "folder") highlight = 0;
      }}
    />
  </div>

  <div class="body">
    {#if current.kind === "git_url"}
      <div class="form">
        {@render destinationField(current.machineId)}
        <div class="actions"><button class="btn primary" type="button" disabled={busy || !current.query.trim() || !destination.trim()} onclick={submitClone}>Clone</button></div>
      </div>
    {:else if current.kind === "forge"}
      <div class="form">
        <p class="muted accounts"><span>{current.login}</span><span>{current.origin}</span></p>
        <div class="actions"><button class="btn primary" type="button" disabled={busy || !current.query.trim()} onclick={lookup}>Look up</button></div>
      </div>
    {:else if current.kind === "confirm"}
      {@const info = current.info}
      <div class="form">
        <div class="card">
          <div class="card-top">
            <Icon name={FORGE_ROW_ICON[info.forge]} size={18} />
            <strong>{info.name_with_owner}</strong>
            <span class="muted mono">{info.host}</span>
          </div>
          <button class="link mono" type="button" onclick={() => store.openLink(info.web_url)}>{info.web_url}</button>
          {#if info.default_branch}<span class="muted branch"><Icon name="branch" size={12} /> <span class="mono">{info.default_branch}</span></span>{/if}
        </div>
        <div class="field">
          Clone with
          <div class="seg" role="radiogroup" aria-label="Clone protocol">
            <button type="button" role="radio" aria-checked={protocol === "ssh"} class:on={protocol === "ssh"} disabled={!info.ssh_url} onclick={() => (protocol = "ssh")}>SSH</button>
            <button type="button" role="radio" aria-checked={protocol === "https"} class:on={protocol === "https"} disabled={!info.https_url} onclick={() => (protocol = "https")}>HTTPS</button>
          </div>
          <small class="mono muted">{protocol === "ssh" ? info.ssh_url : info.https_url}</small>
        </div>
        {@render destinationField(current.machineId)}
        <div class="actions"><button class="btn primary" type="button" disabled={busy || !destination.trim()} onclick={submitClone}>Clone</button></div>
      </div>
    {:else}
      {#if current.kind === "folder" && listingError}
        <p class="error">{listingError}</p>
      {/if}
      <ul class="rows" role="listbox" aria-label="Options" bind:this={listEl}>
        {#each rows as row, i (row.key)}
          <li class="row menu-option" class:hl={i === highlight} class:disabled={row.disabled} role="option" aria-selected={i === highlight} aria-disabled={row.disabled}>
            <button type="button" class="row-main" disabled={row.disabled} onclick={row.run} onmouseenter={() => !row.disabled && (highlight = i)}>
              <span class="row-icon"><Icon name={row.icon} /></span>
              <span class="row-text">
                <span class="row-label" class:mono={row.mono}>{row.label}</span>
                {#if row.sub}<span class="row-sub mono">{row.sub}</span>{/if}
              </span>
              {#if row.badge}
                <span class="chip {row.badgeTone === 'ok' ? 'ok' : row.badgeTone === 'warn' ? 'warn' : ''} badge" data-tooltip={row.badgeTitle ?? undefined}>
                  {#if row.badgeTone === "warn"}<Icon name="warn" size={11} />{/if}<span>{row.badge}</span>
                </span>
              {/if}
              {#if row.meta}<span class="row-meta {row.metaTone}" data-tooltip={row.meta}>{row.meta}</span>{/if}
            </button>
            {#if row.action}
              {@const action = row.action}
              <button type="button" class="btn ghost sm icon row-action" data-tooltip={action.label} aria-label={action.label} onclick={action.run}><Icon name={action.icon} size={13} /></button>
            {/if}
          </li>
        {:else}
          {#if current.kind === "folder"}
            <li class="none muted">{listingLoading ? "Loading…" : listing ? "No folders here." : ""}</li>
          {:else}
            <li class="none muted">No matches.</li>
          {/if}
        {/each}
      </ul>
      {#if current.kind === "folder"}
        <div class="folder-bar">
          {#if current.purpose === "project"}
            <label class="switch"><input type="checkbox" bind:checked={createFolder} /> <span>Create new folder</span></label>
          {/if}
          {#if createFolder}
            <input class="input mono new-name" bind:value={newFolderName} placeholder="folder-name" aria-label="New folder name" />
          {/if}
          <span class="spacer"></span>
          {#if current.machineId === THIS_DEVICE}
            <button class="link" type="button" onclick={pickNative}>Open in Finder…</button>
          {/if}
          <button class="btn primary sm" type="button" disabled={!folderTarget || busy} onclick={submitFolder} data-tooltip={folderTarget ?? ""}>
            {current.purpose === "destination" ? "Use folder" : createFolder ? "Create" : "Add"}
            {#if folderTarget}<span class="target mono">{tilde(folderTarget)}</span>{/if}
          </button>
        </div>
      {/if}
    {/if}
    {#if error}<p class="error" role="alert">{errorAccess.text}</p>{#each errorAccess.links as link (link.url)}<button class="btn sm" type="button" onclick={() => void store.openLink(link.url)}>{link.label}</button>{/each}{/if}
  </div>

  <footer class="foot">
    <span class="hint"><span class="kbd">↑</span><span class="kbd">↓</span> Navigate</span>
    <span class="hint"><span class="kbd">↵</span> {enterHint}</span>
    {#if current.kind === "folder"}<span class="hint"><span class="kbd">⌘↵</span> {current.purpose === "destination" ? "Use folder" : "Add folder"}</span>{/if}
    {#if stack.length > 1}<span class="hint"><span class="kbd">⌫</span> Back</span>{/if}
    <span class="hint"><span class="kbd">esc</span> Close</span>
    <span class="spacer"></span>
    {#if isFinalStep}
      <label class="approval">
        <span class="muted">Approval</span>
        <select use:styledSelect class="select compact" value={approval ?? ""} onchange={(event) => { approvalChoice = event.currentTarget.value as ConcreteApprovalMode; }}>
          {#if !approval}<option value="" disabled>{approvalController.loading ? "Loading…" : "Unavailable"}</option>{/if}
          {#each APPROVAL_MODES as m (m)}<option value={m}>{APPROVAL_LABEL[m]}</option>{/each}
        </select>
      </label>
    {/if}
  </footer>
</dialog>

<style>
  .palette {
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .palette:not([open]) {
    display: none;
  }
  .crumbs {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 10px 14px 0;
    font-size: var(--fs-xs);
    color: var(--faint);
  }
  .crumbs .last {
    color: var(--muted);
  }
  .search {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 6px 14px 10px;
    border-bottom: 1px solid var(--border);
    color: var(--muted);
  }
  .search-icon {
    width: 15px;
    height: 15px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.3;
    stroke-linecap: round;
  }
  .search input {
    flex: 1;
    min-width: 0;
    height: 30px;
    border: 0;
    outline: 0;
    background: transparent;
    color: var(--text);
    font-size: var(--fs-lg);
  }
  .search input.mono {
    font-size: var(--fs-md);
  }
  .search input::placeholder {
    color: var(--faint);
  }
  /* Grows with its rows and only shrinks (scrolling) once the dialog hits its
     max-height. `flex: 1` alone collapsed it to nothing: the dialog has no
     definite height to share out. */
  .body {
    flex: 0 1 auto;
    min-height: 0;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
  }
  .rows {
    list-style: none;
    margin: 0;
    padding: 6px;
  }
  .row {
    display: flex;
    align-items: center;
  }
  .row-main {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 7px 10px;
    border: 0;
    background: transparent;
    text-align: left;
  }
  .row-main:disabled {
    opacity: 1;
    cursor: default;
  }
  .row.disabled .row-icon,
  .row.disabled .row-label {
    color: var(--faint);
  }
  .row-icon {
    display: inline-flex;
    color: var(--muted);
  }
  .row.hl .row-icon {
    color: var(--text);
  }
  .row-text {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  .row-label {
    color: var(--text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .row-sub {
    font-size: var(--fs-xs);
    color: var(--faint);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .row-meta {
    max-width: 45%;
    font-size: var(--fs-xs);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--muted);
  }
  .row-meta.ok {
    color: var(--ok);
  }
  .row-meta.warn {
    color: var(--warn);
  }
  .row-meta.bad {
    color: var(--bad);
  }
  .badge {
    height: 18px;
    flex-shrink: 0;
  }
  .row-action {
    margin-right: 6px;
  }
  .none {
    padding: 12px;
    font-size: var(--fs-sm);
  }
  .form {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 12px 14px;
  }
  .field small {
    font-size: 10px;
    overflow-wrap: anywhere;
  }
  .dest {
    display: flex;
    gap: 6px;
  }
  .dest .input {
    flex: 1;
    min-width: 0;
  }
  .actions {
    display: flex;
    justify-content: flex-end;
    margin-top: 4px;
  }
  .accounts {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
    margin: 0 0 4px;
    font-size: var(--fs-xs);
  }
  .seg {
    display: inline-flex;
    align-self: flex-start;
    padding: 2px;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--panel);
  }
  .seg button {
    height: 22px;
    padding: 0 10px;
    border: 0;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--muted);
    font-size: var(--fs-xs);
  }
  .seg button.on {
    background: var(--panel-active);
    color: var(--text);
  }
  .card {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 10px 12px;
    margin-bottom: 8px;
    border: 1px solid var(--border);
    border-radius: var(--radius-lg);
    background: var(--panel);
  }
  .card-top {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .card-top .mono {
    margin-left: auto;
    font-size: var(--fs-xs);
  }
  .branch {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: var(--fs-xs);
  }
  .branch .mono {
    font-size: var(--fs-xs);
  }
  .link {
    align-self: flex-start;
    padding: 0;
    border: 0;
    background: transparent;
    color: var(--accent);
    font-size: var(--fs-xs);
    text-align: left;
  }
  .link:hover {
    text-decoration: underline;
  }
  .folder-bar {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 8px 14px;
    border-top: 1px solid var(--border);
    position: sticky;
    bottom: 0;
    background: var(--panel-raised);
  }
  .new-name {
    width: 160px;
  }
  .target {
    max-width: 200px;
    overflow: hidden;
    text-overflow: ellipsis;
    font-size: var(--fs-xs);
    opacity: 0.8;
  }
  .spacer {
    flex: 1;
  }
  .error {
    margin: 6px 14px 10px;
    padding: 6px 8px;
    border-radius: var(--radius);
    background: var(--bad-soft);
    color: var(--bad);
    font-size: var(--fs-sm);
    overflow-wrap: anywhere;
  }
  .foot {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 7px 14px;
    border-top: 1px solid var(--border);
    background: var(--panel);
    font-size: var(--fs-xs);
    color: var(--faint);
  }
  .hint {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .approval {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .compact {
    height: 22px;
    font-size: var(--fs-xs);
    background-position:
      calc(100% - 12px) 9px,
      calc(100% - 8px) 9px;
  }
</style>
