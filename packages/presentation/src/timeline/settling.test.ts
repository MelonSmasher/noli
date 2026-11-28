/// <reference types="bun" />
import { describe, expect, test } from "bun:test";
import type { LiveState } from "@melonsmasher/noli-contracts";
import { STUCK_AFTER_MS, settlingStatus, observeProgress, progressAge, pendingBackgroundWork, pendingWorkElapsed } from "./settling";

const live = (over: Partial<LiveState> = {}): LiveState => ({
  process: "live",
  process_detail: null,
  session: { activity: "idle", model: null, thinking: null, context: null, session_name: null, tokens_per_second: null, native_settlement: { settled: false, queued: 1, pending_async_work: false } },
  capabilities: [],
  queue: { steering: [], follow_up: [] },
  statuses: [],
  widgets: [],
  subagents: [],
  agent_controls: null,
  running_tools: [],
  work: null,
  progress_ms: 1_000,
  progress_observed_ms: 2_000,
  ...over,
});

describe("settling status", () => {
  test("only a live waiting or settling thread is explained", () => {
    expect(settlingStatus("running", live(), 2_000)).toBeNull();
    expect(settlingStatus("idle", live(), 2_000)).toBeNull();
    expect(settlingStatus("settling", live({ process: "exited" }), 2_000)).toBeNull();
    expect(settlingStatus("settling", null, 2_000)).toBeNull();
    expect(settlingStatus("waiting", live(), 2_000)).not.toBeNull();
  });

  const work = (over: Partial<NonNullable<LiveState["work"]>> = {}): NonNullable<LiveState["work"]> => ({
    settled: false, streaming: false, admitted_submission: false, queued: 0, hidden_queued: 0, pending_async_work: false, jobs: [], undelivered_results: 0, ...over,
  });
  const job = { id: "bg_1", kind: "bash" as const, label: "glab ci status --live", started_ms: 1, agent_id: null };

  test("background jobs only: waiting on the job, not queued input", () => {
    const status = settlingStatus("settling", live({ work: work({ pending_async_work: true, jobs: [job] }) }), 2_000)!;
    expect(status.wait).toBe("jobs");
    expect(status.summary).toBe("Waiting on 1 background job");
    expect(status.explanation).toContain("background work");
    expect(status.explanation).not.toContain("queued");
    expect(status.jobs.map((j) => j.id)).toEqual(["bg_1"]);
    const two = settlingStatus("settling", live({ work: work({ pending_async_work: true, jobs: [job, { ...job, id: "bg_2" }], undelivered_results: 1 }) }), 2_000)!;
    expect(two.summary).toBe("Waiting on 2 background jobs · 1 finished job result not yet delivered");
    expect(settlingStatus("settling", live({ work: work({ pending_async_work: true }) }), 2_000)!.summary).toBe("Waiting on background work");
  });

  test("queued input only: names the input, not background work", () => {
    const status = settlingStatus("settling", live({ work: work({ queued: 2, hidden_queued: 1 }) }), 2_000)!;
    expect(status.wait).toBe("input");
    expect(status.summary).toBe("1 queued message outside the chat · 1 queued message");
    expect(status.explanation).toContain("queued input");
    expect(status.explanation).not.toContain("background");
    expect(status.jobs).toEqual([]);
    expect(settlingStatus("settling", live({ work: work({ admitted_submission: true }) }), 2_000)!.summary).toBe("A submission is being admitted");
  });

  test("both: names the jobs first, then the queued input", () => {
    const status = settlingStatus("settling", live({
      work: work({ queued: 3, hidden_queued: 1, pending_async_work: true, jobs: [job], undelivered_results: 2 }),
    }), 2_000)!;
    expect(status.wait).toBe("both");
    expect(status.summary).toBe("Waiting on 1 background job · 2 finished job results not yet delivered · 1 queued message outside the chat · 2 queued messages");
    expect(status.explanation).toContain("background work");
    expect(status.explanation).toContain("queued input");
  });

  test("both: undetailed background work is still named alongside queued input or an admitted submission", () => {
    const queued = settlingStatus("settling", live({ work: work({ queued: 1, pending_async_work: true }) }), 2_000)!;
    expect(queued).toMatchObject({ wait: "both", summary: "Waiting on background work · 1 queued message" });
    expect(queued.explanation).toContain("background work");
    expect(queued.explanation).toContain("queued input");
    const admitted = settlingStatus("settling", live({ work: work({ admitted_submission: true, pending_async_work: true }) }), 2_000)!;
    expect(admitted).toMatchObject({ wait: "both", summary: "Waiting on background work · a submission is being admitted" });
  });

  test("quiet background jobs are expected, not a warning; quiet queued input still needs attention", () => {
    const quiet = STUCK_AFTER_MS + 2_000;
    const jobs = live({ work: work({ pending_async_work: true, jobs: [job] }) });
    observeProgress(jobs, 0);
    expect(settlingStatus("settling", jobs, quiet)).toMatchObject({ stuck: true, attention: false });
    const both = live({ work: work({ queued: 1, pending_async_work: true, jobs: [job] }) });
    observeProgress(both, 0);
    expect(settlingStatus("settling", both, quiet)).toMatchObject({ stuck: true, attention: true });
    const input = live({ work: work({ queued: 1 }) });
    observeProgress(input, 0);
    expect(settlingStatus("settling", input, quiet)).toMatchObject({ stuck: true, attention: true });
  });

  test("falls back to native get_state fields when the bridge snapshot is missing", () => {
    expect(settlingStatus("settling", live(), 2_000)).toMatchObject({ wait: "input", summary: "1 queued message" });
    const async = live({ session: { ...live().session!, native_settlement: { settled: false, queued: 0, pending_async_work: true } } });
    expect(settlingStatus("settling", async, 2_000)).toMatchObject({ wait: "jobs", summary: "Waiting on background work" });
    const none = live({ session: { ...live().session!, native_settlement: null } });
    expect(settlingStatus("settling", none, 2_000)).toMatchObject({ wait: "other", summary: "The agent reports unsettled work" });
  });

  test("is possibly stuck only after the full quiet period, and never without an observation", () => {
    const state = live();
    observeProgress(state, 100);
    expect(settlingStatus("settling", state, 100 + STUCK_AFTER_MS - 1_001)?.stuck).toBe(false);
    expect(settlingStatus("settling", state, 100 + STUCK_AFTER_MS - 1_000)?.stuck).toBe(true);
    expect(settlingStatus("settling", live({ progress_ms: null }), 10 * STUCK_AFTER_MS)?.stuck).toBe(false);
  });

  test("server clock offsets do not change quiet age; reconnect includes preexisting quiet time", () => {
    for (const offset of [-600_000, 600_000]) {
      const state = live({ progress_ms: 1_000_000 + offset, progress_observed_ms: 1_120_000 + offset });
      observeProgress(state, 50);
      expect(progressAge(state, 80)).toBe(120_030);
      expect(settlingStatus("settling", state, 50 + 180_000)?.stuck).toBe(true);
      state.progress_ms = 1_130_000 + offset;
      state.progress_observed_ms = 1_130_000 + offset;
      observeProgress(state, 200_000);
      expect(progressAge(state, 200_001)).toBe(1);
      expect(settlingStatus("settling", state, 200_001)?.stuck).toBe(false);
    }
  });

  test("missing observations and backwards server clocks cannot invent quiet time", () => {
    const state = live({ progress_observed_ms: null });
    observeProgress(state, 100);
    expect(progressAge(state, 900_000)).toBeNull();
    state.progress_observed_ms = 999;
    observeProgress(state, 100);
    expect(progressAge(state, 900_000)).toBeNull();
  });
});

describe("named background work", () => {
  const work: NonNullable<LiveState["work"]> = { settled: false, streaming: false, admitted_submission: false, queued: 0, hidden_queued: 0, pending_async_work: true, jobs: [], undelivered_results: 0 };
  const child = { id: "luna", agent: "Luna", description: "Review src/math.ts", status: "running", kind: "sub" as const, state: "running" as const, live: true, streaming: false, created_at: 1_000, duration_ms: 100, tool_count: 0, tokens: 0, cost: 0 };
  const job = { id: "ci", kind: "bash" as const, label: "glab ci status --live", started_ms: 1_000, agent_id: null };
  const wait = { call_id: "wait", name: "functions.wait", arguments: { i: "Waiting for review" }, intent: "Waiting for review", output: "" };

  test("names the subagent and deduplicates its native job and roster entries", () => {
    const state = live({ work: { ...work, jobs: [{ ...job, kind: "task", agent_id: child.id }] }, subagents: [child], agent_controls: { agents: [child] } as LiveState["agent_controls"] });
    expect(pendingBackgroundWork("waiting", state)).toMatchObject({ title: "Waiting on subagent Review src/math.ts", waiting: true });
    expect(pendingBackgroundWork("waiting", state)!.items).toHaveLength(1);
  });

  test("groups subagents first, then commands, and removes completed dependencies on events", () => {
    const state = live({ work: { ...work, jobs: [job] }, subagents: [child, { ...child, id: "sol", description: "Write tests" }], running_tools: [wait] });
    expect(pendingBackgroundWork("waiting", state)!.title).toBe("Waiting on 2 subagents and 1 command");
    expect(pendingBackgroundWork("waiting", state)!.items.map(item => item.label)).toEqual(["Review src/math.ts", "Write tests", job.label]);
    state.subagents = [{ ...child, status: "completed" }];
    expect(pendingBackgroundWork("waiting", state)!.title).toBe(`Waiting on command ${job.label}`);
    state.work = { ...work, jobs: [], settled: true, pending_async_work: false };
    state.running_tools = [];
    expect(pendingBackgroundWork("idle", state)).toBeNull();
  });

  test("explicit wait uses tool intent and a foreground CI watcher uses its exact command", () => {
    const state = live({ running_tools: [wait] });
    expect(pendingBackgroundWork("waiting", state)!.title).toBe("Waiting on background task Waiting for review");
    state.running_tools = [{ ...wait, name: "bash", arguments: { command: job.label } }];
    expect(pendingBackgroundWork("waiting", state)!.title).toBe(`Waiting on command ${job.label}`);
  });

  test("nonblocking children say Running and generation hides the banner", () => {
    const state = live({ work: { ...work, pending_async_work: false }, subagents: [child] });
    expect(pendingBackgroundWork("running", state)!.title).toBe("Running: Review src/math.ts");
    state.work!.streaming = true;
    expect(pendingBackgroundWork("running", state)).toBeNull();
    state.work!.streaming = false;
    state.session!.activity = "running";
    expect(pendingBackgroundWork("running", state)).toBeNull();
    state.session!.activity = "idle";
    state.process = "exited";
    expect(pendingBackgroundWork("waiting", state)).toBeNull();
  });

  test("unknown work stays honest and elapsed time never becomes negative", () => {
    expect(pendingBackgroundWork("waiting", live({ work }))!.title).toBe("Waiting on background work");
    expect(pendingWorkElapsed(null, 2_000)).toBe("Start time unavailable");
    expect(pendingWorkElapsed(3_000, 2_000)).toBe("0s");
    expect(pendingWorkElapsed(1_000, 66_000)).toBe("1m 5s");
    expect(pendingWorkElapsed(1_000, 3_661_000)).toBe("1h 1m");
  });
});
