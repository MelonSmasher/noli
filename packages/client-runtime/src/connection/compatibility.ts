import { msg } from "gt-i18n";
import { translatableDetail } from "../errors/translatable.ts";
import {
  CLIENT_CAPABILITIES_QUERY_PARAM,
  DOCKER_APPROVAL_ASKS_CAPABILITY,
  DOCKER_APPROVALS_CAPABILITY,
  HTTP_USAGE_LIMIT_SOURCES_CAPABILITY,
  ORCHESTRATION_PROTOCOL_QUERY_PARAM,
  ORCHESTRATION_PROTOCOL_VERSION,
  SETTINGS_SECRET_REFERENCES_CAPABILITY,
  type ExecutionEnvironmentDescriptor,
  type MeshUpdateRequired,
} from "@noli/contracts";

import { ConnectionBlockedError, type ConnectionVersionSkew } from "./model.ts";

function versionSkewError(skew: ConnectionVersionSkew): ConnectionBlockedError {
  const host = skew.serverLabel;
  const version = skew.serverVersion;
  return new ConnectionBlockedError({
    reason: "unsupported",
    ...translatableDetail(
      skew.behind === "client"
        ? msg`This app is older than ${{ host }}. Update this app to connect.`
        : msg`${{ host }} runs an older Noli (${{ version }}). Update Noli on ${{ host }}; on a headless machine, run ${{ command: "noli update" }} there.`,
    ),
    versionSkew: skew,
  });
}

export function orchestrationProtocolCompatibilityError(
  descriptor: ExecutionEnvironmentDescriptor,
): ConnectionBlockedError | null {
  // Servers shipped before negotiation use the original wire protocol.
  const serverProtocolVersion = descriptor.orchestrationProtocolVersion ?? 1;
  if (serverProtocolVersion === ORCHESTRATION_PROTOCOL_VERSION) {
    return null;
  }
  return versionSkewError({
    behind: serverProtocolVersion > ORCHESTRATION_PROTOCOL_VERSION ? "client" : "server",
    serverLabel: descriptor.label,
    serverVersion: descriptor.serverVersion,
  });
}

/**
 * A paired server's refusal of a Mesh session, as the same version skew a descriptor mismatch
 * reports: `client_update_required` means this side is behind.
 */
export function meshUpdateRequiredError(input: {
  readonly code: MeshUpdateRequired;
  readonly serverLabel: string;
  readonly serverVersion: string;
}): ConnectionBlockedError {
  return versionSkewError({
    behind: input.code === "client_update_required" ? "client" : "server",
    serverLabel: input.serverLabel,
    serverVersion: input.serverVersion,
  });
}

const clientCapabilities = new Set<string>([
  SETTINGS_SECRET_REFERENCES_CAPABILITY,
  HTTP_USAGE_LIMIT_SOURCES_CAPABILITY,
]);

/**
 * Capabilities only some platforms render, advertised by the platform that does before it
 * connects: the mobile app shares this runtime but has no Docker approval row.
 */
export function advertiseDockerApprovals(): void {
  clientCapabilities.add(DOCKER_APPROVALS_CAPABILITY);
  clientCapabilities.add(DOCKER_APPROVAL_ASKS_CAPABILITY);
}

/** What this client reads, as the `CLIENT_CAPABILITIES_QUERY_PARAM` value. */
export const clientCapabilitiesParam = () => [...clientCapabilities].join(",");

export function appendOrchestrationProtocol(socketUrl: string): string {
  const url = new URL(socketUrl);
  url.searchParams.set(ORCHESTRATION_PROTOCOL_QUERY_PARAM, String(ORCHESTRATION_PROTOCOL_VERSION));
  url.searchParams.set(CLIENT_CAPABILITIES_QUERY_PARAM, clientCapabilitiesParam());
  return url.toString();
}
