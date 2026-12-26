import type { ManagedCliTool } from "@noli/source-control-core/server/ManagedCli";

/**
 * Update checks, telemetry, prompts and helper downloads off. Each switch is documented in the
 * pinned client: gh 2.107 `gh help environment`, glab 1.138 `glab config --help`.
 */
export const CLIENT_SWITCHES: Record<ManagedCliTool, Readonly<Record<string, string>>> = {
  gh: {
    GH_NO_UPDATE_NOTIFIER: "1",
    GH_NO_EXTENSION_UPDATE_NOTIFIER: "1",
    GH_TELEMETRY: "0",
    GH_PROMPT_DISABLED: "1",
  },
  glab: {
    GLAB_CHECK_UPDATE: "false",
    GLAB_SEND_TELEMETRY: "false",
    GLAB_SHOW_WHATS_NEW: "false",
    GLAB_NOTIFY_SKILL_UPDATES: "false",
    GLAB_NO_PROMPT: "true",
    GLAB_NO_MINDER_PROMPT: "true",
    GLAB_DUO_CLI_AUTO_DOWNLOAD: "false",
    GLAB_DUO_CLI_AUTO_RUN: "false",
    GLAB_ORBIT_CLI_AUTO_DOWNLOAD: "false",
    GLAB_ORBIT_CLI_AUTO_RUN: "false",
    GLAB_MINDER_CLI_AUTO_DOWNLOAD: "false",
    GLAB_MINDER_CLI_AUTO_RUN: "false",
  },
};

/** The variables a managed client runs with in a session; its keyring would be the owner's. */
export const managedClientSwitches = (tool: ManagedCliTool): Readonly<Record<string, string>> => ({
  ...CLIENT_SWITCHES[tool],
  ...(tool === "glab" ? { GLAB_USE_KEYRING: "false" } : {}),
});
