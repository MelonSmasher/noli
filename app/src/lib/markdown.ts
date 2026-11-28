// Markdown → sanitized HTML. The only HTML that ever reaches `{@html}`.
import DOMPurify from "dompurify";
import { Marked } from "marked";
import hljs from "highlight.js/lib/common";
import { linkRepositoryReferences, type RepositoryReference, type RepositoryReferenceContext, renderBlocks, type MessageBlocks } from "@melonsmasher/noli-presentation/timeline";
import { composerReferences, validWorkspacePath, decodeContextReference } from "@melonsmasher/noli-presentation/composer";
import { decodeForgeResource } from "./forge-resources";
import { qualificationMarkdown } from "./native-qualification";

function escapeHtml(text: string): string {
  return text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;").replaceAll('"', "&quot;");
}

export type MarkdownPolicy = "conversation" | "provider";

function createMarked(policy: MarkdownPolicy): Marked {
const marked = new Marked({ gfm: true, breaks: false, async: false });
marked.use({ renderer: { code({ text, lang }) {
  const language = lang?.split(/\s+/)[0] || "plaintext";
  const started = import.meta.env.VITE_NOLI_QUALIFICATION === "1" ? performance.now() : 0;
  const html = hljs.highlight(text, { language: hljs.getLanguage(language) ? language : "plaintext" }).value;
  if (import.meta.env.VITE_NOLI_QUALIFICATION === "1" && window.__noliQualification) {
    window.__noliQualification.highlights++;
    window.__noliQualification.highlightMs += performance.now() - started;
  }
  return `<pre><code>${html}</code></pre>`;
}, link({ href, text, tokens }) {
  if (policy === "provider") return false;
  const context = decodeContextReference(href);
  if (context) return `<a class="prompt-reference context ${context.kind}" href="${escapeHtml(href)}" title="${escapeHtml(`${context.kind} · ${context.mode}`)}">◇ ${escapeHtml(context.label)}</a>`;
  let path: string;
  try { path = decodeURIComponent(href); } catch { return false; }
  if (!validWorkspacePath(path) || text !== path.split("/").at(-1) || tokens.some(token => token.type !== "text")) return false;
  return `<a class="prompt-reference file" href="noli-file:${escapeHtml(href)}" title="${escapeHtml(path)}">▤ ${escapeHtml(text)}</a>`;
}, text(token) {
  if (policy === "provider") return false;
  if (token.type === "escape") return `<span class="md-literal">${escapeHtml(token.text)}</span>`;
  if ("tokens" in token && token.tokens) return false;
  const references = composerReferences(token.text).filter(ref => ref.kind === "skill");
  if (!references.length) return false;
  let cursor = 0, html = "";
  for (const ref of references) {
    html += escapeHtml(token.text.slice(cursor, ref.start));
    html += `<span class="skill-chip" title="Skill: ${escapeHtml(ref.value)}"><span class="skill-chip-label">${escapeHtml(ref.label)}</span></span>`;
    cursor = ref.end;
  }
  return html + escapeHtml(token.text.slice(cursor));
} } });
return marked;
}
const marked = createMarked("conversation");
const providerMarked = createMarked("provider");

const ALLOWED_URI = /^(?:(?:https?|mailto):|noli-context:|noli-file:|noli-forge:)/i;
const PROVIDER_URI = /^(?:https?|mailto):/i;

const purify = DOMPurify();
// Links never navigate the webview; they're intercepted and opened through `links_open`.
purify.addHook("afterSanitizeAttributes", (node) => {
  // Convert only sanitized titles; untrusted data attributes remain forbidden.
  const title = node.getAttribute("title");
  if (title !== null) {
    node.removeAttribute("title");
    node.setAttribute("data-tooltip", title);
  }
  if (node.tagName === "A") {
    const href = node.getAttribute("href") ?? "";
    if (!ALLOWED_URI.test(href) || (/^noli-forge:/i.test(href) && !decodeForgeResource(href))) node.removeAttribute("href");
    node.setAttribute("rel", "noopener noreferrer");
  }
});

const SANITIZE_CONFIG = {
  USE_PROFILES: { html: true },
  FORBID_TAGS: ["style", "img", "svg", "math", "iframe", "form", "input", "button"],
  FORBID_ATTR: ["style", "onerror", "onload"],
  ALLOW_DATA_ATTR: false,
  ALLOWED_URI_REGEXP: ALLOWED_URI,
};

export function renderMarkdown(source: string, policy: MarkdownPolicy = "conversation"): string {
  if (import.meta.env.VITE_NOLI_QUALIFICATION === "1") qualificationMarkdown(source);
  const html = (policy === "provider" ? providerMarked : marked).parse(source) as string;
  // Relative links remain inert: provider text cannot acquire local file or thread authority.
  return purify.sanitize(html, policy === "provider" ? { ...SANITIZE_CONFIG, ALLOWED_URI_REGEXP: PROVIDER_URI } : SANITIZE_CONFIG);
}

/** Sanitization remains unchanged; reference SVGs are added by the component afterward. */
export function renderMessageMarkdown(source: string, context: RepositoryReferenceContext | null): { html: string; references: Map<string, RepositoryReference> } {
  if (import.meta.env.VITE_NOLI_QUALIFICATION === "1") qualificationMarkdown(source);
  const tokens = marked.lexer(source);
  const references = linkRepositoryReferences(tokens, context, crypto.randomUUID());
  const html = purify.sanitize(marked.parser(tokens), SANITIZE_CONFIG);
  return { html, references };
}

/**
 * `renderMessageMarkdown` for a message whose text changes in place (a
 * streaming reply): after its first render, only blocks a change touched are
 * parsed, highlighted and sanitized (see markdown-blocks.ts). Every block is
 * DOMPurify output of Markdown-generated, balanced markup on this thread, so
 * the installed trees equal one whole sanitization.
 */
export function renderMessageBlocks(source: string, context: RepositoryReferenceContext | null, previous: MessageBlocks<RepositoryReferenceContext | null> | null): { html: string; blocks: MessageBlocks<RepositoryReferenceContext | null> | null } {
  if (import.meta.env.VITE_NOLI_QUALIFICATION === "1") qualificationMarkdown(source);
  return renderBlocks(marked.lexer(source), context, previous, tokens => {
    linkRepositoryReferences(tokens, context, crypto.randomUUID());
    return purify.sanitize(marked.parser(tokens), SANITIZE_CONFIG);
  }, (tokens, visit) => { marked.walkTokens(tokens, visit); });
}

/** Href of the anchor an event targets, if any (for link interception). */
export function clickedLink(event: MouseEvent): string | null {
  const target = event.target;
  if (!(target instanceof Element)) return null;
  const anchor = target.closest("a[href]");
  return anchor?.getAttribute("href") ?? null;
}
