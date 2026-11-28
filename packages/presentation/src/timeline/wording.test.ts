import { expect, test } from "bun:test";
import { foldCause, foldLabel } from "./turn-presentation";
import { formatDuration } from "./duration";
import { activityLine } from "./activity-category";
import { deliveryLabel, lowerFirst, pastOfProgressive, tensed, toolActivity, toolSentence, verbForms } from "./wording";
import type { ActivityEntry } from "./activity";

test("every forge verb has its progressive, past and participle", () => {
  const forms = (base: string) => Object.values(verbForms(base));
  expect(Object.fromEntries(["add", "approve", "archive", "assign", "cancel", "change", "clear", "clone", "close", "comment", "complete", "configure", "copy", "create", "delete", "disable", "edit", "enable", "fetch", "force-cancel", "fork", "link", "lock", "mark", "merge", "move", "open", "pin", "publish", "push", "queue", "record", "remove", "rename", "reopen", "reply", "request", "reset", "resolve", "retry", "revert", "review", "run", "set", "start", "subscribe", "transfer", "unpin", "update", "upload", "withdraw"].map(base => [base, forms(base).join(" / ")]))).toEqual({
    add: "adding / added / added", approve: "approving / approved / approved", archive: "archiving / archived / archived", assign: "assigning / assigned / assigned",
    cancel: "cancelling / cancelled / cancelled", change: "changing / changed / changed", clear: "clearing / cleared / cleared", clone: "cloning / cloned / cloned",
    close: "closing / closed / closed", comment: "commenting / commented / commented", complete: "completing / completed / completed", configure: "configuring / configured / configured",
    copy: "copying / copied / copied", create: "creating / created / created", delete: "deleting / deleted / deleted", disable: "disabling / disabled / disabled",
    edit: "editing / edited / edited", enable: "enabling / enabled / enabled", fetch: "fetching / fetched / fetched", "force-cancel": "force-cancelling / force-cancelled / force-cancelled",
    fork: "forking / forked / forked", link: "linking / linked / linked", lock: "locking / locked / locked", mark: "marking / marked / marked", merge: "merging / merged / merged",
    move: "moving / moved / moved", open: "opening / opened / opened", pin: "pinning / pinned / pinned", publish: "publishing / published / published", push: "pushing / pushed / pushed",
    queue: "queuing / queued / queued", record: "recording / recorded / recorded", remove: "removing / removed / removed", rename: "renaming / renamed / renamed",
    reopen: "reopening / reopened / reopened", reply: "replying / replied / replied", request: "requesting / requested / requested", reset: "resetting / reset / reset",
    resolve: "resolving / resolved / resolved", retry: "retrying / retried / retried", revert: "reverting / reverted / reverted", review: "reviewing / reviewed / reviewed",
    run: "running / ran / run", set: "setting / set / set", start: "starting / started / started", subscribe: "subscribing / subscribed / subscribed",
    transfer: "transferring / transferred / transferred", unpin: "unpinning / unpinned / unpinned", update: "updating / updated / updated", upload: "uploading / uploaded / uploaded",
    withdraw: "withdrawing / withdrew / withdrawn",
  });
});

test("a phrase reads in every tense, and failures never claim success", () => {
  expect((["request", "progressive", "past", "failed", "stopped", "unknown"] as const).map(tense => tensed("Merge MR !15", tense)))
    .toEqual(["Merge MR !15", "Merging MR !15", "Merged MR !15", "Couldn't merge MR !15", "Didn't merge MR !15", "May not have merged MR !15"]);
  expect(tensed("Withdraw approval on", "unknown")).toBe("May not have withdrawn approval on");
  expect([lowerFirst("Merge MR"), lowerFirst("MR !15"), lowerFirst("CI cache"), lowerFirst("A file")]).toEqual(["merge MR", "MR !15", "CI cache", "a file"]);
});

test("tool intents move into the past once done", () => {
  expect(["Running tests", "Reading model role settings", "Writing the plan", "Checking worktree state", "Updating the held file", "Copying files", "Stopping the server", "Waiting on the pipeline", "Thinking it over", "Commit changes"].map(pastOfProgressive))
    .toEqual(["Ran tests", "Read model role settings", "Wrote the plan", "Checked worktree state", "Updated the held file", "Copied files", "Stopped the server", "Waited on the pipeline", "Thought it over", "Commit changes"]);
});

test("prefixed irregular verbs keep their irregular forms", () => {
  expect(["Overwriting files", "Resending the request", "Rebuilding the index", "Undoing the change", "Rerunning the job", "Understanding the trace", "Withholding the token", "Mistaking the path", "Outrunning the timeout", "Presetting the flags", "Rereading the plan", "Restarting the server", "Preparing a release", "Resetting the cache"].map(pastOfProgressive))
    .toEqual(["Overwrote files", "Resent the request", "Rebuilt the index", "Undid the change", "Reran the job", "Understood the trace", "Withheld the token", "Mistook the path", "Outran the timeout", "Preset the flags", "Reread the plan", "Restarted the server", "Prepared a release", "Reset the cache"]);
  expect(["overwrite", "resend", "rebuild", "undo", "withdraw", "rerun", "reset"].map(base => Object.values(verbForms(base)).join(" / "))).toEqual([
    "overwriting / overwrote / overwritten", "resending / resent / resent", "rebuilding / rebuilt / rebuilt", "undoing / undid / undone",
    "withdrawing / withdrew / withdrawn", "rerunning / reran / rerun", "resetting / reset / reset",
  ]);
});

test("a steer or follow-up claims delivery only once it was sent", () => {
  const states = ["pending", "delivering", "sent", "failed", "cancelled", "unknown"] as const;
  expect(states.map(state => deliveryLabel("steer", state))).toEqual([
    "Steering the agent while it works", "Steering the agent while it works", "Steered the agent while it worked",
    "A message to steer the agent", "A message to steer the agent", "A message to steer the agent",
  ]);
  expect(states.map(state => deliveryLabel("follow_up", state))).toEqual([
    "Queuing as a follow-up", "Queuing as a follow-up", "Queued as a follow-up", "A follow-up message", "A follow-up message", "A follow-up message",
  ]);
  expect(deliveryLabel("prompt", "sent")).toBeNull();
});

test("tool rows say what happened in each state", () => {
  expect((["running", "waiting", "done", "failed", "stopped", "unknown"] as const).map(status => toolSentence("Running tests", status)))
    .toEqual(["Running tests", "Running tests", "Ran tests", "Couldn't finish running tests", "Stopped running tests", "May not have finished running tests"]);
  expect(toolSentence("Running tests", "stopped", "not_started")).toBe("Didn't start running tests");
  expect(toolSentence("Shell", "failed")).toBe("Shell failed");
  expect([toolActivity("read", { path: "a.ts" }), toolActivity("bash", { command: "glab ci status --live" }), toolActivity("bash", { command: "sleep 30" }), toolActivity("read", { path: "xd://recall" }), toolActivity("mcp.weather", {})])
    .toEqual(["Reading a file", "Watching the pipeline", "Waiting 30s", "Recalling memories", "Using mcp.weather"]);
});

test("each activity category is worded active and done", () => {
  const tool = (intent: string, done: boolean, name = "bash", args: unknown = { command: "make" }): ActivityEntry => ({ id: intent, kind: "tool", block: { type: "tool_call", call_id: intent, name, arguments: args as never, intent, result: done ? { text: "", is_error: false } : null }, running: done ? null : { call_id: intent, name, arguments: args, output: "" } as never });
  const detail = (label: string, active: boolean, extra: object = {}): ActivityEntry => ({ id: label, kind: "detail", label, text: "Body text", active, ...extra });
  const line = (entry: ActivityEntry) => { const { lead, text, status } = activityLine(entry); return [lead, text, status]; };
  expect([line(tool("Running tests", false)), line(tool("Running tests", true))]).toEqual([[null, "Running tests", "running"], [null, "Ran tests", "done"]]);
  expect([line(tool("Waiting on the pipeline", false, "bash", { command: "glab ci status --live" })), line(tool("Waiting on the pipeline", true, "bash", { command: "glab ci status --live" }))])
    .toEqual([[null, "Waiting on the pipeline", "waiting"], [null, "Waited on the pipeline", "done"]]);
  expect([line(tool("Editing the parser", false, "edit", {})), line(tool("Editing the parser", true, "edit", {}))]).toEqual([[null, "Editing the parser", "running"], [null, "Edited the parser", "done"]]);
  expect([line(tool("Reading the review skill", false, "read", { path: "skill://review" })), line(tool("", true, "read", { path: "skill://review" }))]).toEqual([[null, "Reading the review skill", "running"], [null, "Read the review skill", "done"]]);
  expect([line(tool("", false, "read", { path: "xd://recall" })), line(tool("", true, "read", { path: "xd://recall" }))]).toEqual([[null, "Recalling memories", "running"], [null, "Recalled memories", "done"]]);
  expect([line(detail("Thinking", true)), line(detail("Thinking", false))]).toEqual([["Thinking", "Body text", "running"], ["Thought", "Body text", "done"]]);
  expect([line(detail("Advisory", true, { severity: "concern" })), line(detail("Advisory", false, { severity: "concern" })), line(detail("Advisory", false))])
    .toEqual([["Advisor is reviewing", "Body text", "running"], ["Advisor raised a concern", "Body text", "done"], ["Advisor noted", "Body text", "done"]]);
  expect(line(detail("Note", false))).toEqual([null, "Body text", null]);
});

// T3's labels, without counts: apps/web/src/components/chat/MessagesTimeline.logic.ts:1184-1190, :1221, :1643; MessagesTimeline.tsx:1377.
test("folds read in T3's words and carry no tool counts", () => {
  expect(foldLabel({ kind: "worked", elapsedMs: 191000 })).toBe("Worked for 3m 11s");
  expect(foldLabel({ kind: "continued", elapsedMs: 42000 })).toBe("Continued for 42s");
  expect(foldLabel({ kind: "stopped", elapsedMs: 62000 })).toBe("You stopped after 1m 2s");
  expect(foldLabel({ kind: "superseded", elapsedMs: 40000 })).toBe("Superseded attempt");
  expect([foldCause({ cause: "steer" }), foldCause({ cause: "error" }), foldCause({})]).toEqual(["Cut off by a steer", "Stopped after an error", null]);
});
// T3 packages/shared/src/orchestrationTiming.ts:34-52: the unit is chosen after rounding.
test("durations format as T3's formatDuration", () => {
  expect([-1, Number.NaN, 0, 0.2, 850, 999.6, 4200, 9949, 9999, 10000, 42000, 59499, 59500, 191000, 3600000, 3605000, 3725000].map(formatDuration))
    .toEqual(["0ms", "0ms", "1ms", "1ms", "850ms", "1000ms", "4.2s", "9.9s", "10s", "10s", "42s", "59s", "1m", "3m 11s", "1h", "1h 5s", "1h 2m 5s"]);
});
