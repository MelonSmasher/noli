import {
  EnvironmentId,
  ORCHESTRATION_PROTOCOL_VERSION,
  type ExecutionEnvironmentDescriptor,
} from "@noli/contracts";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import { describe, expect, it } from "vite-plus/test";

import {
  appendOrchestrationProtocol,
  orchestrationProtocolCompatibilityError,
} from "./compatibility.ts";
import {
  AVAILABLE_CONNECTION_STATE,
  ConnectionBlockedError,
  PrimaryConnectionTarget,
} from "./model.ts";
import {
  connectionStatusText,
  presentConnectionState,
  presentUnsupportedEntry,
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
      "settingsSecretReferences,httpUsageLimitSources",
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

    const connection = presentUnsupportedEntry({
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
