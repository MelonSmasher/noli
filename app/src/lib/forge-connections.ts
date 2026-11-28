import { clientCall } from "./api";
import type { ForgeKind, ForgeOrigin, ForgeProjectConnection } from "@melonsmasher/noli-contracts";

/**
 * Connects every project whose Git remote names a configured GitHub or GitLab
 * deployment, then reports each project. `refresh` re-checks projects that
 * were checked recently; otherwise unchanged projects return their last result.
 */
export async function readProjectConnections(machineId: string, refresh: boolean): Promise<ForgeProjectConnection[]> {
  const { result } = await clientCall(machineId, { command: "forge", request: { op: "project_connections", refresh } });
  if (result.op !== "project_connections") throw new Error("This machine did not report its project connections.");
  return result.result;
}

/**
 * The canonical web base for a deployment address such as `git.example.com`,
 * `https://git.example.com/` or a path-prefixed deployment like
 * `https://example.com/gitlab`. An explicit path prefix is kept, as Noli's
 * origin matching supports it. Returns null for input that cannot name an
 * HTTP(S) deployment (credentials, queries and fragments are rejected).
 */
export function deploymentBase(input: string): string | null {
  const text = input.trim();
  if (!text || /\s/.test(text)) return null;
  try {
    const url = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(text) ? text : `https://${text}`);
    if ((url.protocol !== "https:" && url.protocol !== "http:") || url.username || url.password || url.search || url.hash
      || !url.hostname.includes(".") && url.hostname !== "localhost") return null;
    return `${url.protocol}//${url.host}${url.pathname.replace(/\/+$/, "")}`;
  } catch { return null; }
}

/** The same API endpoints Noli derives for a new deployment (`noli_forge::origins::default_origin`). */
export function deploymentOrigin(provider: ForgeKind, webBase: string, previous: ForgeOrigin | null = null): ForgeOrigin {
  const github = provider === "github";
  const rest = github ? webBase === "https://github.com" ? "https://api.github.com" : `${webBase}/api/v3` : `${webBase}/api/v4`;
  const graphql = github && webBase === "https://github.com" ? "https://api.github.com/graphql" : `${webBase}/api/graphql`;
  return { id: webBase, provider, web_base: webBase, rest_base: rest, graphql_base: graphql, artifact_registry_base: github ? null : previous?.artifact_registry_base ?? null, ca_policy: previous?.ca_policy ?? null, revision: (previous?.revision ?? 0) + 1 };
}

/** Display host for a deployment base: `https://git.example.com` → `git.example.com`. */
export function deploymentHost(webBase: string): string {
  try { return new URL(webBase).host; } catch { return webBase; }
}

export interface ForgeAccessLink { label: string; url: string }

/** Display name of a GitHub App from its install page: `…/apps/noli-tasks/installations/new` → `Noli Tasks`. */
export function githubAppName(installUrl: string): string {
  const slug = installUrl.match(/\/apps\/([A-Za-z0-9-]+)\/installations\/new$/)?.[1];
  return slug ? slug.split("-").filter(Boolean).map(word => word[0]!.toUpperCase() + word.slice(1)).join(" ") : "the GitHub App";
}

/**
 * Splits a server explanation into text and the GitHub App install and
 * installation-settings links it ends with. Only links on this deployment's
 * web origin with exactly those routes become actions; anything else stays text.
 */
export function forgeAccessLinks(message: string, webBase: string | null | undefined): { text: string; links: ForgeAccessLink[] } {
  let base: URL;
  try { base = new URL(webBase ?? ""); } catch { return { text: message, links: [] }; }
  const prefix = base.pathname.replace(/\/+$/, "");
  const links: ForgeAccessLink[] = [];
  const text = message.replace(/\s*https:\/\/\S+/g, match => {
    const href = match.trim().replace(/[.,;:)]+$/, "");
    let url: URL;
    try { url = new URL(href); } catch { return match; }
    if (url.origin !== base.origin || url.username || url.password || url.search || url.hash || !url.pathname.startsWith(`${prefix}/`)) return match;
    const path = url.pathname.slice(prefix.length);
    if (/^\/apps\/[A-Za-z0-9-]+\/installations\/new$/.test(path)) links.push({ label: `Install ${githubAppName(url.href)} on GitHub`, url: url.href });
    else if (/^\/settings\/installations\/\d+$/.test(path)) links.push({ label: "Configure repository access", url: url.href });
    else {
      const organization = path.match(/^\/organizations\/([A-Za-z0-9-]+)\/settings\/installations\/\d+$/)?.[1];
      if (!organization) return match;
      links.push({ label: `Configure repository access for ${organization}`, url: url.href });
    }
    return "";
  }).trim();
  return { text, links };
}
