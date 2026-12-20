import {
  DockerEngineId,
  ProjectId,
  ThreadId,
  type DockerLane,
  type DockerResource,
} from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import { describe, expect, it } from "@effect/vitest";

import { dockerThreadBlockView } from "./threadBlock.ts";

const owner = {
  kind: "thread" as const,
  threadId: ThreadId.make("thread-a"),
  projectId: ProjectId.make("project-a"),
};
const base = {
  engineId: DockerEngineId.make("engine"),
  owner,
  attribution: "proxy" as const,
  keep: false,
  createdAt: DateTime.makeUnsafe(0),
};
const resource = (
  kind: DockerResource["kind"],
  id: string,
  fields: Partial<DockerResource> = {},
): DockerResource => ({ ...base, kind, id, name: id, ...fields });
const anonymous = "a".repeat(64);
const lane = (rows: ReadonlyArray<DockerResource>): DockerLane => ({
  id: "thread:thread-a",
  owner,
  group: "thread",
  counts: { containers: 3, running: 2, images: 1, volumes: 3, networks: 2 },
  bytes: null,
  rows,
  moreRows: 0,
});

describe("dockerThreadBlockView", () => {
  it("names a container's foreign network and port, and counts hashed volumes on one line", () => {
    const view = dockerThreadBlockView(
      lane([
        resource("container", "db", {
          compose: { project: "billing", service: "db" },
          networks: ["net-default"],
          mounts: ["billing_pgdata", anonymous],
          ports: ["127.0.0.1:5433->5432/tcp"],
        }),
        resource("container", "mock", { networks: ["net-bridge"] }),
        resource("network", "net-default", { name: "billing_default" }),
        resource("network", "net-bridge", { name: "bridge", owner: { kind: "user" } }),
        resource("volume", "billing_pgdata", { sizeBytes: 100 }),
        resource("volume", anonymous, { sizeBytes: 0 }),
        resource("volume", "left_behind"),
      ]),
    );
    expect(view.rows.map(({ container, ...row }) => ({ name: container.name, ...row }))).toEqual([
      {
        name: "db",
        port: ":5433",
        ports: 1,
        network: null,
        volumes: [
          { name: "billing_pgdata", resource: expect.objectContaining({ sizeBytes: 100 }) },
        ],
        anonymous: { count: 1, bytes: 0 },
      },
      {
        name: "mock",
        port: null,
        ports: 0,
        network: "bridge",
        volumes: [],
        anonymous: { count: 0, bytes: null },
      },
    ]);
    expect(view.looseVolumes.map((volume) => volume.name)).toEqual(["left_behind"]);
    expect(view.hiddenContainers).toBe(1);
  });
});
