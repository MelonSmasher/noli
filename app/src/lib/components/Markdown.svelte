<script lang="ts" module>
  import { renderMarkdown, renderMessageBlocks, type MarkdownPolicy } from "$lib/markdown";
  import type { MessageBlocks as Blocks, RepositoryReferenceContext as Context, RepositoryReferenceContext } from "@melonsmasher/noli-presentation/timeline";
  type MessageBlocks = Blocks<Context | null>;
  // A windowed conversation unmounts offscreen replies and mounts them again
  // when scrolled back. Recently rendered, already sanitized HTML is reused so
  // returning to a reply does not parse it again. Bounded; least recently
  // used entries go first. An entry is valid only for its exact text, kind
  // and repository context.
  const RECENT = 400;
  const recent = new Map<string, { context: Context | null; html: string }>();
  const cacheKey = (text: string, message: boolean, policy: MarkdownPolicy) => `${policy}:${message ? "m" : "p"}\u0000${text}`;
  /**
   * `previous` is this instance's last render when its text changed in place
   * (a streaming reply): only the blocks the change touched are rendered, and
   * its entry is replaced rather than one added per delta, so a growing reply
   * keeps one entry and never evicts history.
   */
  function cachedRender(text: string, message: boolean, policy: MarkdownPolicy, context: Context | null, previous: { text: string; policy: MarkdownPolicy; blocks: MessageBlocks | null } | null): { html: string; blocks: MessageBlocks | null } {
    const key = cacheKey(text, message, policy);
    const hit = recent.get(key);
    recent.delete(key);
    if (previous) recent.delete(cacheKey(previous.text, message, previous.policy));
    let rendered: { html: string; blocks: MessageBlocks | null };
    if (hit && hit.context === context) rendered = { html: hit.html, blocks: null };
    else if (message && policy === "conversation") rendered = renderMessageBlocks(text, context, previous?.blocks ?? null);
    else rendered = { html: renderMarkdown(text, policy), blocks: null };
    recent.set(key, { context, html: rendered.html });
    if (recent.size > RECENT) recent.delete(recent.keys().next().value!);
    return rendered;
  }
</script>

<script lang="ts">
  import { clickedLink } from "$lib/markdown";
  import { store } from "$lib/store.svelte";
  import { mount, unmount } from "svelte";
  import CopyCodeButton from "./CopyCodeButton.svelte";
  import LargeText from "./LargeText.svelte";
  import { LARGE_TEXT_CHARS } from "$lib/large-text";
  import CodeWrapButton from "./CodeWrapButton.svelte";
  import TableActions from "./TableActions.svelte";
  import { decorateForgeLinks } from "$lib/forge-links";
  import { skillChipIcon } from "$lib/skill-chip";
  import { surfaceVisibility } from "$lib/surface";
  import { contextDisplayText, decodeContextReference, type ContextReference } from "@melonsmasher/noli-presentation/composer";
  import ContextDetails from "./ContextDetails.svelte";
  let selectedContext = $state<ContextReference | null>(null);
  import { revealContextFile } from "$lib/context-navigation";
  import { selectForgeResource, isForgeResourceOwner, decorateForgeResources, type ForgeResourceSelection } from "$lib/forge-resources";
  import ForgeResourceDetails from "./ForgeResourceDetails.svelte";
  let selectedResource = $state<ForgeResourceSelection | null>(null);
  let resourceReturnFocus: { anchor: HTMLAnchorElement; root: HTMLDivElement; href: string; occurrence: number; server: object; generation: number } | null = null;

  let { source, message = false, policy = "conversation" }: { source: string; message?: boolean; policy?: MarkdownPolicy } = $props();

  // Parents rebuild row objects on every live update. Render only when this
  // reply's text or the semantic repository context changes, so unchanged
  // history is never reparsed. Svelte can re-evaluate a derived while
  // dirty-checking even when its inputs compare equal; the single remembered
  // render (bounded to this instance) makes that free. On a hidden
  // conversation surface the last render stands; showing it renders the
  // current text once. Text too large to lay out at once is never parsed:
  // it is shown as chunked plain text (`html` null, see large-text.ts).
  const visible = surfaceVisibility();
  const text = $derived(policy === "provider" ? source : contextDisplayText(source));
  const context = $derived(message && policy === "conversation" ? store.repositoryReferenceContext : null);
  let rendered: { text: string; policy: MarkdownPolicy; context: RepositoryReferenceContext | null; html: string | null; blocks: MessageBlocks | null } | null = null;
  const current = $derived.by(() => {
    if (rendered && !visible()) return rendered;
    if (rendered?.text !== text || rendered.context !== context || rendered.policy !== policy) {
      rendered = { text, policy, context, ...(text.length > LARGE_TEXT_CHARS ? { html: null, blocks: null } : cachedRender(text, message, policy, context, rendered)) };
    }
    return rendered;
  });
  let root = $state<HTMLDivElement>();

  // Sole owner of this element's DOM: install sanitized HTML, then add trusted
  // controls after sanitization; agent HTML cannot supply buttons. Runs only
  // when a new render exists, so unchanged replies keep their DOM, selection
  // and copy controls.
  $effect(() => {
    const html = current.html;
    if (html === null || !root) return;
    root.innerHTML = html;
    if (policy === "conversation" && html.includes('class="skill-chip"')) for (const chip of root.querySelectorAll(".skill-chip")) chip.prepend(skillChipIcon());
    if (message && policy === "conversation") decorateForgeLinks(root, current.context, false);
    if (policy === "conversation" && html.includes("noli-forge:")) decorateForgeResources(root);
    const controls = Array.from(root.querySelectorAll("pre")).flatMap(pre => {
      const code = pre.querySelector("code");
      if (!code) return [];
      const wrapper = document.createElement("div");
      wrapper.className = "code-copy-container";
      pre.replaceWith(wrapper);
      wrapper.append(pre);
      return [mount(CopyCodeButton, { target: wrapper, props: { getText: () => code.textContent ?? "" } }), mount(CodeWrapButton, { target: wrapper, props: { container: wrapper } })];
    });
    for (const table of root.querySelectorAll("table")) {
      const wrapper = document.createElement("div");
      wrapper.className = "table-reading-container";
      const scroller = document.createElement("div");
      scroller.className = "table-scroll";
      table.replaceWith(wrapper);
      scroller.append(table);
      wrapper.append(scroller);
      controls.push(mount(TableActions, { target: wrapper, props: { table } }));
    }
    return () => { for (const control of controls) void unmount(control); };
  });

  function closeResource(event?: Event, closingOwnedFocus = false) {
    const captured = resourceReturnFocus;
    const selected = selectedResource;
    resourceReturnFocus = null;
    const dialog = event?.target;
    if (captured && selected && event?.type === "close" && dialog instanceof HTMLDialogElement && !dialog.open
      && !captured.anchor.isConnected && captured.root === root && root.isConnected && visible()
      && isForgeResourceOwner(store.open, selected.machineId, selected.threadId)
      && store.servers[selected.machineId] === captured.server && store.servers[selected.machineId]?.generation === captured.generation
      && (dialog.contains(document.activeElement) || closingOwnedFocus && document.activeElement === document.body)) {
      // Context can replace this message's anchors while the native modal is open.
      // Connected anchors still use browser return focus; never retarget another message.
      let occurrence = 0;
      for (const anchor of root.querySelectorAll<HTMLAnchorElement>("a[href]")) {
        if (anchor.getAttribute("href") !== captured.href) continue;
        if (occurrence++ === captured.occurrence) { anchor.focus({ preventScroll: true }); break; }
      }
    }
    selectedResource = null;
  }

  // Links inside sanitized Markdown go to the system browser via the core;
  // the webview never navigates. Anchors keep their native keyboard activation.
  function onclick(event: MouseEvent) {
    const href = clickedLink(event);
    if (!href) return;
    event.preventDefault();
    if (policy === "provider") {
      if (/^(?:https?|mailto):/i.test(href)) void store.openLink(href);
      return;
    }
    if (href.startsWith("noli-file:")) {
      try { const path = decodeURIComponent(href.slice(10)); revealContextFile({ version: 1, kind: "symbol", label: path, mode: "live", text: "", source: { machineId: store.open?.machineId, threadId: store.open?.id, path } }); } catch { /* Invalid escaped path cannot be opened. */ }
      return;
    }
    const reference = decodeContextReference(href);
    if (reference) { selectedContext = reference; return; }
    const resource = selectForgeResource(href, store.open);
    if (resource) {
      const anchor = event.target instanceof Element ? event.target.closest<HTMLAnchorElement>("a[href]") : null;
      const server = store.servers[resource.machineId];
      resourceReturnFocus = null;
      if (anchor && root?.contains(anchor) && server) {
        let occurrence = 0;
        for (const candidate of root.querySelectorAll<HTMLAnchorElement>("a[href]")) {
          if (candidate === anchor) break;
          if (candidate.getAttribute("href") === href) occurrence++;
        }
        resourceReturnFocus = { anchor, root, href, occurrence, server, generation: server.generation };
      }
      selectedResource = resource;
      return;
    }
    if (/^noli-forge:/i.test(href)) return;
    void store.openLink(href);
  }

  function onauxclick(event: MouseEvent) {
    if (clickedLink(event)) event.preventDefault();
  }
</script>

{#if current.html === null}
  <!-- Plain text through text nodes only; it is never parsed as Markdown or HTML. -->
  <div class="large-text">
    <div class="large-text-head"><span>Shown as plain text · {current.text.length.toLocaleString()} characters</span><CopyCodeButton getText={() => current.text} noun="text" /></div>
    <LargeText text={current.text} />
  </div>
{:else}
  <!-- Content is DOMPurify output installed by the effect above; nothing else is
       ever rendered raw. Keyboard activation of links fires `click` natively. -->
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div bind:this={root} class="md" {onclick} {onauxclick}></div>
{/if}
{#if policy === "conversation" && selectedContext}<ContextDetails reference={selectedContext} onclose={() => selectedContext = null} />{/if}
{#if policy === "conversation" && selectedResource}<ForgeResourceDetails {...selectedResource} onclose={closeResource} />{/if}
