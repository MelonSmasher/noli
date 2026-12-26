import { type EnvironmentPresentation } from "@noli/client-runtime/connection";
import {
  type EnvironmentMachineKind,
  type MeshControllerPresence,
  type MeshDeviceRole,
  type MeshPresence,
  type MeshStatus,
  resolveEnvironmentMachineKind,
} from "@noli/contracts";
import { msg, useGT, useMessages } from "gt-react";
import { SmartphoneIcon, type LucideProps } from "lucide-react";

import {
  ENVIRONMENT_MACHINE_KIND_LABELS,
  EnvironmentMachineIcon,
} from "../components/EnvironmentMachineIcon";
import { RelativeTime } from "../components/RelativeTime";
import { Badge } from "../components/ui/badge";
import { meshLastSeen, type MeshServerState, meshServerState } from "./presence.logic";

/** A paired device: a machine by the hardware its server reports, or a phone. */
export type MeshDeviceKind = EnvironmentMachineKind | "phone";

const PHONE_LABEL = msg({ context: "kind of paired device" })`Phone`;

/**
 * The icon every surface shows for a paired device, always the one it shows for itself: a server
 * this machine uses by its descriptor, like its environment everywhere else; a device that only
 * uses this one by what its session request named, or a phone by the app's own word.
 */
export function meshDeviceKind(
  status: Pick<MeshStatus, "servers">,
  environment: EnvironmentPresentation | undefined,
  id: string,
  controller: Pick<MeshControllerPresence, "kind" | "machine"> | undefined,
): MeshDeviceKind {
  return status.servers.some((server) => server.instanceId === id)
    ? resolveEnvironmentMachineKind(environment?.serverConfig ?? null)
    : meshControllerDeviceKind(controller);
}

function meshControllerDeviceKind(
  controller: Pick<MeshControllerPresence, "kind" | "machine"> | undefined,
): MeshDeviceKind {
  if (controller?.kind === "mobile") return "phone";
  // An older controller names no icon; it runs the desktop app.
  return controller?.machine ?? "desktop";
}

export function meshDeviceKindLabel(kind: MeshDeviceKind) {
  return kind === "phone" ? PHONE_LABEL : ENVIRONMENT_MACHINE_KIND_LABELS[kind];
}

export function MeshDeviceIcon({
  kind,
  ...props
}: LucideProps & { readonly kind: MeshDeviceKind }) {
  return kind === "phone" ? (
    <SmartphoneIcon {...props} />
  ) : (
    <EnvironmentMachineIcon kind={kind} {...props} />
  );
}

function LabeledMeshDeviceIcon({ kind }: { readonly kind: MeshDeviceKind }) {
  const resolve = useMessages();
  return (
    <MeshDeviceIcon
      kind={kind}
      role="img"
      aria-label={resolve(meshDeviceKindLabel(kind))}
      className="size-3.5 shrink-0 text-muted-foreground"
    />
  );
}

/** A paired server's hardware kind, from the descriptor it served this machine. */
export function MeshServerMachineIcon({
  environment,
}: {
  readonly environment: EnvironmentPresentation | undefined;
}) {
  return (
    <LabeledMeshDeviceIcon
      kind={resolveEnvironmentMachineKind(environment?.serverConfig ?? null)}
    />
  );
}

/** A controller that is not also a paired server: the icon it named, or a phone. */
export function MeshControllerDeviceIcon({ device }: { readonly device: MeshControllerPresence }) {
  return <LabeledMeshDeviceIcon kind={meshControllerDeviceKind(device)} />;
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
