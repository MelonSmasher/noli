import { describe, expect, it } from "@effect/vitest";
import { ThreadId } from "@noli/contracts";

import {
  dockerContainerEvidence,
  dockerContainerUses,
  dockerReplacementName,
  inferDockerThread,
} from "./DockerAccess.ts";

const threadA = ThreadId.make("thread-a");
const threadB = ThreadId.make("thread-b");
const worktrees = [
  { threadId: threadA, path: "/work/trees/a/" },
  { threadId: threadB, path: "/work/trees/b" },
];

describe("inferDockerThread", () => {
  it("names the one thread whose worktree holds the evidence", () => {
    expect(inferDockerThread(["/work/trees/a/infra", "/tmp/cache"], worktrees)).toBe(threadA);
  });
  it("infers nothing when evidence points at several threads or none", () => {
    expect(inferDockerThread(["/work/trees/a", "/work/trees/b/src"], worktrees)).toBeUndefined();
    expect(inferDockerThread(["/work/trees/ab"], worktrees)).toBeUndefined();
    expect(inferDockerThread([], worktrees)).toBeUndefined();
  });
  it("reads compose's working directory and bind sources as evidence", () => {
    const evidence = dockerContainerEvidence({
      Labels: { "com.docker.compose.project.working_dir": "/work/trees/a/infra" },
      Mounts: [
        { Type: "bind", Source: "/work/trees/a/data" },
        { Type: "volume", Name: "db", Source: "/var/lib/docker/volumes/db/_data" },
      ],
    });
    expect(evidence).toEqual(["/work/trees/a/infra", "/work/trees/a/data"]);
  });
});

describe("dockerReplacementName", () => {
  it("recognises compose's recreate name and nothing else", () => {
    expect(dockerReplacementName("/0123456789ab_infra-db-1")).toEqual({
      idPrefix: "0123456789ab",
      original: "infra-db-1",
    });
    expect(dockerReplacementName("infra-db-1")).toBeNull();
    expect(dockerReplacementName("0123456789AB_db")).toBeNull();
  });
});

describe("dockerContainerUses", () => {
  it("lists named volumes, user networks and shared containers, not built-in networks", () => {
    expect(
      dockerContainerUses({
        Mounts: [
          { Type: "volume", Name: "pgdata" },
          { Type: "bind", Source: "/work" },
        ],
        NetworkSettings: {
          Networks: { bridge: { NetworkID: "n0" }, infra_default: { NetworkID: "n1" } },
        },
        HostConfig: { VolumesFrom: ["seed:ro"], PidMode: "container:sidecar" },
      }),
    ).toEqual({
      volumes: ["pgdata"],
      networks: [{ id: "n1", name: "infra_default" }],
      containers: ["sidecar", "seed"],
    });
  });
});
