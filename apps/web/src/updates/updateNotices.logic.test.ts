import type {
  EnvironmentId,
  ManagedToolOperation,
  ManagedToolStatus,
  MeshUpdateStatus,
} from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  appKey,
  appUpdateItem,
  dismissalId,
  lostAppUpdateItem,
  machinesToAsk,
  toolUpdateItems,
} from "./updateNotices.logic";

const BOX = "box" as EnvironmentId;
const OFFER = "a".repeat(32);
const idle = { machine: "studio", started: new Map<string, string>(), pending: new Set<string>() };

const tool = (overrides: Partial<ManagedToolStatus>): ManagedToolStatus => ({
  tool: "claude-code",
  label: "Claude Code",
  supported: true,
  installation: "ready",
  active: { version: "2.1.0", source: "npm" },
  previous: null,
  offer: { id: OFFER, version: "2.2.0" },
  checking: false,
  checkedAt: null,
  checkError: null,
  operation: null,
  ...overrides,
});
const operation = (overrides: Partial<ManagedToolOperation>): ManagedToolOperation => ({
  id: "op",
  kind: "install",
  offerId: OFFER,
  state: "running",
  phase: "downloading",
  version: null,
  message: null,
  startedAt: 1,
  finishedAt: null,
  ...overrides,
});
const tools = (status: ManagedToolStatus, context = idle) =>
  toolUpdateItems(BOX, { automaticChecks: true, tools: [status] }, context);

describe("toolUpdateItems", () => {
  it("names the tool, its version and its machine, and nothing without an update", () => {
    expect(tools(tool({}))).toMatchObject([
      { name: "Claude Code", version: "2.2.0", machine: "studio", state: "offer" },
    ]);
    expect(tools(tool({ offer: null }))).toEqual([]);
    // Setting up a tool that was never installed is not an update.
    expect(tools(tool({ installation: "missing", active: null }))).toEqual([]);
  });

  it("follows a click through to done or failed", () => {
    const key = tools(tool({}))[0]!.key;
    const clicked = { ...idle, started: new Map([[key, "2.1.0"]]), pending: new Set([key]) };
    // Before the machine answers, so a second click has nothing to press.
    expect(tools(tool({}), clicked)).toMatchObject([{ state: "running", target: null }]);
    expect(tools(tool({ operation: operation({}) }))).toMatchObject([
      { state: "running", detail: "Downloading…" },
    ]);
    // The offer is withdrawn while the old version is still active: never name the old one.
    expect(
      tools(tool({ offer: null, operation: operation({ phase: "activating" }) })),
    ).toMatchObject([{ state: "running", version: null }]);
    expect(
      tools(tool({ operation: operation({ state: "failed", message: "No space left" }) })),
    ).toMatchObject([{ state: "failed", detail: "No space left", target: { offerId: OFFER } }]);
    const updated = tool({ offer: null, active: { version: "2.2.0", source: "npm" } });
    expect(tools(updated, { ...clicked, pending: new Set() })).toMatchObject([
      { state: "done", version: "2.2.0" },
    ]);
    // Updated elsewhere: nobody here asked, so nothing is announced.
    expect(tools(updated)).toEqual([]);
  });

  it("shows again at the next version after a dismissal", () => {
    const [first] = tools(tool({}));
    const [next] = tools(tool({ offer: { id: "b".repeat(32), version: "2.3.0" } }));
    expect(dismissalId(first!)).not.toBe(dismissalId(next!));
  });
});

describe("appUpdateItem", () => {
  const app = { environmentId: BOX, instanceId: "peer" };
  // The click names what the row showed, whatever is offered by the time it arrives.
  const target = { kind: "app", ...app, release: "1.1.0" } as const;
  const status = (overrides: Partial<MeshUpdateStatus>): MeshUpdateStatus => ({
    v: 1,
    version: "1.0.0",
    canUpdate: true,
    ...overrides,
  });
  const offer = { version: "1.1.0" };

  it("shows Noli's update only where a click installs it", () => {
    expect(appUpdateItem(app, status({ offer }), idle)).toMatchObject({
      name: "Noli",
      version: "1.1.0",
      state: "offer",
      target,
    });
    expect(appUpdateItem(app, status({}), idle)).toBeNull();
    const desktop = status({ offer, canUpdate: false, reason: "desktop" });
    expect(appUpdateItem(app, desktop, idle)).toBeNull();
  });

  it("follows the update across the restart", () => {
    const started = { ...idle, started: new Map([[appKey(BOX, "peer"), "1.0.0"]]) };
    const restarting = status({ attempt: { phase: "restarting", to: "1.1.0" } });
    expect(appUpdateItem(app, restarting, started)).toMatchObject({
      state: "running",
      detail: "Restarting…",
    });
    expect(appUpdateItem(app, status({ version: "1.1.0" }), started)).toMatchObject({
      state: "done",
      version: "1.1.0",
    });
    const failed = status({ offer, attempt: { phase: "failed", to: "1.1.0" } });
    expect(appUpdateItem(app, failed, started)).toMatchObject({ state: "failed", target });
    // A newer release has not failed yet.
    const next = status({ offer: { version: "1.2.0" }, attempt: { phase: "failed", to: "1.1.0" } });
    expect(appUpdateItem(app, next, started)).toMatchObject({ state: "offer", version: "1.2.0" });
    const stuck = status({
      canUpdate: false,
      reason: "unresolved",
      attempt: { phase: "health_failed", to: "1.1.0" },
    });
    expect(appUpdateItem(app, stuck, started)).toMatchObject({ state: "failed", target: null });
  });

  it("says so when a machine updated from here never came back", () => {
    const started = { ...idle, started: new Map([[appKey(BOX, "peer"), "1.0.0"]]) };
    expect(lostAppUpdateItem(app, started)).toMatchObject({ state: "failed", target: null });
    expect(lostAppUpdateItem(app, idle)).toBeNull();
  });
});

describe("machinesToAsk", () => {
  const machine = { instanceId: "a", label: "a", connected: true, maintained: true, behind: false };
  const asked = (overrides: Partial<typeof machine>, started = false) =>
    machinesToAsk([{ ...machine, ...overrides }], () => started).length === 1;

  it("asks a machine this session may maintain, or one too old to connect to", () => {
    expect(asked({})).toBe(true);
    expect(asked({ connected: false, maintained: false, behind: true })).toBe(true);
  });

  it("leaves chat-only and offline machines alone, but follows an update across a restart", () => {
    expect(asked({ maintained: false })).toBe(false);
    // Full control was withdrawn after the click.
    expect(asked({ maintained: false }, true)).toBe(false);
    expect(asked({ connected: false })).toBe(false);
    expect(asked({ connected: false, maintained: false }, true)).toBe(true);
  });
});
