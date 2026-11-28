<script lang="ts">
  import { onMount } from "svelte";
  import Icon from "./Icon.svelte";

  // One delegated renderer: data-tooltip is plain text, never HTML or a native title.
  const id = $props.id();
  let bubble: HTMLDivElement;
  onMount(() => {
    const home = bubble.parentNode!;
    const next = bubble.nextSibling;
    let hovered: Element | null = null;
    let focused: Element | null = null;
    let anchor: Element | null = null;
    let described: Element | null = null;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let hideTimer: ReturnType<typeof setTimeout> | undefined;
    let observer: MutationObserver | undefined;
    let dismissed: Element | null = null;
    const find = (target: EventTarget | null) => target instanceof Element ? target.closest("[data-tooltip]") : null;
    const undescribe = () => {
      if (!described) return;
      const ids = (described.getAttribute("aria-describedby") ?? "").split(/\s+/).filter(value => value && value !== id);
      if (ids.length) described.setAttribute("aria-describedby", ids.join(" "));
      else described.removeAttribute("aria-describedby");
      described = null;
    };
    function hide() {
      clearTimeout(timer); clearTimeout(hideTimer); timer = undefined; hideTimer = undefined;
      observer?.disconnect(); observer = undefined;
      undescribe(); anchor = null; bubble.hidePopover();
      if (bubble.parentNode !== home) home.insertBefore(bubble, next?.parentNode === home ? next : null);
    }
    function update() {
      if (!anchor?.isConnected || anchor.closest("[inert], [hidden]") || !anchor.getClientRects().length) { hide(); return; }
      const text = anchor.getAttribute("data-tooltip");
      if (!text?.trim()) { hide(); return; }
      const label = bubble.querySelector(".tooltip-text")!;
      if (label.textContent !== text) label.textContent = text;
      bubble.querySelector(".remote-mark")!.toggleAttribute("hidden", anchor.getAttribute("data-tooltip-icon") !== "remote");
      const rect = anchor.getBoundingClientRect();
      const width = bubble.offsetWidth, height = bubble.offsetHeight;
      const left = Math.max(8, Math.min(rect.left + (rect.width - width) / 2, window.innerWidth - width - 8));
      const above = rect.top - height - 6;
      const top = above >= 8 ? above : Math.min(rect.bottom + 6, window.innerHeight - height - 8);
      bubble.style.left = `${left}px`; bubble.style.top = `${Math.max(8, top)}px`;
    }
    function show(target: Element) {
      hide();
      if (target === dismissed || !target.getAttribute("data-tooltip")?.trim()) return;
      anchor = target;
      // A body popover is painted above dialogs but remains inert outside the modal subtree.
      const modal = target.closest("dialog[open]");
      if (modal) modal.append(bubble);
      bubble.showPopover(); update();
      if (!anchor) return;
      // Describe the focused control even when its tooltip belongs to a surrounding label.
      described = focused === target && document.activeElement instanceof Element ? document.activeElement : target;
      const existing = described.getAttribute("aria-describedby");
      described.setAttribute("aria-describedby", `${existing ? existing + " " : ""}${id}`);
      observer = new MutationObserver(update);
      observer.observe(target, { attributes: true, attributeFilter: ["data-tooltip", "data-tooltip-icon", "hidden", "class", "style"] });
      observer.observe(document.body, { childList: true, subtree: true });
    }
    function reconcile(immediate = false) {
      clearTimeout(timer); clearTimeout(hideTimer);
      const target = hovered ?? focused;
      if (!target) {
        dismissed = null;
        hideTimer = setTimeout(hide, 120);
        return;
      }
      if (target !== dismissed) dismissed = null;
      if (target === anchor) return;
      hide();
      if (target !== dismissed) timer = setTimeout(() => { timer = undefined; show(target); }, immediate ? 0 : 350);
    }
    const pointer = (event: PointerEvent) => {
      if (event.pointerType === "touch") return;
      hovered = find(event.target); reconcile();
    };
    const leave = () => { hovered = null; reconcile(); };
    const focus = (event: FocusEvent) => { focused = find(event.target); reconcile(true); };
    const blur = (event: FocusEvent) => { focused = find(event.relatedTarget); reconcile(); };
    const dismiss = () => { dismissed = hovered ?? focused; hide(); };
    const key = (event: KeyboardEvent) => {
      if (event.key === "Escape" && (anchor || timer)) { event.preventDefault(); event.stopPropagation(); dismiss(); }
    };
    document.addEventListener("pointerover", pointer, true);
    document.addEventListener("pointerout", out, true);
    function out(event: PointerEvent) {
      if (!event.relatedTarget) leave();
    }
    document.addEventListener("focusin", focus, true);
    document.addEventListener("focusout", blur, true);
    document.addEventListener("keydown", key, true);
    document.addEventListener("pointerdown", dismiss, true);
    document.addEventListener("scroll", dismiss, true);
    window.addEventListener("resize", dismiss);
    window.addEventListener("blur", leave);
    return () => {
      hide();
      document.removeEventListener("pointerover", pointer, true);
      document.removeEventListener("pointerout", out, true);
      document.removeEventListener("focusin", focus, true);
      document.removeEventListener("focusout", blur, true);
      document.removeEventListener("keydown", key, true);
      document.removeEventListener("pointerdown", dismiss, true);
      document.removeEventListener("scroll", dismiss, true);
      window.removeEventListener("resize", dismiss);
      window.removeEventListener("blur", leave);
    };
  });
</script>

<div bind:this={bubble} {id} class="tooltip" role="tooltip" popover="manual">
  <span class="remote-mark" hidden aria-label="Remote device"><Icon name="remote" size={14} /></span>
  <span class="tooltip-text"></span>
</div>

<style>
  .tooltip { position: fixed; inset: auto; margin: 0; width: max-content; max-width: min(280px, calc(100vw - 16px)); max-height: calc(100vh - 16px); overflow: hidden; pointer-events: none; padding: 6px 9px; background: var(--panel-raised); border: 1px solid var(--border-strong); border-radius: var(--radius-sm); box-shadow: var(--shadow); color: var(--text); font: 400 var(--fs-sm) / 1.45 var(--font); white-space: pre-wrap; overflow-wrap: anywhere; }
  .tooltip:popover-open { display: flex; align-items: flex-start; gap: 7px; }
  .remote-mark { flex-shrink: 0; padding-top: 2px; }
  .remote-mark[hidden] { display: none; }
</style>
