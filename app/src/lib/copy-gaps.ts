/**
 * Placeholders inside a mounted row that stand for content it doesn't mount, such as
 * the unmounted parts of an open work group's list (noli#338). The timeline's copy
 * fills them with their text, as it fills its own unmounted rows (`data-gap-start`).
 */
export const COPY_GAP = "data-copy-gap";
const texts = new WeakMap<Element, () => string>();

/** Marks `node` as a copy gap whose text is `text()` while `active`. */
export function copyGap(node: HTMLElement, gap: { active: boolean; text: () => string }) {
  const apply = ({ active, text }: typeof gap) => {
    node.toggleAttribute(COPY_GAP, active);
    texts.set(node, text);
  };
  apply(gap);
  return { update: apply, destroy() { texts.delete(node); } };
}

/** The text a copy gap stands for, read from the live element. */
export function copyGapText(node: Element): string {
  return texts.get(node)?.() ?? "";
}
