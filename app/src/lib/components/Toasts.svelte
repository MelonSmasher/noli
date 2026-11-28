<script lang="ts">
  import { toasts } from "$lib/toasts.svelte";
</script>

<div class="toasts" aria-live="polite" aria-atomic="false">
  {#each toasts.items as toast (toast.id)}
    <div class="toast {toast.level}" role={toast.level === "error" ? "alert" : "status"}>
      <div class="toast-body">
        <div class="msg">{toast.message}</div>
        {#if toast.detail}<div class="detail mono">{toast.detail}</div>{/if}
      </div>
      {#if toast.action}
        {@const action = toast.action}
        <button
          class="btn primary sm"
          type="button"
          onclick={() => {
            void action.run();
            toasts.dismiss(toast.id);
          }}
        >
          {action.label}
        </button>
      {/if}
      <button class="btn ghost sm icon" type="button" aria-label="Dismiss" onclick={() => toasts.dismiss(toast.id)}>×</button>
    </div>
  {/each}
</div>

<style>
  .toasts {
    position: fixed;
    right: 16px;
    bottom: 16px;
    z-index: 100;
    display: flex;
    flex-direction: column;
    gap: 8px;
    width: 360px;
    max-width: calc(100vw - 32px);
    pointer-events: none;
  }
  .toast {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    padding: 10px 10px 10px 12px;
    border: 1px solid var(--border-strong);
    border-left: 3px solid var(--info);
    border-radius: var(--radius-lg);
    background: var(--panel-raised);
    box-shadow: var(--shadow);
    pointer-events: auto;
    animation: toast-in 160ms ease-out;
  }
  .toast.warning {
    border-left-color: var(--warn);
  }
  .toast.error {
    border-left-color: var(--bad);
  }
  .toast-body {
    flex: 1;
    min-width: 0;
  }
  .msg {
    font-size: var(--fs-sm);
    overflow-wrap: anywhere;
  }
  .detail {
    margin-top: 2px;
    font-size: var(--fs-xs);
    color: var(--muted);
    overflow-wrap: anywhere;
  }
  @keyframes toast-in {
    from {
      opacity: 0;
      transform: translateY(6px);
    }
    to {
      opacity: 1;
      transform: none;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .toast { animation: none; }
  }
</style>
