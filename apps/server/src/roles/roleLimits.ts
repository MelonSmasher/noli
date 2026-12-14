import { OrchestratorMcpFailure } from "@noli/contracts";
import * as Effect from "effect/Effect";

import type { McpInvocationScope } from "../mcp/McpInvocationContext.ts";

/**
 * Inspection a role child may run in a shell. Codex's sandbox keeps any command read-only; Claude
 * and OpenCode have no sandbox, so their adapters allow only these prefixes. A policy, not a
 * sandbox: a repository's own git config could still run a program.
 */
export const ROLE_READ_COMMANDS = ["git diff", "git status", "git log", "git show"] as const;

/** The shell commands a sandbox policy lets a role child run (`RoleAccess.ROLE_SANDBOX_POLICY`). */
export const sandboxReadCommands = (sandboxPolicy: unknown): ReadonlyArray<string> =>
  typeof sandboxPolicy === "object" &&
  sandboxPolicy !== null &&
  "readCommands" in sandboxPolicy &&
  Array.isArray(sandboxPolicy.readCommands)
    ? sandboxPolicy.readCommands.filter((command): command is string => typeof command === "string")
    : [];

/** Claude's tools and pre-approvals for those commands: `Bash`, limited by prefix rules. */
export const claudeRoleReadTools = (sandboxPolicy: unknown) => {
  const commands = sandboxReadCommands(sandboxPolicy);
  return commands.length === 0
    ? { tools: [], allowedTools: [] }
    : { tools: ["Bash"], allowedTools: commands.map((command) => `Bash(${command}:*)`) };
};

const refusal = new OrchestratorMcpFailure({
  code: "capability_denied",
  message:
    "Read-only review agents cannot change anything: no edits, commits, pushes, comments, messages or new tasks. Return your findings to the main agent.",
});

/** Refuses every MCP write from a role child, whatever its harness allowed it to call. */
export const refuseRoleThreadWrites = (scope: McpInvocationScope) =>
  scope.thread?.role === undefined ? Effect.void : Effect.fail(refusal);
