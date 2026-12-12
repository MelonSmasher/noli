import { describe, expect, it } from "vite-plus/test";
import { SecretProviderId } from "@t3tools/contracts";

import {
  nextProviderEnvironmentWithFieldSecret,
  nextProviderEnvironmentWithFieldValue,
} from "./ProviderInstanceCard";

describe("provider environment helpers", () => {
  const apiKeyField = {
    name: "AGENT_API_KEY",
    label: "Agent API key",
    sensitive: true,
  };

  it("writes dedicated provider secrets as sensitive environment variables", () => {
    expect(
      nextProviderEnvironmentWithFieldValue(
        [{ name: "EXTRA_FLAG", value: "1", sensitive: false }],
        apiKeyField,
        "  agent-key  ",
      ),
    ).toEqual([
      { name: "EXTRA_FLAG", value: "1", sensitive: false },
      { name: "AGENT_API_KEY", value: "agent-key", sensitive: true },
    ]);
  });

  it("replaces redacted provider secrets without preserving redaction markers", () => {
    expect(
      nextProviderEnvironmentWithFieldValue(
        [
          {
            name: "AGENT_API_KEY",
            value: "",
            sensitive: true,
            valueRedacted: true,
          },
        ],
        apiKeyField,
        "new-key",
      ),
    ).toEqual([{ name: "AGENT_API_KEY", value: "new-key", sensitive: true }]);
  });

  it("points a stored provider secret at a secret provider and drops the stored value", () => {
    const secret = {
      provider: SecretProviderId.make("personal"),
      reference: "op://Private/Agent/credential",
    };
    const stored = [{ name: "AGENT_API_KEY", value: "", sensitive: true, valueRedacted: true }];
    const referenced = nextProviderEnvironmentWithFieldSecret(stored, apiKeyField, secret);

    expect(referenced).toEqual([{ name: "AGENT_API_KEY", value: secret, sensitive: true }]);
    expect(nextProviderEnvironmentWithFieldSecret(referenced, apiKeyField, undefined)).toEqual([]);
  });
});
