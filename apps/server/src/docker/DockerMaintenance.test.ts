import { describe, expect, it } from "@effect/vitest";
import {
  DEFAULT_DOCKER_CLEANUP_RULES,
  DOCKER_CLEANUP_OFF,
  ProjectId,
  ThreadId,
} from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";

import * as SqlitePersistence from "../persistence/Sqlite.ts";
import {
  dockerRowsChanged,
  orderDockerRemovals,
  planDockerProjectRemoval,
  planDockerScheduledRemoval,
  planDockerThreadCleanup,
} from "./DockerMaintenance.ts";
import * as DockerResources from "./DockerResources.ts";
import { dockerRowKey, type DockerResourceRow } from "./DockerResources.ts";

const NOW = 1_000_000;
const DAY = 24 * 60 * 60 * 1000;
const project = ProjectId.make("project-a");
const thread = ThreadId.make("thread-a");
const other = ThreadId.make("thread-b");

const row = (
  kind: DockerResourceRow["kind"],
  dockerId: string,
  fields: Partial<DockerResourceRow> = {},
): DockerResourceRow => ({
  engineId: "engine",
  kind,
  dockerId,
  createdAtMs: 1,
  owner: { kind: "thread", threadId: thread, projectId: project },
  origin: "agent",
  adopted: false,
  shared: false,
  keep: null,
  stoppedBy: null,
  removeAfterMs: null,
  tags: [],
  startChecked: false,
  bindRoots: [],
  intermediates: [],
  updatedAtMs: 1,
  ...fields,
});

const outcome = (changes: ReturnType<typeof planDockerThreadCleanup>) =>
  Object.fromEntries([
    ...changes.write.map((written) => [
      written.dockerId,
      written.owner.kind === "project" ? "project" : (written.removeAfterMs! - NOW) / DAY,
    ]),
    ...changes.remove.map((key) => [key.dockerId, "dropped"]),
  ]);

describe("planDockerThreadCleanup", () => {
  it("removes containers and networks now and waits a week for volumes and images", () => {
    const rows = [
      row("container", "c"),
      row("network", "n"),
      row("volume", "v"),
      row("image", "i"),
    ];
    expect(
      outcome(planDockerThreadCleanup(thread, rows, DEFAULT_DOCKER_CLEANUP_RULES, NOW)),
    ).toEqual({ c: 0, n: 0, v: 7, i: 7 });
  });

  it("moves kept, shared and off-rule resources to the project and drops tag-only names", () => {
    const rows = [
      row("volume", "kept", { keep: "user" }),
      row("image", "shared", { shared: true }),
      row("container", "c"),
      row("tag", "sha256:1 alpine:3"),
      row("volume", "waiting", { removeAfterMs: NOW + DAY }),
      row("volume", "theirs", { owner: { kind: "thread", threadId: other, projectId: project } }),
    ];
    const changes = planDockerThreadCleanup(thread, rows, DOCKER_CLEANUP_OFF, NOW);
    expect(outcome(changes)).toEqual({
      kept: "project",
      shared: "project",
      c: "project",
      "sha256:1 alpine:3": "dropped",
    });
    expect(changes.write.find((written) => written.dockerId === "kept")?.keep).toBe("user");
  });
});

describe("planDockerProjectRemoval", () => {
  it("removes everything now but volumes unless asked; what stays becomes yours", () => {
    const rows = [
      row("container", "c"),
      row("volume", "v", { owner: { kind: "project", projectId: project } }),
      row("image", "kept", { keep: "agent" }),
    ];
    const kept = planDockerProjectRemoval(project, rows, null, NOW);
    expect(kept.write.map((written) => [written.dockerId, written.removeAfterMs])).toEqual([
      ["c", NOW],
    ]);
    expect(kept.remove.map((key) => key.dockerId)).toEqual(["v", "kept"]);
    const agreed = { engineId: "engine", volumes: [{ name: "v", createdAtMs: 1 }] };
    expect(
      planDockerProjectRemoval(project, rows, agreed, NOW).write.map((written) => written.dockerId),
    ).toEqual(["c", "v"]);
  });

  it("removes only the volumes the preview listed, on the engine it read", () => {
    const rows = [
      row("volume", "listed"),
      row("volume", "remade", { createdAtMs: 2 }),
      row("volume", "listed", { engineId: "other" }),
      row("container", "c", { engineId: "other" }),
    ];
    const agreed = {
      engineId: "engine",
      volumes: [
        { name: "listed", createdAtMs: 1 },
        { name: "remade", createdAtMs: 1 },
      ],
    };
    const changes = planDockerProjectRemoval(project, rows, agreed, NOW);
    expect(changes.write.map((written) => [written.engineId, written.dockerId])).toEqual([
      ["engine", "listed"],
      ["other", "c"],
    ]);
    expect(changes.remove.map((key) => [key.engineId, key.dockerId])).toEqual([
      ["engine", "remade"],
      ["other", "listed"],
    ]);
  });
});

describe("planDockerScheduledRemoval", () => {
  it("schedules only what the preview saw: same engine, same volume, still this thread's", () => {
    const rows = new Map(
      [
        row("volume", "same"),
        row("volume", "moved", { owner: { kind: "project", projectId: project } }),
        row("volume", "remade", { createdAtMs: 2 }),
        row("volume", "kept", { keep: "user" }),
        row("volume", "theirs", { owner: { kind: "thread", threadId: other, projectId: project } }),
        row("container", "elsewhere", { engineId: "other" }),
      ].map((found) => [dockerRowKey(found.kind, found.dockerId), found]),
    );
    const resources = ["same", "moved", "remade", "kept", "theirs", "elsewhere", "missing"].map(
      (id) => ({ kind: id === "elsewhere" ? "container" : "volume", id, createdAtMs: 1 }) as const,
    );
    const changes = planDockerScheduledRemoval(
      { engineId: "engine", threadId: thread, projectId: project, resources },
      rows,
      NOW,
    );
    expect(changes.write.map((written) => [written.dockerId, written.removeAfterMs])).toEqual([
      ["same", NOW],
      ["moved", NOW],
    ]);
  });
});

describe("orderDockerRemovals", () => {
  it("takes containers before the networks and volumes they free, images last", () => {
    const groups = orderDockerRemovals([
      row("image", "i"),
      row("volume", "v"),
      row("container", "c"),
      row("network", "n"),
    ]);
    expect(groups.map((group) => group[0]!.kind)).toEqual([
      "container",
      "network",
      "volume",
      "image",
    ]);
  });
});

describe("dockerRowsChanged", () => {
  it.effect("wakes on a single change and takes a burst at once", () =>
    Effect.gen(function* () {
      const changes = yield* PubSub.unbounded<DockerResources.DockerRowChange>();
      const subscription = yield* PubSub.subscribe(changes);
      const change = { engineId: "engine", kind: "volume", dockerId: "v" } as const;
      yield* PubSub.publish(changes, change);
      yield* dockerRowsChanged(subscription);
      yield* PubSub.publishAll(changes, [change, change, change]);
      yield* dockerRowsChanged(subscription);
      expect(yield* PubSub.takeUpTo(subscription, 10)).toEqual([]);
    }).pipe(Effect.scoped),
  );
});

describe("DockerResources.dueRows", () => {
  it.effect("fills a batch in removal order, so a container comes before its volume", () =>
    Effect.gen(function* () {
      const resources = yield* Layer.build(
        DockerResources.layer.pipe(Layer.provide(SqlitePersistence.layerMemory)),
      ).pipe(Effect.map((context) => Context.get(context, DockerResources.DockerResources)));
      yield* resources.apply({
        write: [
          row("volume", "v1", { removeAfterMs: 1 }),
          row("volume", "v2", { removeAfterMs: 2 }),
          row("image", "i", { removeAfterMs: 1 }),
          row("container", "c", { removeAfterMs: 3 }),
          row("network", "n", { removeAfterMs: NOW + DAY }),
        ],
        remove: [],
      });
      const due = yield* resources.dueRows("engine", NOW, 2);
      expect(due.map((found) => found.dockerId)).toEqual(["c", "v1"]);
    }).pipe(Effect.scoped),
  );
});
