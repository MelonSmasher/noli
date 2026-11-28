// Block-incremental rendering for a Markdown message whose text changes in
// place (a streaming reply). A delta changes the last block or two; earlier
// blocks keep the same source and, while the message's link definitions and
// repository context are unchanged, the same HTML. Free of DOM APIs so the
// reuse rules are tested directly; markdown.ts supplies the real render
// (marked + DOMPurify, on this thread).
import type { Token, TokensList } from "marked";

/** Rendered HTML of a message's top-level blocks, valid for its link definitions and context. */
export interface MessageBlocks<C> { links: string; context: C; html: Map<string, string> }

/**
 * A first render (`previous` null) renders the message whole, exactly as a
 * historical reply, and returns empty blocks so a later change renders block
 * by block. Afterwards each top-level block is rendered alone and reused while
 * its type and source, the link definitions and `context` are unchanged.
 * Raw HTML can leave elements open across blocks, so a message containing any
 * is always rendered whole (null blocks).
 */
export function renderBlocks<C>(tokens: TokensList, context: C, previous: MessageBlocks<C> | null, render: (tokens: Token[]) => string, walk: (tokens: Token[], visit: (token: Token) => void) => void): { html: string; blocks: MessageBlocks<C> | null } {
  let raw = false;
  walk(tokens, token => { if (token.type === "html") raw = true; });
  const links = JSON.stringify(tokens.links);
  if (raw || !previous) return { html: render(tokens), blocks: raw ? null : { links, context, html: new Map() } };
  const reusable = previous.links === links && previous.context === context ? previous.html : null;
  const blocks: MessageBlocks<C> = { links, context, html: new Map() };
  let html = "";
  for (const token of tokens) {
    const key = `${token.type}\u0000${token.raw}`;
    // Reference links were resolved by the lexer; a block renders alone.
    const block = blocks.html.get(key) ?? reusable?.get(key) ?? render([token]);
    blocks.html.set(key, block);
    html += block;
  }
  return { html, blocks };
}
