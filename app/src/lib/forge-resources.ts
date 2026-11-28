import type { ForgeResourceHandle, ForgeResourceSnapshot } from "@melonsmasher/noli-contracts";
import { FORGE_RESOURCE_KINDS, resourceIdentifier, resourceLabel } from "@melonsmasher/noli-presentation/forge";
import { FORGE_ICON_PATH, type ForgeResourceKind as ChipKind } from "./forge-links";

const object = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);
const keys = (value: Record<string, unknown>, allowed: string[]) => Object.keys(value).every(key => allowed.includes(key));
const decimal = (value: unknown): value is string => typeof value === "string" && /^[1-9][0-9]{0,39}$/.test(value);
const opaque = (value: unknown): value is string => typeof value === "string" && value.length > 0 && value.length <= 2048 && !/[\u0000-\u001f\u007f-\u009f]/.test(value);

function isHandle(value: unknown): value is ForgeResourceHandle {
  if (!object(value) || !keys(value, ["origin", "account", "repository", "kind", "resource", "web_url"])) return false;
  if (typeof value.kind !== "string" || !Object.hasOwn(FORGE_RESOURCE_KINDS, value.kind)
    || typeof value.account !== "string" || !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(value.account)
    || typeof value.origin !== "string" || typeof value.web_url !== "string" || !object(value.repository) || !object(value.resource)) return false;
  const repository = value.repository, resource = value.resource;
  const github = repository.provider === "github";
  if (github) {
    if (!keys(repository, ["provider", "repository_id", "node_id"]) || !decimal(repository.repository_id) || !opaque(repository.node_id)) return false;
  } else if (repository.provider !== "gitlab" || !keys(repository, ["provider", "project_id"]) || !decimal(repository.project_id)) return false;
  const numbered = ["issue", "review", "milestone"].includes(value.kind);
  switch (resource.type) {
    case "github":
      if (!github || !keys(resource, ["type", "id", "node_id", "number"]) || !decimal(resource.id) || (resource.number != null && !decimal(resource.number))
        || (resource.node_id != null && !opaque(resource.node_id)) || ["tag", "review_thread", "project_item"].includes(value.kind)) return false;
      break;
    case "gitlab":
      if (github || !keys(resource, ["type", "id", "number"]) || !decimal(resource.id) || (resource.number != null && !decimal(resource.number))
        || ["tag", "review_thread", "release", "project_item"].includes(value.kind)) return false;
      break;
    case "github_node":
      if (!github || !keys(resource, ["type", "node_id"]) || !opaque(resource.node_id) || !["review_thread", "project_item"].includes(value.kind)) return false;
      break;
    case "gitlab_discussion":
      if (github || value.kind !== "review_thread" || !keys(resource, ["type", "discussion_id"]) || !opaque(resource.discussion_id)) return false;
      break;
    case "gitlab_release":
      if (github || value.kind !== "release" || !keys(resource, ["type", "tag_name"]) || !opaque(resource.tag_name)) return false;
      break;
    case "gitlab_board_item":
      if (github || value.kind !== "project_item" || !keys(resource, ["type", "board_id", "issue_id"]) || !decimal(resource.board_id) || !decimal(resource.issue_id)) return false;
      break;
    case "github_tag": case "gitlab_tag":
      if ((resource.type === "github_tag") !== github || value.kind !== "tag" || !keys(resource, ["type", "name"]) || !opaque(resource.name)) return false;
      break;
    default: return false;
  }
  if (numbered && !decimal(resource.number)) return false;
  if (value.kind === "repository" && resource.id !== (github ? repository.repository_id : repository.project_id)) return false;
  if (value.kind === "repository" && github && resource.node_id != null && resource.node_id !== repository.node_id) return false;
  try {
    const origin = new URL(value.origin), destination = new URL(value.web_url);
    const safe = (url: URL) => (url.protocol === "https:" || (url.protocol === "http:" && (/^127(?:\.[0-9]+){3}$/.test(url.hostname) || url.hostname === "[::1]")))
      && !url.username && !url.password && !url.search;
    const prefix = origin.pathname.replace(/\/+$/, "");
    if (!safe(origin) || origin.hash || origin.href.replace(/\/+$/, "") !== value.origin || !safe(destination)
      || destination.href !== value.web_url || origin.origin !== destination.origin
      || !(destination.pathname === prefix || destination.pathname.startsWith(`${prefix}/`))) return false;
  } catch { return false; }
  return true;
}

/** Decoding is not authorization. Every action revalidates the owning thread and actor server-side. */
export function decodeForgeResource(href: string): ForgeResourceHandle | null {
  if (href.length > 64 * 1024) return null;
  try {
    const uri = new URL(href);
    if (uri.protocol !== "noli-forge:" || uri.host || uri.pathname !== "resource" || uri.hash || uri.searchParams.size !== 1) return null;
    const payload = uri.searchParams.get("handle");
    if (!payload || payload.length > 16 * 1024) return null;
    const value: unknown = JSON.parse(payload);
    return isHandle(value) ? value : null;
  } catch { return null; }
}

export interface ForgeResourceSelection { handle: ForgeResourceHandle; machineId: string; threadId: string }
type ThreadOwner = { machineId: string; id: string } | null | undefined;

/** Capture the clicked conversation. Selection changes must not retarget a pending read. */
export function selectForgeResource(href: string, owner: ThreadOwner): ForgeResourceSelection | null {
  const handle = decodeForgeResource(href);
  return handle && owner ? { handle, machineId: owner.machineId, threadId: owner.id } : null;
}

export function isForgeResourceOwner(owner: ThreadOwner, machineId: string, threadId: string): boolean {
  return owner?.machineId === machineId && owner.id === threadId;
}

const CHIP_KIND: Readonly<Record<Exclude<ForgeResourceHandle["kind"], "review">, ChipKind>> = {
  repository: "repository", issue: "issue", work_item: "issue", comment: "discussion", review_thread: "discussion", pipeline: "pipeline",
  job: "job", release: "release", tag: "tag", milestone: "milestone", label: "tag", project_item: "issue",
};
/** A handle's chip kind and icon, the same as a Markdown web link to that resource. */
export function forgeChip(handle: ForgeResourceHandle): { kind: ChipKind; icon: string } {
  const kind = handle.kind === "review" ? (handle.repository.provider === "github" ? "pull-request" : "merge-request") : CHIP_KIND[handle.kind];
  return { kind, icon: FORGE_ICON_PATH[kind] };
}

/** Ordinary Markdown web links remain destination-only; this decorates only explicit handles. */
export function decorateForgeResources(root: HTMLElement): void {
  for (const anchor of root.querySelectorAll<HTMLAnchorElement>('a[href^="noli-forge:"]')) {
    const handle = decodeForgeResource(anchor.getAttribute("href")!);
    if (!handle) continue;
    const label = resourceLabel(handle);
    const chip = forgeChip(handle);
    anchor.classList.add("forge-link", `forge-${chip.kind}`);
    anchor.setAttribute("data-tooltip", `${label}: ${handle.origin}`);
    if (anchor.textContent === anchor.getAttribute("href")) anchor.textContent = resourceIdentifier(handle);
    anchor.setAttribute("aria-label", `${label}: ${anchor.textContent}`);
    const icon = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    icon.setAttribute("viewBox", "0 0 16 16"); icon.setAttribute("aria-hidden", "true");
    const path = document.createElementNS(icon.namespaceURI, "path");
    path.setAttribute("d", chip.icon);
    icon.append(path); anchor.prepend(icon);
    if (!(anchor.textContent ?? "").startsWith(label)) {
      const kind = document.createElement("span"); kind.className = "forge-link-kind"; kind.textContent = label; icon.after(kind);
    }
  }
}

export function freshnessText(snapshot: ForgeResourceSnapshot): string {
  const fetched = new Date(snapshot.fetched_ms).toLocaleString();
  const checked = new Date(snapshot.freshness.checked_ms).toLocaleString();
  return snapshot.freshness.state === "stale" ? `Stale. Fetched ${fetched}. Checked ${checked}.`
    : `Checked ${checked}. Fetched ${fetched}.`;
}
