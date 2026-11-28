<script lang="ts">
  import { paletteFor, type Theme, type ThemeVariant } from "@melonsmasher/noli-presentation/themes";
  import Icon from "../Icon.svelte";

  let { theme, initial, onapply }: {
    theme: Theme;
    initial?: ThemeVariant;
    onapply: (variant: ThemeVariant) => void;
  } = $props();
  let selected = $state<string | null>(null);
  const variant = $derived(theme.variants.find((v) => v.label === selected) ?? initial ?? theme.variants[0]!);
  const colors = $derived(Object.entries(paletteFor(variant)).map(([key, value]) => `${key}:${value}`).join(";"));
</script>

<div class="preview">
  <div class="mini" style={colors} role="img" aria-label={`${theme.name}, ${variant.label}: Noli conversation preview`}>
    <div class="mini-bar"><span></span><span></span><span></span><b>Noli</b></div>
    <div class="mini-body" aria-hidden="true">
      <aside>
        <div class="project"><Icon name="folder-git" size={11} /> Project</div>
        <div class="thread active">Update the app</div>
        <div class="thread">Review changes</div>
        <div class="thread">Explore an idea</div>
      </aside>
      <div class="chat">
        <div class="chat-title">Update the app <span>main</span></div>
        <div class="bubble">Give this a little polish.</div>
        <p>I’ll keep it simple and focused.</p>
        <div class="activity"><Icon name="check" size={9} /> Updated 2 files</div>
        <div class="diff"><div class="removed">− previous value</div><div class="added">+ a better default</div></div>
        <div class="composer">Message… <span>↑</span></div>
      </div>
    </div>
  </div>
  <div class="styles" role="group" aria-label={`Preview styles for ${theme.name}`}>
    {#each theme.variants as choice (choice.label)}
      <button type="button" class:chosen={variant.label === choice.label} aria-pressed={variant.label === choice.label}
        data-tooltip={choice.label} onclick={() => selected = choice.label}>
        <Icon name={choice.appearance === "dark" ? "moon" : "sun"} size={11} />
        <span>{theme.variants.length === 2 && theme.variants[0]?.appearance !== theme.variants[1]?.appearance ? (choice.appearance === "dark" ? "Dark" : "Light") : choice.label}</span>
      </button>
    {/each}
  </div>
  <div class="preview-foot"><span>Preview only</span><button type="button" class="btn sm" onclick={() => onapply(variant)}>Apply style</button></div>
</div>

<style>
  .preview { min-width: 0; }
  .mini { overflow: hidden; border: 1px solid var(--border-strong); border-radius: 7px; background: var(--bg); color: var(--text); font: 10px var(--font); text-align: left; }
  .mini-bar { display: flex; align-items: center; gap: 4px; height: 23px; padding: 0 8px; border-bottom: 1px solid var(--border); background: var(--panel); }
  .mini-bar > span { width: 4px; height: 4px; border-radius: 50%; background: var(--faint); }
  .mini-bar b { margin-left: auto; color: var(--muted); font-size: 8px; font-weight: 500; }
  .mini-body { display: flex; min-height: 176px; }
  aside { width: 29%; min-width: 66px; padding: 8px 4px; border-right: 1px solid var(--border); background: var(--panel); }
  .project { display: flex; gap: 4px; align-items: center; padding: 0 3px 7px; color: var(--text-2); font-size: 9px; }
  .thread { margin-bottom: 3px; padding: 5px 4px; border-radius: 3px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--muted); font-size: 8px; }
  .thread.active { background: var(--panel-active); color: var(--text); }
  .chat { flex: 1; min-width: 0; padding: 0 8px 8px; }
  .chat-title { display: flex; align-items: center; gap: 4px; height: 26px; border-bottom: 1px solid var(--border); font-size: 9px; font-weight: 500; }
  .chat-title span { margin-left: auto; color: var(--muted); font-size: 8px; font-weight: 400; }
  .bubble { width: fit-content; max-width: 100%; margin: 8px 0 7px auto; padding: 5px 7px; border-radius: 5px; background: var(--user-bubble); color: var(--user-bubble-text); font-size: 9px; }
  p { margin: 0 0 6px; font-size: 9px; line-height: 1.4; }
  .activity { display: flex; align-items: center; gap: 4px; margin-bottom: 6px; color: var(--muted); font-size: 8px; }
  .activity :global(.icon) { color: var(--ok); }
  .diff { overflow: hidden; border: 1px solid var(--border); border-radius: 3px; font: 8px/1.6 var(--mono); }
  .diff > div { padding: 0 5px; }
  .added { background: var(--diff-add); color: var(--diff-add-text); }
  .removed { background: var(--diff-del); color: var(--diff-del-text); }
  .composer { display: flex; align-items: center; justify-content: space-between; margin-top: 8px; padding: 5px 6px; border: 1px solid var(--border-strong); border-radius: 5px; background: var(--panel-raised); color: var(--faint); font-size: 9px; }
  .composer span { display: grid; place-items: center; width: 14px; height: 14px; border-radius: 3px; background: var(--accent); color: var(--accent-text); }
  .styles { display: flex; flex-wrap: wrap; gap: 4px; margin-top: 8px; max-height: 110px; overflow: auto; }
  .styles button { display: inline-flex; align-items: center; gap: 5px; min-width: 0; max-width: 100%; padding: 4px 7px; border: 1px solid transparent; border-radius: 5px; background: transparent; color: var(--muted); font-size: var(--fs-xs); }
  .styles button span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .styles button:hover { background: var(--panel-hover); color: var(--text); }
  .styles button.chosen { border-color: var(--border-strong); background: var(--panel-active); color: var(--text); }
  .preview-foot { display: flex; justify-content: space-between; align-items: center; gap: 8px; margin-top: 8px; }
  .preview-foot > span { color: var(--faint); font-size: var(--fs-xs); }
</style>
