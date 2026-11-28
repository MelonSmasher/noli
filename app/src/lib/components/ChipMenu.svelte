<script lang="ts">
  import { tick, type Snippet } from "svelte";
  import Icon from "./Icon.svelte";

  // A compact chip that opens a dropdown below it. Arrow keys move between
  // the menu's `[role=option]` buttons (and from a search field into them);
  // Escape and outside clicks close it and return focus to the chip.
  let {
    label,
    tooltip = undefined,
    open = $bindable(false),
    disabled = false,
    tone = undefined,
    width = 280,
    align = "start",
    trigger,
    children,
  }: {
    label: string;
    tooltip?: string;
    open?: boolean;
    disabled?: boolean;
    tone?: "warn";
    width?: number;
    /** Which trigger edge the dropdown lines up with; "end" for triggers at a row's right edge. */
    align?: "start" | "end";
    trigger: Snippet;
    children: Snippet;
  } = $props();

  let root = $state<HTMLDivElement | null>(null);
  let button = $state<HTMLButtonElement | null>(null);
  let menu = $state<HTMLDivElement | null>(null);
  let left = $state(0);
  let top = $state(0);

  function positionMenu() {
    if (!button || !menu) return;
    const anchor = button.getBoundingClientRect();
    const menuRect = menu.getBoundingClientRect();
    const preferredLeft = align === "end" ? anchor.right - menuRect.width : anchor.left;
    // A transformed workspace dialog is the fixed menu's containing block.
    const originX = menuRect.left - Number.parseFloat(menu.style.left || "0");
    const originY = menuRect.top - Number.parseFloat(menu.style.top || "0");
    left = Math.max(12, Math.min(preferredLeft, window.innerWidth - menuRect.width - 12)) - originX;
    top = anchor.bottom + 6 - originY;
  }

  const options = () => [...(menu?.querySelectorAll<HTMLElement>('[role="option"]:not([disabled])') ?? [])];

  $effect(() => {
    if (!open) return;
    void tick().then(() => {
      positionMenu();
      const target = menu?.querySelector<HTMLElement>("input") ??
        menu?.querySelector<HTMLElement>('[role="option"][aria-selected="true"]:not([disabled])') ?? options()[0];
      target?.focus({ preventScroll: true });
      target?.scrollIntoView?.({ block: "nearest" });
    });
    const outside = (event: PointerEvent) => {
      if (root && !root.contains(event.target as Node)) open = false;
    };
    document.addEventListener("pointerdown", outside, true);
    window.addEventListener("resize", positionMenu);
    document.addEventListener("scroll", positionMenu, true);
    return () => {
      document.removeEventListener("pointerdown", outside, true);
      window.removeEventListener("resize", positionMenu);
      document.removeEventListener("scroll", positionMenu, true);
    };
  });

  function toggle() {
    if (!disabled) open = !open;
  }

  function onkeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      open = false;
      button?.focus();
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    const target = event.target;
    if (!(target instanceof HTMLElement)) return;
    const search = target instanceof HTMLInputElement && !!target.closest(".menu-search");
    if (!search && !target.closest('[role="option"]')) return;
    const list = options();
    if (!list.length) return;
    event.preventDefault();
    const index = list.indexOf(document.activeElement as HTMLElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? list.length - 1 :
      index < 0 ? (event.key === "ArrowDown" ? 0 : list.length - 1) :
      (index + (event.key === "ArrowDown" ? 1 : -1) + list.length) % list.length;
    list[next]?.focus();
    list[next]?.scrollIntoView({ block: "nearest" });
  }

  /** Lets a menu close itself after a choice. */
  export function close() {
    open = false;
    button?.focus();
  }
</script>

<div class="chip-menu" bind:this={root}>
  <button bind:this={button} type="button" class="chip-trigger" class:open class:warn={tone === "warn"}
    aria-haspopup="listbox" aria-expanded={open} aria-label={label} data-tooltip={tooltip} {disabled}
    onclick={toggle} onkeydown={(e) => { if (e.key === "ArrowDown" && !open) { e.preventDefault(); open = true; } }}>
    {@render trigger()}
    <span class="caret"><Icon name="chevron" size={11} /></span>
  </button>
  {#if open}
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div class="dropdown menu-surface" bind:this={menu} style:width="{width}px" style:left="{left}px" style:top="{top}px" {onkeydown}>
      {@render children()}
    </div>
  {/if}
</div>

<style>
  .chip-menu { position: relative; min-width: 0; }
  .chip-trigger { display: inline-flex; align-items: center; gap: 6px; max-width: 100%; height: 28px; padding: 0 7px 0 8px; border: 1px solid var(--border); border-radius: 7px; background: transparent; color: var(--text-2); font-size: var(--fs-sm); cursor: pointer; white-space: nowrap; transition: background 100ms ease, border-color 100ms ease, color 100ms ease; }
  .chip-trigger:hover:not(:disabled), .chip-trigger.open { background: var(--panel-hover); border-color: var(--border-strong); color: var(--text); }
  .chip-trigger:focus-visible { outline: 1px solid var(--accent); outline-offset: 1px; }
  .chip-trigger:disabled { cursor: default; opacity: .6; }
  .chip-trigger.warn { color: var(--warn); border-color: color-mix(in srgb, var(--warn) 35%, transparent); }
  .caret { display: inline-flex; color: var(--faint); transition: transform 120ms ease; }
  /* Viewport positioning keeps menu content out of the modal's intrinsic size. */
  .dropdown { position: fixed; z-index: 60; max-width: calc(100vw - 48px); padding: 5px; }
</style>
