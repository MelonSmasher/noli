let nextSelectId = 0;

type PropertyHook = { restore(): void };
type OptionView = { option: HTMLOptionElement; element: HTMLDivElement; check: HTMLSpanElement; text: HTMLSpanElement; measure: HTMLSpanElement; group: HTMLOptGroupElement | null };

/** Observe native property writes as well as attributes (Svelte writes option.selected). */
function observeProperty(target: object, name: string, changed: () => void): PropertyHook | null {
  const own = Object.getOwnPropertyDescriptor(target, name);
  if (own && !own.configurable) return null;
  let prototype: object | null = target;
  let descriptor: PropertyDescriptor | undefined;
  while (prototype && !descriptor) {
    descriptor = Object.getOwnPropertyDescriptor(prototype, name);
    prototype = Object.getPrototypeOf(prototype) as object | null;
  }
  if (!descriptor?.get || !descriptor.set) return null;
  const get = descriptor.get;
  const set = descriptor.set;
  const wrappedGet = function (this: object) { return get.call(this); };
  const wrappedSet = function (this: object, value: unknown) { set.call(this, value); changed(); };
  Object.defineProperty(target, name, { configurable: true, enumerable: descriptor.enumerable, get: wrappedGet, set: wrappedSet });
  return { restore() {
    const current = Object.getOwnPropertyDescriptor(target, name);
    // Do not overwrite a later action's replacement descriptor.
    if (current?.get !== wrappedGet || current.set !== wrappedSet) return;
    if (own) Object.defineProperty(target, name, own);
    else Reflect.deleteProperty(target, name);
  } };
}

function attribute(element: Element, name: string, value: string | null) {
  if (element.getAttribute(name) === value) return;
  if (value === null) element.removeAttribute(name);
  else element.setAttribute(name, value);
}

/**
 * A single-choice select keeps its native value, bindings, events and form
 * participation; only its presentation becomes a themed combobox/listbox.
 * Focus remains on the trigger so Tab retains the form's natural tab order.
 */
export function styledSelect(node: HTMLSelectElement) {
  if (node.multiple || node.size > 1) return {};
  const document = node.ownerDocument;
  const window = document.defaultView!;
  const id = `noli-select-${++nextSelectId}`;
  const nativeMarker = node.getAttribute("data-styled-select-native");
  let tabIndex = node.getAttribute("tabindex");
  let nativeAriaHidden = node.getAttribute("aria-hidden");
  let destroyed = false;
  let queued = false;
  let open = false;
  let active: HTMLOptionElement | null = null;
  let typeahead = "";
  let typedAt = 0;
  let forwardingFocus = false;
  let form: HTMLFormElement | null = null;
  let views: OptionView[] = [];
  const optionHooks = new Map<HTMLOptionElement, PropertyHook>();
  const labelIds = new Map<HTMLLabelElement, string>();
  const copiedData = new Set<string>();
  let observedLabels: HTMLLabelElement[] = [];
  let observedAncestors: HTMLElement[] = [];

  const trigger = document.createElement("button");
  trigger.type = "button";
  trigger.id = `${id}-trigger`;
  trigger.setAttribute("role", "combobox");
  trigger.setAttribute("aria-haspopup", "listbox");
  trigger.setAttribute("aria-expanded", "false");
  trigger.setAttribute("aria-controls", `${id}-listbox`);
  const label = document.createElement("span");
  label.className = "styled-select-label";
  const measure = document.createElement("span");
  measure.className = "styled-select-measure";
  measure.setAttribute("aria-hidden", "true");
  trigger.append(label, measure);

  const menu = document.createElement("div");
  menu.id = `${id}-listbox`;
  menu.className = "styled-select-menu menu-surface";
  menu.setAttribute("role", "listbox");
  menu.style.left = "0px";
  menu.style.top = "0px";
  menu.hidden = true;
  const topLayer = typeof menu.showPopover === "function";
  if (topLayer) menu.setAttribute("popover", "manual");
  // Keep the native select first in implicit labels so label.control/labels
  // still belong to the original form control, not the inserted button.
  node.after(trigger);
  (node.closest("dialog") ?? document.body).append(menu);
  node.setAttribute("data-styled-select-native", "");
  node.setAttribute("aria-hidden", "true");
  node.tabIndex = -1;

  function schedule() {
    if (destroyed || queued) return;
    queued = true;
    queueMicrotask(() => { queued = false; if (!destroyed) sync(); });
  }

  const valueHooks = [observeProperty(node, "value", schedule), observeProperty(node, "selectedIndex", schedule)].filter((hook): hook is PropertyHook => hook !== null);
  const enabled = (view: OptionView) => !view.option.disabled && !view.group?.disabled && !view.option.hidden && !view.group?.hidden;
  const choices = () => views.filter(enabled);

  function watchContext() {
    const ancestors: HTMLElement[] = [];
    for (let parent = node.parentElement; parent; parent = parent.parentElement) ancestors.push(parent);
    if (ancestors.length !== observedAncestors.length || ancestors.some((parent, index) => parent !== observedAncestors[index])) {
      ancestorObserver.disconnect();
      for (const parent of ancestors) ancestorObserver.observe(parent, { attributes: true, attributeFilter: ["disabled", "hidden", "inert", "class", "style", "open"] });
      observedAncestors = ancestors;
    }
    if (form !== node.form) {
      form?.removeEventListener("reset", reset);
      form = node.form;
      form?.addEventListener("reset", reset);
    }
    const labels = Array.from(node.labels ?? []);
    if (labels.length !== observedLabels.length || labels.some((item, index) => item !== observedLabels[index])) {
      labelObserver.disconnect();
      for (const item of labels) labelObserver.observe(item, { attributes: true, attributeFilter: ["id", "for"], childList: true, characterData: true, subtree: true });
      observedLabels = labels;
    }
    return labels;
  }

  function nameControl(labels: HTMLLabelElement[]) {
    let labelledBy = node.getAttribute("aria-labelledby");
    const ariaLabel = node.getAttribute("aria-label");
    if (!labelledBy && !ariaLabel && labels.length) {
      labelledBy = labels.map(item => {
        if (!item.id) {
          const labelId = `${id}-label-${labelIds.size}`;
          labelIds.set(item, labelId);
          item.id = labelId;
        }
        return item.id;
      }).join(" ");
    }
    attribute(trigger, "aria-labelledby", labelledBy);
    attribute(trigger, "aria-label", labelledBy ? null : ariaLabel);
    attribute(menu, "aria-labelledby", labelledBy || trigger.id);
    for (const name of ["aria-describedby", "aria-details", "aria-errormessage", "aria-invalid", "aria-busy", "aria-readonly", "aria-keyshortcuts", "title", "dir", "lang"]) attribute(trigger, name, node.getAttribute(name));
    attribute(trigger, "aria-required", node.required ? "true" : node.getAttribute("aria-required"));
    // Data attributes include mixed-scope state and the app's tooltip contract.
    const currentData = new Set<string>();
    for (const item of node.attributes) {
      if (item.name.startsWith("data-") && item.name !== "data-styled-select-native") {
        currentData.add(item.name);
        attribute(trigger, item.name, item.value);
      } else if (item.name.startsWith("svelte-")) attribute(trigger, item.name, item.value);
    }
    for (const name of copiedData) if (!currentData.has(name)) trigger.removeAttribute(name);
    copiedData.clear();
    for (const name of currentData) copiedData.add(name);
  }

  function renderOptions() {
    const options = Array.from(node.options);
    const retained = new Set(options);
    for (const [option, hook] of optionHooks) if (!retained.has(option)) { hook.restore(); optionHooks.delete(option); }
    for (const option of options) if (!optionHooks.has(option)) {
      const hook = observeProperty(option, "selected", schedule);
      if (hook) optionHooks.set(option, hook);
    }
    const groupOf = (option: HTMLOptionElement) => option.parentElement instanceof HTMLOptGroupElement ? option.parentElement : null;
    if (options.length !== views.length || options.some((option, index) => option !== views[index]?.option || groupOf(option) !== views[index]?.group)) {
      const previous = new Map(views.map(view => [view.option, view]));
      const fragment = document.createDocumentFragment();
      const measurements = document.createDocumentFragment();
      const groups = new Map<HTMLOptGroupElement, HTMLDivElement>();
      views = options.map((option, index) => {
        let view = previous.get(option);
        if (!view) {
          const element = document.createElement("div");
          element.className = "styled-select-option menu-option";
          element.id = `${id}-option-${index}-${++nextSelectId}`;
          element.setAttribute("role", "option");
          const check = document.createElement("span");
          check.className = "styled-select-check";
          check.textContent = "✓";
          check.setAttribute("aria-hidden", "true");
          const text = document.createElement("span");
          text.className = "styled-select-option-label";
          const optionMeasure = document.createElement("span");
          element.append(check, text);
          view = { option, element, check, text, measure: optionMeasure, group: groupOf(option) };
        }
        view.group = groupOf(option);
        if (view.group) {
          let container = groups.get(view.group);
          if (!container) {
            container = document.createElement("div");
            container.className = "styled-select-group";
            container.setAttribute("role", "group");
            const heading = document.createElement("div");
            heading.className = "styled-select-group-label";
            container.append(heading);
            groups.set(view.group, container);
            fragment.append(container);
          }
          container.append(view.element);
        } else fragment.append(view.element);
        measurements.append(view.measure);
        return view;
      });
      menu.replaceChildren(fragment);
      measure.replaceChildren(measurements);
    }
    for (const view of views) {
      const text = view.option.label;
      if (view.text.textContent !== text) view.text.textContent = text;
      if (view.measure.textContent !== text) view.measure.textContent = text;
      const selected = view.option.selected;
      attribute(view.element, "aria-selected", String(selected));
      attribute(view.element, "aria-disabled", enabled(view) ? null : "true");
      view.element.hidden = view.option.hidden || Boolean(view.group?.hidden);
      view.measure.hidden = view.element.hidden;
      view.check.style.visibility = selected ? "visible" : "hidden";
      if (view.group) {
        const group = view.element.parentElement!;
        attribute(group, "aria-label", view.group.label);
        group.hidden = view.group.hidden;
        const heading = group.firstElementChild!;
        if (heading.textContent !== view.group.label) heading.textContent = view.group.label;
      }
    }
  }

  function setActive(option: HTMLOptionElement | null, scroll = false) {
    active = option;
    let current: OptionView | undefined;
    for (const view of views) {
      const highlighted = view.option === active;
      view.element.classList.toggle("hl", highlighted);
      if (highlighted) current = view;
    }
    attribute(trigger, "aria-activedescendant", open ? current?.element.id ?? null : null);
    if (scroll && current) current.element.scrollIntoView({ block: "nearest", inline: "nearest" });
  }

  function sync() {
    const labels = watchContext();
    trigger.className = `${node.className} select styled-select-trigger${open ? " styled-select-open" : ""}`;
    if (trigger.style.cssText !== node.style.cssText) trigger.style.cssText = node.style.cssText;
    trigger.disabled = node.matches(":disabled");
    trigger.hidden = node.hidden;
    trigger.tabIndex = tabIndex === null ? 0 : Number(tabIndex);
    nameControl(labels);
    renderOptions();
    const selected = views.find(view => view.option.selected);
    const text = selected?.option.label ?? "";
    if (label.textContent !== text) label.textContent = text;
    if (open) {
      if (trigger.disabled || trigger.hidden || !node.isConnected || !trigger.getClientRects().length || node.closest("[inert], [hidden]")) { close(); return; }
      if (!views.some(view => view.option === active && enabled(view))) active = choices().find(view => view.option.selected)?.option ?? choices()[0]?.option ?? null;
      setActive(active);
      position();
    }
  }

  function position() {
    if (!open) return;
    const anchor = trigger.getBoundingClientRect();
    const viewport = window.visualViewport;
    const leftEdge = (viewport?.offsetLeft ?? 0) + 8;
    const topEdge = (viewport?.offsetTop ?? 0) + 8;
    const rightEdge = leftEdge + (viewport?.width ?? window.innerWidth) - 16;
    const bottomEdge = topEdge + (viewport?.height ?? window.innerHeight) - 16;
    const below = Math.max(0, bottomEdge - anchor.bottom - 5);
    const above = Math.max(0, anchor.top - topEdge - 5);
    const upward = below < Math.min(menu.scrollHeight, 240) && above > below;
    menu.style.minWidth = `${Math.min(anchor.width, Math.max(0, rightEdge - leftEdge))}px`;
    menu.style.maxWidth = `${Math.max(0, rightEdge - leftEdge)}px`;
    menu.style.maxHeight = `${Math.min(420, upward ? above : below)}px`;
    const bounds = menu.getBoundingClientRect();
    // The fallback may live inside a transformed modal's containing block.
    const originX = bounds.left - Number.parseFloat(menu.style.left || "0");
    const originY = bounds.top - Number.parseFloat(menu.style.top || "0");
    const left = Math.max(leftEdge, Math.min(anchor.left, rightEdge - bounds.width));
    const top = upward ? anchor.top - bounds.height - 5 : anchor.bottom + 5;
    menu.style.left = `${left - originX}px`;
    menu.style.top = `${Math.max(topEdge, Math.min(top, bottomEdge - bounds.height)) - originY}px`;
  }

  const resize = new ResizeObserver(() => { if (open) position(); });
  function show(edge?: "first" | "last") {
    sync();
    if (destroyed || trigger.disabled || trigger.hidden || !node.isConnected) return;
    if (open) return;
    open = true;
    menu.hidden = false;
    trigger.setAttribute("aria-expanded", "true");
    trigger.classList.add("styled-select-open");
    if (topLayer) menu.showPopover();
    else (node.closest("dialog[open]") ?? document.body).append(menu);
    const available = choices();
    active = edge === "first" ? available[0]?.option ?? null : edge === "last" ? available.at(-1)?.option ?? null : available.find(view => view.option.selected)?.option ?? available[0]?.option ?? null;
    position();
    setActive(active, true);
    trigger.focus({ preventScroll: true });
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("focusin", focusOutside, true);
    document.addEventListener("keydown", keys, true);
    document.addEventListener("scroll", scrolled, true);
    window.addEventListener("resize", position);
    window.addEventListener("blur", blurred);
    window.visualViewport?.addEventListener("resize", position);
    window.visualViewport?.addEventListener("scroll", position);
    resize.observe(trigger);
    resize.observe(menu);
  }

  function close() {
    if (!open) return;
    open = false;
    typeahead = "";
    trigger.setAttribute("aria-expanded", "false");
    trigger.classList.remove("styled-select-open");
    trigger.removeAttribute("aria-activedescendant");
    if (topLayer && menu.matches(":popover-open")) menu.hidePopover();
    menu.hidden = true;
    document.removeEventListener("pointerdown", outside, true);
    document.removeEventListener("focusin", focusOutside, true);
    document.removeEventListener("keydown", keys, true);
    document.removeEventListener("scroll", scrolled, true);
    window.removeEventListener("resize", position);
    window.removeEventListener("blur", blurred);
    window.visualViewport?.removeEventListener("resize", position);
    window.visualViewport?.removeEventListener("scroll", position);
    resize.disconnect();
  }

  function choose(option: HTMLOptionElement | null) {
    sync();
    const view = views.find(item => item.option === option);
    if (!view || !enabled(view) || trigger.disabled) return;
    const previous = node.selectedIndex;
    node.selectedIndex = views.indexOf(view);
    close();
    trigger.focus({ preventScroll: true });
    if (node.selectedIndex !== previous) {
      node.dispatchEvent(new Event("input", { bubbles: true }));
      node.dispatchEvent(new Event("change", { bubbles: true }));
    }
    // Never write again after handlers: confirmations and failed saves may revert.
    schedule();
  }

  function keys(event: KeyboardEvent) {
    if (event.target !== trigger || event.defaultPrevented || event.isComposing || event.ctrlKey || event.metaKey) return;
    if (event.key === "Tab") { close(); return; }
    if (event.key === "Escape") {
      if (!open) return;
      event.preventDefault(); event.stopPropagation(); close(); return;
    }
    if (event.altKey && !["ArrowDown", "ArrowUp"].includes(event.key)) return;
    if (["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
      event.preventDefault(); event.stopPropagation();
      const wasOpen = open;
      show(event.key === "Home" ? "first" : event.key === "End" ? "last" : undefined);
      if (event.altKey && event.key === "ArrowUp") { close(); return; }
      const available = choices();
      if (!available.length) return;
      const index = available.findIndex(view => view.option === active);
      const next = event.key === "Home" ? 0 : event.key === "End" ? available.length - 1 : !wasOpen ? (index < 0 ? (event.key === "ArrowDown" ? 0 : available.length - 1) : index) : (index + (event.key === "ArrowDown" ? 1 : -1) + available.length) % available.length;
      setActive(available[next]!.option, true);
      return;
    }
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault(); event.stopPropagation();
      if (open) choose(active); else show();
      return;
    }
    if (event.key.length !== 1 || event.altKey) return;
    event.preventDefault(); event.stopPropagation();
    show();
    const now = Date.now();
    const character = event.key.toLocaleLowerCase();
    typeahead = now - typedAt > 700 ? character : typeahead + character;
    typedAt = now;
    const repeated = [...typeahead].every(letter => letter === character);
    const query = repeated ? character : typeahead;
    const available = choices();
    const index = available.findIndex(view => view.option === active);
    const start = index + (repeated ? 1 : 0);
    for (let offset = 0; offset < available.length; offset += 1) {
      const view = available[(start + offset + available.length) % available.length]!;
      if (view.option.label.trimStart().toLocaleLowerCase().startsWith(query)) { setActive(view.option, true); break; }
    }
  }

  function click(event: MouseEvent) {
    event.preventDefault();
    if (open) close(); else show();
  }
  function menuPointer(event: PointerEvent) { event.preventDefault(); }
  function menuClick(event: MouseEvent) {
    const target = event.target instanceof Element ? event.target.closest(".styled-select-option") : null;
    choose(views.find(view => view.element === target)?.option ?? null);
  }
  function menuMove(event: PointerEvent) {
    const target = event.target instanceof Element ? event.target.closest(".styled-select-option") : null;
    const view = views.find(item => item.element === target);
    if (view && enabled(view)) setActive(view.option);
  }
  function outside(event: PointerEvent) { if (event.target instanceof Node && !trigger.contains(event.target) && !menu.contains(event.target)) close(); }
  function focusOutside(event: FocusEvent) { if (event.target instanceof Node && !trigger.contains(event.target) && !menu.contains(event.target) && event.target !== node) close(); }
  function scrolled(event: Event) { if (event.target instanceof Node && menu.contains(event.target)) return; position(); }
  function blurred() { close(); }
  function reset() { schedule(); }
  function changed() { schedule(); }
  function nativeFocus() { if (!forwardingFocus && !destroyed) trigger.focus({ preventScroll: true }); }
  function forwardFocus(event: FocusEvent) {
    forwardingFocus = true;
    node.dispatchEvent(new FocusEvent(event.type, { relatedTarget: event.relatedTarget }));
    node.dispatchEvent(new FocusEvent(event.type === "focus" ? "focusin" : "focusout", { bubbles: true, relatedTarget: event.relatedTarget }));
    forwardingFocus = false;
  }
  function invalid() { schedule(); queueMicrotask(() => { if (!destroyed) trigger.focus(); }); }
  function labelClick(event: MouseEvent) {
    if (!(event.target instanceof Element) || trigger.contains(event.target) || menu.contains(event.target)) return;
    const associated = event.target.closest("label");
    if (!associated || associated.control !== node || event.target.closest("a, button, input, textarea, select, [contenteditable]")) return;
    event.preventDefault();
    sync();
    if (!trigger.disabled) { trigger.focus(); show(); }
  }
  function toggled() { if (open && topLayer && !menu.matches(":popover-open")) close(); }

  const ancestorObserver = new MutationObserver(schedule);
  const labelObserver = new MutationObserver(records => {
    if (records.some(record => record.target !== node && !node.contains(record.target) && record.target !== trigger && !trigger.contains(record.target) && record.target !== menu && !menu.contains(record.target))) schedule();
  });
  const observer = new MutationObserver(() => {
    if (node.getAttribute("tabindex") !== "-1") { tabIndex = node.getAttribute("tabindex"); node.tabIndex = -1; }
    if (node.getAttribute("aria-hidden") !== "true") { nativeAriaHidden = node.getAttribute("aria-hidden"); node.setAttribute("aria-hidden", "true"); }
    schedule();
  });
  observer.observe(node, { attributes: true, childList: true, characterData: true, subtree: true });
  trigger.addEventListener("click", click);
  trigger.addEventListener("keydown", keys);
  trigger.addEventListener("focus", forwardFocus);
  trigger.addEventListener("blur", forwardFocus);
  menu.addEventListener("pointerdown", menuPointer);
  menu.addEventListener("pointermove", menuMove);
  menu.addEventListener("click", menuClick);
  menu.addEventListener("toggle", toggled);
  node.addEventListener("input", changed);
  node.addEventListener("change", changed);
  node.addEventListener("focus", nativeFocus);
  node.addEventListener("invalid", invalid);
  document.addEventListener("click", labelClick, true);
  sync();
  schedule();
  if (document.activeElement === node) nativeFocus();

  return { destroy() {
    destroyed = true;
    close();
    observer.disconnect();
    ancestorObserver.disconnect();
    labelObserver.disconnect();
    resize.disconnect();
    form?.removeEventListener("reset", reset);
    document.removeEventListener("click", labelClick, true);
    trigger.removeEventListener("click", click);
    trigger.removeEventListener("keydown", keys);
    trigger.removeEventListener("focus", forwardFocus);
    trigger.removeEventListener("blur", forwardFocus);
    menu.removeEventListener("pointerdown", menuPointer);
    menu.removeEventListener("pointermove", menuMove);
    menu.removeEventListener("click", menuClick);
    menu.removeEventListener("toggle", toggled);
    node.removeEventListener("input", changed);
    node.removeEventListener("change", changed);
    node.removeEventListener("focus", nativeFocus);
    node.removeEventListener("invalid", invalid);
    for (const hook of valueHooks) hook.restore();
    for (const hook of optionHooks.values()) hook.restore();
    for (const [item, labelId] of labelIds) if (item.id === labelId) item.removeAttribute("id");
    attribute(node, "aria-hidden", nativeAriaHidden);
    attribute(node, "tabindex", tabIndex);
    attribute(node, "data-styled-select-native", nativeMarker);
    trigger.remove();
    menu.remove();
  } };
}
