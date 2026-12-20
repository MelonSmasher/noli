import { describe, expect, it } from "@effect/vitest";
import {
  DOCKER_LANES_PER_KIND,
  DOCKER_MODULES_PER_LANE,
  DOCKER_SNAPSHOT_BUDGET_BYTES,
  DockerEngineId,
  DockerResourcesEvent,
  ProjectId,
  ThreadId,
  dockerLaneId,
} from "@noli/contracts";
import * as Schema from "effect/Schema";

import type { DockerEntry, DockerInventoryView } from "./DockerInventory.ts";
import { nextDockerResourcesEvent } from "./DockerLanes.ts";

const encodeEvent = Schema.encodeSync(Schema.toCodecJson(DockerResourcesEvent));
const long = (prefix: string, index: number) => `${prefix}-${index}-${"x".repeat(240)}`;
const proxied = { attribution: "none" as const, keep: false };

/** A daemon far past anything real: thousands of threads' containers at the field caps. */
function hugeDaemon(): DockerInventoryView {
  const entries = new Map<string, DockerEntry>();
  const add = (entry: DockerEntry) => entries.set(`${entry.kind}:${entry.id}`, entry);
  for (let index = 0; index < 4_000; index += 1) {
    const thread = index % 1_000;
    const owner =
      index % 10 === 0
        ? { kind: "user" as const }
        : index % 10 === 1
          ? { kind: "project" as const, projectId: ProjectId.make(`project-${thread}`) }
          : {
              kind: "thread" as const,
              threadId: ThreadId.make(`thread-${thread}`),
              projectId: ProjectId.make(`project-${thread % 7}`),
            };
    const volumes = Array.from({ length: 16 }, (_, volume) => long(`vol-${index}`, volume));
    const networks = Array.from({ length: 16 }, (_, network) =>
      `${index}-${network}`.padEnd(64, "f"),
    );
    for (const name of volumes) {
      add({ kind: "volume", id: name, name, createdAtMs: index, owner, ...proxied, rev: 1 });
    }
    for (const id of networks) {
      add({
        kind: "network",
        id,
        name: long("net", index),
        createdAtMs: index,
        owner,
        ...proxied,
        rev: 1,
      });
    }
    add({
      kind: "container",
      id: `${index}`.padEnd(64, "c"),
      name: long("container", index),
      createdAtMs: index,
      owner,
      ...proxied,
      state: index % 3 === 0 ? "running" : "exited",
      image: long("registry.example/image", index),
      networks,
      mounts: volumes,
      ports: Array.from({ length: 16 }, (_, port) => `[::1]:${40_000 + port}->${port}/tcp`),
      compose: { project: long("project", index), service: long("service", index) },
      rev: 1,
    });
  }
  return {
    state: {
      engine: {
        status: "connected",
        endpoint: { socketPath: "/var/run/docker.sock", source: "known" },
        engine: {
          id: DockerEngineId.make("engine-1"),
          name: "host",
          product: "linux",
          operatingSystem: "Ubuntu",
          architecture: "x86_64",
          serverVersion: "29.10.2",
          apiVersion: "1.47",
        },
      },
      listed: true,
      revision: 1,
      diskUse: null,
    },
    entries,
    sizes: new Map(),
    removedSince: () => [],
  };
}

describe("Docker resource lanes", () => {
  it("keeps the first message under 64 KB whatever the daemon holds", () => {
    const view = hugeDaemon();
    const otherLanes = new Set(
      [...view.entries.values()]
        .filter((entry) => entry.owner.kind !== "user")
        .map((entry) => dockerLaneId(entry.owner)),
    );
    for (const laneLimit of [undefined, 200]) {
      const result = nextDockerResourcesEvent(view, { scope: { kind: "all" }, laneLimit }, null);
      const event = result?.event;
      expect(event?.type).toBe("snapshot");
      if (event?.type !== "snapshot") return;
      const bytes = JSON.stringify(encodeEvent(event)).length;
      expect(bytes).toBeLessThan(DOCKER_SNAPSHOT_BUDGET_BYTES);
      // Lanes are cut to fit, and what was cut is counted rather than dropped.
      const sent = event.lanes.filter((lane) => lane.owner.kind !== "user").length;
      expect(sent + event.moreLanes).toBe(otherLanes.size);
      expect(event.lanes.at(-1)?.owner.kind).toBe("user");
    }
    const first = nextDockerResourcesEvent(view, { scope: { kind: "all" } }, null);
    expect(first?.event?.type === "snapshot" && first.event.lanes.length).toBeLessThanOrEqual(
      DOCKER_LANES_PER_KIND * 2 + 1,
    );
  });

  it("draws inferred stacks and deleted threads in lanes of their own, in map order", () => {
    const view = hugeDaemon();
    const entries = new Map<string, DockerEntry>();
    const add = (entry: DockerEntry) => entries.set(`${entry.kind}:${entry.id}`, entry);
    const projectId = ProjectId.make("project-a");
    const live = { kind: "thread" as const, threadId: ThreadId.make("live"), projectId };
    const idle = { kind: "thread" as const, threadId: ThreadId.make("idle"), projectId };
    const gone = { kind: "thread" as const, threadId: ThreadId.make("gone"), projectId };
    const container = (id: string, owner: DockerEntry["owner"], state: "running" | "exited") =>
      add({ kind: "container", id, name: id, createdAtMs: 1, owner, ...proxied, state, rev: 1 });
    container("live-db", live, "running");
    container("idle-db", idle, "exited");
    container("mine", { kind: "user" }, "running");
    add({
      kind: "container",
      id: "found",
      name: "found",
      createdAtMs: 1,
      owner: { kind: "user" },
      attribution: "inferred",
      inferredThreadId: idle.threadId,
      keep: false,
      state: "exited",
      rev: 1,
    });
    // A deleted thread's volume waits alone, with no container to hang from.
    add({
      kind: "volume",
      id: "pgdata",
      name: "pgdata",
      createdAtMs: 1,
      owner: gone,
      ...proxied,
      removeAfterMs: 86_400_000,
      rev: 1,
    });
    add({
      kind: "volume",
      id: "kept",
      name: "kept",
      createdAtMs: 1,
      owner: { kind: "project", projectId },
      ...proxied,
      rev: 1,
    });
    const result = nextDockerResourcesEvent({ ...view, entries }, { scope: { kind: "all" } }, null);
    const event = result?.event;
    if (event?.type !== "snapshot") throw new Error("expected a snapshot");
    expect(event.lanes.map((lane) => [lane.id, lane.group])).toEqual([
      ["thread:live", "thread"],
      ["thread:idle", "thread"],
      [`inferred:${idle.threadId}`, "inferred"],
      ["thread:gone", "deleted"],
      [`project:${projectId}`, "project"],
      ["user", "user"],
    ]);
    const deleted = event.lanes.find((lane) => lane.group === "deleted");
    expect(deleted?.rows.map((row) => [row.id, row.removeAfter !== undefined])).toEqual([
      ["pgdata", true],
    ]);
    expect(event.lanes.find((lane) => lane.group === "project")?.rows.map((row) => row.id)).toEqual(
      ["kept"],
    );
    expect(event.lanes.find((lane) => lane.group === "user")?.rows.map((row) => row.id)).toEqual([
      "mine",
    ]);
  });

  it("draws what a thread may use of yours before the rest of Yours", () => {
    const view = hugeDaemon();
    const threadId = ThreadId.make("granted");
    const entries = new Map<string, DockerEntry>();
    const add = (entry: DockerEntry) => entries.set(`${entry.kind}:${entry.id}`, entry);
    const user = { kind: "user" as const };
    for (let index = 0; index < DOCKER_MODULES_PER_LANE; index += 1) {
      const id = `running-${index}`;
      add({
        kind: "container",
        id,
        name: id,
        createdAtMs: 10,
        owner: user,
        ...proxied,
        state: "running",
        rev: 1,
      });
    }
    add({
      kind: "container",
      id: "shared",
      name: "shared",
      createdAtMs: 1,
      owner: user,
      ...proxied,
      access: [threadId],
      state: "exited",
      rev: 1,
    });
    add({
      kind: "network",
      id: "shared-net",
      name: "shared-net",
      createdAtMs: 1,
      owner: user,
      ...proxied,
      access: [threadId],
      rev: 1,
    });
    const result = nextDockerResourcesEvent({ ...view, entries }, { scope: { kind: "all" } }, null);
    if (result?.event?.type !== "snapshot") throw new Error("expected a snapshot");
    const yours = result.event.lanes.find((lane) => lane.group === "user");
    expect(yours?.rows.map((row) => row.id)).toEqual(
      expect.arrayContaining(["shared", "shared-net"]),
    );
    expect(yours?.rows.filter((row) => row.kind === "container")).toHaveLength(
      DOCKER_MODULES_PER_LANE,
    );

    // Granted networks past the limit, with no container drawn, are counted for "Not shown".
    const networks = new Map<string, DockerEntry>();
    for (let index = 0; index < DOCKER_MODULES_PER_LANE + 2; index += 1) {
      const id = `granted-net-${index}`;
      networks.set(`network:${id}`, {
        kind: "network",
        id,
        name: id,
        createdAtMs: index,
        owner: user,
        ...proxied,
        access: [threadId],
        rev: 1,
      });
    }
    const loose = nextDockerResourcesEvent(
      { ...view, entries: networks },
      { scope: { kind: "all" } },
      null,
    );
    if (loose?.event?.type !== "snapshot") throw new Error("expected a snapshot");
    const looseYours = loose.event.lanes.find((lane) => lane.group === "user");
    const shown = looseYours?.rows.filter((row) => row.kind === "network").length;
    expect(shown).toBe(DOCKER_MODULES_PER_LANE);
    expect((looseYours?.counts.networks ?? 0) - (shown ?? 0)).toBe(2);
  });

  it("sends a thread's access digest only when asked, and an update when only it changed", () => {
    const view = hugeDaemon();
    const threadId = ThreadId.make("granted");
    const scope = { kind: "thread" as const, threadId };
    const withAccess = (access: ReadonlyArray<ThreadId>, revision: number) => {
      const entries = new Map<string, DockerEntry>();
      entries.set("container:yours", {
        kind: "container",
        id: "yours",
        name: "yours",
        createdAtMs: 1,
        owner: { kind: "user" },
        ...proxied,
        access,
        state: "running",
        rev: revision,
      });
      return { ...view, state: { ...view.state, revision }, entries };
    };

    const unasked = nextDockerResourcesEvent(withAccess([threadId], 1), { scope }, null);
    expect(unasked?.event).not.toHaveProperty("access");

    const input = { scope, access: true };
    const first = nextDockerResourcesEvent(withAccess([], 1), input, null);
    if (first?.event?.type !== "snapshot") throw new Error("expected a snapshot");
    expect(first.event.access).toEqual(expect.any(Number));
    // Granting yours to the thread changes nothing the thread's lanes draw.
    const granted = nextDockerResourcesEvent(withAccess([threadId], 2), input, first.sent);
    if (granted?.event?.type !== "update") throw new Error("expected an update");
    expect(granted.event.lanes).toEqual([]);
    expect(granted.event.access).not.toBe(first.event.access);
    expect(nextDockerResourcesEvent(withAccess([threadId], 3), input, granted.sent)?.event).toBe(
      null,
    );
  });
});
