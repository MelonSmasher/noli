import {
  BearerConnectionTarget,
  meshConnectionId,
  PrimaryConnectionTarget,
} from "@noli/client-runtime/connection";
import { EnvironmentId } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { resolveRemoteOpenState } from "./remoteOpen";

const environmentId = EnvironmentId.make("environment-1");

const primaryTarget = (httpBaseUrl: string) =>
  new PrimaryConnectionTarget({
    environmentId,
    label: "sol",
    httpBaseUrl,
    wsBaseUrl: httpBaseUrl.replace("http", "ws"),
  });

describe("resolveRemoteOpenState", () => {
  it("keeps exec behavior for a loopback primary target", () => {
    expect(
      resolveRemoteOpenState({
        target: primaryTarget("http://127.0.0.1:8000"),
        isDesktopRenderer: false,
        hostEnvironmentId: null,
      }),
    ).toEqual({ mode: "local-exec" });
  });

  it("disables local editor actions outside the local browser", () => {
    expect(
      resolveRemoteOpenState({
        target: primaryTarget("https://example.test"),
        isDesktopRenderer: false,
        hostEnvironmentId: null,
      }),
    ).toEqual({ mode: "remote-unavailable" });
  });

  it("opens a paired machine's workspace over SSH from this machine", () => {
    const instanceId = "a".repeat(64);
    expect(
      resolveRemoteOpenState({
        target: new BearerConnectionTarget({
          environmentId,
          label: "build box",
          connectionId: meshConnectionId(instanceId),
        }),
        isDesktopRenderer: true,
        hostEnvironmentId: null,
      }),
    ).toEqual({ mode: "mesh-ssh", instanceId });
  });
});
