/// <reference types="bun" />
import { expect, test } from "bun:test";
import type { ActivityEntry } from "./activity";
import { toolAction, type ToolAction } from "./activity-category";
import { summarizeWorkGroup, thoughtLine, workEntryLabel, workLog } from "./work-log";
import { bash, detail, edit, firstTurnLog, forge, read, thought, tool, userBash } from "./__fixtures__/work-log-entries";

// Sentences and rules ported from T3 Code at defb7e6e:
// packages/client-runtime/src/work-log/presentation.ts:549-735 (`summarizeToolGroup`),
// apps/web/src/components/chat/MessagesTimeline.logic.ts:92-174 and 229-261 (labels),
// presentation.ts:764-776 (`liveThoughtLine`).

const summary = (entries: ActivityEntry[]) => summarizeWorkGroup(entries).summary;

test("each Noli tool counts as the action its summary names (spec 3.4)", () => {
  const cases: [ActivityEntry, ToolAction][] = [
    [read("src/a.ts"), "read"],
    [tool("read", { path: "skill://unlazy" }), "skill"],
    [tool("read", { path: "xd://recall" }), "memory"],
    [tool("write", { path: "xd://retain" }), "memory"],
    [tool("edit", { path: "a.ts" }), "edit"],
    [tool("apply_patch", { input: "*** Begin Patch" }), "edit"],
    [tool("write", { path: "a.ts", content: "x" }), "edit"],
    [bash("ls"), "command"],
    [tool("shell", { command: "ls" }), "command"],
    [tool("exec", { command: "ls" }), "command"],
    [tool("eval", { code: "1" }), "command"],
    [userBash(0), "command"],
    [tool("grep", { pattern: "x" }), "code-search"],
    [tool("search", { pattern: "x" }), "code-search"],
    [tool("glob", { path: "**/*.ts" }), "code-search"],
    [tool("find", { path: "**/*.ts" }), "code-search"],
    [tool("web_search", { query: "x" }), "search"],
    [tool("fetch", { url: "https://example.com" }), "search"],
    [tool("task", { tasks: [] }), "delegate"],
    [tool("agent", {}), "delegate"],
    [tool("wait", {}), "wait"],
    [bash("sleep 30"), "wait"],
    [tool("todo", { op: "done" }), "update"],
    [detail("Advisory", "Check the draft"), "update"],
    [forge("done"), "forge"],
    [tool("mcp__linear__create_issue", {}), "other"],
    [tool("browser", {}), "other"],
  ];
  expect(cases.map(([entry]) => toolAction(entry))).toEqual(cases.map(([, action]) => action));
});

test("a write to an xd:// device invokes it rather than changing a file; memory devices stay memory", () => {
  const device = tool("write", { path: "xd://report_issue", content: "Broken" });
  expect([device, tool("write", { path: "xd://noli_forge_read_v1", content: "{}" }), tool("write", { file_path: "xd://report_issue", content: "x" }), tool("write", { path: "xd://retain", content: "x" })].map(toolAction)).toEqual(["other", "other", "other", "memory"]);
  expect(workLog([tool("write", { file_path: "xd://report_issue", content: "x" })])).toMatchObject([{ kind: "single", label: "Used xd://report_issue" }]);
  expect(workLog([device])).toMatchObject([{ kind: "single", label: "Used xd://report_issue" }]);
  expect(summarizeWorkGroup([device, read("a"), tool("grep", { pattern: "x" })]).summary).toBe("Read 1 file, searched code 1 time, and performed 1 other action");
});

test("one action: T3's count sentence, singular and plural", () => {
  expect(summarizeWorkGroup([read("a"), read("b"), read("c")])).toEqual({ summary: "Read 3 files", kind: "read", failed: false });
  expect(summary([read("a")])).toBe("Read 1 file");
  expect(summary([bash("ls"), bash("pwd")])).toBe("Ran 2 commands");
  expect(summary([tool("grep", { pattern: "x" })])).toBe("Searched code 1 time");
  expect(summary([tool("web_search", { query: "x" }), tool("fetch", { url: "u" })])).toBe("Searched the web 2 times");
  expect(summary([tool("task", { tasks: [{ id: "a" }, { id: "b" }] })])).toBe("Started 2 sub-agents");
  expect(summary([tool("task", { agent: "reviewer" })])).toBe("Started 1 sub-agent");
  expect(summary([tool("read", { path: "skill://a" })])).toBe("Read 1 skill");
  expect(summary([tool("read", { path: "xd://recall" }), tool("write", { path: "xd://retain" })])).toBe("Used memory 2 times");
  expect(summary([tool("wait", {})])).toBe("Waited 1 time");
  expect(summary([tool("todo", {})])).toBe("Updated the to-do list");
  expect(summary([tool("todo", {}), tool("todo", {})])).toBe("Updated the to-do list 2 times");
  expect(summary([forge("done"), forge("done")])).toBe("Proposed 2 forge changes");
  expect(summary([tool("browser", {})])).toBe("Used 1 tool");
  expect(summary([detail("Advisory", "a"), detail("Advisory", "b")])).toBe("Received 2 updates");
});

test("two actions join with \"and\", lowercasing the second, in first-seen order", () => {
  expect(summarizeWorkGroup([read("a"), read("b"), read("c"), bash("ls"), bash("pwd")])).toEqual({ summary: "Read 3 files and ran 2 commands", kind: "mixed", failed: false });
  expect(summary([bash("ls"), read("a")])).toBe("Ran 1 command and read 1 file");
});

test("three or more: the two highest-priority actions, then \"performed N other actions\" with a serial comma", () => {
  expect(summary([read("a"), read("b"), read("c"), bash("ls"), bash("pwd"), tool("grep", { pattern: "x" })])).toBe("Read 3 files, ran 2 commands, and performed 1 other action");
  // Updates and other tools rank below everything else (presentation.ts:609-649).
  expect(summary([tool("todo", {}), read("a"), tool("browser", {}), tool("browser", {})])).toBe("Updated the to-do list, read 1 file, and performed 2 other actions");
  // Delegation and forge changes are mutations and rank with commands and edits.
  expect(summary([read("a"), tool("task", { tasks: [{ id: "a" }] }), forge("done")])).toBe("Started 1 sub-agent, proposed 1 forge change, and performed 1 other action");
});

test("the spec fixture's first turn reads as T3 rendered it: commands and edits outrank reads and searches", () => {
  expect(summarizeWorkGroup(firstTurnLog())).toEqual({ summary: "Ran 3 commands, changed 2 files, and performed 4 other actions", kind: "mixed", failed: false });
});

test("thoughts only: Thought, or Thought (×N); thoughts beside tools aren't counted", () => {
  expect(summarizeWorkGroup([thought("a")])).toEqual({ summary: "Thought", kind: "thought", failed: false });
  expect(summary([thought("a"), thought("b"), thought("c")])).toBe("Thought (×3)");
  expect(summary([thought("a"), read("x"), thought("b")])).toBe("Read 1 file");
});

test("edits count distinct changed paths; an edit without paths counts once", () => {
  expect(summary([edit(["a.ts"]), edit(["a.ts", "b.ts"])])).toBe("Changed 2 files");
  expect(summary([tool("edit", { path: "a.ts" }), tool("write", { file_path: "a.ts" }), tool("edit", { path: "c.ts" })])).toBe("Changed 2 files");
  expect(summary([tool("edit", { input: "[src/a.ts#AB12]\nPUT 1.=1:\n+x\n[src/b.ts#CD34]\nPUT 2.=2:\n+y" })])).toBe("Changed 2 files");
  expect(summary([tool("apply_patch", { patch: "*** Begin Patch" }), edit(["a.ts"])])).toBe("Changed 2 files");
  // The remainder counts entries, not files.
  expect(summary([edit(["a", "b", "c"]), bash("ls"), read("x"), tool("grep", { pattern: "y" })])).toBe("Changed 3 files, ran 1 command, and performed 2 other actions");
});

test("MCP servers lead the summary as sources and aren't counted again", () => {
  expect(summary([tool("mcp__linear__create_issue", {}), read("a")])).toBe("Used linear and read 1 file");
  expect(summary([tool("mcp__linear__create_issue", {}), tool("mcp__linear__list", {}), tool("mcp__github__pr", {})])).toBe("Used linear and github");
  expect(summary([tool("mcp__linear__a", {}), read("a"), bash("ls")])).toBe("Used linear, read 1 file, and ran 1 command");
});

test("a group fails when its latest tool failed, whatever came before", () => {
  expect(summarizeWorkGroup([bash("a", "fail"), bash("b")]).failed).toBe(false);
  expect(summarizeWorkGroup([bash("a"), bash("b", "fail")]).failed).toBe(true);
  expect(summarizeWorkGroup([bash("a"), bash("b", "fail"), thought("why")]).failed).toBe(true);
  expect(summarizeWorkGroup([bash("a"), userBash(2)]).failed).toBe(true);
  expect(summarizeWorkGroup([read("a"), forge("failed")]).failed).toBe(true);
  // Stopped isn't failed.
  expect(summarizeWorkGroup([bash("a", "stop")]).failed).toBe(false);
});

test("a single row's label is T3's factual label, never the agent's intent (owner decision on spec 3.4)", () => {
  expect(workEntryLabel(bash("bun test", "ok", "Reproducing the flake"))).toBe("bun test");
  expect(workEntryLabel(bash("bun test", "running", "Reproducing the flake"))).toBe("bun test");
  expect(workEntryLabel(bash("bun test", "fail", "Reproducing the flake"))).toBe("bun test");
  expect(workEntryLabel(bash("bun test e2e/login.spec.ts", "running", "Running the login test"), { live: true })).toBe("Running bun");
  expect(workEntryLabel(read("e2e/login.spec.ts"), { live: true })).toBe("Read e2e/login.spec.ts");
  expect(workEntryLabel(tool("grep", { pattern: "setTimeout", path: "e2e" }, "ok", "Searching for fixed timers"))).toBe("Searched setTimeout in e2e");
  expect(workEntryLabel(edit(["a.ts", "b.ts"], "ok", "Replacing the fixed timer"))).toBe("a.ts +1 more");
  // A tool T3 has no factual label for reads as what it does, from its name, not from the intent.
  expect(workEntryLabel(tool("browser", {}, "ok", "Checking the page"))).toBe("Used browser");
  expect(workEntryLabel(tool("eval", { code: "1" }, "running", "Checking a hunch"))).toBe("Running code");
  expect(workEntryLabel(tool("todo", {}, "ok", "Ticking off the plan"))).toBe("Updated the to-do list");
  expect(workEntryLabel(bash("sleep 30", "ok", "Letting CI settle"))).toBe("Waited 30s");
});

test("without an intent, T3's factual label: the command, the read path, the search, the changed paths", () => {
  expect(workEntryLabel(bash("bun test e2e/login.spec.ts"))).toBe("bun test e2e/login.spec.ts");
  expect(workEntryLabel(read("e2e/login.spec.ts"))).toBe("Read e2e/login.spec.ts");
  expect(workEntryLabel(tool("read", {}))).toBe("Read file");
  expect(workEntryLabel(tool("read", { file_path: "src/cache.ts" }))).toBe("Read src/cache.ts");
  expect(workEntryLabel(tool("grep", { pattern: "setTimeout", path: "src/e2e" }))).toBe("Searched setTimeout in e2e");
  expect(workEntryLabel(tool("grep", { pattern: "setTimeout" }))).toBe("Searched setTimeout");
  expect(workEntryLabel(tool("glob", { pattern: "**/*.ts", path: "src" }))).toBe("Searched files **/*.ts in src");
  expect(workEntryLabel(tool("web_search", { query: "bun test retries" }))).toBe("Searched bun test retries");
  expect(workEntryLabel(edit(["e2e/login.spec.ts"]))).toBe("e2e/login.spec.ts");
  expect(workEntryLabel(edit(["e2e/login.spec.ts", "docs/testing.md", "README.md"]))).toBe("e2e/login.spec.ts +2 more");
  expect(workEntryLabel(userBash(0))).toBe("make");
});

test("live labels put commands in the present tense by program (T3 liveWorkEntryLabel)", () => {
  expect(workEntryLabel(bash("bun test", "running"), { live: true })).toBe("Running bun");
  expect(workEntryLabel(bash("bun test"), { live: true })).toBe("Ran bun");
  expect(workEntryLabel(bash("bun test", "fail"), { live: true })).toBe("Failed bun");
  expect(workEntryLabel(bash("bun test", "stop"), { live: true })).toBe("Stopped bun");
  expect(workEntryLabel(bash("cd app && FOO=1 /usr/bin/make check", "running"), { live: true })).toBe("Running make");
  // Wrapper options and their operands are skipped, as T3's commandProgramName does.
  expect(workEntryLabel(bash("sudo -u root pnpm test", "running"), { live: true })).toBe("Running pnpm");
  expect(workEntryLabel(bash("env -u DEBUG bun test", "running"), { live: true })).toBe("Running bun");
  // T3's commandLabel.ts, ported verbatim: lookups aren't runs; exec's options, expansions and heredocs are parsed.
  expect(workEntryLabel(bash("command -v git", "running"), { live: true })).toBe("Running command");
  expect(workEntryLabel(bash("exec -a custom bun test", "running"), { live: true })).toBe("Running bun");
  expect(workEntryLabel(bash("cd ${ROOT:-a;b} && bun test", "running"), { live: true })).toBe("Running bun");
  expect(workEntryLabel(bash("cd /tmp <<EOF\nnot-a-command\nEOF\nbun test", "running"), { live: true })).toBe("Running bun");
  // Settled, a command reads without its shell wrapper.
  expect(workEntryLabel(bash("/bin/zsh -lc 'git status'"))).toBe("git status");
  expect(workEntryLabel(thought("", true), { live: true })).toBe("Thinking");
  expect(workEntryLabel(thought("**Plan**\n\nRead  the   test"), { live: true })).toBe("Plan Read the test");
});

test("a thought's label is its flattened text; open, it is named instead", () => {
  expect(workEntryLabel(thought("**Locating the test**\n\nThe login test is in `e2e`."))).toBe("Locating the test The login test is in e2e.");
  expect(workEntryLabel(thought("Some reasoning"), { expanded: true })).toBe("Thought");
  expect(workEntryLabel(thought("Some reasoning", true), { expanded: true })).toBe("Thinking");
});

test("one visible tool is a single row; an edit's single row reads as its summary, as in T3", () => {
  const ran = bash("bun test", "fail", "Reproducing the flake");
  expect(workLog([ran])).toEqual([{ kind: "single", id: ran.id, entry: ran, label: "bun test", failed: true }]);
  const changed = edit(["a.ts", "b.ts"]);
  expect(workLog([changed])).toEqual([{ kind: "single", id: changed.id, entry: changed, label: "Changed 2 files", failed: false }]);
  const intended = edit(["a.ts"], "ok", "Replacing the fixed timer");
  expect(workLog([intended])[0]).toMatchObject({ kind: "single", label: "Changed 1 file" });
  // A thought without text isn't shown, so it doesn't make a group.
  const lone = read("a.ts");
  expect(workLog([thought(""), lone])).toMatchObject([{ kind: "single", id: lone.id, label: "Read a.ts" }]);
});

test("anything else is one group, named after its first entry, with T3's summary, icon and latest failure", () => {
  const entries = firstTurnLog();
  expect(workLog(entries)).toEqual([{ kind: "group", id: `group:${entries[0]!.id}`, parts: [entries], summary: "Ran 3 commands, changed 2 files, and performed 4 other actions", icon: "mixed", failed: false }]);
  const reads = [read("a"), read("b", "fail")];
  expect(workLog(reads)).toEqual([{ kind: "group", id: `group:${reads[0]!.id}`, parts: [reads], summary: "Read 2 files", icon: "read", failed: true }]);
  // A lone thought keeps the header, named by its flattened text as in t3-web-worked-for-open.png (T3 logic:1785-1797); notes stay reachable behind it.
  const alone = thought("**Locating the test**\n\nThe login test is in `e2e`.");
  expect(workLog([alone])).toMatchObject([{ kind: "group", summary: "Locating the test The login test is in e2e.", icon: "thought" }]);
  expect(workLog([thought("a"), thought("b")])).toMatchObject([{ kind: "group", summary: "Thought (×2)", icon: "thought" }]);
  const noted = [read("a"), detail("Note", "Switched model")];
  expect(workLog(noted)).toMatchObject([{ kind: "group", summary: "Read 1 file", icon: "read" }]);
  expect(workLog([])).toEqual([]);
});

test("the work log is memoized per entry identity: unchanged entries give the same items", () => {
  const entries = firstTurnLog();
  const first = workLog(entries);
  expect(workLog(entries)).toBe(first);
  expect(workLog([...entries])).toEqual(first);
  expect(workLog([...entries])[0]).toBe(first[0]);
  const grown = workLog([...entries, read("z")]);
  expect(grown[0]).not.toBe(first[0]);
  expect(grown[0]).toMatchObject({ id: first[0]!.id, summary: "Ran 3 commands, changed 2 files, and performed 5 other actions" });
});

test("thoughtLine: the bold heading, else the first sentence, as plain text (T3 liveThoughtLine)", () => {
  expect(thoughtLine("**Locating the test**\n\nThe login test is in e2e/login.spec.ts. I should read it.")).toBe("Locating the test");
  expect(thoughtLine("The failure is a race on the cookie. Replace the timer with a wait.")).toBe("The failure is a race on the cookie.");
  expect(thoughtLine("Is it [the cache](https://x)? Maybe `width`.")).toBe("Is it the cache?");
  expect(thoughtLine("- Check *both* files\n- then run")).toBe("Check both files then run");
  expect(thoughtLine("Say \"done.\" Then stop.")).toBe("Say \"done.\"");
});

test("a 10,000-edit log counts distinct paths incrementally: an update to its last part is bounded, and paths are kept once", () => {
  const part = (from: number, to: number, outcome: "ok" | "running" = "ok") => Array.from({ length: to - from }, (_, index) => tool("edit", { path: `src/file-${from + index}.ts` }, outcome));
  const parts: ActivityEntry[][] = [];
  for (let at = 0; at < 10_000; at += 24) parts.push(part(at, Math.min(10_000, at + 24)));
  // Counts every insertion into a Set or Map while `run` runs: an upper bound on the path entries built and kept.
  const insertions = (run: () => void) => {
    const add = Set.prototype.add, set = Map.prototype.set;
    let count = 0;
    Set.prototype.add = function (this: Set<unknown>, value: unknown) { count++; return add.call(this, value); };
    Map.prototype.set = function (this: Map<unknown, unknown>, key: unknown, value: unknown) { count++; return set.call(this, key, value); };
    try { run(); } finally { Set.prototype.add = add; Map.prototype.set = set; }
    return count;
  };
  const row = (parts: readonly (readonly ActivityEntry[])[]) => ({ id: "log", kind: "worklog" as const, parts });
  let items = workLog(row(parts));
  expect(items[0]).toMatchObject({ summary: "Changed 10000 files" });
  // Building once is linear in the log; quadratic copying would insert millions of paths.
  const first = insertions(() => { items = workLog(row(parts.map(p => [...p]))); });
  expect(first).toBeLessThanOrEqual(4 * 10_000);
  // Each live update replaces the last part; it inserts only that part's paths.
  for (let update = 0; update < 4; update++) {
    const live = [...parts.slice(0, -1), [...part(9_984, 9_999), ...part(20_000 + update, 20_001 + update, "running")]];
    const cost = insertions(() => { items = workLog(row(live)); });
    expect(cost).toBeLessThanOrEqual(4 * 24 + 64);
    expect(items[0]).toMatchObject({ summary: "Changed 10000 files" });
  }
});
