/**
 * The homes Noli owns for each harness (port plan §5.6), all under the server's `stateDir`.
 * Accounts of one driver share its home so any of them resumes any session; Codex keeps each
 * account's `auth.json` in a shadow home, and Antigravity a private profile per instance.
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

/** The directory holding one private Antigravity profile per instance. */
export const antigravityManagedProfiles = (path: Path.Path, stateDir: string) =>
  path.join(stateDir, "providers", "antigravity");
