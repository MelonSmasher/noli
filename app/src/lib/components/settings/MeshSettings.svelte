<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { pollWhileVisible } from "$lib/surface";
  import { clientCall, meshPairingHint, meshRequest, meshStatus, openLink } from "$lib/api";
  import { meshStateLabel, meshStateSettling, pairingCanApprove, tailscaleLoginUrl } from "$lib/mesh";
  import { ROLE_DETAIL, ROLE_ICON, ROLE_LABEL, canPair, lastSeenText, meshClients, meshServers } from "$lib/mesh-devices";
  import { ReplicaDecisions, replicaLabel } from "$lib/mesh-replicas";
  import { relativeTime } from "$lib/format";
  import { revealSettingsTarget } from "$lib/settings-search";
  import { machineIcon } from "$lib/sources";
  import { THIS_DEVICE, store } from "$lib/store.svelte";
  import type { FleetReplicaView, GatewayRequest, MeshControllerView, MeshRequest, MeshStatus, PairingHintCode } from "@melonsmasher/noli-contracts";
  import Icon from "../Icon.svelte";
  import PairingComparison from "./PairingComparison.svelte";
  import PairingHintPanel from "./PairingHintPanel.svelte";
  import SettingsEmpty from "./SettingsEmpty.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import StatusChip from "./StatusChip.svelte";
  import type { IconName } from "@melonsmasher/noli-presentation/brand";

  type Chip = { label: string; tone?: "ok" | "info" | "bad"; tooltip?: string };

  let status = $state<MeshStatus | null>(null);
  let loading = $state(true);
  let statusError = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let busy = $state<string | null>(null);
  let openingSignIn = $state(false);
  let compared = $state<Record<string, boolean>>({});
  /** Requests whose card shows the code instead of the emoji, for an older phone. */
  let codeView = $state<Record<string, boolean>>({});
  let now = $state(Date.now());
  let refreshPromise: Promise<boolean> | null = null;
  /** The last status as received, for change detection. */
  let statusKey = "";
  let mounted = false;
  let loginRequested = false;
  let openedAuthUrl: string | null = null;
  /** Gateway fleet sync decisions of this device's own server (noli#205). */
  let replicas = $state<FleetReplicaView[] | null>(null);
  let replicaError = $state<string | null>(null);
  /** This device's server's view of each controller: role, kind and presence (noli#325). */
  let controllerViews = $state<MeshControllerView[] | null>(null);
  let controllerViewsKey = "";
  /** This device's pairing QR code while shown (noli#27); showing it changes no pairing state. */
  let hint = $state<PairingHintCode | null>(null);
  /** Only a code for the identity the helper reports now, while online: a reset retires it. */
  const shownHint = $derived(hint && status?.state === "online" && hint.hint.instance_id === status.instance_id ? hint : null);
  const blocked = $derived(busy !== null || openingSignIn || statusError !== null || status === null);
  const stateLabel = $derived(statusError ? "Unavailable" : status ? meshStateLabel(status.state) : "Loading Tailscale…");
  const discoveryError = $derived(status?.state === "online" && !status.peers.length ? status.error : null);
  const stateTone = $derived<"ok" | "warn" | "bad" | "muted">(statusError || status?.state === "error" || status?.state === "policy_requires_logs" ? "bad"
    : status?.state === "online" ? "ok" : status?.state === "needs_login" || status?.state === "needs_approval" ? "warn" : "muted");
  /** The application key last copied, for the button's confirmation. */
  let copiedKey = $state<string | null>(null);
  async function copyKey(key: string) {
    try { await navigator.clipboard.writeText(key); copiedKey = key; } catch { actionError = "Could not copy the application key."; }
  }
  const servers = $derived(status ? meshServers(status, now) : []);
  const clients = $derived(status ? meshClients(status, controllerViews) : []);
  const localMachine = $derived(store.machine(THIS_DEVICE));
  const localIcon = $derived(localMachine ? machineIcon(localMachine.machine, store.servers[THIS_DEVICE]?.info) : "laptop");

  async function openSignIn(value: string) {
    if (openingSignIn) return;
    const url = tailscaleLoginUrl(value);
    if (!url) {
      actionError = "The local helper did not provide a valid HTTPS Tailscale sign-in URL.";
      loginRequested = false;
      return;
    }
    openingSignIn = true;
    actionError = null;
    try {
      await openLink(url);
      openedAuthUrl = url;
      loginRequested = false;
    } catch {
      actionError = "Could not open Tailscale sign-in in your browser. Try Continue sign-in.";
      loginRequested = false;
    } finally { openingSignIn = false; }
  }

  /** Resolves whether the status changed; an identical status is not replaced, so the panel does not re-render. */
  function refresh(): Promise<boolean> {
    if (refreshPromise) return refreshPromise;
    refreshPromise = (async () => {
      try {
        const next = await meshStatus();
        if (!mounted) return false;
        const encoded = JSON.stringify(next);
        const changed = encoded !== statusKey || statusError !== null;
        if (changed) { status = next; statusKey = encoded; }
        statusError = null;
        // A flow-log policy refusal never supplies a sign-in URL; stop waiting for one.
        if (next.state === "online" || next.state === "policy_requires_logs" || !next.enabled) loginRequested = false;
        if (loginRequested && next.auth_url && next.auth_url !== openedAuthUrl) await openSignIn(next.auth_url);
        return changed;
      } catch (error) {
        if (mounted) statusError = error instanceof Error ? error.message : String(error);
        return false;
      } finally {
        loading = false;
        refreshPromise = null;
      }
    })();
    return refreshPromise;
  }

  /** The local server's replica decisions. Only this device's own server decides; it refuses remote callers. */
  async function replicaCall(request: GatewayRequest): Promise<FleetReplicaView[]> {
    const response = (await clientCall(THIS_DEVICE, { command: "gateway", request })).result;
    if ((response.op !== "fleet.replicas" && response.op !== "fleet.replica") || !("result" in response)) throw new Error("This device returned an unexpected fleet sync result.");
    return response.result as FleetReplicaView[];
  }

  const decisions = new ReplicaDecisions(() => replicaCall({ op: "fleet.replicas" }));
  /** Resolves whether the decisions changed; the CLI can change them while this panel is open. */
  async function loadReplicas(): Promise<boolean> {
    const changed = await decisions.refresh();
    if (mounted) { replicas = decisions.views; replicaError = decisions.error; }
    return changed;
  }

  /**
   * Fleet sync for paired servers and controllers, and controller identities.
   * Resolves whether each changed; nothing is fetched for an empty list.
   */
  function loadDeviceDetails(): Promise<[boolean, boolean]> {
    return Promise.all([
      status?.servers.length || status?.controllers.length ? loadReplicas() : false,
      status?.controllers.length ? loadControllers() : false,
    ]);
  }

  /**
   * Resolves whether the controller views changed. Sent only to a local
   * server that advertises `mesh.controllers@1`: an older one closes the
   * connection on an unknown command. Without views (an older or stopped
   * server) rows fall back to observed server ingress or "unknown", never
   * to "phone".
   */
  async function loadControllers(): Promise<boolean> {
    const local = store.machine(THIS_DEVICE)?.state;
    if (local?.state !== "connected" || !local.server.features?.includes("mesh.controllers@1")) return false;
    try {
      const next = (await clientCall(THIS_DEVICE, { command: "mesh.controllers" })).result;
      const key = JSON.stringify(next);
      if (!mounted || key === controllerViewsKey) return false;
      controllerViews = next;
      controllerViewsKey = key;
      return true;
    } catch { return false; }
  }

  /** Shows a paired server's machine (name, icon, connection, updates) in Settings → Machines. */
  async function openServer(instanceId: string) {
    const view = store.machines.find(view => view.machine.transport.kind === "mesh" && view.machine.transport.instance_id === instanceId);
    if (!view) return;
    store.settingsSection = "machines";
    await revealSettingsTarget(`machine-${view.machine.id}`);
  }

  async function setReplica(controllerId: string, name: string, replicate: boolean): Promise<void> {
    if (busy) return;
    if (replicate && !window.confirm(`Turn on fleet sync with ${name}? It receives this machine's encrypted credentials, policy and usage. Only for your own computers.`)) return;
    busy = `replica:${controllerId}`;
    actionError = null;
    try {
      decisions.accept(await replicaCall({ op: "fleet.replica", peer: controllerId, replicate }));
      replicas = decisions.views; replicaError = decisions.error;
    } catch (error) {
      actionError = error instanceof Error ? error.message : String(error);
    } finally { busy = null; }
  }

  async function request(request: MeshRequest, key: string = request.op): Promise<void> {
    if (busy) return;
    busy = key;
    actionError = null;
    try {
      // Do not let an older status response overwrite the mutation's result.
      if (refreshPromise) await refreshPromise;
      if (request.op === "pair_approve" || request.op === "pair_confirm") {
        const pairing = status?.pairings.find(pairing => pairing.request_id === request.request_id);
        if (!pairing || !compared[pairing.request_id] || !pairingCanApprove(pairing, Date.now())) {
          throw new Error("This pairing expired. Compare fresh emoji on both devices and try again.");
        }
      }
      await meshRequest(request);
      if (request.op === "login" && mounted) {
        openedAuthUrl = null;
        loginRequested = true;
      }
      if (request.op === "disconnect" || request.op === "logout") loginRequested = false;
      if (request.op === "logout") { openedAuthUrl = null; compared = {}; hint = null; }
      await refresh();
      // Approval, revocation or pairing changes the device lists; show each one's role and fleet sync.
      await loadDeviceDetails();
    } catch (error) {
      actionError = error instanceof Error ? error.message : String(error);
      // A reset can commit locally even if persistence reports a later error.
      if (request.op === "logout") { loginRequested = false; openedAuthUrl = null; compared = {}; hint = null; await refresh(); }
    } finally { busy = null; }
  }

  /** Shows this device's pairing QR code. It reads status only; nothing is paired or granted. */
  async function showHint(): Promise<void> {
    if (busy) return;
    busy = "hint";
    actionError = null;
    try {
      const next = await meshPairingHint();
      if (mounted) hint = next;
    } catch (error) {
      hint = null;
      actionError = error instanceof Error ? error.message : String(error);
    } finally { busy = null; }
  }

  /** Replaces a shown code before it expires, without blocking other actions. */
  async function renewHint(): Promise<void> {
    try {
      const next = await meshPairingHint();
      if (mounted && hint) hint = next;
    } catch (error) {
      if (!mounted) return;
      hint = null;
      actionError = `The pairing QR code could not be renewed: ${error instanceof Error ? error.message : String(error)}`;
    }
  }

  async function disconnect() {
    if (!window.confirm("Disconnect Noli from Tailscale? Remote connections close; pairings are kept.")) return;
    await request({ op: "disconnect" });
  }

  async function logout() {
    if (!window.confirm("Log out and reset Tailscale on this device? All pairings are removed and you'll need to sign in and pair again.")) return;
    await request({ op: "logout" });
  }

  async function forget(instanceId: string, name: string) {
    if (!window.confirm(`Forget ${name}? Its projects and threads stay on it.`)) return;
    await request({ op: "forget", instance_id: instanceId }, `forget:${instanceId}`);
  }

  async function revoke(controllerId: string, name: string) {
    if (!window.confirm(`Revoke ${name}'s control of this device? Its connections close now.`)) return;
    await request({ op: "revoke", controller_id: controllerId }, `revoke:${controllerId}`);
  }

  // Status is polled only while this window is visible, backing off to 30 s
  // while nothing changes; sign-in and approval keep the 2 s cadence.
  let pageVisible = $state(!document.hidden);
  onMount(() => {
    mounted = true;
    const visibility = () => { pageVisible = !document.hidden; now = Date.now(); };
    document.addEventListener("visibilitychange", visibility);
    return () => { mounted = false; loginRequested = false; document.removeEventListener("visibilitychange", visibility); };
  });
  $effect(() => {
    if (!pageVisible) return;
    return untrack(() => pollWhileVisible(() => mounted && pageVisible, async () => {
      if (busy || openingSignIn) return true;
      const changed = await refresh();
      // Decisions and presence also change outside Mesh status (CLI, connections), so poll them too.
      const [decided, identified] = await loadDeviceDetails();
      // "Last seen 5m ago" ages while the panel stays open.
      if (clients.some(client => !client.connected && client.lastSeenMs !== null)) now = Date.now();
      return changed || decided || identified || replicaError !== null || loginRequested || (status !== null && meshStateSettling(status.state));
    }, 2_000, 30_000));
  });
  // Pairing countdowns tick each second only while one can still expire.
  const counting = $derived(pageVisible && !!status?.pairings.some(pairing => pairing.expires_ms > now));
  $effect(() => {
    if (!counting) return;
    const clock = window.setInterval(() => { now = Date.now(); }, 1000);
    return () => window.clearInterval(clock);
  });
  // A shown QR code is renewed a minute before it expires, only while it is visible.
  $effect(() => {
    if (!shownHint || !pageVisible) return;
    const timer = window.setTimeout(() => void renewHint(), Math.max(0, shownHint.hint.expires_ms - Date.now() - 60_000));
    return () => window.clearTimeout(timer);
  });
</script>

{#snippet spin(key: string)}{#if busy === key}<span class="spinner sm"></span>{/if}{/snippet}

{#snippet deviceTitle(icon: IconName, name: string, chips: Chip[])}
  <span class="device-title"><span class="device-icon"><Icon name={icon} size={16} /></span><span class="device-name">{name}</span>{#each chips as chip (chip.label)}<span class="chip {chip.tone ?? ''}" data-tooltip={chip.tooltip}>{chip.label}</span>{/each}</span>
{/snippet}

{#snippet thisDeviceRole()}
  <span class="chip" data-tooltip="A desktop runs a Noli server: other devices can pair with it, and it can pair with servers.">Server and controller</span>
{/snippet}

{#snippet tailscaleState()}
  <span role="status"><StatusChip tone={stateTone} label={stateLabel} busy={loading || status?.state === "starting"} /></span>
{/snippet}

{#snippet shortKey(key: string)}
  <span class="key">
    <span class="mono fingerprint" data-tooltip={key} aria-label={`Application key ${key}`}>{key.length > 20 ? `${key.slice(0, 8)}…${key.slice(-8)}` : key}</span>
    <button class="btn ghost sm copy" type="button" aria-label={`Copy application key ${key}`} data-tooltip={copiedKey === key ? "Copied" : "Copy the full key"} onclick={() => copyKey(key)}>{copiedKey === key ? "Copied" : "Copy"}</button>
  </span>
{/snippet}

{#snippet tailscaleControl()}
  {#if status?.enabled}
    <button class="btn sm" type="button" disabled={busy !== null || openingSignIn} onclick={disconnect}>{@render spin("disconnect")}Disconnect</button>
  {:else}
    <button class="btn primary sm" type="button" disabled={blocked} onclick={() => request({ op: "login" })}>{@render spin("login")}Connect to Tailscale</button>
  {/if}
{/snippet}

{#snippet signInControl()}
  <button class="btn sm" type="button" disabled={blocked} onclick={() => status?.auth_url ? openSignIn(status.auth_url) : request({ op: "login" })}>{#if busy === "login" || openingSignIn}<span class="spinner sm"></span>{/if}Continue sign-in</button>
{/snippet}

{#snippet reconnectControl()}
  <button class="btn sm" type="button" disabled={blocked} onclick={() => request({ op: "login" })}>{@render spin("login")}Reconnect to Tailscale</button>
{/snippet}

{#snippet identity()}<span class="mono fingerprint">{status?.instance_id}</span>{/snippet}

{#snippet resetControl()}
  <button class="btn danger sm" type="button" disabled={blocked} onclick={logout}>{@render spin("logout")}Log out and reset</button>
{/snippet}

{#snippet connectionFooter()}
  {#if status?.state === "needs_approval"}<SettingsNotice tone="warn">Ask your tailnet admin to approve this device in Tailscale.</SettingsNotice>{/if}
  {#if status?.error && !discoveryError}<SettingsNotice tone="bad">{status.error}</SettingsNotice>{/if}
  {#if statusError}
    <SettingsNotice tone="bad">Tailscale status unavailable: {statusError}<button class="btn sm" type="button" disabled={busy !== null || loading} onclick={() => { loading = true; void refresh(); }}>{#if loading}<span class="spinner sm"></span>{/if}Retry</button></SettingsNotice>
    <SettingsNotice>Local projects still work.</SettingsNotice>
  {/if}
  {#if actionError}<SettingsNotice tone="bad">{actionError}</SettingsNotice>{/if}
{/snippet}

<SettingsSection id="this-device" title={status?.name || "This device"} icon={localIcon} titleAction={thisDeviceRole} footer={connectionFooter}
  description="Noli joins your tailnet as its own device, without changing your system VPN.">
  <SettingsRow id="mesh-tailscale" title="Tailscale" description="Disconnect closes remote connections and keeps sign-in and pairings." labelled={false} status={tailscaleState} control={tailscaleControl} />
  {#if status?.enabled && status.state === "needs_login"}
    <SettingsRow title="Finish signing in" description="Complete sign-in in your browser. Noli will update automatically." labelled={false} control={signInControl} />
  {:else if status?.state === "error"}
    <SettingsRow title="Connection stopped" description="Reconnect to start Noli's Tailscale node again." labelled={false} control={reconnectControl} />
  {/if}
  {#if status?.instance_id}<SettingsRow title="Device identity" description="This device's Noli application key. Compare it when another device lists this one." status={identity} />{/if}
  <SettingsRow id="mesh-reset" title="Log out and reset" tone="danger" labelled={false} control={resetControl}
    description="Removes Noli's Tailscale sign-in and every pairing." />
</SettingsSection>

{#if status}
  {@const online = status.state === "online"}
  {#if status.pairings.length}
    <SettingsSection id="pairing" title="Pairing requests" description="Compare the emoji on both devices, in order. Pairing grants one direction only.">
      {#each status.pairings as pairing (pairing.request_id)}
        {@const active = pairing.state === "pending" || pairing.state === "approved"}
        {@const expired = pairing.state === "expired" || (active && pairing.expires_ms <= now)}
        {@const incoming = pairing.direction === "incoming"}
        {@const actionable = pairingCanApprove(pairing, now)}
        {@const server = servers.find(device => device.peerId === pairing.peer_id && device.instanceId === pairing.instance_id)}
        {@const serves = status.peers.some(peer => peer.instance_id === pairing.instance_id)}
        {#snippet pairingTitle()}{@render deviceTitle(incoming && !serves ? "remote" : "server", pairing.name, [{ label: incoming ? "Wants to control this device" : "Server" }, { label: expired ? "Expired" : pairing.state, tone: expired ? "bad" : active ? "info" : undefined }])}{/snippet}
        <SettingsRow title={pairingTitle} description={incoming ? `${pairing.name} wants to control this device.` : `This device wants to control ${pairing.name}.`}>
          <article class="pairing" aria-label={`Pairing with ${pairing.name}`}>
            {#if incoming}<p class="authority-warning">Only approve devices you trust. They can run code and manage files here as you.</p>{/if}
            <span class="mono fingerprint">{pairing.instance_id}</span>
            {#if active && !expired}
              {#if pairing.code}<PairingComparison code={pairing.code} bind:showCode={codeView[pairing.request_id]} />{:else}<p class="muted">Loading comparison emoji…</p>{/if}
              <p class="muted">Expires in {Math.max(0, Math.ceil((pairing.expires_ms - now) / 1000))} seconds.</p>
              {#if actionable}
                <label class="comparison"><input type="checkbox" bind:checked={compared[pairing.request_id]} disabled={blocked} />{codeView[pairing.request_id] ? "I compared this code on both devices and they match." : "I compared the emoji on both devices and they match, in the same order."}</label>
                {#if incoming}<p class="muted">Approving grants control only; fleet sync is a separate choice below.</p>{/if}
              {:else if incoming && pairing.state === "approved"}
                <p class="muted" role="status">Approved. Waiting for the other device to confirm.</p>
              {:else if !incoming && pairing.state === "pending"}
                <p class="muted" role="status">Waiting for {pairing.name} to compare these emoji and approve. Then confirm here to finish pairing.</p>
              {/if}
              <div class="actions">
                <button class="btn sm" type="button" disabled={blocked} onclick={() => request({ op: "pair_reject", request_id: pairing.request_id }, `reject:${pairing.request_id}`)}>{@render spin(`reject:${pairing.request_id}`)}{incoming ? "Reject" : "Cancel pairing"}</button>
                {#if actionable}<button class="btn primary sm" type="button" disabled={blocked || !compared[pairing.request_id]} onclick={() => request({ op: incoming ? "pair_approve" : "pair_confirm", request_id: pairing.request_id }, `approve:${pairing.request_id}`)}>{@render spin(`approve:${pairing.request_id}`)}{incoming ? "Approve controller" : "Confirm server"}</button>{/if}
              </div>
            {:else if pairing.state === "complete"}
              <p class="muted">{incoming ? "Paired. Manage this device below." : `Paired. Fleet sync starts only if ${pairing.name} allows it.`}</p>
            {:else}
              <p class="muted">Pairing didn't complete. Revoke any unwanted access before retrying.</p>
              {#if !incoming}
                <div class="actions">
                  <button class="btn sm" type="button" disabled={blocked || !online || !server || !canPair(server)} onclick={() => request({ op: "pair_start", peer_id: pairing.peer_id }, `pair:${pairing.peer_id}`)}>{@render spin(`pair:${pairing.peer_id}`)}{server?.pairing ? "Pairing…" : "Retry pairing"}</button>
                </div>
                {#if !server?.online}<p class="muted">Refresh servers below once the target is online to retry pairing.</p>{/if}
              {:else}
                <p class="muted">The initiating device must start a new pairing request.</p>
              {/if}
            {/if}
            {#if pairing.error}<p class="error" role="alert">{pairing.error}</p>{/if}
          </article>
        </SettingsRow>
      {/each}
    </SettingsSection>
  {/if}

  {#snippet refreshServers()}
    <button class="btn ghost sm" type="button" disabled={blocked || !online} onclick={() => request({ op: "discover" })}>{#if busy === "discover"}<span class="spinner sm"></span>{:else}<Icon name="refresh" size={13} />{/if}Refresh</button>
  {/snippet}
  <SettingsSection id="servers" title="Servers" headerAction={refreshServers}
    description="Noli desktops and servers on your tailnet. Pairing lets you control them from here, not the reverse.">
    {#if discoveryError}<SettingsNotice tone="bad">{discoveryError}</SettingsNotice>
    {:else if !servers.length && !online}<SettingsEmpty icon="cloud-off" title="Not connected" description="Connect to Tailscale to discover servers." />
    {:else if !servers.length}<SettingsEmpty icon="server" title="No Noli servers found" description="Start Noli on the other device and connect it to Tailscale." />
    {/if}
    {#if replicaError && !clients.length && servers.some(server => server.paired)}<SettingsNotice tone="bad">{replicaError}</SettingsNotice>{/if}
    {#each servers as server (server.instanceId)}
      {@const machine = store.machines.find(view => view.machine.transport.kind === "mesh" && view.machine.transport.instance_id === server.instanceId)}
      {@const refused = server.paired && !!replicas?.find(view => view.peer === server.instanceId)?.refused}
      {#snippet serverTitle()}{@render deviceTitle(ROLE_ICON.server_capable, server.name, [
        { label: ROLE_LABEL.server_capable, tooltip: ROLE_DETAIL.server_capable },
        ...(server.paired ? [{ label: "Paired", tone: "ok" as const, tooltip: "This device can control it." }] : []),
        ...(server.controlsThis ? [{ label: "Also controls this device", tooltip: "Paired separately in the other direction: listed again below." }] : []),
      ])}{/snippet}
      {#snippet serverState()}{@render shortKey(server.instanceId)}{/snippet}
      {#snippet serverControl()}
        {#if server.paired}
          <button class="btn sm" type="button" disabled={!machine} data-tooltip={machine ? `Show ${server.name} in Machines` : "Not listed in Machines yet"} onclick={() => openServer(server.instanceId)}>Open</button>
          <button class="btn ghost sm" type="button" disabled={blocked} data-tooltip="Stop controlling it from this device" onclick={() => forget(server.instanceId, server.name)}>{@render spin(`forget:${server.instanceId}`)}Unpair</button>
        {:else if server.peerId !== null}
          {@const peerId = server.peerId}
          <button class="btn primary sm" type="button" disabled={blocked || !online || !canPair(server)} onclick={() => request({ op: "pair_start", peer_id: peerId }, `pair:${peerId}`)}>{@render spin(`pair:${peerId}`)}{server.pairing ? "Pairing…" : "Pair"}</button>
        {/if}
      {/snippet}
      <SettingsRow title={serverTitle} labelled={false} status={serverState} control={serverControl}
        description={[server.online === null ? "Not in the latest discovery" : server.online ? "Online" : "Offline", server.paired ? "This device controls it" : "Not paired"].join(" · ")}>
        <!-- Its host refused this device's fleet sync (noli#142); never shown as syncing. -->
        {#if refused}
          <SettingsNotice tone="warn">Fleet sync is off: {server.name} has not allowed this device to sync fleet settings, provider accounts and forge accounts. On {server.name}, choose Allow fleet sync for this device, or run <code>noli-server mesh replica {status.instance_id} --allow</code></SettingsNotice>
        {/if}
      </SettingsRow>
    {/each}
  </SettingsSection>

  {#snippet pairPhone()}
    {#if shownHint}
      <button class="btn ghost sm" type="button" onclick={() => { hint = null; }}>Hide QR code</button>
    {:else}
      <button class="btn ghost sm" type="button" disabled={blocked || !online} data-tooltip={online ? "Show a QR code Noli Mobile scans to pick this device" : "Connect to Tailscale first"} onclick={showHint}>{#if busy === "hint"}<span class="spinner sm"></span>{:else}<Icon name="phone" size={13} />{/if}Pair a phone</button>
    {/if}
  {/snippet}
  <SettingsSection id="clients" title="Devices that control this one" headerAction={pairPhone}
    description="Devices you approved. They can run code and manage files here as you.">
    {#if shownHint}
      <SettingsRow id="mesh-pairing-hint" title="Pair a phone" description="Scan with Noli Mobile, then approve its request here.">
        <PairingHintPanel code={shownHint} />
      </SettingsRow>
    {/if}
    {#if !clients.length}
      <SettingsEmpty icon="shield" title="No controllers" description="Other devices cannot control this one." />
    {/if}
    {#if replicaError && clients.length}<SettingsNotice tone="bad">{replicaError}</SettingsNotice>{/if}
    {#each clients as client (client.controllerId)}
      {@const replica = replicas?.find(view => view.peer === client.controllerId)}
      {@const syncing = !!replica && replica.basis !== "controller_only"}
      {#snippet clientTitle()}{@render deviceTitle(ROLE_ICON[client.role], client.name, [{ label: ROLE_LABEL[client.role], tone: client.role === "client_only" ? "info" : undefined, tooltip: ROLE_DETAIL[client.role] }])}{/snippet}
      {#snippet clientState()}
        <span class="facts">
          <span>{client.role === "client_only" && !syncing ? "No fleet sync: Noli Mobile never receives fleet credentials or settings" : replicaLabel(replica, replicaError)}</span>
          {#if client.client}<span>{client.client}</span>{/if}
          {@render shortKey(client.controllerId)}
        </span>
      {/snippet}
      {#snippet clientControl()}
        <!-- A phone never needs fleet sync; one that synced before #205 can still stop. -->
        {#if replica && replica.basis !== "outgoing_server" && (syncing || client.role !== "client_only")}
          <button class="btn ghost sm" type="button" disabled={blocked} onclick={() => setReplica(client.controllerId, client.name, !syncing)}>{@render spin(`replica:${client.controllerId}`)}{syncing ? "Stop fleet sync" : "Allow fleet sync"}</button>
        {/if}
        <button class="btn danger sm" type="button" disabled={blocked} onclick={() => revoke(client.controllerId, client.name)}>{@render spin(`revoke:${client.controllerId}`)}Revoke</button>
      {/snippet}
      <SettingsRow title={clientTitle} labelled={false} status={clientState} control={clientControl}
        description={`Full control as this host account · ${lastSeenText(client, ms => relativeTime(ms, now))} · Paired ${new Date(client.createdMs).toLocaleDateString()}`} />
    {/each}
  </SettingsSection>
{/if}

<style>
  .device-title { display: inline-flex; flex-wrap: wrap; align-items: center; gap: 8px; min-width: 0; }
  .device-icon { display: inline-flex; color: var(--muted); }
  .device-name { overflow-wrap: anywhere; }
  .key { display: inline-flex; align-items: center; gap: 6px; }
  .key .copy { height: 20px; padding: 0 6px; }
  .facts { display: flex; flex-direction: column; gap: 2px; }
  .fingerprint { color: var(--faint); font-size: var(--fs-xs); overflow-wrap: anywhere; }
  .pairing { display: flex; flex-direction: column; gap: 10px; margin-top: 10px; }
  .pairing p { margin: 0; font-size: var(--fs-sm); line-height: 1.5; }
  .comparison { display: flex; align-items: flex-start; gap: 8px; font-size: var(--fs-sm); line-height: 1.5; }
  .comparison input { margin-top: 3px; accent-color: var(--accent); }
  .actions { display: flex; justify-content: flex-end; flex-wrap: wrap; gap: 8px; }
  .error { color: var(--bad); overflow-wrap: anywhere; }
  .authority-warning { color: var(--warn); }
</style>
