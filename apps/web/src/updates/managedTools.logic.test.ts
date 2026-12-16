import type {
  EnvironmentId,
  ManagedToolOperation,
  ManagedToolStatus,
  ManagedToolsState,
} from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  lastManagedToolsCheck,
  managedInstallOutcome,
  managedToolGroups,
  managedToolProgressLabel,
  type ManagedToolsMachine,
} from "./managedTools.logic";

const offerA = "a".repeat(32);
const offerB = "b".repeat(32);

const status = (overrides: Partial<ManagedToolStatus>): ManagedToolStatus => ({
  tool: "gh",
  label: "GitHub CLI",
  supported: true,
  installation: "ready",
  active: { version: "2.100.0", source: "github" },
  previous: null,
  offer: null,
  checking: false,
  checkedAt: null,
  checkError: null,
  operation: null,
  ...overrides,
});

const machine = (
  id: string,
  tools: ReadonlyArray<ManagedToolStatus>,
  canMaintain = true,
): ManagedToolsMachine => ({
  environmentId: id as EnvironmentId,
  label: id,
  canMaintain,
  state: { automaticChecks: true, tools } satisfies ManagedToolsState,
});

describe("managedToolGroups", () => {
  it("shows skew and updates each machine with the offer it published", () => {
    const [group] = managedToolGroups([
      machine("laptop", [status({ offer: { id: offerA, version: "2.107.0" } })]),
      machine("server", [
        status({
          active: { version: "2.104.0", source: "github" },
          offer: { id: offerB, version: "2.107.0" },
        }),
      ]),
      machine("viewer", [status({ offer: { id: offerA, version: "2.107.0" } })], false),
    ]);
    expect(group?.skewed).toBe(true);
    expect(group?.rows.map((row) => row.action)).toEqual(["update", "update", "update"]);
    expect(group?.updateAll).toEqual([
      { environmentId: "laptop", tool: "gh", offerId: offerA },
      { environmentId: "server", tool: "gh", offerId: offerB },
    ]);
  });

  it("follows a running install, offers rollback only at rest, and leaves unsupported tools out", () => {
    const running = {
      id: "op-1",
      kind: "install" as const,
      offerId: offerA,
      state: "running" as const,
      phase: "waiting" as const,
      version: null,
      message: null,
      startedAt: 1,
      finishedAt: null,
    };
    const groups = managedToolGroups([
      machine("laptop", [
        status({
          previous: { version: "2.99.0", source: "github" },
          offer: { id: offerA, version: "2.107.0" },
          operation: running,
        }),
        status({ tool: "glab", label: "GitLab CLI", supported: false }),
      ]),
    ]);
    expect(groups.map((group) => group.tool)).toEqual(["gh"]);
    const [row] = groups[0]?.rows ?? [];
    expect(row?.running).toBe(running);
    expect(row?.action).toBeNull();
    expect(row?.canRollback).toBe(false);
    expect(groups[0]?.updateAll).toEqual([]);
    expect(managedToolProgressLabel(running)).toBe("Waiting for running sessions to finish…");
  });

  it("offers install, repair and the failure of a stale offer", () => {
    const groups = managedToolGroups([
      machine("laptop", [
        status({
          installation: "missing",
          active: null,
          offer: { id: offerA, version: "2.107.0" },
        }),
        status({
          tool: "glab",
          label: "GitLab CLI",
          installation: "damaged",
          active: { version: "1.138.0", source: "gitlab" },
          offer: { id: offerB, version: "1.138.0" },
          operation: {
            id: "op-2",
            kind: "install",
            offerId: offerB,
            state: "stale",
            phase: null,
            version: null,
            message: null,
            startedAt: 1,
            finishedAt: 2,
          },
        }),
      ]),
    ]);
    expect(groups.map((group) => group.rows[0]?.action)).toEqual(["install", "repair"]);
    expect(groups[1]?.rows[0]?.failure).toBe(
      "A newer release was published before this one installed. Try again.",
    );
    // A missing tool is installed from its own row, not by "Update all machines".
    expect(groups[0]?.updateAll).toEqual([]);
    expect(groups[1]?.updateAll).toEqual([
      { environmentId: "laptop", tool: "glab", offerId: offerB },
    ]);
  });
});

it("reports the latest check across machines", () => {
  expect(
    lastManagedToolsCheck([
      machine("laptop", [status({ checkedAt: 10 })]),
      machine("server", [status({ checkedAt: 30 }), status({ tool: "glab", checkedAt: null })]),
    ]),
  ).toBe(30);
  expect(lastManagedToolsCheck([machine("laptop", [status({})])])).toBeNull();
});

it("settles an install only on its own operation's end", () => {
  const operation = (overrides: Partial<ManagedToolOperation>): ManagedToolOperation => ({
    id: "op-2",
    kind: "install",
    offerId: offerA,
    state: "running",
    phase: "preparing",
    version: null,
    message: null,
    startedAt: 1,
    finishedAt: null,
    ...overrides,
  });
  const started = operation({});
  const withOperation = (overrides: Partial<ManagedToolOperation>) =>
    status({ operation: operation(overrides) });
  // Right after admission the state can still carry the previous operation.
  expect(managedInstallOutcome(started, withOperation({ id: "op-1", state: "failed" }))).toBe(
    undefined,
  );
  expect(managedInstallOutcome(started, withOperation({ phase: "downloading" }))).toBe(undefined);
  expect(managedInstallOutcome(started, withOperation({ state: "succeeded" }))).toBe(true);
  expect(managedInstallOutcome(started, withOperation({ state: "failed" }))).toBe(false);
  expect(managedInstallOutcome(started, withOperation({ state: "stale" }))).toBe(false);
});
