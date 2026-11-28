import type { Token, Tokens } from "marked";
import type { WorkspaceGitState } from "@melonsmasher/noli-contracts";

export type ReferenceKind = "issue" | "work-item" | "pull-request" | "merge-request";
export interface RepositoryReferenceContext {
  forge: "github" | "gitlab";
  host: string;
  path: string;
  web_url?: string | null;
}
export interface RepositoryReference {
  href: string;
  label: string;
  kind: ReferenceKind;
  tooltip: string;
}

const KIND_LABEL: Record<ReferenceKind, string> = {
  issue: "Issue", "work-item": "Issue / work item", "pull-request": "Pull request", "merge-request": "Merge request",
};

/** Live forge context for shorthand references; null while discovery is pending or ambiguous. */
export function workspaceReferenceContext(git: WorkspaceGitState | null): RepositoryReferenceContext | null {
  // Never use stale project metadata while live discovery is pending or ambiguous.
  if (!git?.is_git || !git.target?.forge) return null;
  const target = git.target;
  if (target.forge !== "github" && target.forge !== "gitlab") return null;
  const remote = git.remotes.find(remote => remote.identity?.key === target.key && remote.web_url);
  return { forge: target.forge, host: target.host, path: target.path, web_url: target.web_url ?? remote?.web_url };
}

/** Reject credentials, transport aliases and unsafe endpoint/path syntax. No network lookup. */
export function repositoryWebUrl(context: RepositoryReferenceContext): URL | null {
  if (!/^[\p{L}\p{N}_.-]+(?:\/[\p{L}\p{N}_.-]+)+$/u.test(context.path)
    || context.path.split("/").some(part => part === "." || part === "..")) return null;
  if (!context.web_url && !/^[a-z\d.-]+(?::\d+)?$/i.test(context.host)) return null;
  try {
    const url = new URL(context.web_url ?? `https://${context.host}/${context.path}`);
    if (!/^https?:$/.test(url.protocol) || url.username || url.password || url.search || url.hash
      || !url.hostname || url.pathname.replace(/\/$/, "") !== `/${context.path}`) return null;
    return url;
  } catch { return null; }
}

function reference(context: RepositoryReferenceContext, number: string, kind: ReferenceKind, label: string): RepositoryReference | null {
  const base = repositoryWebUrl(context);
  if (!base) return null;
  const route = context.forge === "github" ? (kind === "pull-request" ? "pull" : "issues")
    : kind === "merge-request" ? "-/merge_requests" : "-/issues";
  const href = `${base.href.replace(/\/$/, "")}/${route}/${number}`;
  return { href, label, kind, tooltip: `${base.host}/${context.path} · ${KIND_LABEL[kind]} ${number}` };
}

export function textRepositoryReferences(text: string, context: RepositoryReferenceContext | null): Array<RepositoryReference & { start: number; end: number }> {
  if (!context) return [];
  const result: Array<RepositoryReference & { start: number; end: number }> = [];
  // Only plain Markdown text tokens reach here; allow sentence punctuation, not numeric fractions.
  for (const match of text.matchAll(/(^|[\s([{,:;])([!#])([1-9]\d*)(?![\p{L}\p{N}_/-]|\.\d)/gu)) {
    const start = match.index! + match[1]!.length;
    const label = `${match[2]}${match[3]}`;
    if (match[2] === "!" && context.forge !== "gitlab") continue;
    const before = text.slice(0, start);
    const explicitRequest = /(?:\bPR|\bMR|\bpull request|\bmerge request)\s*$/i.test(before);
    // Bare numbers can name pipelines/jobs as well as issues. Require a typed noun.
    if (match[2] === "#" && !explicitRequest && !/(?:\bissue|\bwork item)\s*$/i.test(before)) continue;
    const kind: ReferenceKind = match[2] === "!" ? "merge-request"
      : context.forge === "gitlab" ? explicitRequest ? "merge-request" : "work-item" : explicitRequest ? "pull-request" : "issue";
    const found = reference(context, match[3]!, kind, label);
    if (found) result.push({ ...found, start, end: start + label.length });
  }
  return result;
}

/** Full URLs only infer self-hosted types when their authority matches trusted live context. */
export function urlRepositoryReference(href: string, context: RepositoryReferenceContext | null): RepositoryReference | null {
  try {
    const url = new URL(href);
    if (!/^https?:$/.test(url.protocol) || url.username || url.password || url.search || url.hash) return null;
    const match = url.pathname.match(/^\/(.+?)\/(?:-\/(merge_requests|issues|work_items)|(pull|issues))\/([1-9]\d*)\/?$/);
    if (!match) return null;
    const base = context && repositoryWebUrl(context);
    const forge = url.hostname === "github.com" ? "github" : url.hostname === "gitlab.com" ? "gitlab"
      : base?.origin === url.origin ? context!.forge : null;
    if (!forge || (forge === "github" ? !match[3] : !match[2])) return null;
    const kind: ReferenceKind = match[2] === "merge_requests" ? "merge-request" : match[2] ? "work-item"
      : match[3] === "pull" ? "pull-request" : "issue";
    return { href: url.href, label: href, kind, tooltip: `${url.host}/${match[1]} · ${KIND_LABEL[kind]} ${match[4]}` };
  } catch { return null; }
}

/** Transform only parsed prose. Code, escapes, raw HTML and existing anchors are never walked. */
export function linkRepositoryReferences(tokens: Token[], context: RepositoryReferenceContext | null, marker: string): Map<string, RepositoryReference> {
  const references = new Map<string, RepositoryReference>();
  function linked(found: RepositoryReference, raw: string): Tokens.Link {
    const title = `${marker}:${references.size}`;
    references.set(title, found);
    return { type: "link", raw, href: found.href, title, text: found.label,
      tokens: [{ type: "text", raw: found.label, text: found.label }] };
  }
  function walk(items: Token[]) {
    // Inline raw HTML may span sibling tokens. Keep its whole inline run literal,
    // including content of raw anchors/code that the Markdown lexer cannot own.
    const containsHtml = items.some(token => token.type === "html" && !token.block);
    for (let i = 0; i < items.length; i++) {
      const token = items[i]!;
      if (token.type === "link") {
        if (token.autolink && !containsHtml) {
          const found = urlRepositoryReference(token.href, context);
          if (found) items[i] = linked(found, token.raw);
        }
        continue;
      }
      if (["code", "codespan", "escape", "html", "image"].includes(token.type)) continue;
      if (token.type === "text" && !token.tokens && !containsHtml) {
        const matches = textRepositoryReferences(token.text, context);
        if (!matches.length) continue;
        const replacement: Token[] = [];
        let cursor = 0;
        for (const found of matches) {
          if (found.start > cursor) replacement.push({ type: "text", raw: token.text.slice(cursor, found.start), text: token.text.slice(cursor, found.start) });
          replacement.push(linked(found, found.label));
          cursor = found.end;
        }
        if (cursor < token.text.length) replacement.push({ type: "text", raw: token.text.slice(cursor), text: token.text.slice(cursor) });
        items.splice(i, 1, ...replacement);
        i += replacement.length - 1;
      } else if ("tokens" in token && token.tokens && !containsHtml) walk(token.tokens);
      else if (token.type === "list") for (const item of token.items) walk(item.tokens);
      else if (token.type === "table") for (const cell of [...token.header, ...token.rows.flat()]) walk(cell.tokens);
    }
  }
  walk(tokens);
  return references;
}

