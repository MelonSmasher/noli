import { describe, expect, it } from "vite-plus/test";

import {
  NOLI_MCP_TOOL_NAMES,
  resolveNoliMcpSummaryAction,
  resolveNoliMcpToolPresentation,
} from "./noliMcpToolPresentation.ts";

describe("resolveNoliMcpToolPresentation", () => {
  it("recognizes every Noli tool across provider prefixes and completion suffixes", () => {
    for (const tool of NOLI_MCP_TOOL_NAMES) {
      const presentation = resolveNoliMcpToolPresentation(tool);
      for (const prefix of [
        "mcp__noli-code__",
        "mcp__noli_code__",
        "mcp__noli__",
        "Noli-code.",
        "noli.",
        "noli-code-direct.",
        "mcp__noli_code_direct__",
        "noli_code/",
        "noli:",
        "mcp_noli-code_",
        "Noli ",
        "noli-code · ",
      ]) {
        expect(resolveNoliMcpToolPresentation(`${prefix}${tool} completed`), tool).toEqual(
          presentation,
        );
      }
      expect(resolveNoliMcpToolPresentation(`mcp__another-server__${tool}`), tool).toBeNull();
    }
  });
});

describe("resolveNoliMcpSummaryAction", () => {
  it("summarizes an action tool by the action each call ran", () => {
    expect(resolveNoliMcpSummaryAction("mcp__noli-code__noli_queue", { action: "list" })).toBe(
      "queue-list",
    );
    expect(resolveNoliMcpSummaryAction("noli_queue", { action: "edit" })).toBe("queue-edit");
    expect(resolveNoliMcpSummaryAction("noli_thread_transfer", { action: "status" })).toBe(
      "thread-transfers",
    );
    expect(resolveNoliMcpSummaryAction("noli_thread_configure", {})).toBe("thread-configuration");
    expect(resolveNoliMcpSummaryAction("schedule_task", { scheduledTaskId: "task-1" })).toBe(
      "schedule-update",
    );
    expect(resolveNoliMcpSummaryAction("delegate_task", { task: "x" })).toBe("delegate");
  });
});
