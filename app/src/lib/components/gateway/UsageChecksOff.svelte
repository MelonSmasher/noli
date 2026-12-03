<script lang="ts">
  import { gatewayFor } from "$lib/gateway.svelte";
  import { openSetting, providerRulesRequest, providerSettingsScope } from "$lib/settings-navigation.svelte";
  import { store } from "$lib/store.svelte";
  /** Why a Claude subscription shows no usage, with a way to the switch that controls it. */
  let { machineId }: { machineId: string } = $props();
  function open() {
    // A machine exception keeps checks off even when All machines has them on: open the rules that apply.
    const exception = gatewayFor(machineId).policy?.overrides.some(item => item.field.replace(/^\//, "") === "background_usage_polling");
    providerRulesRequest.target = exception ? machineId : "all";
    // The saved Providers view may show another machine without Claude accounts.
    providerSettingsScope.init();
    if (providerSettingsScope.target !== "all") providerSettingsScope.select(machineId);
    openSetting("provider_accounts", "claude-usage-checks");
  }
</script>

<div class="checks-off" data-testid="usage-checks-off">
  <p>No usage: background Claude usage checks are off on {store.machineLabel(machineId)}.</p>
  <button class="btn ghost sm" type="button" onclick={open}>Claude usage checks</button>
</div>

<style>
  .checks-off { display: flex; align-items: center; flex-wrap: wrap; gap: 4px 10px; font-size: var(--fs-xs); }
  p { margin: 0; color: var(--muted); }
</style>
