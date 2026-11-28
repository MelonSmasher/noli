/**
 * Keyboard behaviour for a group of `role="radio"` or `role="tab"` buttons:
 * one tab stop on the checked item, arrow keys and Home/End move and select.
 * Selection happens through the item's own click handler.
 */
export function roving(node: HTMLElement) {
  const items = () => Array.from(node.querySelectorAll<HTMLElement>('[role="radio"], [role="tab"]')).filter(item => !item.hasAttribute("disabled"));
  const checked = (item: HTMLElement) => item.getAttribute("aria-checked") === "true" || item.getAttribute("aria-selected") === "true";
  const sync = () => {
    const all = items();
    const current = all.find(checked) ?? all[0];
    for (const item of all) item.tabIndex = item === current ? 0 : -1;
  };
  const keydown = (event: KeyboardEvent) => {
    const all = items();
    const index = all.indexOf(document.activeElement as HTMLElement);
    if (index < 0) return;
    const next = { ArrowRight: index + 1, ArrowDown: index + 1, ArrowLeft: index - 1, ArrowUp: index - 1, Home: 0, End: all.length - 1 }[event.key];
    if (next === undefined) return;
    event.preventDefault();
    const target = all[(next + all.length) % all.length]!;
    target.focus();
    target.click();
  };
  const observer = new MutationObserver(sync);
  observer.observe(node, { subtree: true, childList: true, attributes: true, attributeFilter: ["aria-checked", "aria-selected", "disabled"] });
  node.addEventListener("keydown", keydown);
  sync();
  return { destroy() { observer.disconnect(); node.removeEventListener("keydown", keydown); } };
}
