import type { CSSProperties, PointerEvent } from "react";

export const PIERRE_TREE_UNSAFE_CSS = `
  :host {
    --trees-bg-override: transparent;
    /* The picked file is inverse video and focus is the dotted mark, as everywhere else. */
    --trees-selected-bg-override: var(--instrument-lit);
    --trees-selected-fg-override: var(--instrument-lit-foreground);
    --trees-selected-focused-border-color-override: var(--instrument-lit-foreground);
    --trees-focus-ring-color-override: var(--instrument-focus);
    --trees-focus-ring-width-override: 2px;
    --trees-focus-ring-offset-override: -2px;
    --trees-border-radius-override: 2px;
    --trees-hover-bg-override: color-mix(in srgb, currentColor 7%, transparent);
    --trees-border-color-override: color-mix(in srgb, currentColor 14%, transparent);
    /* Names stay sans: the tree is narrow, and mono would truncate them (full paths are mono). */
    --trees-font-family-override: var(--font-sans);
    --trees-font-size-override: 0.75rem;
  }
  [data-truncate-content='visible'] { overflow: hidden; text-overflow: ellipsis; }
  [data-truncate-marker] { display: none; }
  button[data-type='item'], button[data-type='item']::before { border-radius: 2px; }
  button[data-type='item']:is([data-item-focused='true'], :focus-visible)::before { outline-style: dotted !important; }
  button[data-item-selected='true'] {
    --trees-status-added: var(--instrument-lit-foreground);
    --trees-git-added-color: var(--instrument-lit-foreground);
    --trees-status-modified: var(--instrument-lit-foreground);
    --trees-git-modified-color: var(--instrument-lit-foreground);
    --trees-status-deleted: var(--instrument-lit-foreground);
    --trees-git-deleted-color: var(--instrument-lit-foreground);
    --trees-status-renamed: var(--instrument-lit-foreground);
    --trees-git-renamed-color: var(--instrument-lit-foreground);
    --trees-status-untracked: var(--instrument-lit-foreground);
    --trees-git-untracked-color: var(--instrument-lit-foreground);
    --trees-status-ignored: var(--instrument-lit-foreground);
    --trees-git-ignored-color: var(--instrument-lit-foreground);
  }
  svg[data-icon-name='noli-tree-icon-loading'] { opacity: 0.6; }
  @media (forced-colors: active) {
    :host {
      --trees-selected-bg-override: Highlight;
      --trees-selected-fg-override: HighlightText;
      --trees-selected-focused-border-color-override: HighlightText;
    }
    button[data-item-selected='true'] { forced-color-adjust: none; }
    button[data-item-selected='true'] * { color: HighlightText; }
  }
  @media (prefers-reduced-motion: no-preference) {
    svg[data-icon-name='noli-tree-icon-loading'] { animation: noli-tree-spin 1s linear infinite; }
  }
  @keyframes noli-tree-spin { to { transform: rotate(360deg); } }
`;

export function pierreTreeStyle(colorScheme: "light" | "dark"): CSSProperties {
  return {
    colorScheme,
    ["--trees-fg-override" as string]: "var(--contrast-foreground)",
    ["--trees-fg-muted-override" as string]: "var(--contrast-muted-foreground)",
    ["--trees-status-ignored-override" as string]: "var(--contrast-muted-foreground)",
  };
}

// Clipped labels are unreadable and the tree cannot scroll sideways, so a clipped row gets its full name as a native tooltip.
export function titleClippedPierreTreeRow(event: PointerEvent<HTMLElement>) {
  const row = event.nativeEvent
    .composedPath()
    .find(
      (node): node is HTMLElement =>
        node instanceof HTMLElement && node.matches("button[data-type='item']"),
    );
  if (!row) return;
  const label = row.getAttribute("aria-label");
  const clipped = Array.from(
    row.querySelectorAll<HTMLElement>("[data-truncate-content='visible']"),
  ).some((element) => element.scrollWidth > element.clientWidth);
  if (label && clipped) row.title = label;
  else row.removeAttribute("title");
}
