import { describe, expect, it } from "@effect/vitest";

import { presentConnectionDiagnosis } from "./diagnosis.ts";
import { AVAILABLE_CONNECTION_STATE, ConnectionBlockedError } from "./model.ts";

describe("presentConnectionDiagnosis", () => {
  it.each(["session_expired", "session_revoked"] as const)(
    "tells the user to pair again when the host rejects this device's session (%s)",
    (failureCause) => {
      const diagnosis = presentConnectionDiagnosis({
        hostLabel: "Build Mac",
        state: {
          ...AVAILABLE_CONNECTION_STATE,
          phase: "blocked",
          lastFailure: new ConnectionBlockedError({
            reason: "authentication",
            detail: "The environment credential is invalid.",
            hop: "server",
            failureCause,
            traceId: "trace-1",
          }),
        },
      });

      expect(diagnosis?.headline).toBe(
        "Build Mac no longer accepts this device. Pair it again in Settings › Environments.",
      );
      expect(diagnosis?.facts).toContainEqual(["Trace ID", "trace-1"]);
    },
  );
});
