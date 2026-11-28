<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import { tick } from "svelte";
  import { store, type MachineThread } from "$lib/store.svelte";
  import { customSnoozeUntil, snoozePresets } from "$lib/snooze";
  import Icon from "./Icon.svelte";

  let { item, anchor, onclose }: {
    item: MachineThread;
    anchor: { x: number; y: number };
    onclose: () => void;
  } = $props();

  let panel = $state<HTMLDivElement | null>(null);
  let clock = $state(Date.now());
  let choice = $state("hour");
  let amount = $state("1");
  let unit = $state<"minutes" | "hours" | "days">("hours");
  let dateTime = $state(localDateTime(Date.now() + 3_600_000));
  let error = $state("");
  let left = $state(8);
  let top = $state(8);
  const presets = $derived(snoozePresets(new Date(clock)));
  const offline = $derived(!store.isConnected(item.machineId));
  const disabled = $derived(offline || store.closing);
  const selectedUntil = $derived(deadline(clock));
  const validation = $derived(selectedUntil !== null ? "" : choice === "datetime" ?
    "Choose a valid local date and time in the future." : "Enter a positive duration within the supported date range.");

  function localDateTime(ms: number): string {
    const date = new Date(ms);
    const pad = (n: number) => String(n).padStart(2, "0");
    return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
  }

  function deadline(now: number): number | null {
    if (choice === "duration") return customSnoozeUntil(amount, unit, now);
    if (choice === "datetime") {
      if (!/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}$/.test(dateTime)) return null;
      const ms = new Date(dateTime).getTime();
      return Number.isSafeInteger(ms) && ms > now && localDateTime(ms) === dateTime ? ms : null;
    }
    return snoozePresets(new Date(now)).find((preset) => preset.id === choice)?.untilMs ?? null;
  }

  function position() {
    if (!panel) return;
    const box = panel.getBoundingClientRect();
    left = Math.max(8, Math.min(anchor.x, window.innerWidth - box.width - 8));
    top = Math.max(8, Math.min(anchor.y, window.innerHeight - box.height - 8));
  }

  $effect(() => {
    const first = presets[0];
    if (!presets.some((preset) => preset.id === choice) && choice !== "duration" && choice !== "datetime") {
      choice = first?.id ?? "duration";
    }
  });
  $effect(() => {
    const target = panel;
    if (!target) return;
    target.showPopover();
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    void tick().then(() => { if (!target.isConnected) return; position(); target.querySelector<HTMLButtonElement>(".preset:not(:disabled)")?.focus(); });
    const resize = new ResizeObserver(position);
    resize.observe(target);
    window.addEventListener("resize", position);
    const timer = window.setInterval(() => (clock = Date.now()), 30_000);
    return () => {
      resize.disconnect();
      window.removeEventListener("resize", position);
      window.clearInterval(timer);
      if (previous?.isConnected) previous.focus();
    };
  });

  function snooze() {
    if (disabled) return;
    const until = deadline(Date.now());
    if (until === null) {
      error = choice === "datetime" ? "Choose a valid local date and time in the future." : "Enter a positive duration within the supported date range.";
      return;
    }
    error = "";
    // The row moves to Snoozed at once; a refused snooze returns it with a notice.
    void store.snoozeThread(item.machineId, item.thread.id, until);
    onclose();
  }
</script>

<div bind:this={panel} class="popover snooze-picker" popover="auto" role="dialog" tabindex="-1" aria-labelledby="snooze-heading"
  style:left="{left}px" style:top="{top}px"
  ontoggle={(event) => { if (event.newState === "closed") onclose(); }}
  onkeydown={(event) => { if (event.key === "Escape") event.stopPropagation(); }}>
  <form onsubmit={(event) => { event.preventDefault(); snooze(); }}>
    <header><Icon name="moon" size={15} /><h2 id="snooze-heading">Snooze thread</h2></header>
    <p class="thread-title">{item.thread.title || "Untitled"}</p>
    <p class="hint">Hide from your inbox until later. The agent keeps working.</p>
    <div class="presets" role="group" aria-label="Snooze presets">
      {#each presets as preset (preset.id)}
        <button type="button" class="preset menu-option" class:selected={choice === preset.id} aria-pressed={choice === preset.id}
          disabled={disabled} onclick={() => { choice = preset.id; error = ""; }}>
          <span>{preset.label}</span><small>{preset.whenLabel}</small>
        </button>
      {/each}
    </div>
    <fieldset disabled={disabled}>
      <legend>Custom</legend>
      <label class="custom-choice"><input type="radio" name="snooze-custom" value="duration" checked={choice === "duration"}
        onchange={() => { choice = "duration"; error = ""; }} />For a duration</label>
      <div class="duration">
        <input class="input" type="text" inputmode="decimal" aria-label="Snooze duration" bind:value={amount}
          oninput={() => { choice = "duration"; error = ""; }} />
        <select use:styledSelect class="select" aria-label="Snooze duration unit" bind:value={unit} onchange={() => { choice = "duration"; error = ""; }}>
          <option value="minutes">Minutes</option><option value="hours">Hours</option><option value="days">Days</option>
        </select>
      </div>
      <label class="custom-choice"><input type="radio" name="snooze-custom" value="datetime" checked={choice === "datetime"}
        onchange={() => { choice = "datetime"; error = ""; }} />Until a local date and time</label>
      <input class="input datetime" type="datetime-local" aria-label="Snooze until local date and time" bind:value={dateTime}
        oninput={() => { choice = "datetime"; error = ""; }} />
    </fieldset>
    {#if validation}<p class="error" role="status">{validation}</p>{/if}
    {#if offline}<p class="error" role="status">Connect to {store.machineLabel(item.machineId)} to snooze.</p>{/if}
    {#if error}<p class="error" role="alert">{error}</p>{/if}
    <footer>
      <button class="btn" type="button" onclick={onclose}>Cancel</button>
      <button class="btn primary" type="submit" disabled={disabled || selectedUntil === null}>Snooze</button>
    </footer>
  </form>
</div>

<style>
  .snooze-picker { position: fixed; inset: auto; margin: 0; width: 304px; min-width: 0; max-width: calc(100vw - 16px); max-height: calc(100dvh - 16px); padding: 12px; overflow-y: auto; color: var(--text); }
  form { display: flex; flex-direction: column; gap: 9px; min-width: 0; }
  header { display: flex; align-items: center; gap: 7px; color: var(--info); }
  h2 { margin: 0; font-size: var(--fs-md); font-weight: 600; }
  .thread-title { margin: 0; font-size: var(--fs-sm); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .hint { margin: 0; font-size: var(--fs-xs); color: var(--muted); }
  .presets { display: flex; flex-direction: column; gap: 2px; }
  .preset { display: flex; justify-content: space-between; align-items: center; gap: 8px; padding: 7px 8px; border: 1px solid transparent; border-radius: var(--radius); background: transparent; font-size: var(--fs-sm); text-align: left; }
  .preset small { font-size: var(--fs-xs); color: var(--muted); text-align: right; }
  fieldset { display: flex; flex-direction: column; gap: 8px; margin: 0; padding: 9px 0 0; border: 0; border-top: 1px solid var(--border); min-width: 0; }
  legend { padding: 0 5px 0 0; font-size: var(--fs-xs); color: var(--muted); }
  .custom-choice { display: flex; align-items: center; gap: 7px; font-size: var(--fs-sm); }
  .custom-choice input { accent-color: var(--info); }
  .duration { display: flex; gap: 7px; }
  .duration input { flex: 1; min-width: 0; width: 80px; }
  .duration select, .duration :global(.styled-select-trigger) { flex: 1; min-width: 0; }
  .datetime { width: 100%; min-width: 0; }
  .error { margin: 0; font-size: var(--fs-sm); color: var(--bad); overflow-wrap: anywhere; }
  footer { display: flex; justify-content: flex-end; gap: 7px; padding-top: 3px; }
</style>
