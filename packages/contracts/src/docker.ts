import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import {
  NonNegativeInt,
  ProjectId,
  RuntimeRequestId,
  ThreadId,
  TrimmedNonEmptyString,
} from "./baseSchemas.ts";

/**
 * Docker on an environment's own machine: what each thread made there, kept current from the
 * engine's event stream. Each environment serves its own engine; a paired client reaches it over
 * Mesh like any other RPC.
 */

/** The daemon's `ID` from `/info`. */
export const DockerEngineId = TrimmedNonEmptyString.pipe(Schema.brand("DockerEngineId"));
export type DockerEngineId = typeof DockerEngineId.Type;

/**
 * What runs the engine, from `/info`. `linux` is a Linux host whose `/info` names no VM product;
 * an engine Noli does not identify (Docker Desktop for Linux included) is `unknown`.
 */
export const DockerEngineProduct = Schema.Literals([
  "linux",
  "desktop",
  "colima",
  "orbstack",
  "unknown",
]);
export type DockerEngineProduct = typeof DockerEngineProduct.Type;

/** Where a socket came from: the server setting, `DOCKER_HOST`, the current context, or a known path. */
export const DockerEndpointSource = Schema.Literals(["setting", "env", "context", "known"]);
export type DockerEndpointSource = typeof DockerEndpointSource.Type;

/**
 * A local Unix socket or, on Windows, a named pipe. TCP and SSH endpoints are never used, so
 * Docker is never a remote route.
 */
export const DockerEndpoint = Schema.Struct({
  socketPath: Schema.String,
  source: DockerEndpointSource,
});
export type DockerEndpoint = typeof DockerEndpoint.Type;

export const DockerEngineInfo = Schema.Struct({
  id: DockerEngineId,
  /** The daemon's host name. */
  name: Schema.String,
  product: DockerEngineProduct,
  operatingSystem: Schema.String,
  /** As `/info` reports it, e.g. `x86_64` or `aarch64`. */
  architecture: Schema.String,
  serverVersion: Schema.String,
  /** The API version Noli speaks to it, negotiated from `/version`. */
  apiVersion: Schema.String,
});
export type DockerEngineInfo = typeof DockerEngineInfo.Type;

export const DockerEngineStatus = Schema.Union([
  Schema.Struct({
    status: Schema.Literal("connected"),
    endpoint: DockerEndpoint,
    engine: DockerEngineInfo,
  }),
  /** A socket was chosen but the daemon behind it does not answer. */
  Schema.Struct({ status: Schema.Literal("unavailable"), endpoint: DockerEndpoint }),
  /** No socket was found on this machine. */
  Schema.Struct({ status: Schema.Literal("none") }),
]);
export type DockerEngineStatus = typeof DockerEngineStatus.Type;

export const DockerOwner = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("thread"), threadId: ThreadId, projectId: ProjectId }),
  Schema.Struct({ kind: Schema.Literal("project"), projectId: ProjectId }),
  /** Yours. `foreignEnvironment` names another Noli environment's label, for display only. */
  Schema.Struct({
    kind: Schema.Literal("user"),
    foreignEnvironment: Schema.optional(Schema.String),
  }),
]);
export type DockerOwner = typeof DockerOwner.Type;
export type DockerOwnerKind = DockerOwner["kind"];

export const DockerAttribution = Schema.Literals(["proxy", "adopted", "inferred", "none"]);
export type DockerAttribution = typeof DockerAttribution.Type;

export const DockerResourceKind = Schema.Literals(["container", "image", "volume", "network"]);
export type DockerResourceKind = typeof DockerResourceKind.Type;

export const DockerContainerState = Schema.Literals([
  "running",
  "paused",
  "exited",
  "created",
  "dead",
]);
export type DockerContainerState = typeof DockerContainerState.Type;

export const DockerResource = Schema.Struct({
  engineId: DockerEngineId,
  kind: DockerResourceKind,
  /** The full Docker ID; a volume has only its name (its identity adds `createdAt`). */
  id: Schema.String,
  name: Schema.String,
  owner: DockerOwner,
  attribution: DockerAttribution,
  inferredThreadId: Schema.optional(ThreadId),
  state: Schema.optional(DockerContainerState),
  /** Containers: the image reference they run. */
  image: Schema.optional(Schema.String),
  /** Containers: the IDs of the networks they are on, so the map can draw rails. */
  networks: Schema.optional(Schema.Array(Schema.String)),
  /** Containers: the names of the volumes they mount. */
  mounts: Schema.optional(Schema.Array(Schema.String)),
  /** Containers: published ports, e.g. `127.0.0.1:5433->5432/tcp`. */
  ports: Schema.optional(Schema.Array(Schema.String)),
  /** A pending removal. */
  removeAfter: Schema.optional(Schema.DateTimeUtc),
  keep: Schema.Boolean,
  /** From the last disk count. */
  sizeBytes: Schema.optional(NonNegativeInt),
  createdAt: Schema.DateTimeUtc,
  compose: Schema.optional(Schema.Struct({ project: Schema.String, service: Schema.String })),
  /** Yours: the threads given access. */
  access: Schema.optional(Schema.Array(ThreadId)),
});
export type DockerResource = typeof DockerResource.Type;

export const DockerResourceKey = Schema.Struct({ kind: DockerResourceKind, id: Schema.String });
export type DockerResourceKey = typeof DockerResourceKey.Type;

/** Each create rule, per machine and per project. */
export const DockerRuleMode = Schema.Literals(["ask", "allow", "refuse"]);
export type DockerRuleMode = typeof DockerRuleMode.Type;

/** What a create, exec or build may ask for beyond an ordinary container. */
export const DockerPolicyRule = Schema.Literals([
  "privileged",
  "capabilities",
  "securityOptions",
  "devices",
  "gpus",
  "sysctls",
  "hostNamespaces",
  "bindMounts",
  "volumeDrivers",
  "publishedPorts",
]);
export type DockerPolicyRule = typeof DockerPolicyRule.Type;

const askByDefault = DockerRuleMode.pipe(
  Schema.withDecodingDefault(Effect.succeed("ask" as const)),
);

/** The machine's rule for each, asked by default. */
export const DockerPolicyRules = Schema.Struct({
  privileged: askByDefault,
  capabilities: askByDefault,
  securityOptions: askByDefault,
  devices: askByDefault,
  gpus: askByDefault,
  sysctls: askByDefault,
  hostNamespaces: askByDefault,
  bindMounts: askByDefault,
  volumeDrivers: askByDefault,
  publishedPorts: askByDefault,
});
export type DockerPolicyRules = typeof DockerPolicyRules.Type;

/** One project's allowances; a rule it leaves unset follows the machine. */
export const DockerProjectPolicy = Schema.Struct({
  rules: Schema.Struct({
    privileged: Schema.optionalKey(DockerRuleMode),
    capabilities: Schema.optionalKey(DockerRuleMode),
    securityOptions: Schema.optionalKey(DockerRuleMode),
    devices: Schema.optionalKey(DockerRuleMode),
    gpus: Schema.optionalKey(DockerRuleMode),
    sysctls: Schema.optionalKey(DockerRuleMode),
    hostNamespaces: Schema.optionalKey(DockerRuleMode),
    bindMounts: Schema.optionalKey(DockerRuleMode),
    volumeDrivers: Schema.optionalKey(DockerRuleMode),
    publishedPorts: Schema.optionalKey(DockerRuleMode),
  }).pipe(Schema.withDecodingDefault(Effect.succeed({}))),
  /** Directories bind mounts may come from besides the thread's worktree and the project root. */
  allowedBindRoots: Schema.Array(TrimmedNonEmptyString).pipe(
    Schema.withDecodingDefault(Effect.succeed([])),
  ),
  /** Agents may act on the project's resources, not only their own thread's. */
  agentProjectScope: Schema.Boolean.pipe(Schema.withDecodingDefault(Effect.succeed(false))),
  /** Codex's requests to run a Docker command outside its sandbox are answered by Noli. */
  codexDockerApprovals: Schema.Boolean.pipe(Schema.withDecodingDefault(Effect.succeed(false))),
});
export type DockerProjectPolicy = typeof DockerProjectPolicy.Type;

/**
 * The `dockerPolicy` server setting. Writing it needs the access scope: it decides what agents may
 * do with a root-equivalent socket.
 */
export const DockerPolicy = Schema.Struct({
  /** Off: no agent gets a Docker socket from Noli. */
  agentSockets: Schema.Boolean.pipe(Schema.withDecodingDefault(Effect.succeed(true))),
  rules: DockerPolicyRules.pipe(Schema.withDecodingDefault(Effect.succeed({}))),
  projects: Schema.Record(ProjectId, DockerProjectPolicy).pipe(
    Schema.withDecodingDefault(Effect.succeed({})),
  ),
});
export type DockerPolicy = typeof DockerPolicy.Type;

/** Days a thread's resource waits after the thread is deleted: null off, 0 right away. */
export const DockerRemovalDelayDays = Schema.NullOr(
  Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 365 })),
);
export type DockerRemovalDelayDays = typeof DockerRemovalDelayDays.Type;

/** What happens to a thread's Docker resources when it is deleted or archived. */
export const DockerCleanupRules = Schema.Struct({
  /** A compose stack's containers go together. */
  containersOnDelete: Schema.Boolean,
  /** Once no container uses them. */
  networksOnDelete: Schema.Boolean,
  volumesOnDelete: DockerRemovalDelayDays,
  /** Only images the thread built or pulled, and only when nothing else uses them. */
  imagesOnDelete: DockerRemovalDelayDays,
  /** Unarchiving starts the same containers again. */
  stopOnArchive: Schema.Boolean,
});
export type DockerCleanupRules = typeof DockerCleanupRules.Type;

export const DEFAULT_DOCKER_CLEANUP_RULES: DockerCleanupRules = {
  containersOnDelete: true,
  networksOnDelete: true,
  volumesOnDelete: 7,
  imagesOnDelete: 7,
  stopOnArchive: true,
};

/** Off leaves every resource to the project and nothing stopped on archive. */
export const DOCKER_CLEANUP_OFF: DockerCleanupRules = {
  containersOnDelete: false,
  networksOnDelete: false,
  volumesOnDelete: null,
  imagesOnDelete: null,
  stopOnArchive: false,
};

/**
 * The `dockerCleanup` setting, shaped like worktree cleanup: null keeps the machine's rules (the
 * defaults on the machine itself), and a project may turn them off or set its own.
 */
export const DockerCleanup = Schema.NullOr(
  Schema.Union([
    Schema.Struct({ mode: Schema.Literal("off") }),
    Schema.Struct({ mode: Schema.Literal("custom"), rules: DockerCleanupRules }),
  ]),
);
export type DockerCleanup = typeof DockerCleanup.Type;

/**
 * An answer to a Docker approval. `allowProject` is a policy write: the rules it broke set to Allow
 * on the project (a bind mount's directory added to `allowedBindRoots`), or, for Codex, its Docker
 * commands answered by Noli in Auto-accept edits. `allowThread` gives the thread access to
 * resources of yours the question lists.
 */
export const DockerApprovalAnswer = Schema.Literals([
  "allowOnce",
  "allowProject",
  "allowThread",
  "decline",
]);
export type DockerApprovalAnswer = typeof DockerApprovalAnswer.Type;

/**
 * One thing a request asks for that a rule asks about: a folder, capabilities, addresses. On an
 * access question, `stack` is a compose stack of yours the answer shares too.
 */
export const DockerApprovalAsk = Schema.Struct({
  rule: Schema.Union([DockerPolicyRule, Schema.Literal("stack")]),
  /** As the request names it (a path, a list, a stack); the rule's own words where it names nothing. */
  value: Schema.String,
  /** A folder that resolves elsewhere (a symlink): where, which is what Always allows. */
  resolved: Schema.optional(Schema.String),
  /** A stack: the resources of yours in it that the answer shares. */
  members: Schema.optional(Schema.Array(Schema.String)),
});
export type DockerApprovalAsk = typeof DockerApprovalAsk.Type;

/** The `docker` field of a thread's `approval_request` item. */
export const DockerApprovalDetail = Schema.Struct({
  operation: Schema.String,
  resource: Schema.String,
  rule: Schema.optional(Schema.String),
  breaks: Schema.Array(Schema.String),
  /**
   * What `breaks` says, one entry per rule asked about, for a client to show in its own words.
   * Sent only to clients that advertise `DOCKER_APPROVAL_ASKS_CAPABILITY`.
   */
  asks: Schema.optional(Schema.Array(DockerApprovalAsk)),
  /** `proxy`: a call held on the thread's Docker socket; `codex`: a Docker command Codex's sandbox blocks. */
  source: Schema.Literals(["proxy", "codex"]),
  /** The answers it takes; a client offers those its scopes allow. */
  answers: Schema.Array(DockerApprovalAnswer),
});
export type DockerApprovalDetail = typeof DockerApprovalDetail.Type;

export const DockerAnswerApprovalInput = Schema.Struct({
  threadId: ThreadId,
  requestId: RuntimeRequestId,
  answer: DockerApprovalAnswer,
});
export type DockerAnswerApprovalInput = typeof DockerAnswerApprovalInput.Type;

/** The request was already answered, closed, or isn't a Docker approval this answer fits. */
export class DockerApprovalUnavailable extends Schema.TaggedError<DockerApprovalUnavailable>()(
  "DockerApprovalUnavailable",
  { requestId: Schema.String, reason: Schema.String },
) {
  override get message(): string {
    return this.reason;
  }
}

export class DockerNotOwned extends Schema.TaggedError<DockerNotOwned>()("DockerNotOwned", {
  resource: Schema.String,
  owner: DockerOwner,
}) {
  override get message(): string {
    const owner =
      this.owner.kind === "thread"
        ? `thread ${this.owner.threadId}`
        : this.owner.kind === "project"
          ? `project ${this.owner.projectId}`
          : "the user";
    return `Noli: ${this.resource} belongs to ${owner}.`;
  }
}

/** A Docker action Noli won't take on that resource, with the reason in plain words. */
export class DockerActionRefused extends Schema.TaggedError<DockerActionRefused>()(
  "DockerActionRefused",
  { reason: Schema.String },
) {
  override get message(): string {
    return this.reason;
  }
}

export class DockerPolicyRefusal extends Schema.TaggedError<DockerPolicyRefusal>()(
  "DockerPolicyRefusal",
  { rule: Schema.String, detail: Schema.String },
) {
  override get message(): string {
    return `Noli: ${this.detail}`;
  }
}

/** `endpoint` is null when no socket was found at all. */
export class DockerEngineUnavailable extends Schema.TaggedError<DockerEngineUnavailable>()(
  "DockerEngineUnavailable",
  { endpoint: Schema.NullOr(Schema.String) },
) {
  override get message(): string {
    return this.endpoint === null
      ? "No Docker engine was found on this machine."
      : `The Docker engine at ${this.endpoint} is not answering.`;
  }
}

/** The engine answered a request Noli made with an error status. */
export class DockerRequestError extends Schema.TaggedError<DockerRequestError>()(
  "DockerRequestError",
  { operation: Schema.String, status: NonNegativeInt },
) {
  override get message(): string {
    return `Docker refused ${this.operation} (HTTP ${this.status}).`;
  }
}

export const DockerError = Schema.Union([DockerEngineUnavailable, DockerRequestError]);
export type DockerError = typeof DockerError.Type;

/** What adopt, release, Keep and Revoke can fail with. */
export const DockerOwnershipError = Schema.Union([
  DockerEngineUnavailable,
  DockerRequestError,
  DockerNotOwned,
  DockerActionRefused,
]);
export type DockerOwnershipError = typeof DockerOwnershipError.Type;

export const DockerResourceCounts = Schema.Struct({
  containers: NonNegativeInt,
  running: NonNegativeInt,
  images: NonNegativeInt,
  volumes: NonNegativeInt,
  networks: NonNegativeInt,
});
export type DockerResourceCounts = typeof DockerResourceCounts.Type;

/**
 * Disk use from `/system/df`, counted only on Refresh. Image layers shared between owners count
 * once: each owner's image bytes are its share of the layer total.
 */
export const DockerDiskUse = Schema.Struct({
  countedAt: Schema.DateTimeUtc,
  totalBytes: NonNegativeInt,
  threadBytes: NonNegativeInt,
  projectBytes: NonNegativeInt,
  userBytes: NonNegativeInt,
  /** Not attributable to a thread, so counted and left alone. */
  buildCacheBytes: NonNegativeInt,
});
export type DockerDiskUse = typeof DockerDiskUse.Type;

/** Discovered sockets the engine setting may name; at most this many. */
export const DOCKER_ENDPOINT_CANDIDATES_MAX = 8;

/** One read when the Docker page opens. Stays under 2 KB. */
export const DockerSummary = Schema.Struct({
  engine: DockerEngineStatus,
  candidates: Schema.Array(DockerEndpoint),
  /** Per owner; null until the engine has been listed. */
  counts: Schema.NullOr(
    Schema.Struct({
      thread: DockerResourceCounts,
      project: DockerResourceCounts,
      user: DockerResourceCounts,
    }),
  ),
  diskUse: Schema.NullOr(DockerDiskUse),
});
export type DockerSummary = typeof DockerSummary.Type;

export const DockerResourceScope = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("all") }),
  Schema.Struct({ kind: Schema.Literal("project"), projectId: ProjectId }),
  Schema.Struct({ kind: Schema.Literal("thread"), threadId: ThreadId }),
]);
export type DockerResourceScope = typeof DockerResourceScope.Type;

/**
 * `user`, `thread:<id>` or `project:<id>`: one lane per owner. Yours that points at one thread
 * (inferred) has its own lane, `inferred:<thread id>`, until you adopt it.
 */
export const DockerLaneId = Schema.String;
export type DockerLaneId = typeof DockerLaneId.Type;

export const dockerLaneId = (owner: DockerOwner, inferredThreadId?: ThreadId): DockerLaneId =>
  owner.kind === "thread"
    ? `thread:${owner.threadId}`
    : owner.kind === "project"
      ? `project:${owner.projectId}`
      : inferredThreadId === undefined
        ? "user"
        : `inferred:${inferredThreadId}`;

/**
 * Where a lane sits on the map: threads, stacks inferred to a thread, deleted threads whose
 * resources wait for removal, projects, then yours.
 */
export const DockerLaneGroup = Schema.Literals([
  "thread",
  "inferred",
  "deleted",
  "project",
  "user",
]);
export type DockerLaneGroup = typeof DockerLaneGroup.Type;

/** Lanes of each group but yours in a snapshot; the rest are counted behind "N more". */
export const DOCKER_LANES_PER_KIND = 6;
/** Containers drawn per lane, with their volumes and networks; the rest arrive by page. */
export const DOCKER_MODULES_PER_LANE = 6;
export const DOCKER_LIST_PAGE_MAX = 200;
/** A snapshot stays under this many bytes of JSON whatever the daemon holds. */
export const DOCKER_SNAPSHOT_BUDGET_BYTES = 64 * 1024;
/** Live updates are coalesced to one message per this window. */
export const DOCKER_UPDATE_COALESCE_MS = 250;

export const DockerLane = Schema.Struct({
  id: DockerLaneId,
  owner: DockerOwner,
  group: DockerLaneGroup,
  /** An inferred lane: the thread whose worktree its stack points at. */
  inferredThreadId: Schema.optional(ThreadId),
  counts: DockerResourceCounts,
  /** From the last disk count; null before any, or when none of the lane's resources were in it. */
  bytes: Schema.NullOr(NonNegativeInt),
  /**
   * The rows the lane draws: its first containers, the volumes and networks they use, then
   * volumes of its own that no drawn container mounts.
   */
  rows: Schema.Array(DockerResource),
  /** Resources in the lane not in `rows`. */
  moreRows: NonNegativeInt,
});
export type DockerLane = typeof DockerLane.Type;

export const DockerResourcesSubscribeInput = Schema.Struct({
  scope: DockerResourceScope,
  /** Lanes of each kind to send; `DOCKER_LANES_PER_KIND` unless "N more" was expanded. */
  laneLimit: Schema.optional(Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 200 }))),
  /** A thread scope: send `access` with each message. Only to a server with `dockerAccessDigest`. */
  access: Schema.optional(Schema.Boolean),
});
export type DockerResourcesSubscribeInput = typeof DockerResourcesSubscribeInput.Type;

/** A cleanup finished: what it removed, what it freed, what it skipped as changed or refused. */
export const DockerCleanupResult = Schema.Struct({
  cleanupId: Schema.String,
  removed: NonNegativeInt,
  skipped: NonNegativeInt,
  freedBytes: NonNegativeInt,
});
export type DockerCleanupResult = typeof DockerCleanupResult.Type;

export const DockerResourcesEvent = Schema.Union([
  /** First, and again whenever the engine changes or the client must start over. */
  Schema.Struct({
    type: Schema.Literal("snapshot"),
    engine: DockerEngineStatus,
    lanes: Schema.Array(DockerLane),
    /** Lanes in scope not sent, behind "N more". */
    moreLanes: NonNegativeInt,
    diskCountedAt: Schema.NullOr(Schema.DateTimeUtc),
    /**
     * Asked for with `access`: a digest of the thread's access to yours (what, and its state). It
     * changes whenever that does, wherever it changed, so a client reads the access list again.
     */
    access: Schema.optional(NonNegativeInt),
  }),
  /** What changed since the last message, coalesced. */
  Schema.Struct({
    type: Schema.Literal("update"),
    /** Lanes whose header or drawn rows changed, whole. */
    lanes: Schema.Array(DockerLane),
    removedLanes: Schema.Array(DockerLaneId),
    moreLanes: NonNegativeInt,
    /** Other changed resources in scope, for rows a client loaded by page. */
    rows: Schema.Array(DockerResource),
    removedRows: Schema.Array(DockerResourceKey),
    /** Too much changed to list: pages loaded with `docker.list` must be read again. */
    resync: Schema.Boolean,
    diskCountedAt: Schema.NullOr(Schema.DateTimeUtc),
    /** Cleanups that finished on this machine since the last message, for their notice. */
    cleanups: Schema.optional(Schema.Array(DockerCleanupResult)),
    access: Schema.optional(NonNegativeInt),
  }),
]);
export type DockerResourcesEvent = typeof DockerResourcesEvent.Type;

export const DockerSummaryInput = Schema.Struct({});
export type DockerSummaryInput = typeof DockerSummaryInput.Type;

export const DockerRefreshDiskUseInput = Schema.Struct({});
export type DockerRefreshDiskUseInput = typeof DockerRefreshDiskUseInput.Type;

/** One page of a lane's resources of one kind, newest first (running containers first). */
export const DockerListInput = Schema.Struct({
  scope: DockerResourceScope,
  lane: DockerLaneId,
  kind: DockerResourceKind,
  offset: NonNegativeInt,
  limit: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: DOCKER_LIST_PAGE_MAX })),
});
export type DockerListInput = typeof DockerListInput.Type;

export const DockerListResult = Schema.Struct({
  rows: Schema.Array(DockerResource),
  total: NonNegativeInt,
});
export type DockerListResult = typeof DockerListResult.Type;

/** One resource, or every resource of yours carrying a compose project's label. */
export const DockerAdoptTarget = Schema.Union([
  Schema.Struct({ type: Schema.Literal("resource"), kind: DockerResourceKind, id: Schema.String }),
  Schema.Struct({ type: Schema.Literal("compose"), project: TrimmedNonEmptyString }),
]);
export type DockerAdoptTarget = typeof DockerAdoptTarget.Type;

export const DockerAdoptOwner = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("thread"), threadId: ThreadId }),
  Schema.Struct({ kind: Schema.Literal("project"), projectId: ProjectId }),
]);
export type DockerAdoptOwner = typeof DockerAdoptOwner.Type;

export const DockerAdoptInput = Schema.Struct({ target: DockerAdoptTarget, to: DockerAdoptOwner });
export type DockerAdoptInput = typeof DockerAdoptInput.Type;

/** A resource an adopt or access question covers, and what its config breaks under policy. */
export const DockerPolicyBreaks = Schema.Struct({
  kind: DockerResourceKind,
  id: Schema.String,
  name: Schema.String,
  breaks: Schema.Array(Schema.String),
});
export type DockerPolicyBreaks = typeof DockerPolicyBreaks.Type;

/** What Adopt would move: never checked by the proxy's policy, so its breaks are listed first. */
export const DockerAdoptPreview = Schema.Struct({ items: Schema.Array(DockerPolicyBreaks) });
export type DockerAdoptPreview = typeof DockerAdoptPreview.Type;

/** Returns adopted resources to Yours. */
export const DockerReleaseInput = Schema.Struct({ target: DockerAdoptTarget });
export type DockerReleaseInput = typeof DockerReleaseInput.Type;

export const DockerSetKeepInput = Schema.Struct({
  kind: DockerResourceKind,
  id: Schema.String,
  keep: Schema.Boolean,
});
export type DockerSetKeepInput = typeof DockerSetKeepInput.Type;

/** Access to yours held by one thread, or by every thread. */
export const DockerListAccessInput = Schema.Struct({ threadId: Schema.optional(ThreadId) });
export type DockerListAccessInput = typeof DockerListAccessInput.Type;

/** A resource of yours a thread has access to (§1 Access to yours). */
export const DockerAccessEntry = Schema.Struct({
  threadId: ThreadId,
  kind: Schema.Literals(["container", "volume", "network"]),
  id: Schema.String,
  name: Schema.String,
  state: Schema.optional(DockerContainerState),
  grantedAt: Schema.DateTimeUtc,
  /** A service the thread rebuilt (compose's recreate): yours, with access of its own. */
  replacement: Schema.Boolean,
});
export type DockerAccessEntry = typeof DockerAccessEntry.Type;

/** Entries listed past this many are counted instead. */
export const DOCKER_ACCESS_LIST_MAX = 200;

export const DockerAccessList = Schema.Struct({
  entries: Schema.Array(DockerAccessEntry),
  more: NonNegativeInt,
});
export type DockerAccessList = typeof DockerAccessList.Type;

/** Ends a thread's access: to the resources named, or to everything of yours it holds. */
export const DockerRevokeAccessInput = Schema.Struct({
  threadId: ThreadId,
  resources: Schema.optional(Schema.Array(DockerResourceKey)),
});
export type DockerRevokeAccessInput = typeof DockerRevokeAccessInput.Type;

/** The thread's own running containers that use what is revoked: Revoke stops them. */
export const DockerRevokePreview = Schema.Struct({
  stops: Schema.Array(Schema.Struct({ id: Schema.String, name: Schema.String })),
});
export type DockerRevokePreview = typeof DockerRevokePreview.Type;

/** Agent tools (MCP): what a thread sees of its own resources and those it was given access to. */
export const DOCKER_TOOL_LIST_MAX = 100;
export const DOCKER_TOOL_LOG_LINES_MAX = 200;
export const DOCKER_TOOL_OUTPUT_MAX_BYTES = 64 * 1024;

/** A resource's ID, ID prefix or name, as the docker CLI takes them. */
const DockerToolRef = TrimmedNonEmptyString;

export const DockerToolListInput = Schema.Struct({
  scope: Schema.optional(Schema.Literals(["thread", "project"])).annotate({
    description:
      "`thread` (default): this thread's. `project`: also the project's, when the user lets agents act on them.",
  }),
});
export type DockerToolListInput = typeof DockerToolListInput.Type;

export const DockerToolResource = Schema.Struct({
  kind: DockerResourceKind,
  /** Short ID; a volume's name. */
  id: Schema.String,
  name: Schema.String,
  /** `access`: the user's, which this thread was given access to. */
  owner: Schema.Literals(["thread", "project", "access"]),
  state: Schema.optional(DockerContainerState),
  image: Schema.optional(Schema.String),
  ports: Schema.optional(Schema.Array(Schema.String)),
  compose: Schema.optional(Schema.String),
  keep: Schema.Boolean,
});
export type DockerToolResource = typeof DockerToolResource.Type;

export const DockerToolListResult = Schema.Struct({
  resources: Schema.Array(DockerToolResource),
  /** Resources past `DOCKER_TOOL_LIST_MAX`, counted instead. */
  more: NonNegativeInt,
  /** What isn't listed: the user's and other threads' resources, by count. */
  notShown: Schema.String,
});
export type DockerToolListResult = typeof DockerToolListResult.Type;

export const DockerToolTarget = Schema.Struct({ kind: DockerResourceKind, id: DockerToolRef });
export type DockerToolTarget = typeof DockerToolTarget.Type;

export const DockerToolContainerInput = Schema.Struct({ container: DockerToolRef });
export type DockerToolContainerInput = typeof DockerToolContainerInput.Type;

export const DockerToolInspectResult = Schema.Struct({
  /** Docker's inspect JSON; its text cut to 64 KB when `truncated`. */
  inspect: Schema.Unknown,
  truncated: Schema.Boolean,
});
export type DockerToolInspectResult = typeof DockerToolInspectResult.Type;

export const DockerToolLogsInput = Schema.Struct({
  container: DockerToolRef,
  tail: Schema.optional(
    Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: DOCKER_TOOL_LOG_LINES_MAX })),
  ).annotate({ description: "Last lines to read, at most 200 (default 100)." }),
});
export type DockerToolLogsInput = typeof DockerToolLogsInput.Type;

export const DockerToolLogsResult = Schema.Struct({
  logs: Schema.String,
  /** Cut to the last 64 KB. */
  truncated: Schema.Boolean,
});
export type DockerToolLogsResult = typeof DockerToolLogsResult.Type;

export const DockerToolKeepInput = Schema.Struct({
  kind: DockerResourceKind,
  id: DockerToolRef,
  keep: Schema.Boolean.annotate({
    description: "true: kept when this thread is deleted (moved to the project). false: undo it.",
  }),
});
export type DockerToolKeepInput = typeof DockerToolKeepInput.Type;

export const DockerToolActionResult = Schema.Struct({ result: Schema.String });
export type DockerToolActionResult = typeof DockerToolActionResult.Type;

export const DockerToolStatsInput = DockerToolListInput;
export type DockerToolStatsInput = typeof DockerToolStatsInput.Type;

export const DockerToolContainerStats = Schema.Struct({
  /** Short ID. */
  id: Schema.String,
  name: Schema.String,
  /** 100 per core. */
  cpuPercent: Schema.Number,
  memoryBytes: NonNegativeInt,
  /** Null when no limit below the machine's is set. */
  memoryLimitBytes: Schema.NullOr(NonNegativeInt),
  networkReceivedBytesPerSecond: NonNegativeInt,
  networkSentBytesPerSecond: NonNegativeInt,
});
export type DockerToolContainerStats = typeof DockerToolContainerStats.Type;

export const DockerToolStatsResult = Schema.Struct({
  containers: Schema.Array(DockerToolContainerStats),
  /** Running containers in scope with no sample this time. */
  notSampled: NonNegativeInt,
  /** The machine's CPUs and memory, as Docker reports them. */
  machine: Schema.Struct({ cpus: NonNegativeInt, memoryBytes: NonNegativeInt }),
});
export type DockerToolStatsResult = typeof DockerToolStatsResult.Type;

/** A user's stop, start or restart of one container (by ID or name). */
export const DockerContainerActionInput = Schema.Struct({ container: TrimmedNonEmptyString });
export type DockerContainerActionInput = typeof DockerContainerActionInput.Type;

export const DockerRemoveInput = Schema.Struct({
  kind: DockerResourceKind,
  id: TrimmedNonEmptyString,
});
export type DockerRemoveInput = typeof DockerRemoveInput.Type;

export const DockerActionResult = Schema.Struct({ result: Schema.String });
export type DockerActionResult = typeof DockerActionResult.Type;

/** Stops or starts every container of a thread's or project's lane. */
export const DockerLaneActionInput = Schema.Struct({ owner: DockerAdoptOwner });
export type DockerLaneActionInput = typeof DockerLaneActionInput.Type;

/** Accepted: the containers counted are stopped or started one by one after the answer. */
export const DockerLaneActionAccepted = Schema.Struct({ count: NonNegativeInt });
export type DockerLaneActionAccepted = typeof DockerLaneActionAccepted.Type;

/** A container's log, read on demand: at most this many lines back… */
export const DOCKER_LOG_TAIL_MAX = 500;
/** …and this many bytes in any one message; a client keeps no more than this of a followed log. */
export const DOCKER_LOG_BYTES_MAX = 256 * 1024;

export const DockerLogsInput = Schema.Struct({
  container: TrimmedNonEmptyString,
  tail: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: DOCKER_LOG_TAIL_MAX })),
  /** Keep the stream open for new lines while the client stays subscribed. */
  follow: Schema.Boolean,
});
export type DockerLogsInput = typeof DockerLogsInput.Type;

/** The next stretch of log text, stdout and stderr interleaved as Docker wrote them. */
export const DockerLogsChunk = Schema.Struct({
  text: Schema.String,
  /** Earlier output in this stretch was dropped to stay under `DOCKER_LOG_BYTES_MAX`. */
  truncated: Schema.Boolean,
});
export type DockerLogsChunk = typeof DockerLogsChunk.Type;

/** Engine stats streams a machine keeps open at once, for every client and agent together. */
export const DOCKER_STATS_STREAMS_MAX = 24;
/** One sample per container per this window, and one message per subscriber. */
export const DOCKER_STATS_INTERVAL_MS = 2_000;
/** A sample older than this is dropped, not shown. */
export const DOCKER_STATS_STALE_MS = 6_000;
/** A subscriber's messages per window stay under this, framing included. */
export const DOCKER_STATS_BUDGET_BYTES = 2_048;
/** Lanes a subscription may name: the ones a client has on screen. */
export const DOCKER_STATS_LANES_MAX = 64;
/** Samples name a container by this many characters of its ID. */
export const DOCKER_STATS_ID_LENGTH = 12;

export const DockerStatsSubscribeInput = Schema.Struct({
  scope: DockerResourceScope,
  /** The lanes on screen; only their running Thread and Project containers are sampled. */
  lanes: Schema.Array(DockerLaneId).check(Schema.isMaxLength(DOCKER_STATS_LANES_MAX)),
});
export type DockerStatsSubscribeInput = typeof DockerStatsSubscribeInput.Type;

/**
 * One container's latest sample, as a tuple to stay within the wire budget: the index of its lane
 * in the subscription's `lanes`, its short ID, CPU % (100 per core), memory used and its limit in
 * KiB (0 when no limit below the machine's is set), and network KiB per second received and sent
 * (any traffic at all is at least 1).
 */
export const DockerStatsSample = Schema.Tuple([
  NonNegativeInt,
  Schema.String,
  Schema.Number,
  NonNegativeInt,
  NonNegativeInt,
  NonNegativeInt,
  NonNegativeInt,
]);
export type DockerStatsSample = typeof DockerStatsSample.Type;

/** Every window while something changed: the latest fresh sample of each container sampled. */
export const DockerStatsEvent = Schema.Struct({
  /** The engine's CPUs and memory, for the page's totals. */
  cpus: NonNegativeInt,
  memoryBytes: NonNegativeInt,
  /** Running Thread and Project containers in the scope, sampled or not. */
  running: NonNegativeInt,
  samples: Schema.Array(DockerStatsSample),
});
export type DockerStatsEvent = typeof DockerStatsEvent.Type;

/** Items a preview lists past this many are counted instead. */
export const DOCKER_DELETION_PREVIEW_MAX = 100;

/** A resource a thread deletion would leave to the project, because its rule is off. */
export const DockerDeletionItem = Schema.Struct({
  kind: DockerResourceKind,
  id: Schema.String,
  /** Docker's `CreatedAt`: a volume's name alone could be one made again since. */
  createdAtMs: Schema.Number,
  name: Schema.String,
  sizeBytes: Schema.optional(NonNegativeInt),
  /** A `--rm` container's anonymous volumes: removed with it, never a separate choice. */
  removedWith: Schema.optional(Schema.Array(Schema.String)),
});
export type DockerDeletionItem = typeof DockerDeletionItem.Type;

export const DockerThreadDeletionInput = Schema.Struct({ threadId: ThreadId });
export type DockerThreadDeletionInput = typeof DockerThreadDeletionInput.Type;

/**
 * What deleting the thread would move to its project under the rules that are off, on `engineId`,
 * the engine connected when previewed (null with nothing to list).
 */
export const DockerThreadDeletionPreview = Schema.Struct({
  engineId: Schema.NullOr(Schema.String),
  items: Schema.Array(DockerDeletionItem),
  more: NonNegativeInt,
});
export type DockerThreadDeletionPreview = typeof DockerThreadDeletionPreview.Type;

/**
 * The delete prompt's Remove: Noli's own schedule removes these now. Only as the preview saw them:
 * on its engine, the same resource, still the thread's or moved to its project.
 */
export const DockerScheduleRemovalInput = Schema.Struct({
  engineId: Schema.String,
  threadId: ThreadId,
  projectId: ProjectId,
  resources: Schema.Array(
    Schema.Struct({ kind: DockerResourceKind, id: Schema.String, createdAtMs: Schema.Number }),
  ).check(Schema.isMaxLength(DOCKER_DELETION_PREVIEW_MAX)),
});
export type DockerScheduleRemovalInput = typeof DockerScheduleRemovalInput.Type;

export const DockerProjectRemovalInput = Schema.Struct({ projectId: ProjectId });
export type DockerProjectRemovalInput = typeof DockerProjectRemovalInput.Type;

/** Volumes a project removal lists, and so can remove, past which they are only counted. */
export const DOCKER_PROJECT_REMOVAL_VOLUMES_MAX = 500;

/** A volume as a preview saw it: Docker's `CreatedAt` tells it from one made again by name. */
const DockerVolumeIdentity = Schema.Struct({ name: Schema.String, createdAtMs: Schema.Number });

/**
 * Removing a project removes its threads' and its own containers, networks and images; its
 * volumes only when asked. Kept items, and volumes left, become yours. All of it on `engineId`,
 * the engine connected when previewed.
 */
export const DockerProjectRemovalPreview = Schema.Struct({
  engineId: Schema.String,
  containers: NonNegativeInt,
  networks: NonNegativeInt,
  images: NonNegativeInt,
  kept: NonNegativeInt,
  volumes: Schema.Array(
    Schema.Struct({ ...DockerVolumeIdentity.fields, sizeBytes: Schema.optional(NonNegativeInt) }),
  ).check(Schema.isMaxLength(DOCKER_PROJECT_REMOVAL_VOLUMES_MAX)),
  moreVolumes: NonNegativeInt,
});
export type DockerProjectRemovalPreview = typeof DockerProjectRemovalPreview.Type;

/**
 * The volumes a user agreed to remove with a project: those its preview listed, on that engine.
 * Its other volumes, and any on other engines, become yours.
 */
export const DockerProjectVolumesRemoval = Schema.Struct({
  engineId: Schema.String,
  volumes: Schema.Array(DockerVolumeIdentity).check(
    Schema.isMaxLength(DOCKER_PROJECT_REMOVAL_VOLUMES_MAX),
  ),
});
export type DockerProjectVolumesRemoval = typeof DockerProjectVolumesRemoval.Type;

/**
 * What Prune removes, by kind, and what each Clean up item is. They don't overlap: dangling images
 * are untagged ones a thread built, unused images tagged ones no container uses.
 */
export const DockerCleanupKind = Schema.Literals([
  "stoppedContainers",
  "unusedNetworks",
  "danglingImages",
  "unusedImages",
  "unusedVolumes",
]);
export type DockerCleanupKind = typeof DockerCleanupKind.Type;

/** Every kind but unused volumes, which can hold data you want and are never ticked for you. */
export const DOCKER_CLEANUP_DEFAULT_KINDS: ReadonlyArray<DockerCleanupKind> = [
  "stoppedContainers",
  "unusedNetworks",
  "danglingImages",
  "unusedImages",
];

/** Why a resource of the owners asked about isn't in the plan. */
export const DockerCleanupSkipReason = Schema.Literals([
  "kept",
  /** Waiting out a removal delay (Prune; Clean up lists it unticked). */
  "waiting",
  /** An image another thread also pulled or built (Prune). */
  "shared",
  /** An image with a tag its thread didn't make. */
  "otherTags",
  /** Running, or used by a container that stays. */
  "inUse",
]);
export type DockerCleanupSkipReason = typeof DockerCleanupSkipReason.Type;

/**
 * Prune: what threads made that nothing uses, by kind (`kinds` are ticked). Clean up: everything
 * the owners in scope have that nothing else uses, project resources included.
 */
export const DockerCleanupPreset = Schema.Literals(["prune", "cleanup"]);
export type DockerCleanupPreset = typeof DockerCleanupPreset.Type;

/** Items a plan lists past this many are counted; the plan still covers them. */
export const DOCKER_CLEANUP_ITEMS_MAX = 200;
/** Resources of yours a Clean up lists, locked; the rest are counted. */
export const DOCKER_CLEANUP_YOURS_MAX = 20;
/** A plan token is single use and expires after this long. */
export const DOCKER_CLEANUP_PLAN_TTL_MS = 10 * 60 * 1000;

export const DockerCleanupInput = Schema.Struct({
  preset: DockerCleanupPreset,
  /** `all` is every thread (Prune) or every owner (Clean up); `project` includes its threads. */
  scope: DockerResourceScope,
  /** Kinds ticked; `DOCKER_CLEANUP_DEFAULT_KINDS` when absent. */
  kinds: Schema.optional(Schema.Array(DockerCleanupKind)),
  /** Items whose tick differs from what their kind and state give them. */
  toggled: Schema.optional(
    Schema.Array(DockerResourceKey).check(Schema.isMaxLength(DOCKER_CLEANUP_ITEMS_MAX)),
  ),
});
export type DockerCleanupInput = typeof DockerCleanupInput.Type;

export const DockerCleanupItem = Schema.Struct({
  kind: DockerResourceKind,
  id: Schema.String,
  name: Schema.String,
  owner: DockerOwner,
  category: DockerCleanupKind,
  selected: Schema.Boolean,
  /** From the last disk count; an estimate. */
  sizeBytes: Schema.optional(NonNegativeInt),
  state: Schema.optional(DockerContainerState),
  /** Images: every tag removing it removes. */
  tags: Schema.optional(Schema.Array(Schema.String)),
  /** A pending removal, removed early only when ticked. */
  removeAfter: Schema.optional(Schema.DateTimeUtc),
  createdAt: Schema.DateTimeUtc,
});
export type DockerCleanupItem = typeof DockerCleanupItem.Type;

export const DockerCleanupKindTotal = Schema.Struct({
  kind: DockerCleanupKind,
  count: NonNegativeInt,
  bytes: NonNegativeInt,
});
export type DockerCleanupKindTotal = typeof DockerCleanupKindTotal.Type;

export const DockerCleanupSkipped = Schema.Struct({
  reason: DockerCleanupSkipReason,
  kind: DockerResourceKind,
  count: NonNegativeInt,
});
export type DockerCleanupSkipped = typeof DockerCleanupSkipped.Type;

/**
 * One plan format for Prune and Clean up. The token covers exactly the ticked items, including
 * any not listed; changing the ticks asks for a new plan.
 */
export const DockerCleanupPlan = Schema.Struct({
  planToken: Schema.String,
  expiresAt: Schema.DateTimeUtc,
  preset: DockerCleanupPreset,
  items: Schema.Array(DockerCleanupItem),
  moreItems: NonNegativeInt,
  /** Every candidate by kind, ticked or not. */
  kinds: Schema.Array(DockerCleanupKindTotal),
  skipped: Schema.Array(DockerCleanupSkipped),
  selectedCount: NonNegativeInt,
  /** The ticked items' sizes from the last disk count: an estimate. */
  totalBytes: NonNegativeInt,
  /** Yours that would qualify, counted and never included; with `all` scope only. */
  yours: Schema.NullOr(
    Schema.Struct({
      kinds: Schema.Array(DockerCleanupKindTotal),
      items: Schema.Array(DockerCleanupItem),
      more: NonNegativeInt,
    }),
  ),
  /** Prune: project resources in scope, which only Clean up removes. */
  project: Schema.NullOr(Schema.Struct({ count: NonNegativeInt, bytes: NonNegativeInt })),
  /** Docker's build cache, shared by every build: counted, never removed. Null before a count. */
  buildCacheBytes: Schema.NullOr(NonNegativeInt),
  diskCountedAt: Schema.NullOr(Schema.DateTimeUtc),
});
export type DockerCleanupPlan = typeof DockerCleanupPlan.Type;

export const DockerApplyCleanupInput = Schema.Struct({ planToken: TrimmedNonEmptyString });
export type DockerApplyCleanupInput = typeof DockerApplyCleanupInput.Type;

/** Accepted: the removals run after the answer; `cleanupId` names its finished notice. */
export const DockerCleanupAccepted = Schema.Struct({
  cleanupId: Schema.String,
  count: NonNegativeInt,
  estimateBytes: NonNegativeInt,
});
export type DockerCleanupAccepted = typeof DockerCleanupAccepted.Type;

export const DockerToolCleanupInput = Schema.Struct({
  kinds: Schema.optional(Schema.Array(DockerCleanupKind)).annotate({
    description:
      "What to remove. Default: stopped containers, unused networks, dangling and unused images. Add unusedVolumes only when asked: volumes hold data.",
  }),
  scope: Schema.optional(Schema.Literals(["thread", "project"])).annotate({
    description:
      "`thread` (default): this thread's. `project`: also the project's, when the user lets agents act on them.",
  }),
  planToken: Schema.optional(TrimmedNonEmptyString).annotate({
    description:
      "Apply the plan a preview returned, exactly as previewed. Without it, nothing is removed.",
  }),
});
export type DockerToolCleanupInput = typeof DockerToolCleanupInput.Type;

export const DockerToolCleanupItem = Schema.Struct({
  kind: DockerResourceKind,
  /** Short ID; a volume's name. */
  id: Schema.String,
  name: Schema.String,
  category: DockerCleanupKind,
  sizeBytes: Schema.optional(NonNegativeInt),
});
export type DockerToolCleanupItem = typeof DockerToolCleanupItem.Type;

export const DockerToolCleanupResult = Schema.Struct({
  /** Preview: pass it back to apply this plan; it expires in 10 minutes. */
  planToken: Schema.optional(Schema.String),
  items: Schema.Array(DockerToolCleanupItem),
  /** Items past `DOCKER_TOOL_LIST_MAX`, counted. */
  more: NonNegativeInt,
  result: Schema.String,
});
export type DockerToolCleanupResult = typeof DockerToolCleanupResult.Type;

/**
 * Volume files: a listing stops at this many of the folder's direct entries, this many bytes of
 * encoded listing, this many bytes streamed or this many milliseconds, and says it was cut short.
 */
export const DOCKER_VOLUME_LIST_ENTRIES_MAX = 500;
export const DOCKER_VOLUME_LIST_BYTES_MAX = 64 * 1024;
export const DOCKER_VOLUME_LIST_STREAM_MAX = 256 * 1024 * 1024;
export const DOCKER_VOLUME_LIST_WITHIN_MS = 2_000;
/** A preview reads at most this much of a file. */
export const DOCKER_VOLUME_PREVIEW_BYTES_MAX = 256 * 1024;
export const DOCKER_VOLUME_PATH_MAX = 4_096;

/** A Thread or Project volume as the client saw it: its name and Docker's `CreatedAt`. */
export const DockerVolumeRef = Schema.Struct({
  name: TrimmedNonEmptyString,
  createdAt: Schema.DateTimeUtc,
});
export type DockerVolumeRef = typeof DockerVolumeRef.Type;

/** `path` is relative to the volume's root, `""` for the root itself, parts joined by `/`. */
export const DockerVolumeFilesInput = Schema.Struct({
  volume: DockerVolumeRef,
  path: Schema.String.check(Schema.isMaxLength(DOCKER_VOLUME_PATH_MAX)),
});
export type DockerVolumeFilesInput = typeof DockerVolumeFilesInput.Type;

export const DockerVolumeEntryType = Schema.Literals(["folder", "file", "link", "other"]);
export type DockerVolumeEntryType = typeof DockerVolumeEntryType.Type;

export const DockerVolumeEntry = Schema.Struct({
  name: Schema.String,
  type: DockerVolumeEntryType,
  /** Files only. */
  sizeBytes: Schema.optional(NonNegativeInt),
  /** A link's target as written; links are listed, never opened. */
  target: Schema.optional(Schema.String),
});
export type DockerVolumeEntry = typeof DockerVolumeEntry.Type;

/** A folder's direct entries, in Docker's order (by name). */
export const DockerVolumeListing = Schema.Struct({
  path: Schema.String,
  entries: Schema.Array(DockerVolumeEntry),
  /** A cap stopped the read: later entries, or entries after a large subfolder, may be missing. */
  cutShort: Schema.Boolean,
  /** Docker's stream ended early: the folder changed while Noli read it. */
  changed: Schema.Boolean,
});
export type DockerVolumeListing = typeof DockerVolumeListing.Type;

export const DockerVolumeFileContent = Schema.Union([
  Schema.TaggedStruct("text", {
    text: Schema.String,
    /** Only the first `DOCKER_VOLUME_PREVIEW_BYTES_MAX` bytes. */
    truncated: Schema.Boolean,
  }),
  Schema.TaggedStruct("binary", {}),
  /** Docker's stream ended early: the file changed while Noli read it. */
  Schema.TaggedStruct("changed", {}),
]);
export type DockerVolumeFileContent = typeof DockerVolumeFileContent.Type;

export const DockerVolumeFile = Schema.Struct({
  path: Schema.String,
  sizeBytes: NonNegativeInt,
  modifiedAt: Schema.NullOr(Schema.DateTimeUtc),
  content: DockerVolumeFileContent,
});
export type DockerVolumeFile = typeof DockerVolumeFile.Type;

/** The dialog closed: the volume's helper goes now rather than after two idle minutes. */
export const DockerCloseVolumeFilesInput = Schema.Struct({ volume: DockerVolumeRef });
export type DockerCloseVolumeFilesInput = typeof DockerCloseVolumeFilesInput.Type;
