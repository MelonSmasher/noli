import { assert, describe, it } from "@effect/vitest";

import {
  NOLI_CODE_DEVICE_TOOL_INSTRUCTIONS,
  NOLI_CODE_ORCHESTRATION_INSTRUCTIONS,
  noliAcpPromptWithInstructions,
  noliOrchestrationPrompt,
  noliOrchestrationSystemPrompt,
} from "./orchestrationInstructions.ts";

describe("Noli device instructions", () => {
  it("reach OpenCode and Cursor only when the session holds device access", () => {
    assert.include(noliOrchestrationSystemPrompt(true, true), NOLI_CODE_DEVICE_TOOL_INSTRUCTIONS);
    assert.notInclude(noliOrchestrationSystemPrompt(true, false), "## Noli devices");
    assert.isUndefined(noliOrchestrationSystemPrompt(false, true));

    const firstRun = (hasDeviceTools: boolean) =>
      noliOrchestrationPrompt({
        prompt: "Check the login screen.",
        hasNoliMcp: true,
        hasDeviceTools,
        orchestrationDelivered: false,
        deviceInstructionsDelivered: false,
      });
    assert.include(firstRun(true), NOLI_CODE_DEVICE_TOOL_INSTRUCTIONS);
    assert.notInclude(firstRun(false), "## Noli devices");

    const laterRun = (deviceInstructionsDelivered: boolean) =>
      noliOrchestrationPrompt({
        prompt: "Check the login screen.",
        hasNoliMcp: true,
        hasDeviceTools: true,
        orchestrationDelivered: true,
        deviceInstructionsDelivered,
      });
    assert.include(laterRun(false), NOLI_CODE_DEVICE_TOOL_INSTRUCTIONS);
    assert.notInclude(laterRun(false), NOLI_CODE_ORCHESTRATION_INSTRUCTIONS.trim());
    assert.equal(laterRun(true), "Check the login screen.");

    // A provider's own guidance reaches a conversation that already had the rest.
    const providerRun = (providerInstructionsDelivered: boolean) =>
      noliOrchestrationPrompt({
        prompt: "Check the login screen.",
        hasNoliMcp: true,
        hasDeviceTools: false,
        orchestrationDelivered: true,
        deviceInstructionsDelivered: false,
        providerInstructions: "Mark awaited shells.",
        providerInstructionsDelivered,
      });
    assert.include(providerRun(false), "Mark awaited shells.");
    assert.notInclude(providerRun(false), NOLI_CODE_ORCHESTRATION_INSTRUCTIONS.trim());
    assert.equal(providerRun(true), "Check the login screen.");
  });

  it("reach ACP agents again when device access changes mid-thread", () => {
    const state = { interactionMode: "default", hasNoliMcp: true, hasDeviceTools: false } as const;
    const withDevices = noliAcpPromptWithInstructions({
      prompt: "Check the login screen.",
      state: { ...state, hasDeviceTools: true },
      previousState: state,
    });
    assert.include(withDevices, NOLI_CODE_DEVICE_TOOL_INSTRUCTIONS);
    assert.equal(
      noliAcpPromptWithInstructions({ prompt: "Again.", state, previousState: state }),
      "Again.",
    );
    assert.notInclude(noliAcpPromptWithInstructions({ prompt: "Hi.", state }), "## Noli devices");
    const withProxy = noliAcpPromptWithInstructions({
      prompt: "Render a chart.",
      state: { ...state, toolExposure: "deferred-proxy" },
    });
    assert.include(withProxy, "including `delegate_task`");
    assert.include(withProxy, "tool_call({ name, arguments })");
    assert.notInclude(noliAcpPromptWithInstructions({ prompt: "Hi.", state }), "tool_call(");
  });
});
