import {
  FORGEJO_MACHINE_LOGIN,
  forgejoDefaultKey,
  forgeAuthority,
  type AccountId,
  type ProjectId,
  type OrchestrationProjectShell,
  type ServerSettings,
  type ServerSettingsError,
} from "@noli/contracts";

import { isSshRemoteUrl } from "@noli/shared/sourceControl";
import {
  checkoutScope,
  type CheckoutScope,
} from "@noli/source-control-core/server/IssueTrackerHost";
import type { ResolveCheckout } from "@noli/source-control-core/server/SourceControlHost";
import * as Effect from "effect/Effect";

export interface AccountTarget {
  readonly kind: string;
  readonly host?: string | undefined;
  readonly purpose?: "ssh" | "publish" | undefined;
  /** Undefined is unowned, null means the checkout could not be identified. */
  readonly projectId?: ProjectId | null | undefined;
}
export type AccountSelection =
  | { source: "blocked" }
  | { source: "none" }
  | { source: "machine" }
  | { source: "forge"; id: AccountId }
  | { source: "profile"; id: string };

export function makeAssignmentIndex() {
  const snapshots = new WeakMap<ServerSettings, ReturnType<typeof indexAssignments>>();
  return (settings: ServerSettings) => {
    let pins = snapshots.get(settings);
    if (!pins) {
      pins = indexAssignments(settings);
      snapshots.set(settings, pins);
    }
    return pins;
  };
}
function indexAssignments(settings: ServerSettings) {
  const hosts = new Set<string>();
  const projects = new Set<string>();
  for (const [project, override] of Object.entries(settings.projectSettingsOverrides)) {
    for (const host of Object.keys(override.forgeHostAccounts ?? {})) {
      hosts.add(forgeAuthority(host));
      projects.add(project);
    }
  }
  const local = new Set<string>();
  for (const key of Object.keys(settings.sourceControlProfileIds ?? {})) {
    const split = key.indexOf(":");
    if (split > 0 && !key.startsWith("forgejo@")) local.add(key.slice(0, split));
  }
  return {
    projects,
    local,
    hasForge: (host?: string) => (host ? hosts.has(host) : hosts.size > 0),
  };
}

function forgejoAuthority(settings: ServerSettings, id: string) {
  const profile = settings.sourceControlProfiles[id];
  if (profile?.kind !== "forgejo" || !profile.host || !URL.canParse(profile.host)) return undefined;
  const url = new URL(profile.host);
  return url.protocol === "https:" ? forgejoDefaultKey(url.host) : undefined;
}

export function forgejoDefault(
  settings: ServerSettings,
  host: string | undefined,
  purpose?: "ssh" | "publish",
) {
  const ids = settings.sourceControlProfileIds;
  let key = host ? forgejoDefaultKey(host) : undefined;
  if (!key || (purpose === "ssh" && !ids[key])) {
    const defaults = Object.keys(ids).filter((key) => key.startsWith("forgejo@"));
    if (!defaults.length) return undefined;
    // An unknown SSH name may alias a managed server. Only a project pin disambiguates it.
    if (purpose === "ssh" || defaults.length > 1) return null;
    key = defaults[0]!;
  }
  const id = ids[key];
  if (id === undefined) return undefined;
  return forgejoAuthority(settings, id) === key ? id : null;
}

// Existing settings can still name the default HTTPS port explicitly.
function forgeAccount(values: Readonly<Record<string, AccountId>> | undefined, host: string) {
  return values?.[host] ?? values?.[host + ":443"];
}
export function defaultForgeAccount(s: ServerSettings, host: string) {
  const authority = forgeAuthority(host);
  return (
    forgeAccount(s.localForgeHostAccounts, authority) ??
    forgeAccount(s.forgeHostAccounts, authority)
  );
}
function projectAccount(s: ServerSettings, project: ProjectId, host: string) {
  return forgeAccount(s.projectSettingsOverrides[project]?.forgeHostAccounts, forgeAuthority(host));
}
function projectProfile(s: ServerSettings, kind: string, project: ProjectId) {
  return s.sourceControlProfileIds?.[kind + ":" + project];
}

export function isManagedForge(kind: string) {
  return kind === "github" || kind === "gitlab" || kind === "forge";
}

/** Resolve identity before opening a vault, CLI home, or network connection. A missing
 * assigned credential can only fail, never trigger a second selection. */
export function resolveAccount(s: ServerSettings | null, target: AccountTarget): AccountSelection {
  const { kind, projectId, host, purpose } = target;
  if (!s || projectId === null) return { source: "blocked" };
  if (isManagedForge(kind)) {
    const authority = host && forgeAuthority(host);
    if (!authority || s.pausedForgeHosts[authority] || s.pausedForgeHosts[authority + ":443"])
      return { source: "blocked" };
    const id =
      (projectId ? projectAccount(s, projectId, authority) : undefined) ??
      defaultForgeAccount(s, authority);
    if (id !== undefined) return { source: "forge", id };
    return s.useOwnForgeLogin ? { source: "machine" } : { source: "none" };
  }
  const pin = projectId ? projectProfile(s, kind, projectId) : undefined;
  if (kind === "forgejo" && pin !== undefined) {
    if (pin === FORGEJO_MACHINE_LOGIN) return { source: "machine" };
    const authority = forgejoAuthority(s, pin);
    if (!authority || (host && purpose !== "ssh" && authority !== forgejoDefaultKey(host)))
      return { source: "blocked" };
  }
  const id =
    pin ??
    (kind === "forgejo" ? forgejoDefault(s, host, purpose) : s.sourceControlProfileIds?.[kind]);
  if (id === undefined) return { source: "machine" };
  if (id === null || s.sourceControlProfiles?.[id]?.kind !== kind) return { source: "blocked" };
  return { source: "profile", id };
}

export function scopeForHost(
  project: OrchestrationProjectShell,
  kind: string,
  host: string,
  refined?: string | null,
): CheckoutScope {
  const identity = project.repositoryIdentity;
  return kind === "forgejo" &&
    !refined &&
    identity &&
    !identity.webUrl &&
    isSshRemoteUrl(identity.locator.remoteUrl)
    ? { projectId: project.id, sshHost: host }
    : { projectId: project.id };
}

// Internal only. Wire keys identify projects, never vault accounts or profile ids.
export function checkoutReaderKey(
  settings: ServerSettings,
  host: string,
  kind: string,
  projectId: ProjectId,
  sshHost?: string,
) {
  const selection = resolveAccount(settings, {
    kind,
    host,
    projectId,
    purpose: sshHost ? "ssh" : undefined,
  });
  return JSON.stringify([
    kind,
    host,
    selection.source,
    "id" in selection ? selection.id : selection.source === "blocked" ? projectId : null,
  ]);
}

export function checkoutViewerKey(
  settings: ServerSettings,
  host: string,
  kind: string,
  project: ProjectId,
) {
  const pinned = isManagedForge(kind)
    ? projectAccount(settings, project, host)
    : projectProfile(settings, kind, project);
  return pinned ? host + " " + project : host;
}

export function remoteGroupingKey(
  s: ServerSettings,
  project: ProjectId,
  pins: ReturnType<typeof indexAssignments>,
) {
  return pins.projects.has(project) ? "project:" + project : projectProfile(s, "forgejo", project);
}

export function localProfileId(settings: ServerSettings | null, target: AccountTarget) {
  const selection = resolveAccount(settings, target);
  return selection.source === "profile"
    ? selection.id
    : selection.source === "machine"
      ? undefined
      : null;
}

type ProjectLookup = (cwd: string) => Effect.Effect<ProjectId | undefined | null>;
export function makeCheckoutResolver(
  read: Effect.Effect<ServerSettings, ServerSettingsError>,
  projects: { projectOf?: ProjectLookup; remoteProject?: ProjectLookup },
  epoch?: (kind: string) => number,
): ResolveCheckout {
  const pins = makeAssignmentIndex();
  return Effect.fn("SourceControl.resolveCheckout")(function* (kind, { cwd, host, purpose }) {
    const revision = epoch?.(kind) ?? 0;
    // A managed CLI can name a different host. Freeze the project here, then resolve
    // its assignment against the actual destination at the credential boundary.
    if (isManagedForge(kind)) {
      const projectId = projects.remoteProject ? yield* projects.remoteProject(cwd) : undefined;
      return { kind, host, projectId, id: undefined, revision };
    }
    const settings = yield* read.pipe(Effect.orElseSucceed(() => null));
    const projectId =
      settings && pins(settings).local.has(kind)
        ? projects.projectOf
          ? yield* projects.projectOf(cwd)
          : null
        : undefined;
    const scope = kind === "forgejo" ? yield* checkoutScope : undefined;
    const id = localProfileId(settings, {
      kind,
      host,
      projectId,
      purpose: purpose ?? (host && host === scope?.sshHost ? "ssh" : undefined),
    });
    return { kind, host, projectId, id, revision };
  });
}
