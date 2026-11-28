import type { ActivityEntry } from "../activity";

// Activity entries for work-log and live-activity tests.

type Outcome = "ok" | "fail" | "stop" | "running";
let next = 0;
/** A tool call entry; "running" has a live entry and no result. */
export function tool(name: string, args: Record<string, unknown> = {}, outcome: Outcome = "ok", intent?: string): ActivityEntry {
  const call_id = `call-${++next}`;
  const result = outcome === "running" ? null : { text: outcome === "fail" ? "exit code 1" : "ok", is_error: outcome !== "ok", ...(outcome === "stop" ? { interruption: "started" as const } : {}) };
  return {
    id: `tool:${call_id}`, kind: "tool",
    block: { type: "tool_call", call_id, name, arguments: args as never, ...(intent ? { intent } : {}), result },
    running: outcome === "running" ? { call_id, name, arguments: args, ...(intent ? { intent } : {}), output: "" } as never : null,
  };
}
export const thought = (text: string, active = false): ActivityEntry => ({ id: `thought-${++next}`, kind: "detail", label: "Thinking", text, ...(active ? { active } : {}) });
export const detail = (label: string, text: string): ActivityEntry => ({ id: `detail-${++next}`, kind: "detail", label, text });
export const forge = (status: string): ActivityEntry => ({ id: `forge-${++next}`, kind: "item", label: "Commented on issue #219", item: { id: `forge-${next}`, body: { kind: "input" } } as never, change: { text: "Commented on issue #219", description: "Commented on issue #219", status } as never });
export const userBash = (exit_code: number | null): ActivityEntry => ({ id: `bash-${++next}`, kind: "item", label: "Shell · make", item: { id: `bash-${next}`, created_ms: 1, binding_id: "b", entry_id: null, turn_id: null, on_path: true, body: { kind: "bash", command: "make", output: "", exit_code } } as never });
export const read = (path: string, outcome?: Outcome) => tool("read", { path }, outcome);
export const bash = (command: string, outcome?: Outcome, intent?: string) => tool("bash", { command }, outcome, intent);
export const edit = (paths: string[], outcome?: Outcome, intent?: string) => tool("edit", { perFileDiffPreview: paths.map(path => ({ path, diff: "@@ -1 +1 @@\n-a\n+b" })) }, outcome, intent);

/** The spec fixture's first turn (`/tmp/nm-wt/t3-spec-src/noli-shots.ts`, the entries after "I'll read the test…"). */
export function firstTurnLog(): ActivityEntry[] {
  return [
    read("e2e/login.spec.ts"), read("e2e/helpers/session.ts"), read("docs/testing.md"),
    tool("grep", { pattern: "setTimeout\\(", path: "e2e" }, "ok", "Searching for fixed timers"),
    bash("bun test e2e/login.spec.ts --repeat 20", "fail", "Reproducing the flake"),
    thought("The failure is a race on the cookie. Replace the timer with a wait."),
    edit(["e2e/login.spec.ts", "docs/testing.md"], "ok", "Replacing the fixed timer"),
    bash("bun test e2e/login.spec.ts --repeat 50", "ok", "Running the test 50 times"),
    bash("git diff --stat"),
  ];
}
