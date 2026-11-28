<script lang="ts">
  import { untrack } from "svelte";
  import { store } from "$lib/store.svelte";

  let dialog = $state<HTMLDialogElement | null>(null);
  let cancelButton = $state<HTMLButtonElement | null>(null);

  $effect(() => {
    const pending = store.deleteConfirmation;
    const element = dialog;
    if (!pending || !element) return;
    const returnFocus = untrack(() => {
      const focused = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      element.showModal();
      cancelButton?.focus();
      return focused;
    });
    return () => {
      element.close();
      pending.resolve(false);
      returnFocus?.focus();
    };
  });

  function answer(confirmed: boolean) {
    store.deleteConfirmation?.resolve(confirmed);
  }
</script>

{#if store.deleteConfirmation}
  <dialog bind:this={dialog} class="delete-confirmation" role="alertdialog" aria-labelledby="delete-thread-heading" aria-describedby="delete-thread-description"
    oncancel={(event) => { event.preventDefault(); answer(false); }}>
    <h2 id="delete-thread-heading">Delete thread “{store.deleteConfirmation.title}”?</h2>
    <p id="delete-thread-description">Its worktree and uncommitted changes are deleted too. This can't be undone.</p>
    <div class="confirmation-actions">
      <button bind:this={cancelButton} class="btn ghost" type="button" onclick={() => answer(false)}>Cancel</button>
      <button class="btn danger" type="button" onclick={() => answer(true)}>Delete thread</button>
    </div>
  </dialog>
{/if}

<style>
  .delete-confirmation {
    width: min(440px, calc(100vw - 32px));
    padding: 20px;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-lg);
    background: var(--panel);
    color: var(--text);
  }
  .delete-confirmation::backdrop { background: rgb(0 0 0 / 58%); backdrop-filter: blur(3px); }
  h2 { margin: 0 0 12px; font-size: var(--fs-md); overflow-wrap: anywhere; }
  p { margin: 0 0 20px; color: var(--text-2); line-height: 1.5; }
  .confirmation-actions { display: flex; justify-content: flex-end; gap: 8px; }
</style>
