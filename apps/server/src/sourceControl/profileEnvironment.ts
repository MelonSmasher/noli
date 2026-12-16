import {
  FORGEJO_MACHINE_LOGIN,
  canonicalForgeHosts,
  forgejoDefaultKey,
  SourceControlProfileId,
  type ServerSettings,
  type ProjectId,
  type AccountId,
  type ServerSettingsPatch,
  type SourceControlProfileKind,
} from "@noli/contracts";

import { hostSecretReferences } from "./sourceControlHostSecrets.ts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Stream from "effect/Stream";
import type { ServerSettingsService } from "../serverSettings.ts";
import * as Schema from "effect/Schema";
import type * as Path from "effect/Path";

import { checkoutScope } from "@noli/source-control-core/server/IssueTrackerHost";
export { checkoutScope };
export const checkoutProject = Effect.map(checkoutScope, (scope) => scope?.projectId);
// A publish confirmation also freezes the absence of a project for a new repository.
export const repositoryOwner = Context.Reference<{ id: ProjectId | undefined } | undefined>(
  "noli/sourceControl/repositoryOwner",
  { defaultValue: () => undefined },
);
export const writeProvider = Context.Reference<string | undefined>(
  "noli/sourceControl/writeProvider",
  { defaultValue: () => undefined },
);
export const writeRevision = Context.Reference<number | undefined>(
  "noli/sourceControl/writeRevision",
  { defaultValue: () => undefined },
);

const validId = Schema.is(SourceControlProfileId);
export function profileHome(path: Path.Path, stateDir: string, id: string) {
  if (!validId(id)) return undefined;
  return path.join(stateDir, "source-control-profiles", id);
}

export function cliKind(command: string, operation: string): SourceControlProfileKind | undefined {
  if (command === "cafe") return "gitcafe";
  if (command === "src") return "tanstack-source";
  if (command === "origin") return "cursor-origin";
  if (command === "fj" || command === "gt") return "forgejo";
  if (command === "az" || operation.startsWith("AzureDevOpsCli.execute")) return "azure-devops";
  return undefined;
}

export function azureExtensionDirectory(path: Path.Path, env: NodeJS.ProcessEnv, home: string) {
  return (
    env.AZURE_EXTENSION_DIR ||
    path.join(env.AZURE_CONFIG_DIR || path.join(home, ".azure"), "cliextensions")
  );
}
export function profileEnvironment(
  path: Path.Path,
  home: string,
  kind: SourceControlProfileKind,
  azureExtensions?: string,
) {
  const env: Record<string, string> = {
    HOME: home,
    USERPROFILE: home,
    APPDATA: path.join(home, "roaming"),
    LOCALAPPDATA: path.join(home, "local"),
    XDG_CONFIG_HOME: path.join(home, "config"),
    XDG_DATA_HOME: path.join(home, "data"),
    XDG_CACHE_HOME: path.join(home, "cache"),
    XDG_STATE_HOME: path.join(home, "state"),
  };
  if (kind === "gitcafe") Object.assign(env, { CAFE_TOKEN: "", CAFE_HOST: "git.cafe" });
  if (kind === "tanstack-source")
    Object.assign(env, { SRC_TOKEN: "", SRC_HOST: "source.tanstack.com" });
  if (kind === "azure-devops")
    Object.assign(env, {
      ...(azureExtensions ? { AZURE_EXTENSION_DIR: azureExtensions } : {}),
      AZURE_CONFIG_DIR: path.join(home, "azure"),
      AZURE_DEVOPS_EXT_PAT: "",
    });
  if (kind === "forgejo")
    Object.assign(env, { GITEA_TOKEN: "", FORGEJO_TOKEN: "", GT_TOKEN: "", FJ_TOKEN: "" });
  if (kind === "cursor-origin") Object.assign(env, { CURSOR_API_KEY: "", ORIGIN_TOKEN: "" });
  return env;
}

/** Resolve only the current provider. Its saved machine credentials remain intact when switching back. */
export function profileSettings(
  settings: ServerSettings,
  kind: string,
  id: string | undefined | null,
): ServerSettings | undefined {
  if (id === undefined) return settings;
  if (id === null || !validId(id)) return undefined;
  const profile = settings.sourceControlProfiles[id];
  if (!profile || profile.kind !== kind) return undefined;
  if (kind !== "gitcafe" && kind !== "bitbucket" && kind !== "tanstack-source") return settings;
  if (
    kind === "bitbucket" &&
    (profile.cliLogin || (profile.email !== undefined && !/^[!-~]+@[!-~]+$/.test(profile.email)))
  )
    return undefined;
  const token = profile.token;
  if (!profile.cliLogin && (!token || !/^[!-~]+$/.test(token))) return undefined;
  const fields =
    kind === "gitcafe"
      ? token
        ? { token }
        : {}
      : kind === "bitbucket"
        ? profile.email
          ? { email: profile.email, apiToken: token }
          : { accessToken: token }
        : {
            ...settings.sourceControlHosts[kind],
            tokens: token ? { "source.tanstack.com": token } : {},
          };
  return {
    ...settings,
    sourceControlProfileIds: { ...settings.sourceControlProfileIds, [kind]: id },
    sourceControlHosts: { ...settings.sourceControlHosts, [kind]: fields },
  };
}

export function validProfileBindings(
  next: ServerSettings,
  current: ServerSettings,
  redacted: string,
  patch: ServerSettingsPatch,
) {
  // Keep existing assignments blocked after deletion. A stale edit must not resurrect
  // a removed profile and silently take ownership of those assignments.
  for (const [kind, id] of Object.entries(next.sourceControlProfileIds)) {
    if (
      !Object.hasOwn(patch.sourceControlProfileIds ?? {}, kind) &&
      !Object.hasOwn(patch.sourceControlProfiles ?? {}, id)
    )
      continue;
    if (id === FORGEJO_MACHINE_LOGIN && /^forgejo:.+$/.test(kind)) continue;
    const profile = next.sourceControlProfiles[id];
    if (current.sourceControlProfileIds[kind] === id) {
      if (!profile && patch.sourceControlProfiles?.[id] === null) continue;
      if (!current.sourceControlProfiles[id]) return false;
    }
    if (!validId(id) || !profile || kind === "forgejo") return false;
    if (kind.startsWith("forgejo@")) {
      if (
        profile.kind !== "forgejo" ||
        !profile.host ||
        !URL.canParse(profile.host) ||
        forgejoDefaultKey(new URL(profile.host).host) !== kind
      )
        return false;
    } else if (profile.kind !== kind.split(":")[0]) return false;
  }
  for (const id of Object.keys(patch.sourceControlProfiles ?? {})) {
    const profile = next.sourceControlProfiles[id];
    if (!profile) continue;
    const old = current.sourceControlProfiles[id];
    if (
      !validId(id) ||
      !profile.label.trim() ||
      (old &&
        (old.kind !== profile.kind ||
          old.cliLogin !== profile.cliLogin ||
          old.host !== profile.host ||
          old.forgeClient !== profile.forgeClient))
    )
      return false;
    if (
      profile.kind === "forgejo" &&
      (!profile.forgeClient ||
        !profile.host ||
        !/^https:\/\/[a-zA-Z0-9.-]+(?::[0-9]+)?(?:\/[a-zA-Z0-9._-]+)*\/?$/.test(profile.host) ||
        !URL.canParse(profile.host) ||
        (profile.forgeClient === "fj" && new URL(profile.host).pathname !== "/"))
    )
      return false;
    if (profile.kind !== "forgejo" && (profile.host || profile.forgeClient)) return false;
    if (profile.email && (profile.kind !== "bitbucket" || !/^[!-~]+@[!-~]+$/.test(profile.email)))
      return false;
    if (profile.cliLogin) {
      if (
        (profile.kind !== "gitcafe" && profile.kind !== "tanstack-source") ||
        profile.token !== undefined
      )
        return false;
      continue;
    }
    if (
      profile.kind === "gitcafe" ||
      profile.kind === "bitbucket" ||
      profile.kind === "tanstack-source"
    ) {
      if (
        !profile.token ||
        (profile.token === redacted
          ? !old?.token || old.email !== profile.email
          : !/^[!-~]+$/.test(profile.token))
      )
        return false;
    } else if (profile.token !== undefined) return false;
  }
  return true;
}

// Keep the shared assignment blocked on peers until explicitly cleared. A local copy
// preserves the selection here even if a peer later clears the shared assignment.
export function forgeScopePatch(
  current: ServerSettings,
  localIds: ReadonlySet<AccountId>,
): ServerSettingsPatch | undefined {
  const local: Record<string, AccountId> = {};
  const existing = canonicalForgeHosts(current.localForgeHostAccounts);
  for (const [host, id] of Object.entries(canonicalForgeHosts(current.forgeHostAccounts))) {
    if (localIds.has(id) && !existing[host]) local[host] = id;
  }
  return Object.keys(local).length ? { localForgeHostAccounts: local } : undefined;
}

export function credentialFields(s: ServerSettings) {
  const fields = new Map<string, unknown[]>();
  fields.set("forge", [
    s.forgeHostAccounts,
    s.localForgeHostAccounts,
    s.pausedForgeHosts,
    s.useOwnForgeLogin,
    Object.entries(s.projectSettingsOverrides)
      .filter(([, p]) => p.forgeHostAccounts)
      .map(([id, p]) => [id, p.forgeHostAccounts]),
  ]);
  for (const [kind, host] of Object.entries(s.sourceControlHosts ?? {})) {
    fields.set(kind, [
      host,
      hostSecretReferences(kind, host).map((ref) => s.secretProviders[ref.provider]),
    ]);
  }
  for (const [key, id] of Object.entries(s.sourceControlProfileIds ?? {})) {
    const kind = key.startsWith("forgejo@") ? "forgejo" : key.split(":")[0]!;
    const p = s.sourceControlProfiles[id];
    const list = fields.get(kind) ?? [];
    list.push([key, id, p?.kind, p?.cliLogin, p?.host, p?.forgeClient, p?.email, p?.token]);
    fields.set(kind, list);
  }
  return fields;
}
export const watchCredentialChanges = Effect.fn("SourceControl.watchCredentialChanges")(function* (
  service: ServerSettingsService["Service"],
  reset: Effect.Effect<void>,
  kind?: string,
) {
  const { subscribeChanges, credentialEpoch } = yield* service.credentialState;
  const changes = yield* subscribeChanges;
  let revision = credentialEpoch(kind);
  yield* changes.pipe(
    Stream.runForEach(() => {
      const next = credentialEpoch(kind);
      if (revision === next) return Effect.void;
      revision = next;
      return reset;
    }),
    Effect.forkScoped,
  );
});
