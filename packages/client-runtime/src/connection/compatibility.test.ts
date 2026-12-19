import {
  EnvironmentId,
  ORCHESTRATION_PROTOCOL_VERSION,
  type ExecutionEnvironmentDescriptor,
  type MeshUpdateRequired,
} from "@noli/contracts";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import { describe, expect, it } from "vite-plus/test";

import {
  BearerConnectionCredential,
  BearerConnectionProfile,
  BearerConnectionRegistration,
  connectionRegistrationCatalogEntry,
} from "./catalog.ts";
import {
  appendOrchestrationProtocol,
  meshUpdateRequiredError,
  orchestrationProtocolCompatibilityError,
} from "./compatibility.ts";
import {
  AVAILABLE_CONNECTION_STATE,
  BearerConnectionTarget,
  ConnectionBlockedError,
  PrimaryConnectionTarget,
} from "./model.ts";
import {
  connectionStatusText,
  presentConnectionState,
  presentPausedEntry,
} from "./presentation.ts";

const descriptor = (orchestrationProtocolVersion?: number): ExecutionEnvironmentDescriptor => ({
  environmentId: EnvironmentId.make("environment-remote"),
  label: "Build Mac",
  platform: { os: "darwin", arch: "arm64" },
  serverVersion: "9.0.0",
  ...(orchestrationProtocolVersion === undefined ? {} : { orchestrationProtocolVersion }),
  capabilities: { repositoryIdentity: true },
});

const decodeBlockedError = Schema.decodeSync(ConnectionBlockedError);

describe("orchestration protocol compatibility", () => {
  it("accepts the current protocol and announces it without disturbing socket credentials", () => {
    expect(
      orchestrationProtocolCompatibilityError(descriptor(ORCHESTRATION_PROTOCOL_VERSION)),
    ).toBeNull();

    const socketUrl = new URL(
      appendOrchestrationProtocol("wss://host.test/ws?wsTicket=secret&connectionMethod=relay"),
    );
    expect(socketUrl.searchParams.get("orchestrationProtocol")).toBe(
      String(ORCHESTRATION_PROTOCOL_VERSION),
    );
    expect(socketUrl.searchParams.get("clientCapabilities")).toBe(
      "settingsSecretReferences,httpUsageLimitSources,dockerApprovals",
    );
    expect(socketUrl.searchParams.get("wsTicket")).toBe("secret");
    expect(socketUrl.searchParams.get("connectionMethod")).toBe("relay");
  });

  it("names the machine that runs the older Noli", () => {
    const clientBehind = orchestrationProtocolCompatibilityError(
      descriptor(ORCHESTRATION_PROTOCOL_VERSION + 1),
    );
    expect(clientBehind).toMatchObject({
      reason: "unsupported",
      versionSkew: { behind: "client", serverLabel: "Build Mac", serverVersion: "9.0.0" },
    });
    expect(clientBehind?.message).toBe(
      "This app is older than Build Mac. Update this app to connect.",
    );

    const serverBehind = orchestrationProtocolCompatibilityError(
      descriptor(ORCHESTRATION_PROTOCOL_VERSION - 1),
    );
    expect(serverBehind?.versionSkew).toEqual({
      behind: "server",
      serverLabel: "Build Mac",
      serverVersion: "9.0.0",
    });
    expect(serverBehind?.message).toBe(
      "Build Mac runs an older Noli (9.0.0). Update Noli on Build Mac; on a headless machine, run noli update there.",
    );
    expect(
      connectionStatusText(
        presentConnectionState({
          ...AVAILABLE_CONNECTION_STATE,
          phase: "blocked",
          lastFailure: serverBehind,
        }),
      ),
    ).toBe("Build Mac runs an older Noli (9.0.0)");
  });

  it("still reads a verdict recorded before it named the machine that is behind", () => {
    const decoded = decodeBlockedError({
      _tag: "ConnectionBlockedError",
      reason: "unsupported",
      detail: "This client requires a newer server.",
    });
    expect(decoded.versionSkew).toBeUndefined();

    const connection = presentPausedEntry({
      target: new PrimaryConnectionTarget({
        environmentId: EnvironmentId.make("environment-remote"),
        label: "Build Mac",
        httpBaseUrl: "http://127.0.0.1:3773",
        wsBaseUrl: "ws://127.0.0.1:3773",
      }),
      profile: Option.none(),
      enabled: true,
      unsupportedReason: decoded.message,
    });
    expect(connection).toEqual({
      phase: "unsupported",
      error: "This client requires a newer server.",
      traceId: null,
    });
    expect(connection && connectionStatusText(connection)).toBe("Client not supported");
  });
});

describe("a paired server's Mesh version refusal", () => {
  const target = new BearerConnectionTarget({
    environmentId: EnvironmentId.make("environment-remote"),
    label: "Build Mac",
    connectionId: "mesh:remote",
  });
  const registration = (code: MeshUpdateRequired) => {
    const refusal = meshUpdateRequiredError({
      code,
      serverLabel: "Build Mac",
      serverVersion: "9.0.0",
    });
    return new BearerConnectionRegistration({
      target,
      profile: new BearerConnectionProfile({
        connectionId: target.connectionId,
        environmentId: target.environmentId,
        label: target.label,
        httpBaseUrl: "http://127.0.0.1:4001/",
        wsBaseUrl: "ws://127.0.0.1:4001/",
      }),
      credential: new BearerConnectionCredential({ token: "" }),
      unsupported: {
        reason: refusal.message,
        ...(refusal.versionSkew === undefined ? {} : { versionSkew: refusal.versionSkew }),
      },
    });
  };

  it("pauses the server with the same version skew as a descriptor mismatch", () => {
    const serverBehind = presentPausedEntry(
      connectionRegistrationCatalogEntry(registration("server_update_required")),
    );
    expect(serverBehind).toEqual({
      phase: "unsupported",
      error:
        "Build Mac runs an older Noli (9.0.0). Update Noli on Build Mac; on a headless machine, run noli update there.",
      traceId: null,
      versionSkew: { behind: "server", serverLabel: "Build Mac", serverVersion: "9.0.0" },
    });

    const clientBehind = presentPausedEntry(
      connectionRegistrationCatalogEntry(registration("client_update_required")),
    );
    expect(clientBehind?.versionSkew).toEqual({
      behind: "client",
      serverLabel: "Build Mac",
      serverVersion: "9.0.0",
    });
    expect(clientBehind?.error).toBe(
      "This app is older than Build Mac. Update this app to connect.",
    );
  });

  it("reads a suspended server as offline, unless a version skew also pauses it", () => {
    const skewed = connectionRegistrationCatalogEntry(registration("server_update_required"));
    const { unsupportedReason: _reason, versionSkew: _skew, ...compatible } = skewed;
    expect(presentPausedEntry(compatible)).toBeNull();
    expect(presentPausedEntry({ ...compatible, suspended: true })).toEqual({
      phase: "offline",
      error: null,
      traceId: null,
    });
    // Switched off reads as switched off, suspended or not.
    expect(presentPausedEntry({ ...compatible, enabled: false, suspended: true })).toBeNull();
    expect(presentPausedEntry({ ...skewed, suspended: true })).toMatchObject({
      phase: "unsupported",
      versionSkew: { behind: "server" },
    });
  });
});
