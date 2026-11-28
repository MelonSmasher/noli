<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { composerReferences, decodeContextReference, type ContextReference } from "@melonsmasher/noli-presentation/composer";
  import ContextDetails from "./ContextDetails.svelte";
  import { revealContextFile } from "$lib/context-navigation";
  import { store } from "$lib/store.svelte";
  import { skillChipIcon } from "$lib/skill-chip";
  let selectedContext = $state<ContextReference | null>(null);

  let { value, disabled = false, placeholder, label, oninput, onkeydown, onpaste, oncaret }: {
    value: string; disabled?: boolean; placeholder: string; label: string;
    oninput: (value: string) => void; onkeydown: (event: KeyboardEvent) => void;
    onpaste: (event: ClipboardEvent) => void; oncaret: (cursor: number) => void;
  } = $props();
  let root: HTMLDivElement;
  let rendered = "";
  let composing = false;
  function refreshCaret() {
    const selected = window.getSelection();
    if (disabled || composing || document.activeElement !== root || !selected?.rangeCount || !root.contains(selected.anchorNode)) return;
    oncaret(selection()[0]);
  }
  onMount(() => {
    document.addEventListener("selectionchange", refreshCaret);
    return () => document.removeEventListener("selectionchange", refreshCaret);
  });
  $effect(() => { value; disabled; void tick().then(refreshCaret); });
  const undo: { text: string; start: number; end: number }[] = [];
  const redo: typeof undo = [];
  function remember() {
    const [start, end] = selection();
    if (undo.at(-1)?.text !== value) undo.push({ text: value, start, end });
    if (undo.length > 100) undo.shift();
    redo.length = 0;
  }

  function source(node: Node): string {
    if (node instanceof HTMLElement && node.dataset.source !== undefined) return node.dataset.source;
    if (node.nodeType === Node.TEXT_NODE) return (node.textContent ?? "").replaceAll("\u00a0", " ");
    // Chromium adds a trailing caret placeholder after deleting beside an atom.
    // Intentional newlines enter through replace() as text, never this sentinel.
    if (node.nodeName === "BR") return node.nextSibling ? "\n" : "";
    return Array.from(node.childNodes).map(source).join("");
  }
  // Source-coordinate mapping treats a chip as its full serialized token.
  function offset(node: Node, position: number): number {
    let result = node.nodeType === Node.TEXT_NODE ? position : Array.from(node.childNodes).slice(0, position).reduce((n, child) => n + source(child).length, 0);
    while (node !== root && node.parentNode) {
      for (const sibling of Array.from(node.parentNode.childNodes)) { if (sibling === node) break; result += source(sibling).length; }
      node = node.parentNode;
    }
    return result;
  }
  function selection(): [number, number] {
    const selected = window.getSelection();
    if (!selected?.rangeCount || !root.contains(selected.anchorNode)) return [value.length, value.length];
    const range = selected.getRangeAt(0);
    return [offset(range.startContainer, range.startOffset), offset(range.endContainer, range.endOffset)];
  }
  export function focus() { root.focus(); }
  export function selectionStart(): number { return selection()[0]; }
  export function selectionEnd(): number { return selection()[1]; }
  export function focused(): boolean { return document.activeElement === root; }
  export function setSelectionRange(start: number, end: number) {
    const locate = (wanted: number): [Node, number] => {
      let cursor = 0;
      for (const [index, node] of Array.from(root.childNodes).entries()) {
        const size = source(node).length;
        if (wanted <= cursor + size) {
          if (node.nodeType === Node.TEXT_NODE) return [node, Math.max(0, wanted - cursor)];
          return [root, index + (wanted > cursor ? 1 : 0)];
        }
        cursor += size;
      }
      return [root, root.childNodes.length];
    };
    const a = locate(start), b = locate(end), range = document.createRange();
    range.setStart(...a); range.setEnd(...b);
    const selected = window.getSelection(); selected?.removeAllRanges(); selected?.addRange(range);
    oncaret(start);
    refreshCaret();
  }
  function render(text: string) {
    const fragment = document.createDocumentFragment();
    let cursor = 0;
    for (const ref of composerReferences(text)) {
      fragment.append(document.createTextNode(text.slice(cursor, ref.start).replaceAll(" ", "\u00a0")));
      const chip = document.createElement("span");
      chip.className = ref.kind === "skill" ? "skill-chip" : `composer-reference ${ref.kind}`;
      chip.contentEditable = "false";
      chip.dataset.source = ref.source;
      const context = ref.kind === "context" ? decodeContextReference(ref.value.slice(ref.value.indexOf("noli-context:"), -1)) : null;
      chip.dataset.tooltip = context ? `View ${context.kind} · ${context.mode}` : ref.kind === "file" ? ref.value : `Skill: ${ref.value}`;
      if (ref.kind === "skill") {
        const label = document.createElement("span");
        label.className = "skill-chip-label";
        label.textContent = ref.label;
        chip.append(skillChipIcon(), label);
      } else chip.textContent = `${ref.kind === "file" ? "▤" : "◇"} ${ref.label}`;
      if (context) { chip.tabIndex = 0; chip.setAttribute("role", "button"); chip.onclick = () => selectedContext = context; chip.onkeydown = event => { if (event.key === "Enter" || event.key === " ") { event.preventDefault(); event.stopPropagation(); selectedContext = context; } }; }
      else if (ref.kind === "file") { chip.tabIndex = 0; chip.setAttribute("role", "button"); chip.onclick = () => revealContextFile({ version: 1, kind: "symbol", label: ref.label, mode: "live", text: "", source: { machineId: store.open?.machineId, threadId: store.open?.id, path: ref.value } }); }
      fragment.append(chip);
      cursor = ref.end;
    }
    fragment.append(document.createTextNode(text.slice(cursor).replaceAll(" ", "\u00a0")));
    root.replaceChildren(fragment);
    rendered = text;
  }
  $effect(() => {
    const text = value;
    untrack(() => {
      if (rendered === text && root.childNodes.length) return;
      const active = document.activeElement === root;
      const [start, end] = selection();
      render(text);
      if (active) setSelectionRange(Math.min(start, text.length), Math.min(end, text.length));
    });
  });
  function update() {
    if (composing) return;
    const [start, end] = selection();
    const text = source(root);
    oninput(text);
    render(text);
    setSelectionRange(start, end);
  }
  async function replace(insertion: string) {
    const [start, end] = selection();
    remember();
    oninput(value.slice(0, start) + insertion + value.slice(end));
    await tick();
    setSelectionRange(start + insertion.length, start + insertion.length);
  }
  function beforeInput(event: InputEvent) {
    if (composing || event.isComposing) return;
    if (event.inputType === "insertText" && event.data !== null) {
      event.preventDefault();
      void replace(event.data);
    } else remember();
  }
  function key(event: KeyboardEvent) {
    onkeydown(event);
    if (event.defaultPrevented || event.isComposing) return;
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "z") {
      event.preventDefault();
      const from = event.shiftKey ? redo : undo, to = event.shiftKey ? undo : redo;
      const previous = from.pop();
      if (previous) {
        const [start, end] = selection();
        to.push({ text: value, start, end });
        oninput(previous.text);
        void tick().then(() => setSelectionRange(previous.start, previous.end));
      }
      return;
    }
    const [start, end] = selection();
    if (start === end && (event.key === "Backspace" || event.key === "Delete")) {
      const ref = composerReferences(value).find(ref => event.key === "Backspace" ? ref.end === start : ref.start === start);
      if (ref) { event.preventDefault(); remember(); oninput(value.slice(0, ref.start) + value.slice(ref.end)); void tick().then(() => setSelectionRange(ref.start, ref.start)); }
    }
    if (event.key === "Enter") { event.preventDefault(); void replace("\n"); }
  }
  function paste(event: ClipboardEvent) {
    onpaste(event);
    if (event.defaultPrevented) return;
    event.preventDefault();
    void replace(event.clipboardData?.getData("text/plain") ?? "");
  }
  function copy(event: ClipboardEvent, cut = false) {
    const [start, end] = selection();
    if (start === end) return;
    event.preventDefault(); event.clipboardData?.setData("text/plain", value.slice(start, end));
    if (cut) { remember(); oninput(value.slice(0, start) + value.slice(end)); void tick().then(() => setSelectionRange(start, start)); }
  }
</script>

<div class="input-frame">
  <div bind:this={root} class="prompt-input" class:is-empty={!value} contenteditable={!disabled} role="textbox" aria-multiline="true" aria-label={label} aria-disabled={disabled} data-placeholder={placeholder} tabindex={disabled ? -1 : 0}
    onbeforeinput={beforeInput} oncompositionstart={() => { composing = true; }} oncompositionend={() => { composing = false; update(); }}
    oninput={update} onkeydown={key} onpaste={paste} oncopy={(event) => copy(event)} oncut={(event) => copy(event, true)}
    onkeyup={refreshCaret} onclick={refreshCaret} onfocus={refreshCaret}></div>
</div>
{#if selectedContext}<ContextDetails reference={selectedContext} onclose={() => selectedContext = null} />{/if}

<style>
  .input-frame { position: relative; overflow: hidden; }
  .prompt-input { display: block; position: relative; width: 100%; min-height: 64px; max-height: 220px; overflow-y: auto; padding: 16px 18px 6px; font-family: var(--font); font-size: var(--fs-md); color: var(--text); line-height: 1.5; text-align: left; outline: none; white-space: pre-wrap; overflow-wrap: anywhere; }
  .is-empty::before { position: absolute; left: 18px; right: 18px; top: 16px; content: attr(data-placeholder); color: var(--muted); pointer-events: none; }
  .prompt-input[aria-disabled="true"] { opacity: .6; }
  .prompt-input :global(.composer-reference) { display: inline-flex; gap: 4px; padding: 0 5px; border: 1px solid var(--border-strong); border-radius: 5px; background: var(--panel-raised); color: var(--info); font-size: .9em; line-height: 1.4; white-space: nowrap; vertical-align: baseline; }
</style>
