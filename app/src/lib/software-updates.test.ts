import { expect, test } from "bun:test";
import type { OmpSetup, UiCommand } from "@melonsmasher/noli-contracts";
import { machine, offer, updatesFeature } from "../../test/fixtures/software-updates";
import { ProviderUpdates } from "./software-updates.svelte";

const release = offer("codex-13", "1.3");
const running = { id: "external", offer: release.offer!.id, state: "running", started_ms: 123 } as const;
const succeeded = { ...running, state: "succeeded", version: "1.3", finished_ms: 124 } as const;

function fixture(features?: string[]) {
  const machines = [machine("studio", "Studio", features)];
  const setup: OmpSetup = { codex_update: release };
  const server = { generation: 1, infoReady: true, info: { omp_setup: setup, started_ms: 10, source_revision: "initial" } };
  const servers = { studio: server };
  const calls: { machineId: string; command: UiCommand }[] = [];
  let call = async (_: UiCommand): Promise<unknown> => undefined;
  const coordinator = new ProviderUpdates({ machines, servers, machine: (id) => machines.find((view) => view.machine.id === id) }, (machineId, command) => {
    calls.push({ machineId, command });
    return call(command);
  });
  return { machines, server, setup, calls, coordinator, setCall(next: typeof call) { call = next; } };
}

test("acceptance and a no-op recheck preserve pending until the matching operation settles", async () => {
  const { setup, calls, coordinator } = fixture();
  await coordinator.install("studio", "codex", release.offer!.id);
  expect(calls).toEqual([{ machineId: "studio", command: { command: "codex.update", offer: "codex-13", operation_id: expect.any(String) } }]);
  const id = coordinator.status("studio", "codex").pending!.operationId;
  expect(id).toMatch(/^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/);
  setup.codex_update = { ...release, checked_ms: 200 };
  coordinator.reconcile();
  expect(coordinator.status("studio", "codex").pending?.operationId).toBe(id);
  await coordinator.install("studio", "codex", "codex-13");
  expect(calls).toHaveLength(1);
  setup.codex_update = { ...release, operation: { ...running, id }, updating: true, phase: "pending_activation" };
  coordinator.reconcile();
  expect(coordinator.groups()[0]?.rows[0]?.progress).toBe("Waiting to activate…");
  setup.codex_update = { ...release, operation: { ...succeeded, id }, current_version: "1.3", available_version: null, offer: null };
  coordinator.reconcile();
  expect(coordinator.status("studio", "codex").pending).toBeUndefined();
  expect(coordinator.groups()[0]?.rows[0]?.state).toBe("succeeded");
});

const interrupted = "The update was interrupted or replaced. Check for updates and try again.";

test("an acknowledged update survives the cached reconnect state but clears on a restarted server snapshot", async () => {
  const { setup, machines, server, calls, coordinator } = fixture();
  await coordinator.install("studio", "codex", "codex-13");
  const id = coordinator.status("studio", "codex").pending!.operationId;
  setup.codex_update = { ...release, operation: { ...running, id }, updating: true };
  coordinator.reconcile();

  const connected = machines[0]!.state;
  machines[0]!.state = { state: "reconnecting", attempt: 1, reason: "offline", code: "connection.closed", retry_in_ms: 100 };
  server.generation++;
  server.infoReady = false;
  coordinator.reconcile();
  machines[0]!.state = connected;
  coordinator.reconcile();
  expect(coordinator.status("studio", "codex").pending?.operationId).toBe(id);

  setup.codex_update = release;
  server.info = { omp_setup: setup, started_ms: 20, source_revision: "restarted" };
  server.infoReady = true;
  coordinator.reconcile();
  expect(coordinator.status("studio", "codex").pending).toBeUndefined();
  expect(coordinator.groups()[0]?.rows[0]).toMatchObject({ offerId: "codex-13", ready: true, failure: interrupted });
  await coordinator.install("studio", "codex", "codex-13");
  expect(calls).toHaveLength(2);
  expect(coordinator.status("studio", "codex").pending?.operationId).not.toBe(id);
});

test("an admission acknowledged without an operation clears pending on a fresh idle publication", async () => {
  const { setup, server, setCall, coordinator } = fixture();
  const ack = Promise.withResolvers<void>();
  setCall(() => ack.promise);
  const install = coordinator.install("studio", "codex", "codex-13");
  setup.codex_update = { ...release, operation: { ...succeeded, offer: "old-offer" } };
  server.info = { ...server.info, source_revision: "fresh" };
  coordinator.reconcile();
  expect(coordinator.status("studio", "codex").pending).toBeDefined();

  ack.resolve();
  await install;
  coordinator.reconcile();
  expect(coordinator.status("studio", "codex").pending).toBeUndefined();
  expect(coordinator.status("studio", "codex")).toMatchObject({ ready: true, failure: { text: interrupted } });
  expect(coordinator.status("studio", "claude_code").failure).toBeNull();
  setup.codex_update = offer("codex-14", "1.4");
  expect(coordinator.status("studio", "codex").failure).toBeNull();
});

test("an acknowledged join follows the running operation through reconnect and completion", async () => {
  const { setup, server, coordinator } = fixture();
  await coordinator.install("studio", "codex", "codex-13");
  setup.codex_update = { ...release, operation: running, updating: true };
  server.info = { ...server.info, source_revision: "running" };
  coordinator.reconcile();

  server.generation++;
  coordinator.reconcile();
  expect(coordinator.status("studio", "codex").pending).toBeDefined();
  setup.codex_update = { ...release, operation: succeeded, current_version: "1.3", available_version: null, offer: null };
  server.info = { ...server.info, source_revision: "done" };
  coordinator.reconcile();
  expect(coordinator.status("studio", "codex").pending).toBeUndefined();
  expect(coordinator.groups()[0]?.rows[0]).toMatchObject({ state: "succeeded", offerId: "codex-13" });
});

test("a failed admission is scoped to its offer, can retry, and shows the next undismissed target", async () => {
  const { setup, calls, setCall, coordinator } = fixture();
  setCall(async () => { throw new Error("Reconnect and retry."); });
  await coordinator.install("studio", "codex", "codex-13");
  expect(coordinator.status("studio", "codex")).toMatchObject({ ready: true, failure: { text: "Reconnect and retry." } });
  await coordinator.install("studio", "codex", "codex-13");
  expect(calls[0]?.command).not.toEqual(calls[1]?.command);
  coordinator.dismiss("studio", "codex", "codex-13");
  expect(coordinator.groups()).toHaveLength(0);
  setup.codex_update = offer("codex-14", "1.4");
  expect(coordinator.groups()[0]).toMatchObject({ version: "1.4", rows: [{ ready: true }] });
  expect(coordinator.status("studio", "codex").failure).toBeNull();
});

test("legacy updates send unit commands and never report verified success", async () => {
  const { setup, calls, coordinator } = fixture([updatesFeature]);
  await coordinator.install("studio", "codex", "1.3");
  expect(calls).toEqual([{ machineId: "studio", command: { command: "codex.update" } }]);
  setup.codex_update = { ...release, current_version: "1.3", available_version: null, operation: succeeded };
  expect(coordinator.groups()).toHaveLength(0);
});

test("unsupported machines and first-time installs do not offer upgrades", async () => {
  const unsupported = fixture([]);
  expect(unsupported.coordinator.groups()).toHaveLength(0);
  await unsupported.coordinator.install("studio", "codex", "codex-13");
  expect(unsupported.calls).toHaveLength(0);
  const { setup, calls, coordinator } = fixture();
  setup.codex_update = { ...release, current_version: null };
  expect(coordinator.groups()).toHaveLength(0);
  await coordinator.install("studio", "codex", "codex-13");
  expect(calls).toHaveLength(0);
  await coordinator.install("studio", "codex", "codex-13", true);
  const id = coordinator.status("studio", "codex").pending!.operationId;
  setup.codex_update = { ...release, operation: { ...succeeded, id }, current_version: "1.3", available_version: null, offer: null };
  coordinator.reconcile();
  expect(coordinator.status("studio", "codex").initialInstall).toBe(true);
  expect(coordinator.groups()).toHaveLength(0);
  expect(calls).toHaveLength(1);
});

test("offline previously capable machines retain a disabled row; Claude SDK releases group separately", () => {
  const { setup, machines, coordinator } = fixture();
  setup.claude_code_update = offer("claude-20", "1.0", "0.2.0");
  coordinator.reconcile();
  machines[0]!.state = { state: "reconnecting", attempt: 1, reason: "offline", code: "connection.closed", retry_in_ms: 100 };
  expect(coordinator.groups()[0]?.rows[0]).toMatchObject({ ready: false, reason: "Offline. Reconnect to update." });
  setup.claude_code_update = { ...offer("claude-21", "1.0", "0.2.1"), operation: {
    ...succeeded, offer: "claude-20", version: "1.0", sdk_version: "0.2.0",
  } };
  expect(coordinator.groups().filter(group => group.kind === "claude_code").map(group => group.sdkVersion)).toEqual(["0.2.1", "0.2.0"]);
});
