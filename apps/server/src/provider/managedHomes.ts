/**
 * The homes Noli owns for each harness (port plan §5.6), all under the server's `stateDir`.
 * Accounts of one driver share its home so any of them resumes any session; Codex keeps each
 * account's `auth.json` in a shadow home, Antigravity a private profile per instance, and
 * OpenCode, whose accounts are pinned to their own endpoints, a private home per instance.
 */
import type { ProviderInstanceId } from "@noli/contracts";
import type * as Path from "effect/Path";

/** `CLAUDE_CONFIG_DIR` for every Claude instance. */
export const claudeManagedHome = (path: Path.Path, stateDir: string) =>
  path.join(stateDir, "providers", "claude", "home");

/** The Codex home every instance shares: sessions, config and state. */
export const codexManagedSharedHome = (path: Path.Path, stateDir: string) =>
  path.join(stateDir, "providers", "codex", "home");

/** One Codex instance's `CODEX_HOME`: its own `auth.json`, the rest linked to the shared home. */
export const codexManagedShadowHome = (
  path: Path.Path,
  stateDir: string,
  instanceId: ProviderInstanceId,
) => path.join(stateDir, "providers", "codex", "instances", instanceId);

/** Where each Codex ChatGPT login runs, in a scratch home removed once the vault has its sign-in. */
export const codexSignInHomes = (path: Path.Path, stateDir: string) =>
  path.join(stateDir, "providers", "codex", "sign-in");

/** A Codex account's private refresh profile; only the refresher uses it, and only while it runs. */
export const codexRefreshProfile = (path: Path.Path, stateDir: string, accountId: string) =>
  path.join(stateDir, "providers", "codex", "refresh", accountId);

/** The directory holding one private Antigravity profile per instance. */
export const antigravityManagedProfiles = (path: Path.Path, stateDir: string) =>
  path.join(stateDir, "providers", "antigravity");

/** One OpenCode instance's private home and XDG folders. */
export interface OpenCodeManagedHome {
  readonly home: string;
  readonly config: string;
  readonly data: string;
  readonly state: string;
  readonly cache: string;
}

/** The directory holding one private OpenCode home per instance. */
export const opencodeManagedHomes = (path: Path.Path, stateDir: string) =>
  path.join(stateDir, "providers", "opencode");

/** One OpenCode instance's home; instances share nothing (D11). */
export const opencodeManagedHome = (
  path: Path.Path,
  stateDir: string,
  instanceId: ProviderInstanceId,
): OpenCodeManagedHome => {
  const root = path.join(opencodeManagedHomes(path, stateDir), instanceId);
  return {
    home: path.join(root, "home"),
    config: path.join(root, "config"),
    data: path.join(root, "data"),
    state: path.join(root, "state"),
    cache: path.join(root, "cache"),
  };
};
