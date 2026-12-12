import type { ConnectionTarget } from "@noli/client-runtime/connection";

const MESH_CONNECTION_ID_PREFIX = "mesh:";

export function meshConnectionId(instanceId: string): string {
  return `${MESH_CONNECTION_ID_PREFIX}${instanceId}`;
}

/** A paired server reached through this machine's Mesh helper. */
export function isMeshConnectionTarget(target: ConnectionTarget): boolean {
  return (
    target._tag === "BearerConnectionTarget" &&
    target.connectionId.startsWith(MESH_CONNECTION_ID_PREFIX)
  );
}

/** The paired server a Mesh connection reaches, or null for any other connection. */
export function meshInstanceId(target: ConnectionTarget): string | null {
  return target._tag === "BearerConnectionTarget" &&
    target.connectionId.startsWith(MESH_CONNECTION_ID_PREFIX)
    ? target.connectionId.slice(MESH_CONNECTION_ID_PREFIX.length)
    : null;
}
