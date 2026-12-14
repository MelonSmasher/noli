import { type EnvironmentPresentation } from "@noli/client-runtime/connection";
import {
  type MeshControllerPresence,
  type MeshDeviceRole,
  type MeshPresence,
  type MeshStatus,
  resolveEnvironmentMachineKind,
} from "@noli/contracts";
import { useGT, useMessages } from "gt-react";

import {
  ENVIRONMENT_MACHINE_KIND_LABELS,
  EnvironmentMachineIcon,
} from "../components/EnvironmentMachineIcon";
import { RelativeTime } from "../components/RelativeTime";
import { Badge } from "../components/ui/badge";
import { meshLastSeen, type MeshServerState, meshServerState } from "./presence.logic";

/** A paired server's hardware kind, from the descriptor it served this machine. */
export function MeshServerMachineIcon({
  environment,
}: {
  readonly environment: EnvironmentPresentation | undefined;
}) {
  const resolve = useMessages();
  const kind = resolveEnvironmentMachineKind(environment?.serverConfig ?? null);
  return (
    <EnvironmentMachineIcon
      kind={kind}
      role="img"
      aria-label={resolve(ENVIRONMENT_MACHINE_KIND_LABELS[kind])}
      className="size-3.5 shrink-0 text-muted-foreground"
    />
  );
}

function MeshServerStateText({ state }: { readonly state: MeshServerState }) {
  const gt = useGT();
  switch (state) {
    case "online":
      return gt`Online.`;
    case "mesh_off":
      return gt`Offline. Noli Mesh is off on this machine.`;
    case "not_answering":
      return gt`Offline. It is not answering on the tailnet.`;
    case "needs_update":
      return gt`Offline. One of the two machines needs an update.`;
    case "not_discovered":
      return gt`Not in the latest discovery.`;
    case "connecting":
      return gt`Connecting…`;
  }
}

/** Whether a paired server is online and, when it is not, the one reason why. */
export function MeshServerPresenceText({
  status,
  presence,
  instanceId,
  environment,
}: {
  readonly status: MeshStatus;
  readonly presence: MeshPresence | null;
  readonly instanceId: string;
  readonly environment: EnvironmentPresentation | undefined;
}) {
  const gt = useGT();
  const state = meshServerState(
    status,
    presence,
    instanceId,
    environment?.connection.phase ?? null,
  );
  const lastReachedMs =
    presence?.servers.find((server) => server.instanceId === instanceId)?.lastReachedMs ?? null;
  return (
    <>
      <MeshServerStateText state={state} />
      {state === "online" || lastReachedMs === null ? null : (
        <>
          {" "}
          {gt`Last answered`} <RelativeTime timestamp={new Date(lastReachedMs).toISOString()} />
        </>
      )}
    </>
  );
}

function MeshRoleChip({ role }: { readonly role: MeshDeviceRole }) {
  const gt = useGT();
  const label =
    role === "server_capable"
      ? gt({ context: "Mesh device role: runs a Noli server" })`Server`
      : role === "client_only"
        ? gt({ context: "Mesh device role: controls servers and runs none" })`Controller only`
        : gt({ context: "Mesh device role: not yet known" })`Client`;
  return (
    <Badge variant="outline" size="sm">
      {label}
    </Badge>
  );
}

/** A controller's role, when it was last here, and the app it named. */
export function MeshControllerPresenceText({
  device,
}: {
  readonly device: MeshControllerPresence;
}) {
  const gt = useGT();
  const seen = meshLastSeen(device);
  return (
    <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
      <MeshRoleChip role={device.role} />
      <span>
        {seen._tag === "connected" ? (
          gt`Connected now`
        ) : seen._tag === "never" ? (
          gt`Not connected since pairing`
        ) : (
          <>
            {gt`Last seen`} <RelativeTime timestamp={new Date(seen.atMs).toISOString()} />
          </>
        )}
      </span>
      {device.app === null ? null : <span>{device.app}</span>}
    </span>
  );
}
