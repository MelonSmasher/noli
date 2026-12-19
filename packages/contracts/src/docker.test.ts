import { describe, expect, it } from "@effect/vitest";
import * as DateTime from "effect/DateTime";
import * as Schema from "effect/Schema";

import { ProjectId, ThreadId } from "./baseSchemas.ts";
import { DockerEngineId, DockerResourcesEvent, DockerSummary, dockerLaneId } from "./docker.ts";

const eventCodec = Schema.toCodecJson(DockerResourcesEvent);
const summaryCodec = Schema.toCodecJson(DockerSummary);
const overJson = <A>(codec: Schema.Codec<A, unknown>, value: A): A =>
  Schema.decodeUnknownSync(codec)(JSON.parse(JSON.stringify(Schema.encodeSync(codec)(value))));

describe("Docker contracts", () => {
  it("carry times, owners and engine states across the wire unchanged", () => {
    const createdAt = DateTime.makeUnsafe("2026-12-19T10:00:00.000Z");
    const owner = {
      kind: "thread" as const,
      threadId: ThreadId.make("thread-1"),
      projectId: ProjectId.make("project-1"),
    };
    const snapshot: DockerResourcesEvent = {
      type: "snapshot",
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
      lanes: [
        {
          id: dockerLaneId(owner),
          owner,
          group: "thread",
          counts: { containers: 1, running: 1, images: 0, volumes: 0, networks: 0 },
          bytes: null,
          rows: [
            {
              engineId: DockerEngineId.make("engine-1"),
              kind: "container",
              id: "c".repeat(64),
              name: "db",
              owner,
              attribution: "proxy",
              state: "running",
              ports: ["127.0.0.1:5433->5432/tcp"],
              keep: false,
              createdAt,
              compose: { project: "app", service: "db" },
            },
          ],
          moreRows: 0,
        },
      ],
      moreLanes: 3,
      diskCountedAt: null,
    };
    expect(overJson(eventCodec, snapshot)).toEqual(snapshot);
    expect(dockerLaneId(owner)).toBe("thread:thread-1");
    expect(dockerLaneId({ kind: "user", foreignEnvironment: "other" })).toBe("user");

    const summary: DockerSummary = {
      engine: { status: "none" },
      candidates: [],
      counts: null,
      diskUse: {
        countedAt: createdAt,
        totalBytes: 10,
        threadBytes: 1,
        projectBytes: 2,
        userBytes: 3,
        buildCacheBytes: 4,
      },
    };
    expect(overJson(summaryCodec, summary)).toEqual(summary);
  });
});
