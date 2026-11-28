import { describe, expect, test } from "bun:test";
import {
  CAPABILITIES,
  commandAvailability,
  familyAvailability,
  newerOnServer,
  sameContract,
  streamAvailability,
  updateRequired,
} from "./index";

const every = CAPABILITIES.features.map(feature => feature.name);
/** What a pre-negotiation server grants. */
const old = ["terminal.stream"];

describe("the capability declarations", () => {
  test("declare every family mobile relies on, each versioned on its own", () => {
    const families = new Map(CAPABILITIES.features.map(feature => [feature.family, feature]));
    for (const family of ["tasks", "forge.reads", "forge.approvals", "queue", "preferences", "gateway", "terminal.stream"]) {
      expect(families.get(family)?.version).toBe(1);
    }
    expect(families.get("tasks")?.items).toContain("timeline_body.task_snapshot");
    expect(families.get("forge.approvals")?.items).toContain("input_prompt.forge_approval");
  });

  test("never classify a command or stream twice", () => {
    const commands = [...CAPABILITIES.baseline_commands, ...CAPABILITIES.features.flatMap(feature => feature.commands)];
    const streams = [...CAPABILITIES.baseline_streams, ...CAPABILITIES.features.flatMap(feature => feature.streams)];
    expect(new Set(commands).size).toBe(commands.length);
    expect(new Set(streams).size).toBe(streams.length);
  });

  test("are frozen", () => {
    expect(Object.isFrozen(CAPABILITIES.features[0]!.commands)).toBe(true);
  });
});

describe("against a current server", () => {
  test("every declared command and stream is available", () => {
    for (const feature of CAPABILITIES.features) {
      for (const command of feature.commands) expect(commandAvailability(CAPABILITIES, every, command)).toEqual({ kind: "available" });
      for (const stream of feature.streams) expect(streamAvailability(CAPABILITIES, every, stream)).toEqual({ kind: "available" });
    }
  });
});

describe("against an old server without capabilities", () => {
  test("gated families ask for a server update instead of being tried", () => {
    expect(commandAvailability(CAPABILITIES, old, "tasks.start")).toEqual({ kind: "update_server", feature: "tasks@1" });
    expect(commandAvailability(CAPABILITIES, old, "queued.add")).toEqual({ kind: "update_server", feature: "queue@1" });
    expect(commandAvailability(CAPABILITIES, old, "forge.approvals")).toEqual({ kind: "update_server", feature: "forge.approvals@1" });
    expect(streamAvailability(CAPABILITIES, old, "preferences")).toEqual({ kind: "update_server", feature: "preferences@1" });
    expect(familyAvailability(CAPABILITIES, old, "gateway")).toEqual({ kind: "update_server", feature: "gateway@1" });
    expect(familyAvailability(CAPABILITIES, [], "terminal.stream")).toEqual({ kind: "update_server", feature: "terminal.stream" });
  });

  test("baseline thread operations stay available", () => {
    expect(commandAvailability(CAPABILITIES, old, "threads.settle")).toEqual({ kind: "available" });
    expect(streamAvailability(CAPABILITIES, [], "shell")).toEqual({ kind: "available" });
  });
});

describe("against a newer server", () => {
  const newer = [...every, "tasks@2", "holograms@1"];

  test("unknown features are reported for an app update and never used", () => {
    expect(newerOnServer(CAPABILITIES, newer)).toEqual(["tasks@2", "holograms@1"]);
    expect(familyAvailability(CAPABILITIES, newer, "holograms")).toEqual({ kind: "unknown" });
  });

  test("a command this contract doesn't name is unknown, not baseline", () => {
    expect(commandAvailability(CAPABILITIES, newer, "holograms.project")).toEqual({ kind: "unknown" });
    expect(streamAvailability(CAPABILITIES, newer, "holograms")).toEqual({ kind: "unknown" });
  });
});

describe("version mismatches", () => {
  test("name the side to update and nothing else", () => {
    expect(updateRequired("server_update_required")).toBe("server");
    expect(updateRequired("client_update_required")).toBe("app");
    expect(updateRequired("connection_lost")).toBeNull();
  });
});

describe("sameContract", () => {
  test("matches the native library's declaration regardless of key order and rejects drift", () => {
    const reversed = <T extends object>(value: T): T => Object.fromEntries(Object.entries(value).reverse()) as T;
    const native = reversed({ ...CAPABILITIES, features: CAPABILITIES.features.map(reversed) });
    expect(Object.keys(native)[0]).toBe("baseline_streams");
    expect(sameContract(CAPABILITIES, native)).toBe(true);
    expect(sameContract(CAPABILITIES, { ...CAPABILITIES, wire_versions: { min: 1, max: 2 } })).toBe(false);
    expect(sameContract(CAPABILITIES, { ...CAPABILITIES, features: CAPABILITIES.features.slice(1) })).toBe(false);
  });
});
