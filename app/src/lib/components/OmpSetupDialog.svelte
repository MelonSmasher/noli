<script lang="ts">
  import { clientCall, UiError } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import Icon from "./Icon.svelte";
  import NoliLogo from "./brand/NoliLogo.svelte";
  import { appearance } from "$lib/appearance.svelte";
  import { openSetting, providerSettingsScope } from "$lib/settings-navigation.svelte";
  import type { OmpInstallStep } from "@melonsmasher/noli-contracts";

  let { machineId, onclose }: { machineId: string; onclose: () => void } = $props();
  type SetupStatus = { profile: string; completion: boolean; runtime_ready: boolean; error?: string; warnings?: string[] };
  let dialog = $state<HTMLDialogElement | null>(null);
  let status = $state<SetupStatus | null>(null);
  let busy = $state(false);
  let error = $state("");
  let reference = $state("");
  let attempted = $state("");
  const info = $derived(store.servers[machineId]?.info ?? null);
  const connected = $derived(store.machine(machineId)?.state.state === "connected");
  const install = $derived(info?.omp_setup?.install ?? null);
  const version = $derived(info?.omp_setup?.update?.current_version ?? "");
  const preparationError = $derived(install?.error ?? info?.omp_setup?.update?.error ?? "");
  const ready = $derived(status?.completion === true);
  const labels: Record<OmpInstallStep, string> = { preparing: "Preparing Oh My Pi…", downloading: "Downloading Oh My Pi and its plugin…", verifying: "Verifying Oh My Pi…", ready: "Oh My Pi ready" };
  $effect(() => { if (dialog && !dialog.open) dialog.showModal(); });
  $effect(() => store.watchSettings(machineId));
  $effect(() => {
    const key = `${machineId}/${version}`;
    if (connected && version && !install && attempted !== key && !busy) { attempted = key; void prepareSetup(); }
  });
  async function prepareSetup() {
    if (busy || !connected) return;
    const target = machineId;
    busy = true; error = ""; reference = "";
    try {
      const settings = await store.readSettings(target);
      const call = async (workflow: string) => {
        const { result } = await clientCall(target, { command: "omp.control", profile: settings.omp?.default_profile ?? "default", request: { action: "workflow", workflow, parameters: {}, confirmed: false } });
        if (result.kind !== "workflow") throw new Error("The machine returned an unexpected setup response.");
        return result.data as SetupStatus;
      };
      let next = await call("onboarding.status");
      if (!next.completion && next.runtime_ready) next = await call("onboarding.prepare");
      if (machineId !== target) return;
      status = next;
      if (next.error || (!next.completion && next.runtime_ready)) error = next.error ?? "Your environment could not be prepared. Retry setup; existing configuration is unchanged.";
    } catch (cause) {
      if (machineId !== target) return;
      error = cause instanceof Error ? cause.message : "Environment preparation failed. Existing configuration is unchanged.";
      reference = cause instanceof UiError ? cause.correlationId : "";
    } finally { if (machineId === target) busy = false; }
  }
  async function retryRuntime() {
    if (busy || !connected) return;
    busy = true; error = "";
    try { await clientCall(machineId, { command: "omp.install" }); attempted = ""; }
    catch (cause) { error = cause instanceof Error ? cause.message : "Could not prepare the runtime. Retry when connected."; }
    finally { busy = false; }
  }
</script>

<dialog bind:this={dialog} class="omp-setup" aria-labelledby="omp-setup-title" oncancel={event => { event.preventDefault(); onclose(); }}>
  <header><span class="brand"><NoliLogo variant="mark" size={28} title={null} working={store.anyAgentRunning} themeKey={`${appearance.theme.id}/${appearance.variant.label}`} />Noli setup</span><span class="machine">{store.machineLabel(machineId)}</span></header>
  <section>
    <div class="hero" class:done={ready}><Icon name={ready ? "check" : "link"} size={26} /></div>
    <h1 id="omp-setup-title">{ready ? "Your agent is ready" : "Making yourself at home"}</h1>
      <p class="subtitle">{ready ? "Your Oh My Pi environment is ready. Your system install is unchanged." : !version && !install ? "Install a private Oh My Pi runtime and omp-noli plugin for this machine. Your system installation stays unchanged." : "Noli is setting up a private Oh My Pi environment. Add credentials in Providers."}</p>
      {#if !connected}<p class="notice" role="status">Reconnect to this machine to continue.</p>
      {:else if busy}<div class="progress" role="status" aria-live="polite"><span class="spinner sm"></span>Preparing your environment…</div>
      {:else if install && !install.error}<div class="progress" role="status" aria-live="polite"><span class="spinner sm"></span>{labels[install.step]}</div>
      {:else if !version && !error && !preparationError}<button class="btn primary" onclick={retryRuntime}>Install OMP and omp-noli</button>
      {:else if !ready && !error && !preparationError}<div class="progress" role="status"><span class="spinner sm"></span>Preparing Oh My Pi…</div>{/if}
      {#if error || preparationError}<p class="failure" role="alert">{error || preparationError}</p><button class="btn primary" disabled={busy || !connected} onclick={() => version && !install ? prepareSetup() : retryRuntime()}>Retry preparation</button>
        <details class="diagnostics"><summary>Setup diagnostics</summary><p>Check this machine’s Noli server log.{#if reference} Reference: <code>{reference}</code>.{/if}</p></details>
      {/if}
      {#each status?.warnings ?? [] as warning}<p class="notice">{warning}</p>{/each}
      {#if ready}<div class="actions"><button class="btn primary" onclick={onclose}>Start using Noli <Icon name="chevron" size={14} /></button><button class="btn ghost" onclick={() => { providerSettingsScope.init(); providerSettingsScope.select(machineId); openSetting("provider_accounts", "models-accounts"); onclose(); }}>Providers</button></div>{/if}
  </section>
  <footer><span>{ready ? "OMP and the Noli plugin update independently of your system." : !version && !install && !busy ? "Installation starts only when you choose Install." : "Preparation continues in the background."}</span><button class="text-button" onclick={onclose}>Close</button></footer>
</dialog>

<style>
  .omp-setup { width: min(460px, calc(100vw - 32px)); max-height: calc(100dvh - 48px); padding: 0; overflow-y: auto; border: 1px solid var(--border-strong); border-radius: 16px; background: var(--panel); color: var(--text); box-shadow: 0 24px 90px #0006; }
  .omp-setup::backdrop { background: #0008; backdrop-filter: blur(6px); }
  header { display: flex; justify-content: space-between; gap: 16px; padding: 24px 28px 0; }
  .brand { display: inline-flex; align-items: center; gap: 10px; font-weight: 600; font-size: var(--fs-md); }
  .machine { color: var(--muted); font-size: var(--fs-xs); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 50%; }
  section { padding: 28px; }
  .hero { display: grid; place-items: center; width: 56px; height: 56px; margin-bottom: 20px; border-radius: 14px; background: var(--accent-soft); color: var(--accent); }
  .hero.done { background: var(--ok-soft); color: var(--ok); }
  h1 { margin: 0 0 12px; font-size: 26px; font-weight: 600; letter-spacing: -.025em; }
  p { line-height: 1.6; overflow-wrap: anywhere; }
  .subtitle { color: var(--text-2); font-size: var(--fs-sm); margin: 0 0 24px; }
  .progress, .notice { display: flex; align-items: center; gap: 10px; padding: 14px; border: 1px solid var(--border); border-radius: 8px; font-size: var(--fs-sm); }
  .failure { color: var(--bad); font-size: var(--fs-sm); }
  .diagnostics { color: var(--muted); font-size: var(--fs-xs); margin-top: 16px; }
  summary { cursor: pointer; }
  .actions { display: flex; flex-direction: column; gap: 10px; }
  .actions .btn { justify-content: center; min-height: 40px; }
  .actions :global(.icon) { transform: rotate(-90deg); }
  footer { display: flex; align-items: center; justify-content: space-between; gap: 16px; padding: 16px 28px; border-top: 1px solid var(--border); }
  footer span { color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .text-button { border: 0; background: none; color: var(--text-2); font-size: var(--fs-xs); }
  @media (max-width: 480px) { header { padding: 20px 22px 0; } section { padding: 24px 22px; } footer { padding: 14px 22px; } }
</style>
