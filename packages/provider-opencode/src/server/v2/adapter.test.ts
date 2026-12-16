import { assert, it } from "@effect/vitest";

import { readOnlyRoleRules } from "./adapter.ts";

const readOnly = {
  runtimeMode: "full-access",
  interactionMode: "default",
  approvalPolicy: "never",
  sandboxPolicy: {
    type: "readOnly",
    access: { type: "fullAccess" },
    readCommands: ["git diff", "git status"],
  },
} as const;

// OpenCode applies the last rule whose action and wildcard resource match.
const matches = (pattern: string, value: string) =>
  pattern.endsWith("*") ? value.startsWith(pattern.slice(0, -1)) : pattern === value;
const effectOf = (rules: ReturnType<typeof readOnlyRoleRules>, action: string, resource: string) =>
  [{ action: "*", resource: "*", effect: "allow" }, ...rules].findLast(
    (rule) => matches(rule.action, action) && matches(rule.resource, resource),
  )?.effect;

it("a role child under a full-access parent edits nothing and runs only the named git reads", () => {
  const rules = readOnlyRoleRules(readOnly);
  assert.equal(effectOf(rules, "edit", "src/index.ts"), "deny");
  assert.equal(effectOf(rules, "task", "*"), "deny");
  assert.equal(effectOf(rules, "noliu-1234abcd-github_create_issue", "*"), "deny");
  assert.equal(effectOf(rules, "shell", "git diff"), "allow");
  assert.equal(effectOf(rules, "shell", "git diff main...HEAD -- src"), "allow");
  assert.equal(effectOf(rules, "shell", "git status --short"), "allow");
  assert.equal(effectOf(rules, "shell", "git commit -am wip"), "deny");
  assert.equal(effectOf(rules, "shell", "git diffstat"), "deny");
  assert.equal(effectOf(rules, "read", "src/index.ts"), "allow");
});

it("a thread that is not a role child keeps its mode's rules", () => {
  assert.deepEqual(readOnlyRoleRules({ ...readOnly, approvalPolicy: undefined }), []);
  assert.deepEqual(
    readOnlyRoleRules({ ...readOnly, sandboxPolicy: { type: "workspaceWrite" } }),
    [],
  );
});
