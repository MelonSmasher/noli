import {
  DOCKER_LANES_PER_KIND,
  DOCKER_SNAPSHOT_BUDGET_BYTES,
  DOCKER_MODULES_PER_LANE,
  DockerLane,
  dockerLaneId,
  type DockerEngineId,
  type DockerLaneGroup,
  type DockerLaneId,
  type DockerResource,
  type DockerResourceCounts,
  type DockerEngineStatus,
  type DockerResourceKey,
  type DockerResourceKind,
  type DockerResourcesEvent,
  type DockerResourcesSubscribeInput,
  type DockerResourceScope,
  type ThreadId,
} from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import * as Schema from "effect/Schema";

import { dockerEntryKey, type DockerEntry, type DockerInventoryView } from "./DockerInventory.ts";
import { DOCKER_BUILT_IN_NETWORKS } from "./DockerPolicy.ts";

/** What a snapshot holds besides its lanes (engine status, framing), allowed for in the budget. */
const SNAPSHOT_OVERHEAD_BYTES = 2048;

const encodeLane = Schema.encodeSync(Schema.toCodecJson(DockerLane));

export function inDockerScope(entry: DockerEntry, scope: DockerResourceScope): boolean {
  switch (scope.kind) {
    case "all":
      return true;
    case "project":
      return entry.owner.kind !== "user" && entry.owner.projectId === scope.projectId;
    case "thread":
      return entry.owner.kind === "thread" && entry.owner.threadId === scope.threadId;
  }
}

/** The lane an entry is drawn in: its owner's, or for yours that points at a thread, its own. */
export const dockerEntryLaneId = (entry: DockerEntry): DockerLaneId =>
  dockerLaneId(entry.owner, entry.owner.kind === "user" ? entry.inferredThreadId : undefined);

export function toDockerResource(
  entry: DockerEntry,
  engineId: DockerEngineId,
  sizes: ReadonlyMap<string, number>,
): DockerResource {
  const size = sizes.get(dockerEntryKey(entry.kind, entry.id));
  return {
    engineId,
    kind: entry.kind,
    id: entry.id,
    name: entry.name,
    owner: entry.owner,
    attribution: entry.attribution,
    ...(entry.inferredThreadId === undefined ? {} : { inferredThreadId: entry.inferredThreadId }),
    ...(entry.state === undefined ? {} : { state: entry.state }),
    ...(entry.image === undefined ? {} : { image: entry.image }),
    ...(entry.networks === undefined ? {} : { networks: entry.networks }),
    ...(entry.mounts === undefined ? {} : { mounts: entry.mounts }),
    ...(entry.ports === undefined ? {} : { ports: entry.ports }),
    ...(entry.removeAfterMs === undefined
      ? {}
      : { removeAfter: DateTime.makeUnsafe(entry.removeAfterMs) }),
    keep: entry.keep,
    ...(size === undefined ? {} : { sizeBytes: size }),
    createdAt: DateTime.makeUnsafe(entry.createdAtMs),
    ...(entry.compose === undefined ? {} : { compose: entry.compose }),
    ...(entry.access === undefined ? {} : { access: entry.access }),
  };
}

/** Running containers first, then newest first; ties by ID so the order is stable. */
export function compareDockerEntries(left: DockerEntry, right: DockerEntry): number {
  return (
    Number(right.state === "running") - Number(left.state === "running") ||
    right.createdAtMs - left.createdAtMs ||
    left.id.localeCompare(right.id)
  );
}

const granted = (entry: DockerEntry) => (entry.access?.length ?? 0) > 0;

/** Yours draws what a thread was given access to first, so its grant can be seen and revoked. */
function grantedFirst(left: DockerEntry, right: DockerEntry): number {
  return Number(granted(right)) - Number(granted(left)) || compareDockerEntries(left, right);
}

const emptyCounts = (): { -readonly [K in keyof DockerResourceCounts]: number } => ({
  containers: 0,
  running: 0,
  images: 0,
  volumes: 0,
  networks: 0,
});

const COUNT_FIELD = {
  container: "containers",
  image: "images",
  volume: "volumes",
  network: "networks",
} as const satisfies Record<DockerResourceKind, keyof DockerResourceCounts>;

export function countDockerEntries(entries: Iterable<DockerEntry>): DockerResourceCounts {
  const counts = emptyCounts();
  for (const entry of entries) {
    counts[COUNT_FIELD[entry.kind]] += 1;
    if (entry.state === "running") counts.running += 1;
  }
  return counts;
}

interface LaneGroup {
  readonly id: DockerLaneId;
  readonly owner: DockerEntry["owner"];
  readonly inferredThreadId: DockerEntry["inferredThreadId"];
  readonly entries: Array<DockerEntry>;
  running: number;
  newestMs: number;
  /** A thread's resource waits out a deletion rule: the thread is deleted. */
  waiting: boolean;
}

const laneGroupOf = (group: LaneGroup): DockerLaneGroup =>
  group.owner.kind === "thread"
    ? group.waiting
      ? "deleted"
      : "thread"
    : group.owner.kind === "project"
      ? "project"
      : group.inferredThreadId === undefined
        ? "user"
        : "inferred";

interface BuiltDockerLane {
  readonly lane: DockerLane;
  /** The lane's JSON, which is also what a change is detected by. */
  readonly json: string;
  /** Entry keys of the rows it draws. */
  readonly drawn: ReadonlySet<string>;
}

interface DockerLanesView {
  readonly lanes: ReadonlyArray<BuiltDockerLane>;
  readonly moreLanes: number;
}

/** Each lane's entries, in scope, grouped by owner. */
function groupLanes(entries: Iterable<DockerEntry>, scope: DockerResourceScope) {
  const groups = new Map<DockerLaneId, LaneGroup>();
  for (const entry of entries) {
    if (!inDockerScope(entry, scope)) continue;
    const id = dockerEntryLaneId(entry);
    let group = groups.get(id);
    if (group === undefined) {
      group = {
        id,
        owner: entry.owner,
        inferredThreadId: entry.owner.kind === "user" ? entry.inferredThreadId : undefined,
        entries: [],
        running: 0,
        newestMs: 0,
        waiting: false,
      };
      groups.set(id, group);
    }
    group.entries.push(entry);
    if (entry.state === "running") group.running += 1;
    if (entry.removeAfterMs !== undefined) group.waiting = true;
    group.newestMs = Math.max(group.newestMs, entry.createdAtMs);
  }
  return groups;
}

/** The order lanes are drawn in, `laneLimit` of each group; yours always comes last. */
const LANE_GROUPS = ["thread", "inferred", "deleted", "project"] as const;

/**
 * Threads with something running, then the rest, then stacks inferred to a thread, deleted
 * threads still waiting, then projects, each newest first; yours last.
 */
function orderLanes(groups: ReadonlyMap<DockerLaneId, LaneGroup>, laneLimit: number) {
  const newest = (left: LaneGroup, right: LaneGroup) =>
    right.newestMs - left.newestMs || left.id.localeCompare(right.id);
  const all = [...groups.values()];
  const others: Array<LaneGroup> = [];
  let hidden = 0;
  for (const kind of LANE_GROUPS) {
    const lanes = all
      .filter((group) => laneGroupOf(group) === kind)
      .toSorted((left, right) =>
        kind === "thread"
          ? Number(right.running > 0) - Number(left.running > 0) || newest(left, right)
          : newest(left, right),
      );
    others.push(...lanes.slice(0, laneLimit));
    hidden += Math.max(0, lanes.length - laneLimit);
  }
  return { others, user: groups.get("user"), hidden };
}

function buildLane(
  group: LaneGroup,
  modules: number,
  input: {
    readonly engineId: DockerEngineId;
    readonly lookup: (key: string) => DockerEntry | undefined;
    readonly sizes: ReadonlyMap<string, number>;
    readonly sized: boolean;
  },
): BuiltDockerLane {
  const containers = group.entries
    .filter((entry) => entry.kind === "container")
    .toSorted(grantedFirst)
    .slice(0, modules);
  const rows: Array<DockerEntry> = [...containers];
  const drawn = new Set(containers.map((entry) => dockerEntryKey(entry.kind, entry.id)));
  const draw = (key: string) => {
    if (drawn.has(key)) return;
    const entry = input.lookup(key);
    if (entry === undefined) return;
    drawn.add(key);
    rows.push(entry);
  };
  for (const container of containers) {
    for (const name of container.mounts ?? []) draw(dockerEntryKey("volume", name));
  }
  for (const container of containers) {
    for (const id of container.networks ?? []) draw(dockerEntryKey("network", id));
  }
  // A deleted thread's waiting volume, one a project kept, or one of yours a thread may use, is
  // drawn even with no container.
  const loose = group.entries
    .filter(
      (entry) =>
        (entry.kind === "volume" || (entry.kind === "network" && granted(entry))) &&
        !drawn.has(dockerEntryKey(entry.kind, entry.id)),
    )
    .toSorted(grantedFirst)
    .slice(0, modules);
  for (const entry of loose) draw(dockerEntryKey(entry.kind, entry.id));
  const ownRows = rows.filter((entry) => dockerEntryLaneId(entry) === group.id).length;
  // Null when none of the lane was in the last count (made after it): 0 B would be a guess.
  let bytes: number | null = null;
  for (const entry of group.entries) {
    const size = input.sizes.get(dockerEntryKey(entry.kind, entry.id));
    if (size !== undefined) bytes = (bytes ?? 0) + size;
  }
  const lane: DockerLane = {
    id: group.id,
    owner: group.owner,
    group: laneGroupOf(group),
    ...(group.inferredThreadId === undefined ? {} : { inferredThreadId: group.inferredThreadId }),
    // Docker's built-in networks are listed as yours but can never be given to a thread.
    counts: countDockerEntries(
      group.entries.filter(
        (entry) => !(entry.kind === "network" && DOCKER_BUILT_IN_NETWORKS.has(entry.name)),
      ),
    ),
    bytes: input.sized ? bytes : null,
    rows: rows.map((entry) => toDockerResource(entry, input.engineId, input.sizes)),
    moreRows: group.entries.length - ownRows,
  };
  return { lane, json: JSON.stringify(encodeLane(lane)), drawn };
}

/**
 * The lanes a client draws, within `budgetBytes` of JSON whatever the daemon holds: fewer modules
 * per lane first, then fewer thread and project lanes (counted in `moreLanes`), then headers
 * alone. Yours always keeps its lane.
 */
function buildDockerLanes(input: {
  readonly entries: Iterable<DockerEntry>;
  readonly lookup: (key: string) => DockerEntry | undefined;
  readonly sizes: ReadonlyMap<string, number>;
  /** A disk count exists, so lanes carry bytes. */
  readonly sized: boolean;
  readonly scope: DockerResourceScope;
  readonly engineId: DockerEngineId;
  readonly laneLimit?: number | undefined;
  readonly budgetBytes: number;
}): DockerLanesView {
  const { others, user, hidden } = orderLanes(
    groupLanes(input.entries, input.scope),
    input.laneLimit ?? DOCKER_LANES_PER_KIND,
  );
  // Lanes are built in order until the budget runs out, so a huge daemon costs one budget's work.
  const fitting = (modules: number) => {
    const userLane = user === undefined ? [] : [buildLane(user, modules, input)];
    let bytes = SNAPSHOT_OVERHEAD_BYTES + (userLane[0]?.json.length ?? 0);
    const lanes: Array<BuiltDockerLane> = [];
    for (const group of bytes <= input.budgetBytes ? others : []) {
      const lane = buildLane(group, modules, input);
      if (bytes + lane.json.length + 1 > input.budgetBytes) break;
      bytes += lane.json.length + 1;
      lanes.push(lane);
    }
    return {
      lanes: [...lanes, ...userLane],
      shown: lanes.length,
      fits: bytes <= input.budgetBytes,
    };
  };
  for (let modules = DOCKER_MODULES_PER_LANE; modules >= 1; modules -= 1) {
    const result = fitting(modules);
    if (result.fits && result.shown === others.length) {
      return { lanes: result.lanes, moreLanes: hidden };
    }
  }
  const drawn = fitting(1);
  const result = drawn.fits && drawn.shown > 0 ? drawn : fitting(0);
  return { lanes: result.lanes, moreLanes: hidden + (others.length - result.shown) };
}

/** One page of a lane's resources of one kind, in the order lanes draw them. */
export function listDockerLane(input: {
  readonly entries: Iterable<DockerEntry>;
  readonly scope: DockerResourceScope;
  readonly lane: DockerLaneId;
  readonly kind: DockerResourceKind;
  readonly offset: number;
  readonly limit: number;
}): { readonly rows: ReadonlyArray<DockerEntry>; readonly total: number } {
  const matching: Array<DockerEntry> = [];
  for (const entry of input.entries) {
    if (
      entry.kind === input.kind &&
      dockerEntryLaneId(entry) === input.lane &&
      inDockerScope(entry, input.scope)
    ) {
      matching.push(entry);
    }
  }
  matching.sort(compareDockerEntries);
  return {
    rows: matching.slice(input.offset, input.offset + input.limit),
    total: matching.length,
  };
}

/** Rows of an update beyond the drawn lanes; past this the client reads its pages again. */
const UPDATE_ROWS_MAX = 200;

/** What a subscriber was sent: the engine, each lane's JSON, the revision and the disk count. */
export interface DockerResourcesSent {
  readonly engine: string;
  readonly lanes: ReadonlyMap<DockerLaneId, string>;
  readonly moreLanes: number;
  readonly revision: number;
  readonly diskCountedAt: number | null;
  readonly access: number | null;
}

/** FNV-1a over what the thread was given access to, by key, name and state. */
function dockerAccessDigest(view: DockerInventoryView, threadId: ThreadId): number {
  const held: Array<string> = [];
  for (const [key, entry] of view.entries) {
    if (entry.owner.kind === "user" && entry.access?.includes(threadId)) {
      held.push(`${key}\u0000${entry.name}\u0000${entry.state ?? ""}`);
    }
  }
  let hash = 0x811c9dc5;
  for (const char of held.toSorted().join("\u0001")) {
    hash = Math.imul(hash ^ char.charCodeAt(0), 0x01000193);
  }
  return hash >>> 0;
}

const engineKey = (engine: DockerEngineStatus) =>
  JSON.stringify(engine.status === "connected" ? [engine.endpoint, engine.engine.id] : engine);

/**
 * The next message for a subscriber: a snapshot first and whenever the engine changes, then only
 * the lanes whose JSON changed, other rows changed since the last revision, and removals. The
 * event is null when nothing it holds changed; the whole result is null before the engine is known.
 */
export function nextDockerResourcesEvent(
  view: DockerInventoryView,
  input: DockerResourcesSubscribeInput,
  previous: DockerResourcesSent | null,
): { readonly event: DockerResourcesEvent | null; readonly sent: DockerResourcesSent } | null {
  const { state } = view;
  if (state.engine === null) return null;
  if (state.engine.status === "connected" && !state.listed) return null;
  const engineId = state.engine.status === "connected" ? state.engine.engine.id : null;
  const built: DockerLanesView =
    engineId === null
      ? { lanes: [], moreLanes: 0 }
      : buildDockerLanes({
          entries: view.entries.values(),
          lookup: (key) => view.entries.get(key),
          sizes: view.sizes,
          sized: state.diskUse !== null,
          scope: input.scope,
          engineId,
          laneLimit: input.laneLimit,
          budgetBytes: DOCKER_SNAPSHOT_BUDGET_BYTES,
        });
  const diskCountedAt = state.diskUse?.countedAt ?? null;
  const access =
    input.access === true && input.scope.kind === "thread" && engineId !== null
      ? dockerAccessDigest(view, input.scope.threadId)
      : null;
  const sent: DockerResourcesSent = {
    engine: engineKey(state.engine),
    lanes: new Map(built.lanes.map(({ lane, json }) => [lane.id, json])),
    moreLanes: built.moreLanes,
    revision: state.revision,
    diskCountedAt: diskCountedAt === null ? null : DateTime.toEpochMillis(diskCountedAt),
    access,
  };
  if (previous === null || previous.engine !== sent.engine) {
    return {
      sent,
      event: {
        type: "snapshot",
        engine: state.engine,
        lanes: built.lanes.map(({ lane }) => lane),
        moreLanes: built.moreLanes,
        diskCountedAt,
        ...(access === null ? {} : { access }),
      },
    };
  }
  const lanes = built.lanes.filter(({ lane, json }) => previous.lanes.get(lane.id) !== json);
  const removedLanes = [...previous.lanes.keys()].filter((id) => !sent.lanes.has(id));
  const drawn = new Set(built.lanes.flatMap((lane) => [...lane.drawn]));
  // New sizes touch every row a client paged in, so it reads them again.
  let resync = previous.diskCountedAt !== sent.diskCountedAt;
  const rows: Array<DockerResource> = [];
  if (engineId !== null && !resync) {
    for (const [key, entry] of view.entries) {
      if (entry.rev <= previous.revision || drawn.has(key)) continue;
      if (!inDockerScope(entry, input.scope)) continue;
      if (rows.length === UPDATE_ROWS_MAX) {
        resync = true;
        break;
      }
      rows.push(toDockerResource(entry, engineId, view.sizes));
    }
  }
  let removedRows: ReadonlyArray<DockerResourceKey> = [];
  if (!resync) {
    const removed = view.removedSince(previous.revision);
    if (removed === null || removed.length > UPDATE_ROWS_MAX) resync = true;
    else removedRows = removed;
  }
  if (
    lanes.length === 0 &&
    removedLanes.length === 0 &&
    rows.length === 0 &&
    removedRows.length === 0 &&
    !resync &&
    previous.moreLanes === built.moreLanes &&
    previous.access === access
  ) {
    return { sent, event: null };
  }
  return {
    sent,
    event: {
      type: "update",
      lanes: lanes.map(({ lane }) => lane),
      removedLanes,
      moreLanes: built.moreLanes,
      rows: resync ? [] : rows,
      removedRows: resync ? [] : removedRows,
      resync,
      diskCountedAt,
      ...(access === null ? {} : { access }),
    },
  };
}
