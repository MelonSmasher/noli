import {
  BearerConnectionTarget,
  meshConnectionId,
  PrimaryConnectionTarget,
} from "@noli/client-runtime/connection";
import { EnvironmentId } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { resolveRemoteOpenState } from "../remoteOpen";
import { meshRemoteOpenState } from "./remoteOpen";

const environmentId = EnvironmentId.make("environment-1");
const instanceId = "a".repeat(64);
const meshTarget = new BearerConnectionTarget({
  environmentId,
  label: "build box",
  connectionId: meshConnectionId(instanceId),
});

describe("meshRemoteOpenState", () => {
  it("opens a paired machine's workspace over SSH from this machine", () => {
    expect(meshRemoteOpenState(meshTarget)).toEqual({ mode: "mesh-ssh", instanceId });
    expect(
      resolveRemoteOpenState({
        target: meshTarget,
        isDesktopRenderer: true,
        hostEnvironmentId: null,
      }),
    ).toEqual({ mode: "mesh-ssh", instanceId });
  });

  it("leaves any other remote target to the upstream resolution", () => {
    expect(
      meshRemoteOpenState(
        new PrimaryConnectionTarget({
          environmentId,
          label: "sol",
          httpBaseUrl: "https://example.test",
          wsBaseUrl: "wss://example.test",
        }),
      ),
    ).toBeNull();
  });
});
