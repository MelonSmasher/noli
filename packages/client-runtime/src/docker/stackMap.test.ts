import {
  DockerEngineId,
  ProjectId,
  ThreadId,
  type DockerLane,
  type DockerResource,
} from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import { describe, expect, it } from "@effect/vitest";

import { dockerLaneSchematic } from "./stackMap.ts";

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
const network = (
  id: string,
  name: string,
  of: DockerResource["owner"] = owner,
): DockerResource => ({
  ...base,
  owner: of,
  kind: "network",
  id,
  name,
});
const container = (id: string, fields: Partial<DockerResource>): DockerResource => ({
  ...base,
  kind: "container",
  id,
  name: id,
  ...fields,
});
const lane = (rows: ReadonlyArray<DockerResource>, containers: number): DockerLane => ({
  id: "thread:thread-a",
  owner,
  group: "thread",
  counts: { containers, running: 1, images: 0, volumes: 1, networks: 2 },
  bytes: null,
  rows,
  moreRows: 0,
});

describe("dockerLaneSchematic", () => {
  it("draws a container once, on its compose default network, with the rest named", () => {
    const schematic = dockerLaneSchematic(
      lane(
        [
          container("app", {
            state: "running",
            networks: ["n-bridge", "n-default"],
            compose: { project: "flaky", service: "app" },
            mounts: ["pgdata", "anon"],
          }),
          container("ryuk", { state: "exited", networks: ["n-bridge"] }),
          network("n-default", "flaky_default"),
          network("n-bridge", "bridge", { kind: "user" }),
          { ...base, kind: "volume", id: "pgdata", name: "pgdata" },
        ],
        4,
      ),
    );
    expect(
      schematic.rails.map((rail) => [rail.name, rail.shared, rail.lit, rail.modules.length]),
    ).toEqual([
      ["flaky_default", false, true, 1],
      ["bridge", true, false, 1],
    ]);
    const app = schematic.rails[0]!.modules[0]!;
    expect(app.alsoOn).toEqual(["bridge"]);
    expect(app.volumes.map((volume) => [volume.name, volume.resource !== null])).toEqual([
      ["pgdata", true],
      ["anon", false],
    ]);
    expect(schematic.looseVolumes).toEqual([]);
    expect(schematic.hiddenContainers).toBe(2);
  });

  it("keeps a volume nothing drawn mounts as a loose cartridge", () => {
    const pgdata: DockerResource = { ...base, kind: "volume", id: "pgdata", name: "pgdata" };
    const schematic = dockerLaneSchematic(lane([pgdata], 0));
    expect(schematic.rails).toEqual([]);
    expect(schematic.looseVolumes).toEqual([pgdata]);
  });
});
