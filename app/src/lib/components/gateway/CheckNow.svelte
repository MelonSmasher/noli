<script lang="ts">
  import { gatewayFor } from "$lib/gateway.svelte";
  let { machineId, accountId, label }: { machineId: string; accountId: string; label: string } = $props();
  let phase = $state<"idle" | "pending" | "done" | "failed">("idle");
  let note = $state("");
  async function check() {
    phase = "pending";
    try {
      await gatewayFor(machineId).call({ op: "accounts.check_now", account_id: accountId });
      phase = "done";
      note = "The next request will recheck this account.";
    } catch (failure) {
      phase = "failed";
      note = failure instanceof Error ? failure.message : String(failure);
    }
  }
</script>

<div class="check-now" data-testid="check-now">
  <button class="btn ghost sm" type="button" aria-label={`Check ${label} now`} disabled={phase === "pending"} onclick={() => void check()}>{phase === "pending" ? "Checking…" : "Check now"}</button>
  {#if phase === "done" || phase === "failed"}<span class="note" class:failed={phase === "failed"} role="status">{note}</span>{/if}
</div>

<style>
  .check-now { display: flex; align-items: center; flex-wrap: wrap; gap: 4px 10px; margin-top: 6px; font-size: var(--fs-xs); }
  .note { color: var(--muted); } .note.failed { color: var(--bad); }
</style>
