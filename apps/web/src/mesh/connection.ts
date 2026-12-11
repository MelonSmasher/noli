import type { ConnectionTarget } from "@t3tools/client-runtime/connection";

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
