import { describe, expect, it } from "@effect/vitest";
import {
  DockerEngineId,
  DockerRequestError,
  EnvironmentId,
  ProjectId,
  ThreadId,
  type ServerSettings as ServerSettingsValue,
} from "@noli/contracts";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";

import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as SqlitePersistence from "../persistence/Sqlite.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as DockerEngine from "./DockerEngine.ts";
import * as DockerInventory from "./DockerInventory.ts";
import * as DockerResources from "./DockerResources.ts";

type Json = Record<string, unknown>;

/** An engine in memory that answers list and inspect calls and emits Docker's events. */
function makeFakeDaemon(events: Queue.Queue<DockerEngine.DockerEvent>) {
  const containers = new Map<string, Json>();
  const images = new Map<string, Json>();
  const volumes = new Map<string, Json>();
  const networks = new Map<string, Json>();
  const emit = (type: string, action: string, actorId: string, attributes = {}) =>
    Queue.offerUnsafe(events, { type, action, actorId, attributes });
  const container = (id: string) => containers.get(id)!;

  const daemon = {
    createNetwork: (id: string, name: string) => {
      networks.set(id, {
        Id: id,
        Name: name,
        Created: "2026-12-19T10:00:00.123456789Z",
        Labels: {},
      });
      emit("network", "create", id, { name, type: "bridge" });
    },
    removeNetwork: (id: string) => {
      networks.delete(id);
      emit("network", "destroy", id);
    },
    createVolume: (name: string, labels: Json = {}) => {
      volumes.set(name, { Name: name, CreatedAt: "2026-12-19T10:00:01Z", Labels: labels });
      emit("volume", "create", name, { driver: "local" });
    },
    removeVolume: (name: string) => {
      volumes.delete(name);
      emit("volume", "destroy", name);
    },
    pullImage: (id: string, tag: string) => {
      images.set(id, { Id: id, RepoTags: [tag], Created: 1_766_000_000, Labels: {} });
      emit("image", "pull", tag, { name: tag.split(":")[0]! });
    },
    tagImage: (id: string, tag: string) => {
      for (const image of images.values()) {
        image.RepoTags = (image.RepoTags as Array<string>).filter((existing) => existing !== tag);
      }
      const image = images.get(id)!;
      image.RepoTags = [...(image.RepoTags as Array<string>), tag];
      emit("image", "tag", id, { name: tag });
    },
    deleteImage: (id: string) => {
      images.delete(id);
      emit("image", "delete", id);
    },
    createContainer: (id: string, name: string, network: string, volume: string) => {
      containers.set(id, {
        Id: id,
        Names: [`/${name}`],
        Image: "postgres:17",
        State: "created",
        Created: 1_766_100_000,
        Ports: [],
        Labels: { "com.docker.compose.project": "app", "com.docker.compose.service": name },
        Mounts: [{ Type: "volume", Name: volume, Destination: "/data" }],
        NetworkSettings: { Networks: { [network]: { NetworkID: network } } },
      });
      emit("container", "create", id, { name, image: "postgres:17" });
    },
    startContainer: (id: string) => {
      container(id).State = "running";
      container(id).Ports = [{ IP: "127.0.0.1", PrivatePort: 5432, PublicPort: 5433, Type: "tcp" }];
      emit("container", "start", id);
    },
    stopContainer: (id: string) => {
      container(id).State = "exited";
      container(id).Ports = [];
      emit("container", "die", id);
      emit("container", "stop", id);
    },
    execInContainer: (id: string) => emit("container", "exec_start: sh", id),
    connectNetwork: (network: string, id: string) => {
      (container(id).NetworkSettings as { Networks: Json }).Networks[network] = {
        NetworkID: network,
      };
      emit("network", "connect", network, { container: id });
    },
    renameContainer: (id: string, name: string) => {
      container(id).Names = [`/${name}`];
      emit("container", "rename", id, { name });
    },
    removeContainer: (id: string) => {
      containers.delete(id);
      emit("container", "destroy", id);
    },
  };

  const notFound = (operation: string) => new DockerRequestError({ operation, status: 404 });
  const get = (operation: string, path: string): Effect.Effect<unknown, DockerRequestError> => {
    const url = new URL(path, "http://docker");
    const [, kind, id, rest] = url.pathname.split("/");
    if (kind === "containers") {
      const filter = url.searchParams.get("filters");
      const ids: ReadonlyArray<string> | null = filter === null ? null : JSON.parse(filter).id;
      return Effect.succeed(
        [...containers.values()].filter(
          (item) => ids === null || ids.some((prefix) => String(item.Id).startsWith(prefix)),
        ),
      );
    }
    if (kind === "images" && id === "json") return Effect.succeed([...images.values()]);
    if (kind === "images" && rest === "json") {
      const name = decodeURIComponent(id!);
      const image =
        images.get(name) ??
        [...images.values()].find((item) => (item.RepoTags as Array<string>).includes(name));
      if (image === undefined) return Effect.fail(notFound(operation));
      const { Created, Labels, ...inspect } = image;
      return Effect.succeed({
        ...inspect,
        Created: DateTime.formatIso(DateTime.makeUnsafe((Created as number) * 1000 + 456)),
        Config: { Labels },
      });
    }
    if (kind === "system" && id === "df") {
      const usage = (volume: Json) => ({ ...volume, UsageData: { Size: 1024, RefCount: 0 } });
      return Effect.succeed({
        Images: [],
        Containers: [],
        Volumes: [...volumes.values()].map(usage),
      });
    }
    if (kind === "volumes" && id === undefined) {
      return Effect.succeed({ Volumes: [...volumes.values()], Warnings: [] });
    }
    if (kind === "volumes") {
      const volume = volumes.get(decodeURIComponent(id!));
      return volume === undefined ? Effect.fail(notFound(operation)) : Effect.succeed(volume);
    }
    if (kind === "networks" && id === undefined) return Effect.succeed([...networks.values()]);
    if (kind === "networks") {
      const network = networks.get(decodeURIComponent(id!));
      return network === undefined ? Effect.fail(notFound(operation)) : Effect.succeed(network);
    }
    return Effect.fail(notFound(operation));
  };

  const endpoint = { socketPath: "/var/run/docker.sock", source: "known" as const };
  const engine = DockerEngine.DockerEngine.of({
    discover: () => Effect.succeed({ candidates: [endpoint], selected: endpoint }),
    connect: () =>
      Effect.succeed({
        endpoint,
        info: {
          id: DockerEngineId.make("engine-1"),
          name: "host",
          product: "linux",
          operatingSystem: "Ubuntu",
          architecture: "x86_64",
          serverVersion: "29.10.2",
          apiVersion: "1.47",
        },
        machine: { cpus: 8, memoryBytes: 16 * 1024 ** 3 },
        rootless: false,
        windowsContainers: false,
        get,
        send: () => Effect.die("unused"),
        call: () => Effect.die("unused"),
        read: () => Effect.die("unused"),
        openStream: () => Effect.die("unused"),
        openEvents: () => Effect.succeed(Stream.fromQueue(events)),
      }),
  });
  return { daemon, engine };
}

const environment = ServerEnvironment.ServerEnvironment.of({
  getEnvironmentId: Effect.succeed(EnvironmentId.make("environment-1")),
  getDescriptor: Effect.die("unused"),
});

const buildResources = Layer.build(
  DockerResources.layer.pipe(Layer.provide(SqlitePersistence.layerMemory)),
).pipe(Effect.map((context) => Context.get(context, DockerResources.DockerResources)));

/** `layerTest` keeps updates but announces none; the watcher follows the announcements. */
const layerSettings = Layer.effect(
  ServerSettings.ServerSettingsService,
  Effect.gen(function* () {
    const settings = yield* ServerSettings.ServerSettingsService;
    const changes = yield* PubSub.unbounded<ServerSettingsValue>();
    return ServerSettings.ServerSettingsService.of({
      ...settings,
      updateSettings: (patch) =>
        settings.updateSettings(patch).pipe(Effect.tap((next) => PubSub.publish(changes, next))),
      subscribeChanges: PubSub.subscribe(changes).pipe(Effect.map(Stream.fromSubscription)),
    });
  }),
).pipe(Layer.provide(ServerSettings.ServerSettingsService.layerTest()));

const buildInventoryWithSettings = (
  engine: DockerEngine.DockerEngine["Service"],
  resources?: DockerResources.DockerResources["Service"],
) =>
  Layer.build(
    DockerInventory.layer.pipe(
      Layer.provide(
        resources === undefined
          ? DockerResources.layer.pipe(Layer.provide(SqlitePersistence.layerMemory))
          : Layer.succeed(DockerResources.DockerResources, resources),
      ),
      Layer.provide(Layer.succeed(DockerEngine.DockerEngine, engine)),
      Layer.provide(Layer.succeed(ServerEnvironment.ServerEnvironment, environment)),
      Layer.provideMerge(layerSettings),
    ),
  ).pipe(
    Effect.map((context) => ({
      inventory: Context.get(context, DockerInventory.DockerInventory),
      settings: Context.get(context, ServerSettings.ServerSettingsService),
    })),
  );

const buildInventory = (
  engine: DockerEngine.DockerEngine["Service"],
  resources?: DockerResources.DockerResources["Service"],
) => buildInventoryWithSettings(engine, resources).pipe(Effect.map(({ inventory }) => inventory));

const indexOf = (view: DockerInventory.DockerInventoryView) =>
  Object.fromEntries([...view.entries].map(([key, entry]) => [key, { ...entry, rev: 0 }]));

describe("DockerInventory", () => {
  it.effect("applying events one by one ends where listing everything again does", () =>
    Effect.gen(function* () {
      const events = yield* Queue.unbounded<DockerEngine.DockerEvent>();
      const { daemon, engine } = makeFakeDaemon(events);
      daemon.createNetwork("net-bridge", "bridge");
      daemon.pullImage("sha256:old", "postgres:17");
      daemon.createVolume("kept");

      const watched = yield* buildInventory(engine);
      yield* watched.acquire;
      const { state: first } = yield* watched.ready;

      daemon.createNetwork("net-app", "app_default");
      daemon.createVolume("app_data", { "com.docker.compose.project": "app" });
      daemon.pullImage("sha256:new", "postgres:18");
      // A tag moving from one image to another leaves the first without it.
      daemon.tagImage("sha256:new", "postgres:17");
      daemon.createContainer("c-db", "db", "net-app", "app_data");
      daemon.startContainer("c-db");
      daemon.execInContainer("c-db");
      daemon.connectNetwork("net-bridge", "c-db");
      daemon.createContainer("c-tmp", "tmp", "net-app", "app_data");
      daemon.renameContainer("c-tmp", "tmp-renamed");
      daemon.stopContainer("c-db");
      daemon.removeContainer("c-tmp");
      daemon.deleteImage("sha256:old");
      daemon.removeVolume("kept");
      daemon.createNetwork("net-gone", "gone");
      daemon.removeNetwork("net-gone");
      // Events apply in order, so once this one shows, every one before it has.
      daemon.createVolume("sentinel");
      const incremental = yield* watched.changes.pipe(
        Stream.mapEffect(() => watched.view),
        Stream.filter((view) => view.entries.has("volume:sentinel")),
        Stream.runHead,
        Effect.flatMap(Effect.fromOption),
      );

      const listed = yield* buildInventory(engine);
      yield* listed.acquire;
      const fresh = yield* listed.ready;

      expect(indexOf(incremental)).toEqual(indexOf(fresh));
      expect(incremental.entries.get("image:sha256:new")?.tags).toEqual([
        "postgres:18",
        "postgres:17",
      ]);
      expect(incremental.entries.has("image:sha256:old")).toBe(false);
      expect(incremental.entries.get("container:c-db")).toMatchObject({
        state: "exited",
        networks: ["net-app", "net-bridge"],
        mounts: ["app_data"],
      });
      // What was on screen and went; `c-tmp` came and went within one batch, so nobody saw it.
      expect(incremental.removedSince(first.revision)).toEqual(
        expect.arrayContaining([
          { kind: "volume", id: "kept" },
          { kind: "image", id: "sha256:old" },
        ]),
      );
    }).pipe(Effect.scoped),
  );
  it.effect("a row decides ownership, and goes when its resource does", () =>
    Effect.gen(function* () {
      const events = yield* Queue.unbounded<DockerEngine.DockerEvent>();
      const { daemon, engine } = makeFakeDaemon(events);
      daemon.createNetwork("net-app", "app_default");
      daemon.createVolume("app_data");
      daemon.createContainer("c-db", "db", "net-app", "app_data");
      const resources = yield* buildResources;
      const watched = yield* buildInventory(engine, resources);
      yield* watched.acquire;
      const before = yield* watched.ready;
      const userRev = before.entries.get("container:c-db")!.rev;
      expect(before.entries.get("container:c-db")?.owner).toEqual({ kind: "user" });

      const owner = {
        kind: "thread" as const,
        threadId: ThreadId.make("thread-1"),
        projectId: ProjectId.make("project-1"),
      };
      const row = (kind: DockerResources.DockerRowKind, dockerId: string, createdAtMs = 0) => ({
        engineId: "engine-1",
        kind,
        dockerId,
        createdAtMs,
        owner,
        origin: "agent" as const,
        adopted: false,
        shared: false,
        keep: null,
        stoppedBy: null,
        removeAfterMs: null,
        tags: [],
        startChecked: false,
        bindRoots: [],
        intermediates: [],
        updatedAtMs: 0,
      });
      yield* resources.record(row("container", "c-db"));
      // A volume of the same name made again since its row was written is someone else's.
      yield* resources.record(row("volume", "app_data", 1));
      const claimed = yield* watched.changes.pipe(
        Stream.mapEffect(() => watched.view),
        Stream.filter((view) => view.entries.get("container:c-db")?.owner.kind === "thread"),
        Stream.runHead,
        Effect.flatMap(Effect.fromOption),
      );
      expect(claimed.entries.get("container:c-db")).toMatchObject({ owner, attribution: "proxy" });
      expect(claimed.entries.get("container:c-db")!.rev).toBeGreaterThan(userRev);
      expect(claimed.entries.get("volume:app_data")?.owner).toEqual({ kind: "user" });

      daemon.removeContainer("c-db");
      yield* watched.changes.pipe(
        Stream.mapEffect(() => watched.view),
        Stream.filter((view) => !view.entries.has("container:c-db")),
        Stream.runHead,
      );
      const rows = yield* resources.rows("engine-1");
      expect(rows.has(DockerResources.dockerRowKey("container", "c-db"))).toBe(false);
    }).pipe(Effect.scoped),
  );

  it.effect("an engine that fails to connect shows no disk count from the last one", () =>
    Effect.gen(function* () {
      const events = yield* Queue.unbounded<DockerEngine.DockerEvent>();
      const { daemon, engine } = makeFakeDaemon(events);
      daemon.createVolume("app_data");
      const other = { socketPath: "/run/other/docker.sock", source: "known" as const };
      const { inventory, settings } = yield* buildInventoryWithSettings({
        ...engine,
        discover: (setting) =>
          setting === "other"
            ? Effect.succeed({ candidates: [other], selected: other })
            : engine.discover(setting),
        connect: (endpoint) =>
          endpoint.socketPath === other.socketPath
            ? Effect.fail(new DockerRequestError({ operation: "version", status: 0 }))
            : engine.connect(endpoint),
      });
      yield* inventory.acquire;
      yield* inventory.ready;
      expect(yield* inventory.refreshDiskUse).toMatchObject({ totalBytes: 1024 });

      yield* settings.updateSettings({ dockerEngine: "other" });
      const failed = yield* inventory.changes.pipe(
        Stream.filter(
          (state) =>
            state.engine?.status === "unavailable" &&
            state.engine.endpoint.socketPath === other.socketPath,
        ),
        Stream.runHead,
        Effect.flatMap(Effect.fromOption),
      );
      expect(failed.diskUse).toBeNull();
      expect((yield* inventory.view).sizes.size).toBe(0);
    }).pipe(Effect.scoped),
  );
});

describe("classifyDockerEntry", () => {
  const thread = ThreadId.make("thread-1");
  const grant = (createdAtMs: number): DockerResources.DockerAccessRow => ({
    engineId: "engine",
    threadId: thread,
    kind: "volume",
    dockerId: "pgdata",
    createdAtMs,
    grantedAtMs: 1,
    startChecked: false,
    bindRoots: [],
    replacementOf: null,
  });
  const volume = { kind: "volume" as const, id: "pgdata", name: "pgdata", createdAtMs: 1000 };

  it("keeps access and inference on yours, never ownership", () => {
    const entry = DockerInventory.classifyDockerEntry(
      volume,
      undefined,
      new Map([[thread, grant(1000)]]),
      thread,
    );
    expect(entry.owner).toEqual({ kind: "user" });
    expect(entry.attribution).toBe("inferred");
    expect(entry.inferredThreadId).toBe(thread);
    expect(entry.access).toEqual([thread]);
  });

  it("drops access to a volume made again under the same name", () => {
    const entry = DockerInventory.classifyDockerEntry(
      volume,
      undefined,
      new Map([[thread, grant(999)]]),
      undefined,
    );
    expect(entry.access).toBeUndefined();
    expect(entry.attribution).toBe("none");
  });
});
