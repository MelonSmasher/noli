export type ForgeResourceKind = "issue" | "merge-request" | "pull-request" | "pipeline" | "job" | "commit" | "release" | "tag" | "branch" | "compare" | "discussion" | "milestone" | "file" | "repository" | "artifact" | "workflow";
export type ForgeContext = { forge?: string | null; host: string; path: string };
export type ForgeResource = { kind: ForgeResourceKind; id: string; repository: string };

export const RESOURCE_LABEL: Record<ForgeResourceKind, string> = {
  issue: "Issue", "merge-request": "MR", "pull-request": "PR", pipeline: "Pipeline", job: "Job",
  commit: "Commit", release: "Release", tag: "Tag", branch: "Branch", compare: "Compare",
  discussion: "Discussion", milestone: "Milestone", file: "File", repository: "Repository",
  artifact: "Artifact", workflow: "Workflow",
};

const gitlabKinds: Record<string, ForgeResourceKind> = {
  issues: "issue", merge_requests: "merge-request", pipelines: "pipeline", jobs: "job", commit: "commit",
  releases: "release", tags: "tag", tree: "branch", compare: "compare", milestones: "milestone", blob: "file",
};
const githubKinds: Record<string, ForgeResourceKind> = {
  issues: "issue", pull: "pull-request", commit: "commit", tree: "branch", blob: "file", compare: "compare",
  discussions: "discussion", milestone: "milestone",
};
const numericKinds: Partial<Record<ForgeResourceKind, true>> = { issue: true, "merge-request": true, "pull-request": true, pipeline: true, job: true, discussion: true, milestone: true };

/** Infer only from a canonical route, never a link's label or a bare number. */
export function forgeResource(href: string, context: ForgeContext | null = null, hint = ""): ForgeResource | null {
  let url: URL;
  try { url = new URL(href); } catch { return null; }
  if (!["https:", "http:"].includes(url.protocol) || url.username || url.password) return null;
  // Upgrade boundary: former providers are plain links, including explicit hints.
  if (url.hostname === "bitbucket.org" || url.hostname === "dev.azure.com" || url.hostname.endsWith(".visualstudio.com")) return null;
  const parts = url.pathname.split("/").filter(Boolean);
  const knownHost = context?.host.toLowerCase() === url.host.toLowerCase();
  let kind: ForgeResourceKind | undefined;
  let id = "";
  let repository = "";
  const separator = parts.indexOf("-");
  if (separator >= 2) {
    repository = parts.slice(0, separator).join("/");
    const route = parts[separator + 1] ?? "";
    kind = Object.hasOwn(gitlabKinds, route) ? gitlabKinds[route] : undefined;
    id = parts.slice(separator + 2).join("/");
    if (kind === "job" && parts[separator + 3] === "artifacts") kind = "artifact";
  } else if (url.hostname === "github.com" || (knownHost && context?.forge === "github")) {
    repository = parts.slice(0, 2).join("/");
    if (parts.length >= 4) {
      const route = parts[2] ?? "";
      kind = Object.hasOwn(githubKinds, route) ? githubKinds[route] : undefined;
      id = parts.slice(3).join("/");
      if (parts[2] === "actions" && parts[3] === "runs") { kind = "pipeline"; id = parts[4] ?? ""; }
      if (parts[2] === "actions" && parts[3] === "runs" && parts[5] === "job") { kind = "job"; id = parts[6] ?? ""; }
      if (parts[2] === "actions" && parts[3] === "workflows") { kind = "workflow"; id = parts.slice(4).join("/"); }
      if (parts[2] === "releases" && parts[3] === "tag") { kind = "release"; id = parts.slice(4).join("/"); }
    }
  }
  if (kind) {
    if (!id || (numericKinds[kind] && !/^[1-9]\d*(?:\/|$)/.test(id)) || (kind === "commit" && !/^[a-f\d]{7,64}(?:\/|$)/i.test(id))) return null;
    // Subpages and note/line fragments keep their original href; chips identify the owning resource.
    if (numericKinds[kind] || kind === "commit") id = id.split("/")[0]!;
    try { id = decodeURIComponent(id); } catch { return null; }
    return { kind, id, repository };
  }
  // Explicit Markdown title supplies a type for routes we cannot recognise. No custom URI scheme.
  const explicit = hint.match(/^noli:([a-z-]+)$/)?.[1];
  if (explicit && Object.hasOwn(RESOURCE_LABEL, explicit)) {
    return { kind: explicit as ForgeResourceKind, id: "", repository: url.host };
  }
  return null;
}

/** Resolve only GitLab's unambiguous MR shorthand, and only in the owning repository. */
export function mergeRequestUrl(number: string, context: ForgeContext | null): string | null {
  if (context?.forge !== "gitlab" || !/^[1-9]\d*$/.test(number) || !context.path || !context.host) return null;
  try {
    const url = new URL(`https://${context.host}`);
    if (url.username || url.password || url.pathname !== "/" || url.search || url.hash) return null;
    url.pathname = `/${context.path.split("/").map(encodeURIComponent).join("/")}/-/merge_requests/${number}`;
    return url.href;
  } catch { return null; }
}

/** Every forge chip's type icon: Markdown links, resource handles and timeline changes. */
export const FORGE_ICON_PATH: Record<ForgeResourceKind, string> = {
  issue: "M8 2a6 6 0 1 0 0 12A6 6 0 0 0 8 2Zm0 3v4m0 2v.1",
  "merge-request": "M4 4v8m0-8a1.5 1.5 0 1 0 0-.1m0 8a1.5 1.5 0 1 0 0-.1M12 4v3c0 3-5 1-5 5m5-8a1.5 1.5 0 1 0 0-.1",
  "pull-request": "M4 4v8m0-8a1.5 1.5 0 1 0 0-.1m0 8a1.5 1.5 0 1 0 0-.1M9 3h2a1 1 0 0 1 1 1v7m0 2a1.5 1.5 0 1 0 0-.1M9 1 7 3l2 2",
  pipeline: "M2 8h3m6 0h3M5 5h6v6H5ZM2 6v4m12-4v4",
  job: "M5 2h6v3H5ZM3 3h2m6 0h2v11H3V3Zm2 5h6m-6 3h4",
  commit: "M2 8h3m6 0h3M8 5a3 3 0 1 0 0 6 3 3 0 0 0 0-6Z",
  release: "m8 2 2 4 4 .5-3 3 1 4.5-4-2-4 2 1-4.5-3-3L6 6Z",
  tag: "M2 2h6l6 6-6 6-6-6ZM5 5h.1",
  branch: "M4 3v10m0-10a1.5 1.5 0 1 0 0-.1m0 10a1.5 1.5 0 1 0 0-.1M12 3v3c0 4-8 1-8 5m8-8a1.5 1.5 0 1 0 0-.1",
  compare: "M3 5h10m-3-3 3 3-3 3M13 11H3m3-3-3 3 3 3",
  discussion: "M2 2h12v9H7l-4 3v-3H2Z",
  milestone: "M3 14V2h10l-2 3 2 3H3",
  file: "M3 2h6l4 4v8H3ZM9 2v4h4",
  repository: "M3 2h10v12H3ZM3 11h10M6 2v9",
  artifact: "m2 4 6-2 6 2v8l-6 2-6-2ZM2 4l6 2 6-2M8 6v8",
  workflow: "M2 2h4v4H2Zm8 8h4v4h-4ZM4 6v6h6M10 2h4v4h-4ZM6 4h4",
};

/** Trusted decoration runs after DOMPurify, so source HTML cannot inject SVG or link metadata. */
export function decorateForgeLinks(root: HTMLElement, context: ForgeContext | null, shorthand = true): void {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const texts: Text[] = [];
  while (shorthand && walker.nextNode()) {
    const text = walker.currentNode as Text;
    if (!text.parentElement?.closest("a, code, pre, script, style, textarea, .md-literal") && text.data.includes("!")) texts.push(text);
  }
  for (const text of texts) {
    const matches = [...text.data.matchAll(/(?<![\w/!])!([1-9]\d*)\b/g)];
    if (!matches.length) continue;
    const fragment = document.createDocumentFragment();
    let offset = 0;
    for (const match of matches) {
      const href = mergeRequestUrl(match[1]!, context);
      if (!href) continue;
      fragment.append(text.data.slice(offset, match.index));
      const anchor = document.createElement("a");
      anchor.href = href;
      anchor.rel = "noopener noreferrer";
      anchor.textContent = match[0];
      fragment.append(anchor);
      offset = match.index + match[0].length;
    }
    if (offset) { fragment.append(text.data.slice(offset)); text.replaceWith(fragment); }
  }
  for (const anchor of root.querySelectorAll<HTMLAnchorElement>("a[href]")) {
    const href = anchor.getAttribute("href")!;
    const resource = forgeResource(href, context, anchor.getAttribute("data-tooltip") ?? "");
    if (!resource) continue;
    const label = RESOURCE_LABEL[resource.kind];
    if (anchor.textContent === href) anchor.textContent = resource.id || href;
    anchor.classList.add("forge-link", `forge-${resource.kind}`);
    anchor.setAttribute("data-tooltip", `${label} · ${resource.repository}`);
    const hasType = new RegExp(`^${label}(?:\\s|$)`, "i").test(anchor.textContent ?? "");
    anchor.setAttribute("aria-label", hasType ? anchor.textContent! : `${label}: ${anchor.textContent}`);
    const icon = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    icon.setAttribute("viewBox", "0 0 16 16");
    icon.setAttribute("aria-hidden", "true");
    const path = document.createElementNS(icon.namespaceURI, "path");
    path.setAttribute("d", FORGE_ICON_PATH[resource.kind]);
    icon.append(path);
    const kind = document.createElement("span");
    kind.className = "forge-link-kind";
    kind.textContent = label;
    anchor.prepend(icon);
    if (!hasType) icon.after(kind);
  }
}
