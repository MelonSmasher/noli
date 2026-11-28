import { expect, test } from "bun:test";
import { Marked, type Token } from "marked";
import { renderBlocks, type MessageBlocks } from "./markdown-blocks";

// The production renderer is marked + DOMPurify (DOM-only); reuse rules are
// exercised with marked's own HTML, which per-block rendering must reproduce.
const marked = new Marked({ gfm: true, async: false });
const rendered: string[] = [];
const render = (tokens: Token[]) => { rendered.push(tokens.map(t => t.type).join(",")); return marked.parser(tokens); };
const walk = (tokens: Token[], visit: (token: Token) => void) => { marked.walkTokens(tokens, visit); };
const blocks = (text: string, context: string | null, previous: MessageBlocks<string | null> | null) => renderBlocks(marked.lexer(text), context, previous, render, walk);

const REPLY = [
  "**Reply.** Fixed issue #12; see [the docs][docs] and https://example.com/a.",
  "### Plan\n\n1. Keep `rows` bounded.\n2. Measure *before* and after.\n   - nested item",
  "```ts\nexport function window(rows: Row[], limit = 50): Row[] {\n  return rows.slice(-limit); // newest\n}\n```",
  "| Scenario | Before | After |\n| --- | --- | --- |\n| open | 120 | 40 |",
  "> Quoted note with \\*escaped\\* text.",
  "Final paragraph.\n\n[docs]: https://example.com/docs \"Docs\"",
].join("\n\n");

test("a growing reply renders the same HTML as a whole render at every delta", () => {
  let previous: MessageBlocks<string | null> | null = null;
  for (let end = 1; end <= REPLY.length; end += 5) {
    const text = REPLY.slice(0, end);
    const result = blocks(text, null, previous);
    expect(result.html).toBe(marked.parse(text) as string);
    previous = result.blocks;
  }
});

test("after the first render only changed blocks are rendered", () => {
  const first = blocks("One\n\nTwo", null, null);
  rendered.length = 0;
  const second = blocks("One\n\nTwo and", null, first.blocks);
  expect(rendered).toEqual(["paragraph", "space", "paragraph"]);
  rendered.length = 0;
  blocks("One\n\nTwo and more", null, second.blocks);
  // "One" and the separator are reused; only the growing block renders.
  expect(rendered).toEqual(["paragraph"]);
});

test("new link definitions or context invalidate every block", () => {
  const before = blocks("See [docs][d].\n\nTwo", null, null);
  const split = blocks("See [docs][d].\n\nTwo more", null, before.blocks);
  expect(split.html).not.toContain("<a");
  rendered.length = 0;
  const defined = blocks("See [docs][d].\n\nTwo more\n\n[d]: https://example.com", null, split.blocks);
  expect(defined.html).toContain('<a href="https://example.com">docs</a>');
  expect(rendered[0]).toBe("paragraph");
  rendered.length = 0;
  blocks("See [docs][d].\n\nTwo more\n\n[d]: https://example.com", "repository", defined.blocks);
  expect(rendered.filter(type => type === "paragraph")).toHaveLength(2);
});

test("raw HTML is always rendered whole", () => {
  const text = "<div>\n\nopen across blocks\n\n</div>\n\nafter";
  const first = blocks("plain", null, null);
  rendered.length = 0;
  const result = blocks(text, null, first.blocks);
  expect(result.blocks).toBeNull();
  expect(rendered).toHaveLength(1);
  expect(result.html).toBe(marked.parse(text) as string);
});
