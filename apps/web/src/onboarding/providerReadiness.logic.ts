import type { ServerProvider } from "@noli/contracts";

// Antigravity reports a missing sign-in as a warning, so an error is a setup failure to name.
export function isProviderSetupFailure(
  provider: Pick<ServerProvider, "driver" | "status">,
): boolean {
  return provider.driver === "antigravity" && provider.status === "error";
}

export function getOnboardingProviderState(provider: ServerProvider | undefined) {
  if (provider === undefined) return "checking";
  if (!provider.enabled || provider.status === "disabled") return "disabled";
  if (!provider.installed && provider.status === "warning" && provider.auth.status === "unknown")
    return "checking";
  if (!provider.installed) return "install";
  if (provider.auth.status === "unauthenticated" && !isProviderSetupFailure(provider)) {
    return "signIn";
  }
  if (provider.status === "ready") return "ready";
  return "attention";
}

/**
 * The terminal sign-in command for Claude Code and Codex; other agents have none. The agent's
 * terminal puts the release Noli installed first on PATH.
 */
export function resolveOnboardingProviderLoginCommand(provider: ServerProvider): string | null {
  if (provider.driver === "claudeAgent") return "claude auth login";
  if (provider.driver === "codex") return "codex login";
  return null;
}
