import {
  DockerEngineUnavailable,
  type DockerAttribution,
  type DockerContainerState,
  type DockerDiskUse,
  type DockerEndpoint,
  type DockerEngineStatus,
  type DockerOwner,
  type DockerRequestError,
  type DockerResourceKey,
  type DockerResourceKind,
  type EnvironmentId,
  type ThreadId,
} from "@noli/contracts";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as RcRef from "effect/RcRef";
import * as Ref from "effect/Ref";
import type * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";

import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as ProjectionStore from "../orchestration-v2/ProjectionStore.ts";
import * as ServerSettings from "../serverSettings.ts";
import {
  COMPOSE_PROJECT_LABEL,
  dockerContainerEvidence,
  inferDockerThread,
  type DockerWorktree,
} from "./DockerAccess.ts";
import * as DockerEngine from "./DockerEngine.ts";
import { isBuiltInNetwork } from "./DockerPolicy.ts";
import * as DockerResources from "./DockerResources.ts";

/** One resource on the engine as the inventory holds it; `rev` is the revision it last changed in. */
export interface DockerEntry {
  readonly kind: DockerResourceKind;
  readonly id: string;
  readonly name: string;
  readonly createdAtMs: number;
  /** From the resource's `docker_resources` row; Yours without one. */
  readonly owner: DockerOwner;
  readonly attribution: DockerAttribution;
  /** Yours, with no Noli labels: the one thread its evidence points at (display only). */
  readonly inferredThreadId?: ThreadId;
  readonly keep: boolean;
  /** A deleted thread's resource waiting out its rule's delay. */
  readonly removeAfterMs?: number;
  /** Yours: the threads given access to it. */
  readonly access?: ReadonlyArray<ThreadId>;
  /** Containers with no Noli labels: paths that may lie in a thread's worktree. */
  readonly evidence?: ReadonlyArray<string>;
  /** Its compose project, when it has no Noli labels: a stack is inferred as one. */
  readonly composeProject?: string;
  /** Another Noli environment's label, kept so a resource that loses its row names it again. */
  readonly foreignEnvironment?: string;
  readonly state?: DockerContainerState;
  readonly image?: string;
  /** Containers: the ID of the image they run, so cleanup knows which images are in use. */
  readonly imageId?: string;
  /** Images: their tags, so a tag that moves can find the image it left. */
  readonly tags?: ReadonlyArray<string>;
  readonly networks?: ReadonlyArray<string>;
  /** Networks: one the engine comes with, which can be neither given to a thread nor removed. */
  readonly builtIn?: true;
  readonly mounts?: ReadonlyArray<string>;
  readonly ports?: ReadonlyArray<string>;
  readonly compose?: { readonly project: string; readonly service: string };
  readonly rev: number;
}
type DockerEntryInput = Omit<DockerEntry, "rev">;
/** What the engine says; ownership is added from the rows. */
type DockerEntryListed = Omit<
  DockerEntryInput,
  "owner" | "attribution" | "keep" | "access" | "inferredThreadId" | "removeAfterMs"
>;

export const dockerEntryKey = (kind: DockerResourceKind, id: string) => `${kind}:${id}`;

export interface DockerInventoryState {
  /** Null until the watcher has tried the engine. */
  readonly engine: DockerEngineStatus | null;
  /** The engine has been listed since the watcher (re)connected. */
  readonly listed: boolean;
  readonly revision: number;
  readonly diskUse: DockerDiskUse | null;
}

/** Live: read it synchronously, since it changes as events arrive. */
export interface DockerInventoryView {
  readonly state: DockerInventoryState;
  readonly entries: ReadonlyMap<string, DockerEntry>;
  /** Bytes per entry key from the last disk count. */
  readonly sizes: ReadonlyMap<string, number>;
  /** Resources removed after `revision`, or null when that is older than what is kept. */
  readonly removedSince: (revision: number) => ReadonlyArray<DockerResourceKey> | null;
}

export class DockerInventory extends Context.Service<
  DockerInventory,
  {
    /**
     * Keeps the engine watched while the scope is open: the Docker page now, a thread's socket
     * once one is bound. The watcher stops a while after the last holder leaves.
     */
    readonly acquire: Effect.Effect<void, never, Scope.Scope>;
    /** The current state, then every change. */
    readonly changes: Stream.Stream<DockerInventoryState>;
    /** Waits until the engine has been listed or found unavailable; hold `acquire` first. */
    readonly ready: Effect.Effect<DockerInventoryView>;
    readonly view: Effect.Effect<DockerInventoryView>;
    /**
     * Containers that just started (or were found running on a reconcile) whose row asks for
     * their bind sources to be checked on every start.
     */
    readonly startsToCheck: Stream.Stream<{ readonly engineId: string; readonly id: string }>;
    /** An engine's ID each time it has been listed in full, so checks kept in rows are redone. */
    readonly reconciled: Stream.Stream<string>;
    /** Counts disk use with `/system/df`: on Refresh only, never on a timer or page open. */
    readonly refreshDiskUse: Effect.Effect<
      DockerDiskUse,
      DockerEngineUnavailable | DockerRequestError
    >;
  }
>()("noli/docker/DockerInventory") {}

const EVENT_TYPES = ["container", "image", "volume", "network"] as const;
// Container events that change nothing the inventory holds.
const IGNORED_CONTAINER_ACTIONS: ReadonlySet<string> = new Set([
  "attach",
  "detach",
  "resize",
  "top",
  "export",
  "commit",
  "copy",
  "archive-path",
  "extract-to-dir",
  "health_status",
  "exec_create",
  "exec_start",
  "exec_die",
  "exec_detach",
]);
const TOMBSTONES_KEPT = 1024;
const EVENT_BATCH_MAX = 512;
const REFRESH_IDS_PER_CALL = 100;
const MAX_BACKOFF_MS = 30_000;
/** Keeps the watcher through a page reload or a quick hide and show. */
const IDLE_TIME_TO_LIVE = Duration.seconds(15);
const FIELD_ITEMS_MAX = 16;
const FIELD_TEXT_MAX = 256;

const record = (value: unknown): Record<string, unknown> =>
  typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
const text = (value: unknown): string => (typeof value === "string" ? value : "");
const clip = (value: string) =>
  value.length > FIELD_TEXT_MAX ? value.slice(0, FIELD_TEXT_MAX) : value;
// References stay whole so they still find what they name; only their number is capped.
const references = (values: ReadonlyArray<string>) =>
  [...new Set(values.filter((value) => value !== ""))].slice(0, FIELD_ITEMS_MAX);
const items = (values: ReadonlyArray<string>) => references(values).map(clip);
const labelsOf = (value: unknown): Record<string, string> => {
  const labels: Record<string, string> = {};
  for (const [key, label] of Object.entries(record(value))) {
    if (typeof label === "string") labels[key] = label;
  }
  return labels;
};
/** Docker reports some times in seconds and others as ISO text with nanoseconds. */
const timeMs = (value: unknown): number => {
  if (typeof value === "number") return value * 1000;
  const parsed = Date.parse(text(value));
  return Number.isNaN(parsed) ? 0 : parsed;
};
const toSeconds = (ms: number) => Math.floor(ms / 1000) * 1000;

const CONTAINER_STATES: Readonly<Record<string, DockerContainerState>> = {
  running: "running",
  restarting: "running",
  paused: "paused",
  exited: "exited",
  removing: "exited",
  created: "created",
  dead: "dead",
};

/** Another Noli environment's label is named for display only; no label decides ownership. */
const foreignEnvironmentOf =
  (environmentId: EnvironmentId) =>
  (labels: Readonly<Record<string, string>>): { readonly foreignEnvironment?: string } => {
    const environment = labels["codes.noli.environment"];
    return environment !== undefined && environment !== environmentId
      ? { foreignEnvironment: clip(environment) }
      : {};
  };
type Classify = ReturnType<typeof foreignEnvironmentOf>;

/**
 * The row decides: a resource is a thread's or a project's only when this environment recorded
 * it, and a volume only while its `CreatedAt` still matches the one recorded. Everything else is
 * yours, with the threads given access to it and, when its evidence points at one thread, that
 * thread for display; inference never moves anything.
 */
export function classifyDockerEntry(
  entry: DockerEntryListed,
  row: DockerResources.DockerResourceRow | undefined,
  access: ReadonlyMap<string, DockerResources.DockerAccessRow> | undefined,
  inferred: ThreadId | undefined,
): DockerEntryInput {
  if (row === undefined || (entry.kind === "volume" && row.createdAtMs !== entry.createdAtMs)) {
    const { foreignEnvironment } = entry;
    const threads = [...(access?.values() ?? [])]
      .filter(
        (grant) =>
          grant.threadId !== null &&
          (entry.kind !== "volume" || grant.createdAtMs === entry.createdAtMs),
      )
      .map((grant) => grant.threadId!)
      .toSorted();
    return {
      ...entry,
      owner:
        foreignEnvironment === undefined ? { kind: "user" } : { kind: "user", foreignEnvironment },
      attribution: inferred === undefined ? "none" : "inferred",
      ...(inferred === undefined ? {} : { inferredThreadId: inferred }),
      keep: false,
      ...(threads.length === 0 ? {} : { access: threads }),
    };
  }
  return {
    ...entry,
    owner: row.owner,
    attribution: row.adopted ? "adopted" : "proxy",
    keep: row.keep !== null,
    ...(row.removeAfterMs === null ? {} : { removeAfterMs: row.removeAfterMs }),
  };
}

const NOLI_LABEL = /^codes\.noli\./;
const hasNoliLabels = (labels: Readonly<Record<string, string>>) =>
  Object.keys(labels).some((key) => NOLI_LABEL.test(key));
/** Inference reads only resources no Noli ever labelled. */
const inferenceOf = (labels: Readonly<Record<string, string>>) => {
  if (hasNoliLabels(labels)) return {};
  const project = labels[COMPOSE_PROJECT_LABEL];
  return project === undefined ? {} : { composeProject: clip(project) };
};

const composeOf = (labels: Readonly<Record<string, string>>) => {
  const project = labels["com.docker.compose.project"];
  const service = labels["com.docker.compose.service"];
  return project === undefined || service === undefined
    ? {}
    : { compose: { project: clip(project), service: clip(service) } };
};

const publishedPort = (port: unknown): string => {
  const { IP, PrivatePort, PublicPort, Type } = record(port);
  if (typeof PublicPort !== "number" || typeof PrivatePort !== "number") return "";
  const ip = text(IP);
  const host = ip === "" ? "" : ip.includes(":") ? `[${ip}]:` : `${ip}:`;
  return `${host}${PublicPort}->${PrivatePort}/${text(Type) || "tcp"}`;
};

/** From `/containers/json`, which carries the relationships the map draws. */
function containerEntry(value: unknown, classify: Classify): DockerEntryListed | null {
  const json = record(value);
  const id = text(json.Id);
  if (id === "") return null;
  const labels = labelsOf(json.Labels);
  const names = Array.isArray(json.Names) ? json.Names.map(text) : [];
  const mounts = Array.isArray(json.Mounts) ? json.Mounts.map(record) : [];
  const networks = Object.values(record(record(json.NetworkSettings).Networks)).map((network) =>
    text(record(network).NetworkID),
  );
  return {
    kind: "container",
    id,
    name: clip((names[0] ?? "").replace(/^\//, "")),
    createdAtMs: timeMs(json.Created),
    ...classify(labels),
    state: CONTAINER_STATES[text(json.State)] ?? "created",
    image: clip(text(json.Image)),
    ...(text(json.ImageID) === "" ? {} : { imageId: text(json.ImageID) }),
    networks: references(networks),
    mounts: references(
      mounts.filter((mount) => mount.Type === "volume").map((mount) => text(mount.Name)),
    ),
    ports: items(Array.isArray(json.Ports) ? json.Ports.map(publishedPort) : []),
    ...composeOf(labels),
    ...inferenceOf(labels),
    ...(hasNoliLabels(labels) ? {} : { evidence: references(dockerContainerEvidence(json)) }),
  };
}

/** From `/images/json` or an image inspect; their times differ in precision, so seconds. */
function imageEntry(value: unknown, classify: Classify): DockerEntryListed | null {
  const json = record(value);
  const id = text(json.Id);
  if (id === "") return null;
  const tags = references(
    (Array.isArray(json.RepoTags) ? json.RepoTags.map(text) : []).filter(
      (tag) => tag !== "<none>:<none>",
    ),
  );
  const labels = labelsOf(json.Labels ?? record(json.Config).Labels);
  return {
    kind: "image",
    id,
    name: clip(tags[0] ?? ""),
    createdAtMs: toSeconds(timeMs(json.Created)),
    ...classify(labels),
    tags,
  };
}

function volumeEntry(value: unknown, classify: Classify): DockerEntryListed | null {
  const json = record(value);
  const name = text(json.Name);
  if (name === "") return null;
  const labels = labelsOf(json.Labels);
  return {
    kind: "volume",
    id: name,
    name: clip(name),
    createdAtMs: timeMs(json.CreatedAt),
    ...classify(labels),
    ...composeOf(labels),
    ...inferenceOf(labels),
  };
}

function networkEntry(value: unknown, classify: Classify): DockerEntryListed | null {
  const json = record(value);
  const id = text(json.Id);
  if (id === "") return null;
  const labels = labelsOf(json.Labels);
  return {
    kind: "network",
    id,
    name: clip(text(json.Name)),
    createdAtMs: timeMs(json.Created),
    ...(isBuiltInNetwork(text(json.Name), text(json.Driver)) ? { builtIn: true } : {}),
    ...classify(labels),
    ...composeOf(labels),
    ...inferenceOf(labels),
  };
}

const sameWorktrees = (left: ReadonlyArray<DockerWorktree>, right: ReadonlyArray<DockerWorktree>) =>
  JSON.stringify(left) === JSON.stringify(right);

const sameEntry = (left: DockerEntry, right: DockerEntryInput) =>
  JSON.stringify({ ...left, rev: 0 }) === JSON.stringify({ ...right, rev: 0 });

const idFilter = (ids: ReadonlyArray<string>) => encodeURIComponent(JSON.stringify({ id: ids }));

const backoffMs = (failures: number) => Math.min(MAX_BACKOFF_MS, 1000 * 2 ** (failures - 1));

const notFoundAsNull = <A, R>(
  effect: Effect.Effect<A, DockerEngineUnavailable | DockerRequestError, R>,
) =>
  effect.pipe(
    Effect.catchTags({
      DockerRequestError: (error) =>
        error.status === 404 ? Effect.succeed(null) : Effect.fail(error),
    }),
  );

const make = Effect.gen(function* () {
  const engine = yield* DockerEngine.DockerEngine;
  const resources = yield* DockerResources.DockerResources;
  const settings = yield* ServerSettings.ServerSettingsService;
  const classify = foreignEnvironmentOf(
    yield* (yield* ServerEnvironment.ServerEnvironment).getEnvironmentId,
  );
  // Optional only so tests can build the inventory without threads; the server provides it.
  const projections = yield* Effect.serviceOption(ProjectionStore.ProjectionStoreV2);
  const starts = yield* PubSub.unbounded<{ readonly engineId: string; readonly id: string }>();
  const reconciles = yield* PubSub.unbounded<string>();

  // The watched engine's ownership rows, live; empty while no engine is listed.
  let engineId: string | null = null;
  let rows: ReadonlyMap<string, DockerResources.DockerResourceRow> = new Map();
  let access: DockerResources.DockerAccessRows = new Map();
  // Volume helpers and their image are Noli's own: no view lists them.
  let helpers: DockerResources.DockerHelpers = { rows: new Map(), ids: new Set(), imageId: null };
  const shownContainer = (item: unknown) => !DockerResources.isDockerHelperContainer(helpers, item);
  const shownImage = (item: unknown) =>
    helpers.imageId === null || record(item).Id !== helpers.imageId;
  const rowOf = (kind: DockerResourceKind, id: string) =>
    rows.get(DockerResources.dockerRowKey(kind, id));
  // Inference: each thread's worktree, read on reconcile and when a container made around Noli
  // appears; compose projects take the one thread their containers point at.
  let worktrees: ReadonlyArray<DockerWorktree> = [];
  const stackThreads = new Map<string, ThreadId>();
  let touchedStacks = new Set<string>();
  const inferredOf = (entry: DockerEntryListed): ThreadId | undefined => {
    if (entry.kind === "container") {
      return entry.evidence === undefined
        ? undefined
        : inferDockerThread(entry.evidence, worktrees);
    }
    if (entry.kind === "image" || entry.composeProject === undefined) return undefined;
    return stackThreads.get(entry.composeProject);
  };
  /** Docker may restart it on its own and its starts are checked: its row's or any access row's. */
  const startChecked = (id: string) =>
    rowOf("container", id)?.startChecked === true ||
    [...(access.get(DockerResources.dockerRowKey("container", id))?.values() ?? [])].some(
      (grant) => grant.startChecked,
    );
  // Rows of resources seen removed, and images whose tags changed, settled after each batch.
  let goneRows: Array<{ readonly kind: DockerResources.DockerRowKind; readonly dockerId: string }> =
    [];
  let touchedImages = new Set<string>();
  let goneAccess: Array<{
    readonly kind: DockerResources.DockerAccessKind;
    readonly dockerId: string;
  }> = [];

  // One writer, the watcher fiber; every mutation runs without yielding in between.
  const entries = new Map<string, DockerEntry>();
  const sizes = new Map<string, number>();
  /** The engine `sizes` and the published disk use were counted on, and where it was reached. */
  let counted: { readonly engineId: string; readonly socketPath: string } | null = null;
  let tombstones: Array<{ readonly key: DockerResourceKey; readonly rev: number }> = [];
  // Updates from before this revision cannot be listed; a client must start over.
  let tombstoneFloor = 0;
  let revision = 0;

  const state = yield* SubscriptionRef.make<DockerInventoryState>({
    engine: null,
    listed: false,
    revision: 0,
    diskUse: null,
  });
  const connection = yield* Ref.make<DockerEngine.DockerConnection | null>(null);
  const publish = (patch: Partial<Omit<DockerInventoryState, "revision">>) =>
    SubscriptionRef.update(state, (current) => ({ ...current, ...patch, revision }));

  const upsert = (listed: DockerEntryListed | null) => {
    if (listed === null) return;
    if (listed.kind === "image") touchedImages.add(listed.id);
    if (listed.kind === "container" && listed.composeProject !== undefined) {
      touchedStacks.add(listed.composeProject);
    }
    const entry = classifyDockerEntry(
      listed,
      rowOf(listed.kind, listed.id),
      access.get(DockerResources.dockerRowKey(listed.kind, listed.id)),
      inferredOf(listed),
    );
    const key = dockerEntryKey(entry.kind, entry.id);
    const existing = entries.get(key);
    if (existing !== undefined && sameEntry(existing, entry)) return;
    revision += 1;
    entries.set(key, { ...entry, rev: revision });
  };
  /** A row changed: the entry takes its new owner, Keep and attribution in a new revision. */
  const reclassify = (kind: DockerResourceKind, id: string) => {
    const existing = entries.get(dockerEntryKey(kind, id));
    if (existing === undefined) return;
    const {
      owner: _owner,
      attribution: _attribution,
      keep: _keep,
      access: _access,
      inferredThreadId: _inferred,
      removeAfterMs: _removeAfter,
      rev: _rev,
      ...listed
    } = existing;
    upsert(listed);
  };
  /** Each touched stack takes the one thread its containers point at, and its volumes and networks follow. */
  const inferStacks = () => {
    const stacks = touchedStacks;
    touchedStacks = new Set();
    if (stacks.size === 0) return;
    const threads = new Map<string, Set<ThreadId | undefined>>();
    for (const entry of entries.values()) {
      if (entry.kind !== "container" || entry.composeProject === undefined) continue;
      if (!stacks.has(entry.composeProject) || entry.owner.kind !== "user") continue;
      const found = threads.get(entry.composeProject) ?? new Set();
      found.add(entry.inferredThreadId);
      threads.set(entry.composeProject, found);
    }
    const changed = new Set<string>();
    for (const stack of stacks) {
      const found = [...(threads.get(stack) ?? [])];
      const thread = found.length === 1 ? found[0] : undefined;
      if (stackThreads.get(stack) === thread) continue;
      if (thread === undefined) stackThreads.delete(stack);
      else stackThreads.set(stack, thread);
      changed.add(stack);
    }
    if (changed.size === 0) return;
    for (const entry of entries.values()) {
      if (entry.kind !== "container" && entry.composeProject !== undefined) {
        if (changed.has(entry.composeProject)) reclassify(entry.kind, entry.id);
      }
    }
  };
  /** Reads the threads' worktrees again and infers every container made around Noli anew. */
  const refreshWorktrees = Effect.fnUntraced(function* () {
    if (Option.isNone(projections)) return;
    const found = yield* projections.value
      .getThreadWorktreePaths({ includeArchived: true })
      .pipe(Effect.orElseSucceed(() => null));
    if (found === null) return;
    const next = found.map(({ threadId, worktreePath }) => ({ threadId, path: worktreePath }));
    if (sameWorktrees(next, worktrees)) return;
    worktrees = next;
    for (const entry of entries.values()) {
      if (entry.kind === "container" && entry.evidence !== undefined) {
        reclassify(entry.kind, entry.id);
      }
    }
    inferStacks();
  });
  const remove = (kind: DockerResourceKind, id: string) => {
    const key = dockerEntryKey(kind, id);
    if (rowOf(kind, id) !== undefined) goneRows.push({ kind, dockerId: id });
    if (kind !== "image" && access.has(DockerResources.dockerRowKey(kind, id))) {
      goneAccess.push({ kind, dockerId: id });
    }
    const gone = entries.get(key);
    if (gone?.kind === "container" && gone.composeProject !== undefined) {
      touchedStacks.add(gone.composeProject);
    }
    if (kind === "image") touchedImages.add(id);
    if (!entries.delete(key)) return;
    sizes.delete(key);
    revision += 1;
    tombstones.push({ key: { kind, id }, rev: revision });
    if (tombstones.length > TOMBSTONES_KEPT) {
      tombstoneFloor = tombstones[0]!.rev;
      tombstones = tombstones.slice(-TOMBSTONES_KEPT);
    }
  };
  const clear = () => {
    engineId = null;
    rows = new Map();
    access = new Map();
    helpers = { rows: new Map(), ids: new Set(), imageId: null };
    goneRows = [];
    goneAccess = [];
    touchedImages = new Set();
    stackThreads.clear();
    touchedStacks = new Set();
    entries.clear();
    tombstones = [];
    revision += 1;
    tombstoneFloor = revision;
  };

  const view: Effect.Effect<DockerInventoryView> = SubscriptionRef.get(state).pipe(
    Effect.map((current) => ({
      state: current,
      entries,
      sizes,
      removedSince: (since: number) =>
        since < tombstoneFloor
          ? null
          : tombstones.filter((tombstone) => tombstone.rev > since).map(({ key }) => key),
    })),
  );

  /**
   * Deletes the rows of resources that are gone and drops recorded tags and tag-only names that
   * moved or vanished. A row written after `since` is left alone: what was read predates it.
   */
  const settleRows = Effect.fnUntraced(
    function* (since: number, everything: boolean) {
      const watched = engineId;
      if (watched === null) return;
      const gone = goneRows;
      const touched = touchedImages;
      const accessGone = goneAccess;
      goneRows = [];
      goneAccess = [];
      touchedImages = new Set();
      if (everything) {
        // Access names a resource by identity: one gone, or made again under its name, loses it.
        for (const [key, grants] of access) {
          const [first] = grants.values();
          if (first === undefined || first.grantedAtMs >= since) continue;
          const entry = entries.get(key);
          if (
            entry === undefined ||
            (first.kind === "volume" && entry.createdAtMs !== first.createdAtMs)
          ) {
            accessGone.push({ kind: first.kind, dockerId: first.dockerId });
          }
        }
      }
      const patches: Array<{ readonly id: string; readonly tags: ReadonlyArray<string> }> = [];
      // A tag list at the cap may be cut short, so nothing is dropped from it.
      const tagsOf = (imageId: string) => {
        const tags = entries.get(dockerEntryKey("image", imageId))?.tags;
        return tags === undefined || tags.length >= FIELD_ITEMS_MAX ? null : tags;
      };
      if (everything || touched.size > 0) {
        for (const row of rows.values()) {
          if (row.updatedAtMs >= since) continue;
          if (row.kind === "tag") {
            const { imageId, name } = DockerResources.parseDockerTagRowId(row.dockerId);
            if (!everything && !touched.has(imageId)) continue;
            const present = entries.has(dockerEntryKey("image", imageId));
            const tags = tagsOf(imageId);
            if (!present || (tags !== null && !tags.includes(name))) gone.push(row);
            continue;
          }
          const entry = entries.get(dockerEntryKey(row.kind, row.dockerId));
          if (everything && (entry === undefined || entry.createdAtMs !== row.createdAtMs)) {
            // Gone while unwatched, or a volume of the same name made again since.
            if (entry === undefined || row.kind === "volume") {
              gone.push(row);
              continue;
            }
          }
          if (row.kind !== "image" || (!everything && !touched.has(row.dockerId))) continue;
          const tags = tagsOf(row.dockerId);
          if (tags === null) continue;
          const kept = row.tags.filter((tag) => tags.includes(tag));
          if (kept.length !== row.tags.length) patches.push({ id: row.dockerId, tags: kept });
        }
      }
      yield* resources.remove(watched, gone);
      yield* resources.removeAccess(watched, accessGone);
      for (const { id, tags } of patches) yield* resources.update(watched, "image", id, { tags });
    },
    Effect.catch((cause) => Effect.logWarning("Could not settle Docker ownership rows.", cause)),
  );

  const reconcile = Effect.fn("DockerInventory.reconcile")(function* (
    docker: DockerEngine.DockerConnection,
  ) {
    const startedMs = yield* Clock.currentTimeMillis;
    const [containers, images, volumes, networks] = yield* Effect.all(
      [
        docker.get("list containers", "/containers/json?all=1"),
        docker.get("list images", "/images/json"),
        docker.get("list volumes", "/volumes"),
        docker.get("list networks", "/networks"),
      ],
      { concurrency: 4 },
    );
    const listed = [
      ...(Array.isArray(containers) ? containers : [])
        .filter(shownContainer)
        .map((item) => containerEntry(item, classify)),
      ...(Array.isArray(images) ? images : [])
        .filter(shownImage)
        .map((item) => imageEntry(item, classify)),
      ...(Array.isArray(record(volumes).Volumes) ? (record(volumes).Volumes as unknown[]) : []).map(
        (item) => volumeEntry(item, classify),
      ),
      ...(Array.isArray(networks) ? networks : []).map((item) => networkEntry(item, classify)),
    ].filter((entry) => entry !== null);
    const present = new Set(listed.map((entry) => dockerEntryKey(entry.kind, entry.id)));
    for (const [key, entry] of entries) {
      if (!present.has(key)) remove(entry.kind, entry.id);
    }
    if (listed.some((entry) => entry.kind === "container" && entry.evidence !== undefined)) {
      yield* refreshWorktrees();
    }
    // Containers first, so their stacks are inferred before their volumes and networks.
    for (const entry of listed) if (entry.kind === "container") upsert(entry);
    inferStacks();
    for (const entry of listed) if (entry.kind !== "container") upsert(entry);
    for (const key of sizes.keys()) if (!present.has(key)) sizes.delete(key);
    yield* settleRows(startedMs, true);
    yield* PubSub.publish(reconciles, docker.info.id);
    // Docker may have restarted these while nobody watched.
    for (const entry of entries.values()) {
      if (entry.kind === "container" && entry.state === "running" && startChecked(entry.id)) {
        yield* PubSub.publish(starts, { engineId: docker.info.id, id: entry.id });
      }
    }
  });

  // Per batch: the events name what changed; one list call (containers) or inspect reads it now.
  const applyEvents = Effect.fn("DockerInventory.applyEvents")(function* (
    docker: DockerEngine.DockerConnection,
    events: ReadonlyArray<DockerEngine.DockerEvent>,
  ) {
    const startedMs = yield* Clock.currentTimeMillis;
    const startedIds: Array<string> = [];
    const dirty = {
      container: new Set<string>(),
      image: new Set<string>(),
      volume: new Set<string>(),
      network: new Set<string>(),
    };
    const removeNow = (kind: DockerResourceKind, id: string) => {
      dirty[kind].delete(id);
      remove(kind, id);
    };
    for (const event of events) {
      const action = event.action.split(":")[0]!.trim();
      const id = event.actorId;
      switch (event.type) {
        case "container":
          if (IGNORED_CONTAINER_ACTIONS.has(action)) break;
          if (action === "destroy") removeNow("container", id);
          else dirty.container.add(id);
          if (action === "start") startedIds.push(id);
          break;
        case "network":
          if (action === "destroy") removeNow("network", id);
          else if (action === "connect" || action === "disconnect") {
            const container = event.attributes.container;
            if (container) dirty.container.add(container);
          } else dirty.network.add(id);
          break;
        case "volume":
          if (action === "destroy") removeNow("volume", id);
          else if (action === "create") dirty.volume.add(id);
          break;
        case "image": {
          // A delete is checked before the image is dropped: a pull may have just tagged it.
          dirty.image.add(id);
          const tag = event.attributes.name;
          if (tag === undefined) break;
          const named = tag.includes(":") ? tag : `${tag}:latest`;
          // A pull holding this name must not claim a tag put on it from outside.
          if (action === "tag") resources.sawTag(docker.info.id, named);
          for (const entry of entries.values()) {
            if (entry.kind === "image" && entry.tags?.includes(named)) dirty.image.add(entry.id);
          }
          break;
        }
      }
    }

    const containerIds = [...dirty.container];
    for (let start = 0; start < containerIds.length; start += REFRESH_IDS_PER_CALL) {
      const ids = containerIds.slice(start, start + REFRESH_IDS_PER_CALL);
      const listed = yield* docker.get(
        "list containers",
        `/containers/json?all=1&filters=${idFilter(ids)}`,
      );
      const found = (Array.isArray(listed) ? listed : [])
        .filter(shownContainer)
        .map((item) => containerEntry(item, classify))
        .filter((entry) => entry !== null);
      const foundIds = new Set(found.map((entry) => entry.id));
      // A container made around Noli may sit in a worktree made since the last read.
      if (
        found.some(
          (entry) =>
            entry.evidence !== undefined &&
            entry.evidence.length > 0 &&
            !entries.has(dockerEntryKey("container", entry.id)),
        )
      ) {
        yield* refreshWorktrees();
      }
      for (const entry of found) upsert(entry);
      // The id filter matches prefixes, so only exact ids that are gone are removed.
      for (const id of ids) if (!foundIds.has(id)) remove("container", id);
    }
    const inspected = yield* Effect.forEach(
      [
        ...[...dirty.image].map((id) => ({
          kind: "image" as const,
          id,
          path: `/images/${encodeURIComponent(id)}/json`,
        })),
        ...[...dirty.volume].map((id) => ({
          kind: "volume" as const,
          id,
          path: `/volumes/${encodeURIComponent(id)}`,
        })),
        ...[...dirty.network].map((id) => ({
          kind: "network" as const,
          id,
          path: `/networks/${encodeURIComponent(id)}`,
        })),
      ],
      (target) =>
        notFoundAsNull(docker.get(`inspect ${target.kind}`, target.path)).pipe(
          Effect.map((json) => ({ ...target, json })),
        ),
      { concurrency: 4 },
    );
    inferStacks();
    for (const { kind, id, json } of inspected) {
      if (json === null || (kind === "image" && !shownImage(json))) {
        // A pull's event names a reference, not an image ID, so only an ID is dropped.
        if (kind !== "image" || id.startsWith("sha256:") || json !== null) remove(kind, id);
        continue;
      }
      upsert(
        kind === "image"
          ? imageEntry(json, classify)
          : kind === "volume"
            ? volumeEntry(json, classify)
            : networkEntry(json, classify),
      );
    }
    inferStacks();
    yield* settleRows(startedMs, false);
    for (const id of startedIds) {
      if (startChecked(id)) yield* PubSub.publish(starts, { engineId: docker.info.id, id });
    }
  });

  const forgetDiskUse = Effect.suspend(() => {
    sizes.clear();
    counted = null;
    return publish({ diskUse: null });
  });

  /** Connects, opens the event stream before listing, then applies events until it drops. */
  const runConnected = Effect.fnUntraced(function* (
    endpoint: DockerEndpoint,
    onListed: Effect.Effect<void>,
  ) {
    // Another engine's disk count must not show under this one; the same engine's stays. Its
    // totals go with the marker, and another endpoint's go before connecting, so a connection
    // that fails at any step leaves neither behind.
    if (counted !== null && counted.socketPath !== endpoint.socketPath) yield* forgetDiskUse;
    const docker = yield* engine.connect(endpoint);
    const watched = docker.info.id;
    if (counted !== null && counted.engineId !== watched) yield* forgetDiskUse;
    rows = yield* resources.rows(watched);
    // Unread access would classify every grant away; the connection retries with backoff instead.
    access = yield* resources
      .access(watched)
      .pipe(Effect.tapError((cause) => Effect.logWarning("Could not read Docker access.", cause)));
    helpers = yield* resources.helpers(watched);
    engineId = watched;
    // A helper's ID or the helper image becomes known after Docker may have reported it.
    const helperChanges = yield* resources.subscribeHelperChanges;
    yield* Effect.forever(
      PubSub.takeAll(helperChanges).pipe(
        Effect.flatMap((changes) =>
          Effect.suspend(() => {
            for (const change of changes) {
              if (change.engineId !== watched) continue;
              if (change.kind === "container" || change.kind === "image") {
                remove(change.kind, change.dockerId);
              }
            }
            return publish({});
          }),
        ),
      ),
    ).pipe(Effect.forkScoped);
    // Subscribed before listing, so a row written meanwhile still reclassifies its resource.
    const rowChanges = yield* resources.subscribeChanges;
    yield* Effect.forever(
      PubSub.takeAll(rowChanges).pipe(
        Effect.flatMap((changes) =>
          Effect.suspend(() => {
            for (const change of changes) {
              if (change.engineId === watched && change.kind !== "tag") {
                if (change.kind === "container") {
                  const entry = entries.get(dockerEntryKey("container", change.dockerId));
                  if (entry?.composeProject !== undefined) touchedStacks.add(entry.composeProject);
                }
                reclassify(change.kind, change.dockerId);
              }
            }
            inferStacks();
            return publish({});
          }),
        ),
      ),
    ).pipe(Effect.forkScoped);
    const events = yield* docker.openEvents(EVENT_TYPES);
    // Bounded: a slow reader backs pressure onto the socket; a daemon that drops it is reconciled.
    const queue = yield* Queue.bounded<DockerEngine.DockerEvent>(4096);
    const reader = yield* events.pipe(
      Stream.runForEach((event) => Queue.offer(queue, event)),
      Effect.forkScoped,
    );
    yield* reconcile(docker);
    yield* Ref.set(connection, docker);
    yield* publish({
      engine: { status: "connected", endpoint, engine: docker.info },
      listed: true,
    });
    yield* onListed;
    const applying = Effect.forever(
      Queue.takeBetween(queue, 1, EVENT_BATCH_MAX).pipe(
        Effect.flatMap((batch) => applyEvents(docker, batch)),
        Effect.andThen(publish({})),
      ),
    );
    const dropped = Fiber.join(reader).pipe(
      Effect.andThen(Effect.fail(new DockerEngineUnavailable({ endpoint: endpoint.socketPath }))),
    );
    return yield* Effect.raceFirst(applying, dropped);
  });

  /** Watches the engine the setting picks, reconnecting with backoff, until interrupted. */
  const watchWith = (setting: string) =>
    Effect.suspend(() => {
      // What another engine listed must not show under this one.
      clear();
      let failures = 0;
      const attempt = Effect.gen(function* () {
        const { selected } = yield* engine.discover(setting);
        if (selected === null) {
          // No engine: the last one's disk count must not show beside "No Docker engine found".
          if (counted !== null) yield* forgetDiskUse;
          yield* publish({ engine: { status: "none" }, listed: false });
        } else {
          yield* Effect.scoped(
            runConnected(
              selected,
              Effect.sync(() => {
                failures = 0;
              }),
            ),
          ).pipe(Effect.ignore, Effect.ensuring(Ref.set(connection, null)));
          clear();
          yield* publish({ engine: { status: "unavailable", endpoint: selected }, listed: false });
        }
        failures += 1;
        yield* Effect.sleep(Duration.millis(backoffMs(failures)));
      });
      return Effect.forever(attempt);
    });

  const engineSetting = Stream.unwrap(
    Effect.gen(function* () {
      const changes = yield* settings.subscribeChanges;
      const current = yield* settings.getSettings.pipe(Effect.orElseSucceed(() => null));
      return Stream.concat(
        Stream.make(current?.dockerEngine ?? ""),
        changes.pipe(Stream.map((next) => next.dockerEngine)),
      );
    }),
  ).pipe(Stream.changes);

  const watcher = engineSetting.pipe(
    Stream.switchMap((setting) => Stream.fromEffect(watchWith(setting))),
    Stream.runDrain,
    Effect.ensuring(
      Effect.suspend(() => {
        clear();
        return publish({ engine: null, listed: false });
      }),
    ),
  );

  const running = yield* RcRef.make({
    acquire: Effect.forkScoped(watcher).pipe(Effect.asVoid),
    idleTimeToLive: IDLE_TIME_TO_LIVE,
  });
  const acquire = RcRef.get(running);

  const ready = SubscriptionRef.changes(state).pipe(
    Stream.filter(
      (current) =>
        current.engine !== null && (current.engine.status !== "connected" || current.listed),
    ),
    Stream.runHead,
    Effect.andThen(view),
  );

  const refreshDiskUse = Effect.fn("DockerInventory.refreshDiskUse")(function* () {
    yield* acquire;
    const current = yield* ready;
    const docker = yield* Ref.get(connection);
    if (docker === null) {
      return yield* new DockerEngineUnavailable({
        endpoint:
          current.state.engine?.status === "unavailable"
            ? current.state.engine.endpoint.socketPath
            : null,
      });
    }
    const df = record(yield* docker.get("disk use", "/system/df"));
    const owners = { thread: 0, project: 0, user: 0 };
    const imageBytes = { thread: 0, project: 0, user: 0 };
    let imageTotal = 0;
    const next = new Map<string, number>();
    const add = (kind: DockerResourceKind, id: string, bytes: unknown, into = owners) => {
      if (typeof bytes !== "number" || bytes < 0 || id === "") return;
      const key = dockerEntryKey(kind, id);
      next.set(key, Math.round(bytes));
      into[entries.get(key)?.owner.kind ?? "user"] += Math.round(bytes);
    };
    for (const image of Array.isArray(df.Images) ? df.Images.map(record) : []) {
      add("image", text(image.Id), image.Size, imageBytes);
      if (typeof image.Size === "number" && image.Size > 0) imageTotal += image.Size;
    }
    for (const container of Array.isArray(df.Containers) ? df.Containers.map(record) : []) {
      add("container", text(container.Id), container.SizeRw);
    }
    for (const volume of Array.isArray(df.Volumes) ? df.Volumes.map(record) : []) {
      add("volume", text(volume.Name), record(volume.UsageData).Size);
    }
    // Layers shared between images count once: each owner gets its share of the layer total.
    const layers = typeof df.LayersSize === "number" ? df.LayersSize : imageTotal;
    const scale = imageTotal > 0 ? layers / imageTotal : 0;
    for (const kind of ["thread", "project", "user"] as const) {
      owners[kind] += Math.round(imageBytes[kind] * scale);
    }
    const buildCacheBytes = (Array.isArray(df.BuildCache) ? df.BuildCache.map(record) : []).reduce(
      (total, cache) => total + (typeof cache.Size === "number" && cache.Size > 0 ? cache.Size : 0),
      0,
    );
    const diskUse: DockerDiskUse = {
      countedAt: yield* DateTime.now,
      totalBytes: owners.thread + owners.project + owners.user + Math.round(buildCacheBytes),
      threadBytes: owners.thread,
      projectBytes: owners.project,
      userBytes: owners.user,
      buildCacheBytes: Math.round(buildCacheBytes),
    };
    // Watching another engine (or none) since the count started: it must not land there.
    if (engineId !== docker.info.id) {
      return yield* new DockerEngineUnavailable({ endpoint: docker.endpoint.socketPath });
    }
    sizes.clear();
    for (const [key, bytes] of next) sizes.set(key, bytes);
    counted = { engineId: docker.info.id, socketPath: docker.endpoint.socketPath };
    revision += 1;
    yield* publish({ diskUse });
    return diskUse;
  }, Effect.scoped);

  return DockerInventory.of({
    acquire,
    startsToCheck: Stream.fromPubSub(starts),
    reconciled: Stream.fromPubSub(reconciles),
    changes: SubscriptionRef.changes(state),
    ready,
    view,
    refreshDiskUse: refreshDiskUse(),
  });
});

export const layer = Layer.effect(DockerInventory, make);
