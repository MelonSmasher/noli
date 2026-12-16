import type { MeshOpenTerminalInput } from "@noli/contracts";
import { TerminalIcon } from "lucide-react";
import { T } from "gt-react";

import { MenuItem, MenuItemLabel } from "~/components/ui/menu";
import type { RemoteOpenState } from "~/remoteOpen";

import { openTerminalOverMesh } from "./editor";

/**
 * "Terminal" in the open-in menu of a workspace on a paired machine: a terminal on this machine
 * with a login shell in that folder there. Nothing for any other workspace.
 */
export function MeshTerminalMenuItem({
  remote,
  path,
  density,
  disabled,
  open = openTerminalOverMesh,
}: {
  readonly remote: RemoteOpenState;
  readonly path: string | null;
  readonly density: "default" | "touch";
  readonly disabled: boolean;
  /** Tests pass their own; the app opens through this machine's server. */
  readonly open?: (input: MeshOpenTerminalInput) => Promise<boolean>;
}) {
  if (remote.mode !== "mesh-ssh") return null;
  return (
    <MenuItem
      density={density}
      disabled={disabled || path === null}
      onClick={() => {
        if (path !== null) void open({ instanceId: remote.instanceId, path });
      }}
    >
      <TerminalIcon aria-hidden="true" className="text-muted-foreground" />
      <MenuItemLabel>
        <T>Terminal</T>
      </MenuItemLabel>
    </MenuItem>
  );
}
