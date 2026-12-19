import { describe, expect, it } from "@effect/vitest";
import { ProjectId, ThreadId, type DockerLane } from "@noli/contracts";

import { applyDockerResourcesEvent, appendDockerLogs } from "./docker.ts";

const lane = (id: string, group: DockerLane["group"], running = 0): DockerLane => ({
  id,
  owner:
    group === "project"
      ? { kind: "project", projectId: ProjectId.make(id) }
      : group === "user" || group === "inferred"
        ? { kind: "user" }
        : { kind: "thread", threadId: ThreadId.make(id), projectId: ProjectId.make("p") },
  group,
  counts: { containers: 1, running, images: 0, volumes: 0, networks: 0 },
  bytes: null,
  rows: [],
  moreRows: 0,
});

const update = (lanes: ReadonlyArray<DockerLane>) => ({
  type: "update" as const,
  lanes,
  removedLanes: [],
  moreLanes: 0,
  rows: [],
  removedRows: [],
  resync: false,
  diskCountedAt: null,
});

describe("applyDockerResourcesEvent", () => {
  it("keeps every other lane's identity and each lane's place while the map is open", () => {
    const first = applyDockerResourcesEvent(null, {
      type: "snapshot",
      engine: { status: "none" },
      lanes: [lane("a", "thread", 1), lane("b", "thread"), lane("p", "project"), lane("u", "user")],
      moreLanes: 0,
      diskCountedAt: null,
    });
    // "a" stops and "b" is deleted: both stay where they were.
    const next = applyDockerResourcesEvent(
      first,
      update([lane("a", "thread"), lane("b", "deleted"), lane("i", "inferred")]),
    );
    expect(next.lanes.map((each) => each.id)).toEqual(["a", "b", "i", "p", "u"]);
    expect(next.lanes[3]).toBe(first.lanes[2]);
    expect(next.lanes[4]).toBe(first.lanes[3]);
  });
});

describe("appendDockerLogs", () => {
  it("keeps the newest lines once the log passes the cap", () => {
    const line = `${"x".repeat(1023)}\n`;
    let state = { text: "", truncated: false };
    for (let index = 0; index < 300; index += 1) {
      state = appendDockerLogs(state, { text: line, truncated: false });
    }
    expect(state.truncated).toBe(true);
    expect(state.text.length).toBeLessThanOrEqual(256 * 1024);
    expect(state.text.startsWith("x")).toBe(true);
  });
});
