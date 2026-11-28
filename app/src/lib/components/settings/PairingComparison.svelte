<script lang="ts">
  import { comparisonEmoji } from "@melonsmasher/noli-presentation/pairing";

  /**
   * `code` is the helper's comparison code for one pairing request (noli#328).
   * `showCode` shows it instead of the emoji, for older Noli Mobile releases
   * that show the code; the parent binds it to word its confirmation to match.
   * It has no fallback because the parent binds a per-request entry that starts
   * undefined, meaning the emoji.
   */
  let { code, showCode = $bindable() }: { code: string; showCode?: boolean } = $props();

  /** Null for a malformed code: it never looks comparable. */
  const emoji = $derived.by(() => { try { return comparisonEmoji(code); } catch { return null; } });
</script>

{#if emoji}
  <div class="comparison-view">
    {#if showCode}
      <div class="code mono" role="group" aria-label="Comparison code">{code}</div>
    {:else}
      <!-- Each name sits under its emoji, so the comparison still works without a colour emoji font. -->
      <ol class="emoji-grid" aria-label={`Comparison emoji, in order: ${emoji.map(item => item.name).join(", ")}`}>
        {#each emoji as item, position (position)}
          <li><span class="glyph" aria-hidden="true">{item.emoji}</span><span class="name">{item.name}</span></li>
        {/each}
      </ol>
    {/if}
    <button class="btn ghost sm" type="button" onclick={() => { showCode = !showCode; }}>{showCode ? "Compare emoji instead" : "Compare a code instead"}</button>
  </div>
{:else}
  <p class="error" role="alert">This request's comparison code is malformed, so there is nothing safe to compare. Reject it and pair again.</p>
{/if}

<style>
  .comparison-view { container: pairing-comparison / inline-size; display: flex; flex-direction: column; align-items: flex-start; gap: 6px; width: 100%; }
  /*
   * Equal cells in two balanced rows of 6 and 5, or one row of 11 when it fits:
   * never a lopsided 8 + 3. Cells shrink together on a narrow window, and the
   * grid keeps its shape whichever emoji and names a code yields.
   */
  .emoji-grid { display: grid; grid-template-columns: repeat(6, minmax(0, 84px)); justify-content: center; gap: 4px; width: 100%; margin: 0; padding: 12px; box-sizing: border-box; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel-raised); list-style: none; }
  /* 11 × 84 px cells, 10 gaps, padding and border. */
  @container pairing-comparison (min-width: 990px) { .emoji-grid { grid-template-columns: repeat(11, 84px); } }
  .emoji-grid li { display: flex; flex-direction: column; align-items: center; gap: 4px; min-width: 0; padding: 4px 2px; text-align: center; }
  .glyph { height: 34px; font: 28px/34px "Apple Color Emoji", "Segoe UI Emoji", "Noto Color Emoji", "Twemoji Mozilla", var(--font); }
  .name { max-width: 100%; color: var(--text); font-size: var(--fs-xs); line-height: 1.3; overflow-wrap: anywhere; }
  .code { width: 100%; box-sizing: border-box; padding: 12px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel-raised); color: var(--text); font-size: var(--fs-lg); letter-spacing: .12em; overflow-wrap: anywhere; }
  .error { margin: 0; color: var(--bad); font-size: var(--fs-sm); line-height: 1.5; }
  @media (max-width: 650px) { .code { letter-spacing: .04em; } }
</style>
