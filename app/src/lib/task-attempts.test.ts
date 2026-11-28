import { expect, test } from "bun:test";
import { attemptKey, attemptRecoveryCommand, canResumeAttempt, canStop, holdsWriter, pendingHandoffs, primaryAttemptAction, replaceAttemptPage } from "./task-attempts";
import type { FleetAttempt, PrimaryAttemptAction } from "./task-attempts";
import * as attemptHelpers from "./task-attempts";
import { compileModule } from "svelte/compiler";
import { readFile } from "node:fs/promises";
import type { TaskAttemptHistory } from "@melonsmasher/noli-contracts";

function history(id: string, state: TaskAttemptHistory["admission"]["state"] = "active", revision = 1): TaskAttemptHistory {
  const issue = { origin: "https://forge.example.test", account: "019a12a0-0000-7000-8000-000000000001", repository: { provider: "gitlab" as const, project_id: "101" }, kind: "issue" as const, resource: { type: "gitlab" as const, id: "1790", number: "179" }, web_url: "https://forge.example.test/group/project/-/issues/179" };
  return {
    attempt: { role: "writer", association: { attempt_id: id, issue, provenance: { issue, context: { repository: { origin: issue.origin, id: issue.repository }, account: issue.account, authorization_generation: 1, binding_generation: 1, origin_revision: 1, ca_policy: null }, snapshot_revision: "fixture", fetched_ms: 1 }, machine_id: "fixture-server", project_id: "project", thread_id: `thread-${id}`, workspace: null }, phase: "active", revision: 1, base: "refs/heads/main", base_oid: "a".repeat(40), branch: `noli/${id}`, workspace_path: `/isolated/${id}`, branch_created: true, worktree_created: true, thread_created: true, seed_created: true, watcher_id: "watcher", settings: { approval: "agent_default", model: null, thinking: null, profile: null, auto_compaction: null, extended_context: null, prewalk: null }, created_ms: 1, updated_ms: 1, blocked_reason: null },
    admission: { attempt_id: id, role: "writer", state, revision, created_ms: 1, updated_ms: 1 }, handoffs: [], acceptance: null, snapshot: null, lifecycle: [],
  };
}

test("uncertain and reserved writers retain ownership without presenting compensation as Stop", () => {
  for (const state of ["reserved", "active", "stopping", "recovery_required"] as const) expect(holdsWriter(history("a", state))).toBe(true);
  for (const state of ["stopped", "released"] as const) expect(holdsWriter(history("a", state))).toBe(false);
  expect(canStop(history("a", "reserved"))).toBe(false);
  expect(canStop(history("a", "recovery_required"))).toBe(true);
  const reviewer = history("reviewer"); reviewer.admission.role = "reviewer";
  expect(holdsWriter(reviewer)).toBe(false);
});

test("a failed or restart-interrupted attempt reads as needing recovery, not as starting", () => {
  const blocked = (state: TaskAttemptHistory["admission"]["state"], phase: TaskAttemptHistory["attempt"]["phase"]) => {
    const sample = history("blocked", state);
    sample.attempt.phase = phase;
    sample.attempt.blocked_reason = "Interrupted by a server restart. Resume or compensate it.";
    return sample;
  };
  expect(attemptHelpers.admissionLabel(blocked("reserved", "worktree"))).toBe("Needs recovery");
  expect(attemptHelpers.admissionLabel(blocked("stopped", "compensating"))).toBe("Couldn't finish removing unused resources. Needs recovery");
  expect(attemptHelpers.admissionLabel(blocked("reserved", "compensated"))).toBe("Creation cancelled");
  expect(attemptHelpers.admissionLabel(history("starting", "reserved"))).toBe("Starting");
});

test("fleet identity includes the source server and paging cannot roll revision back", () => {
  const left: FleetAttempt = { machineId: "left", serverId: "server-left", history: history("same-id", "stopped", 4) };
  const right: FleetAttempt = { machineId: "right", serverId: "server-right", history: history("same-id") };
  expect(attemptKey(left)).not.toBe(attemptKey(right));
  const rows = replaceAttemptPage([left, right], "left", "server-left", { attempts: [history("same-id", "active", 2)], next: null }, true);
  expect(rows).toHaveLength(2);
  expect(rows.find(row => row.machineId === "left")?.history.admission.state).toBe("stopped");
  const replaced = replaceAttemptPage(rows, "left", "replacement-server", { attempts: [history("new-id")], next: null }, false);
  expect(replaced.some(row => row.serverId === "server-left")).toBe(false);
  expect(replaced.some(row => row.serverId === "server-right")).toBe(true);
});

test("only the destination offers retry for an undelivered immutable link", () => {
  const source = history("source"); const destination = history("destination");
  const delivery = { handoff: { handoff_id: "handoff", source: { server_id: "source-server", association: source.attempt.association }, destination: { server_id: "destination-server", association: destination.attempt.association }, context: { type: "identity_only" as const }, source_stop_revision: null, created_ms: 1 }, peer_machine_id: "source-machine", peer_recorded: false };
  source.handoffs = [delivery]; destination.handoffs = [delivery];
  expect(pendingHandoffs({ machineId: "source-machine", serverId: "source-server", history: source })).toEqual([]);
  expect(pendingHandoffs({ machineId: "destination-machine", serverId: "destination-server", history: destination })).toEqual([delivery]);
  delivery.peer_recorded = true;
  expect(pendingHandoffs({ machineId: "destination-machine", serverId: "destination-server", history: destination })).toEqual([]);
});

test("every admission/saga combination preserves Stop, continuation, creation recovery and read-only outcomes", () => {
  const phases: TaskAttemptHistory["attempt"]["phase"][] = ["reserved", "branch", "worktree", "thread", "seed", "watcher", "active", "compensating", "compensated"];
  const states: TaskAttemptHistory["admission"]["state"][] = ["reserved", "active", "stopping", "recovery_required", "stopped", "released"];
  const admissionAction = { reserved: "cancel", active: "stop", stopping: "history", recovery_required: "stop", stopped: "continue", released: "history" } as const;
  for (const state of states) for (const phase of phases) {
    const value = history(`${state}-${phase}`, state); value.attempt.phase = phase;
    const expected = phase === "compensated" ? "history" : phase === "compensating" ? "compensate" : state === "reserved" && phase === "active" ? "resume" : admissionAction[state];
    expect(primaryAttemptAction(value)).toBe(expected);
    const creationRecovery = state === "reserved" && phase !== "compensating" && phase !== "compensated";
    expect(canResumeAttempt(value)).toBe(creationRecovery);
    expect(attemptRecoveryCommand(value, "resume")).toBe(creationRecovery ? "tasks.resume" : null);
    expect(attemptRecoveryCommand(value, "compensate")).toBe(phase === "active" || phase === "compensated" ? null : "tasks.compensate");
  }
});

interface AttemptConsumer {
  primary: () => PrimaryAttemptAction;
  resume: () => Promise<void>;
  remove: () => Promise<void>;
  continue: () => void;
  confirmStop: () => void;
  stop: () => Promise<void>;
  state: () => { continuation: string | null; confirmStop: string | null; error: string };
}
interface AttemptRequest { machine: string; command: Record<string, unknown>; resolve: (value: unknown) => void }

// Compile the actual rune-backed script with native request seams, not copied handlers.
async function attemptConsumer(sample: TaskAttemptHistory) {
  const source = await readFile(new URL("components/issues/TaskAttempts.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  type MachineAuthority"), end = source.indexOf("</script>", start);
  if (start < 0 || end < start) throw new Error("Missing actual TaskAttempts consumer script");
  const requests: AttemptRequest[] = [];
  const code = `
    import { untrack } from "svelte";
    export function mount(sample, helpers, send) {
      let api;
      const dispose = $effect.root(() => {
        const { admissionLabel, attemptKey, attemptRecoveryCommand, attemptRoleLabel, canResumeAttempt, canStop, holdsWriter, primaryAttemptAction, replaceAttemptPage } = helpers;
        const machineId = "machine", projectId = "project", issue = sample.attempt.association.issue;
        const inspectAttemptId = null, oninspect = undefined;
        const store = $state({
          machines: [{ machine: { id: machineId, label: "Machine", transport: { kind: "mesh", instance_id: "mesh-machine" } }, state: { state: "connected", server: { server_id: "server" } } }],
          servers: { machine: { generation: 1, info: { server_id: "server", forges: [] }, threads: {} } },
          view: "tasks", isConnected: () => true, machineLabel: () => "Machine", openThread: async () => {}, openLink: async () => {}
        });
        const readAttemptPage = async () => ({ attempts: [sample], next: null });
        const clientCall = send, meshStatus = async () => ({ instance_id: "local-instance" });
        ${source.slice(start, end)}
        api = {
          primary: () => primaryAttemptAction(rows[0].history),
          resume: () => recover(rows[0], "resume"), remove: () => recover(rows[0], "compensate"),
          continue: () => chooseContinuation(rows[0]), confirmStop: () => selectStop(rows[0]), stop: () => stop(rows[0], false),
          state: () => ({ continuation: continuation?.history.attempt.association.attempt_id ?? null, confirmStop, error })
        };
      });
      return { api: () => api, dispose };
    }
  `;
  const js = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  const compiled = compileModule(js, { filename: "attempt-actions.svelte.js", generate: "client", dev: false }).js.code;
  const internal = new URL("../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  // This test loads a runtime-compiled consumer and its exact client runtime, not Bun's default server entry.
  const { flush, tick } = await import(internal);
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const mounted = module.mount(sample, attemptHelpers, (machine: string, command: Record<string, unknown>) => {
    const { promise, resolve } = Promise.withResolvers<unknown>();
    requests.push({ machine, command, resolve });
    return promise;
  });
  async function settle() { flush(); await Promise.resolve(); await tick(); flush(); }
  await settle();
  return { api: mounted.api() as AttemptConsumer, requests, settle, dispose: mounted.dispose as () => void };
}

test("stopped actual consumer selects separate continuation and never dispatches Resume", async () => {
  const sample = history("stopped", "stopped", 7);
  const consumer = await attemptConsumer(sample);
  try {
    expect(consumer.api.primary()).toBe("continue");
    await consumer.api.resume();
    expect(consumer.requests).toEqual([]);
    consumer.api.continue();
    expect(consumer.api.state().continuation).toBe("stopped");
    expect(consumer.requests).toEqual([]);
  } finally { consumer.dispose(); }
});

test("uncertain actual consumer requires exact native Stop confirmation before continuation", async () => {
  const sample = history("uncertain", "recovery_required", 9);
  const consumer = await attemptConsumer(sample);
  try {
    expect(consumer.api.primary()).toBe("stop");
    await consumer.api.resume();
    expect(consumer.requests).toEqual([]);
    consumer.api.confirmStop();
    expect(consumer.api.state().confirmStop).not.toBeNull();
    expect(consumer.requests).toEqual([]);
    const stop = consumer.api.stop();
    expect(consumer.requests[0]?.command).toEqual({ command: "tasks.attempt_stop", request: { attempt_id: "uncertain", expected_revision: 9 } });
    consumer.requests[0]!.resolve({ result: { state: "stopped", attempt_id: "wrong-attempt" } });
    await stop;
    expect(consumer.api.state().continuation).toBeNull();
    expect(consumer.api.state().confirmStop).not.toBeNull();
    await consumer.settle();
    const confirmed = consumer.api.stop();
    sample.admission.state = "stopped"; sample.admission.revision++;
    consumer.requests[1]!.resolve({ result: { state: "stopped", attempt_id: "uncertain" } });
    await confirmed; await consumer.settle();
    expect(consumer.api.state().confirmStop).toBeNull();
    expect(consumer.api.primary()).toBe("continue");
    consumer.api.continue();
    expect(consumer.api.state().continuation).toBe("uncertain");
  } finally { consumer.dispose(); }
});

test("actual reserved recovery and compensation use their existing distinct native commands", async () => {
  for (const phase of ["worktree", "active", "compensating", "compensated"] as const) {
    const sample = history(`reserved-${phase}`, "reserved"); sample.attempt.phase = phase;
    const consumer = await attemptConsumer(sample);
    try {
      const recovering = consumer.api.resume();
      if (phase === "worktree" || phase === "active") {
        expect(consumer.requests[0]?.command).toEqual({ command: "tasks.resume", project_id: "project", attempt_id: sample.attempt.association.attempt_id });
        consumer.requests[0]!.resolve({ result: { ...sample.attempt, thread_created: false } });
      } else expect(consumer.requests).toEqual([]);
      await recovering; await consumer.settle();
      if (phase === "compensating") {
        expect(consumer.api.primary()).toBe("compensate");
        const removal = consumer.api.remove();
        expect(consumer.requests[0]?.command).toEqual({ command: "tasks.compensate", project_id: "project", attempt_id: sample.attempt.association.attempt_id });
        consumer.requests[0]!.resolve({ result: { ...sample.attempt, phase: "compensated" } });
        await removal;
      }
      if (phase === "compensated") {
        expect(consumer.api.primary()).toBe("history");
        await consumer.api.remove();
        expect(consumer.requests).toEqual([]);
      }
    } finally { consumer.dispose(); }
  }
});
