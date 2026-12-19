// oxlint-disable effecttsgo/node-builtin-import -- the proxy listens on Unix sockets, hashes names for their paths, resolves bind sources through symlinks and reads the machine's interfaces.
import {
  DockerNotOwned,
  DockerPolicy as DockerPolicySchema,
  DockerPolicyRefusal,
  DockerPolicyRule as DockerPolicyRuleSchema,
  type DockerPolicyRule,
  type DockerEngineProduct,
  type DockerOwner,
  type EnvironmentId,
  type ProjectId,
  type ThreadId,
} from "@noli/contracts";
import * as AgentThreadEnvironment from "@noli/provider-core/server/AgentThreadEnvironment";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import * as NodeCrypto from "node:crypto";
import * as NodeFSP from "node:fs/promises";
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as ProjectionStore from "../orchestration-v2/ProjectionStore.ts";
import * as ProjectStore from "../orchestration-v2/ProjectStore.ts";
import * as PortScanner from "../preview/PortScanner.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as DockerApprovals from "./DockerApprovals.ts";
import { DOCKER_APPROVAL_WAITING } from "./DockerApprovals.ts";
import * as DockerBuildKit from "./DockerBuildKit.ts";
import * as DockerEngine from "./DockerEngine.ts";
import * as DockerInventory from "./DockerInventory.ts";
import * as DockerPolicy from "./DockerPolicy.ts";
import * as DockerResources from "./DockerResources.ts";
import {
  errorResponse,
  ProxyConnection,
  requestFraming,
  withoutHeaders,
  type BodyFraming,
  type RequestHead,
  type ResponseMode,
} from "./DockerProxyHttp.ts";

class DockerProxyConnectionError extends Schema.TaggedError<DockerProxyConnectionError>()(
  "DockerProxyConnectionError",
  { cause: Schema.Defect() },
) {
  override get message(): string {
    return "A Docker proxy connection broke off.";
  }
}

export class DockerProxyBindError extends Schema.TaggedError<DockerProxyBindError>()(
  "DockerProxyBindError",
  { threadId: Schema.String, cause: Schema.Defect() },
) {
  override get message(): string {
    return "Could not open the thread's Docker socket.";
  }
}

/** What a bound thread's processes get: the socket and the environment that points at it. */
export interface DockerProxyBinding {
  readonly socketPath: string;
  readonly environment: Readonly<Record<string, string>>;
}

/** Something the proxy or the watcher did on its own that the thread should hear about. */
export type DockerProxyNotice = {
  readonly kind: "stoppedForBind";
  readonly owner: DockerOwner;
  readonly containerId: string;
  readonly containerName: string;
  /** Bind sources as written that now lead outside what the container may mount. */
  readonly sources: ReadonlyArray<string>;
};

export class DockerProxy extends Context.Service<
  DockerProxy,
  {
    /**
     * Opens the thread's socket for `holder` (a provider session or a terminal), or returns the one
     * already open; idempotent per holder. Null when "Give agents a Docker socket" is off, no
     * engine is found, the thread is unknown or the socket can't be opened. While any socket is
     * bound the engine is watched.
     */
    readonly hold: (threadId: ThreadId, holder: string) => Effect.Effect<DockerProxyBinding | null>;
    /** Drops `holder`; the socket is unbound once the thread has no holder left. */
    readonly release: (threadId: ThreadId, holder: string) => Effect.Effect<void>;
    /**
     * Closes the socket and every connection on it whatever holds it (archive, delete), and
     * cancels the thread's held requests.
     */
    readonly unbind: (threadId: ThreadId) => Effect.Effect<void>;
    readonly socketPath: (threadId: ThreadId) => string;
    /** The thread's socket while it is bound (and so its processes' `DOCKER_HOST`), else null. */
    readonly boundSocket: (threadId: ThreadId) => string | null;
    /** Containers stopped because a bind source now leads outside: a seam for the thread notice. */
    readonly notices: Stream.Stream<DockerProxyNotice>;
  }
>()("noli/docker/DockerProxy") {}

/**
 * The variables a thread's processes get beside `DOCKER_HOST`. Testcontainers mounts a Docker
 * socket into its Ryuk reaper: the thread's own socket where the engine can bind a host socket
 * file (Linux, Docker Desktop), with Ryuk unprivileged since Java's is privileged by default; on
 * Colima, OrbStack and any engine Noli doesn't identify the bind never connects, so Ryuk is off.
 */
export function dockerAgentEnvironment(
  product: DockerEngineProduct,
  socketPath: string,
): Readonly<Record<string, string>> {
  const host = { DOCKER_HOST: `unix://${socketPath}` };
  return product === "linux" || product === "desktop"
    ? {
        ...host,
        TESTCONTAINERS_DOCKER_SOCKET_OVERRIDE: socketPath,
        TESTCONTAINERS_RYUK_CONTAINER_PRIVILEGED: "false",
      }
    : { ...host, TESTCONTAINERS_RYUK_DISABLED: "true" };
}

/**
 * Docker's reference grammar, in the familiar form `RepoTags` uses: `docker.io/` and `library/`
 * dropped, `:latest` when nothing else is named. Null for `--all-tags` (neither tag nor digest).
 */
export function normalizeImageReference(fromImage: string, tag = ""): string | null {
  let rest = fromImage.trim();
  if (rest === "") return null;
  let digest = "";
  const at = rest.indexOf("@");
  if (at >= 0) {
    digest = rest.slice(at + 1);
    rest = rest.slice(0, at);
  }
  let named = "";
  const colon = rest.lastIndexOf(":");
  if (colon > rest.lastIndexOf("/")) {
    named = rest.slice(colon + 1);
    rest = rest.slice(0, colon);
  }
  if (tag !== "") {
    if (tag.startsWith("sha256:")) digest = tag;
    else {
      named = tag;
      digest = "";
    }
  }
  const parts = rest.split("/");
  const domain = parts.length > 1 && /[.:]|^localhost$/.test(parts[0]!) ? parts[0]! : null;
  if (domain === "docker.io" || domain === "index.docker.io") parts.shift();
  if (parts.length === 2 && parts[0] === "library" && (domain === null || parts[0] !== domain)) {
    parts.shift();
  }
  const repository = parts.join("/").toLowerCase();
  if (digest !== "") return `${repository}@${digest}`;
  if (named !== "") return `${repository}:${named}`;
  return fromImage.includes(":") || tag !== "" ? `${repository}:latest` : null;
}

/** A tag name as a client writes it, `latest` when none is given. */
const tagName = (reference: string) =>
  normalizeImageReference(reference) ?? normalizeImageReference(`${reference}:latest`);

const DEFAULT_DOCKER_POLICY = Schema.decodeSync(DockerPolicySchema)({});
const SOCKET_DIR_HASH = 8;
const SOCKET_THREAD_HASH = 12;
const JSON_BODY_MAX_BYTES = 1024 * 1024;
/** A request that arrives before the engine is listed waits this long for it. */
const ENGINE_WAIT = Duration.seconds(10);
/** Binding waits at most this long to learn the engine's product. */
const BIND_ENGINE_WAIT = Duration.seconds(3);
const BUILT_IN_NETWORKS = new Set(["bridge", "none"]);
const NOLI_LABEL = /^codes\.noli\./;
const toJsonText = (value: unknown): string => JSON.stringify(value) ?? "null";
const sha256 = (value: string) => NodeCrypto.createHash("sha256").update(value).digest("hex");

type Json = Record<string, unknown>;
const record = (value: unknown): Json =>
  typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Json) : {};
const text = (value: unknown): string => (typeof value === "string" ? value : "");
const parseJson = (body: Buffer | null): unknown => {
  if (body === null || body.length === 0) return null;
  try {
    return JSON.parse(body.toString("utf8"));
  } catch {
    return null;
  }
};
const timeMs = (value: unknown): number => {
  const parsed = Date.parse(text(value));
  return Number.isNaN(parsed) ? 0 : parsed;
};

/** A bind source as Docker will resolve it: through symlinks, from the nearest existing parent. */
async function resolveNearest(path: string): Promise<string> {
  let current = NodePath.resolve(path);
  const tail: Array<string> = [];
  for (;;) {
    try {
      return NodePath.join(await NodeFSP.realpath(current), ...tail.toReversed());
    } catch {
      const parent = NodePath.dirname(current);
      if (parent === current) return NodePath.resolve(path);
      tail.push(NodePath.basename(current));
      current = parent;
    }
  }
}

const resolveAll = async (paths: Iterable<string>) => {
  const unique = [...new Set(paths)];
  const resolved = await Promise.all(unique.map(resolveNearest));
  return new Map(unique.map((path, index) => [path, resolved[index]!] as const));
};

function machineAddresses() {
  const addresses = Object.values(NodeOS.networkInterfaces()).flatMap((entries) => entries ?? []);
  return {
    reachable: addresses.some((entry) => !entry.internal),
    ipv6Loopback: addresses.some((entry) => entry.internal && entry.address === "::1"),
  };
}

const describeOwner = (owner: DockerOwner | null): DockerOwner => owner ?? { kind: "user" };

interface BoundThread {
  readonly threadId: ThreadId;
  readonly projectId: ProjectId;
  readonly socketPath: string;
  readonly server: NodeNet.Server;
  readonly scope: Scope.Closeable;
  /** Provider sessions and terminals of the thread using the socket. */
  readonly holders: Set<string>;
  readonly fibers: Set<Fiber.Fiber<void>>;
  /** Exec IDs made through this socket and the container each runs in. */
  readonly execs: Map<string, string>;
}

interface Request {
  readonly head: RequestHead;
  readonly prefix: string;
  readonly path: string;
  readonly query: URLSearchParams;
  readonly framing: BodyFraming;
  bodyRead: boolean;
}

type Outcome = "next" | "done";

/** One request's view of the engine and of what the thread may touch. */
interface Session {
  readonly docker: DockerEngine.DockerConnection;
  readonly engineId: string;
  readonly product: DockerEngineProduct;
  readonly engineSocket: string;
  readonly rows: ReadonlyMap<string, DockerResources.DockerResourceRow>;
  readonly view: DockerInventory.DockerInventoryView;
  readonly bound: BoundThread;
  readonly projectScope: boolean;
  /** When the request arrived. */
  readonly nowMs: number;
}

interface Resolved {
  readonly id: string;
  readonly name: string;
  readonly createdAtMs: number;
  readonly json: Json;
}

const make = Effect.gen(function* () {
  const engine = yield* DockerEngine.DockerEngine;
  const inventory = yield* DockerInventory.DockerInventory;
  const resources = yield* DockerResources.DockerResources;
  const approvals = yield* DockerApprovals.DockerApprovals;
  const settings = yield* ServerSettings.ServerSettingsService;
  const projections = yield* ProjectionStore.ProjectionStoreV2;
  const projects = yield* ProjectStore.ProjectStoreV2;
  const environmentId: EnvironmentId = yield* (yield* ServerEnvironment.ServerEnvironment)
    .getEnvironmentId;
  const platform = yield* HostProcess.Platform;
  const env = yield* HostProcess.Environment;
  const home = yield* HostProcess.HomeDirectory;
  const runFork = Effect.runForkWith(yield* Effect.context<never>());
  const runPromise = Effect.runPromiseWith(yield* Effect.context<never>());
  const buildkit = new DockerBuildKit.BuildKitState();
  const notices = yield* PubSub.unbounded<DockerProxyNotice>();
  const binding = yield* Semaphore.make(1);
  const bound = new Map<ThreadId, BoundThread>();

  // Short and outside the state dir: Unix socket paths stop at 104 to 108 bytes.
  const socketDir = NodePath.join(
    (platform === "darwin" ? env.TMPDIR : env.XDG_RUNTIME_DIR) || NodeOS.tmpdir(),
    `noli-${sha256(environmentId).slice(0, SOCKET_DIR_HASH)}`,
    "d",
  );
  const socketPath = (threadId: ThreadId) =>
    NodePath.join(socketDir, `${sha256(threadId).slice(0, SOCKET_THREAD_HASH)}.sock`);

  let cached: { readonly key: string; readonly docker: DockerEngine.DockerConnection } | null =
    null;
  const connectionFor = Effect.fnUntraced(function* (
    status: Extract<DockerInventory.DockerInventoryState["engine"], { status: "connected" }>,
  ) {
    const key = `${status.endpoint.socketPath}\u0000${status.engine.id}`;
    if (cached?.key === key) return cached.docker;
    const docker = yield* engine.connect(status.endpoint);
    cached = { key, docker };
    return docker;
  });

  const policyFor = (projectId: ProjectId) =>
    settings.getSettings.pipe(
      Effect.map((current) => current.dockerPolicy),
      Effect.orElseSucceed(() => DEFAULT_DOCKER_POLICY),
      Effect.map((policy) => ({ policy, ...DockerPolicy.resolveDockerPolicy(policy, projectId) })),
    );

  /** The thread's project and the directories its binds may come from (unresolved). */
  const threadRoots = Effect.fnUntraced(function* (threadId: ThreadId) {
    const shell = yield* projections
      .getThreadShell(threadId)
      .pipe(Effect.orElseSucceed(() => null));
    if (shell === null) return null;
    const project = yield* projects
      .get(shell.projectId)
      .pipe(Effect.orElseSucceed(() => Option.none()));
    const roots = [shell.worktreePath, Option.getOrUndefined(project)?.workspaceRoot].filter(
      (root): root is string => typeof root === "string" && root !== "",
    );
    return { projectId: shell.projectId, roots };
  });

  const engineSockets = (engineSocket: string) =>
    DockerPolicy.dockerEngineSocketPaths({
      home,
      endpointSocket: engineSocket,
      discovered: env.XDG_RUNTIME_DIR ? [NodePath.join(env.XDG_RUNTIME_DIR, "docker.sock")] : [],
    });
  const engineSocketSet = async (engineSocket: string) => {
    const written = engineSockets(engineSocket);
    const resolved = await resolveAll(written);
    return new Set([...written, ...resolved.values()]);
  };

  const rowOf = (session: Session, kind: DockerResources.DockerRowKind, id: string) =>
    session.rows.get(DockerResources.dockerRowKey(kind, id));

  /** The row's owner while it still names this resource (a volume by name and CreatedAt). */
  const ownerOf = (
    session: Session,
    kind: "container" | "image" | "volume" | "network",
    resolved: Pick<Resolved, "id" | "createdAtMs">,
  ) => {
    const row = rowOf(session, kind, resolved.id);
    if (row === undefined) return null;
    if (kind === "volume" && row.createdAtMs !== resolved.createdAtMs) return null;
    return row;
  };

  const inScope = (session: Session, owner: DockerResources.DockerRowOwner | null | undefined) =>
    owner != null &&
    ((owner.kind === "thread" && owner.threadId === session.bound.threadId) ||
      (owner.kind === "project" &&
        session.projectScope &&
        owner.projectId === session.bound.projectId));

  const INSPECT_PATHS = {
    container: (ref: string) => `/containers/${encodeURIComponent(ref)}/json`,
    image: (ref: string) => `/images/${ref}/json`,
    volume: (ref: string) => `/volumes/${encodeURIComponent(ref)}`,
    network: (ref: string) => `/networks/${encodeURIComponent(ref)}`,
  } as const;

  /** What a name, ID or ID prefix names now, or null when nothing does. */
  const resolve = Effect.fnUntraced(function* (
    session: Session,
    kind: "container" | "image" | "volume" | "network",
    ref: string,
  ) {
    const answer = yield* session.docker.send(`inspect ${kind}`, "GET", INSPECT_PATHS[kind](ref));
    if (answer.status !== 200) return null;
    const json = record(answer.body);
    const resolved: Resolved =
      kind === "volume"
        ? { id: text(json.Name), name: text(json.Name), createdAtMs: timeMs(json.CreatedAt), json }
        : {
            id: text(json.Id),
            name:
              kind === "image"
                ? text((json.RepoTags as Array<unknown> | undefined)?.[0])
                : text(json.Name).replace(/^\//, ""),
            createdAtMs: timeMs(json.Created),
            json,
          };
    return resolved.id === "" ? null : resolved;
  });

  const notOwned = (resource: string, owner: DockerOwner | null) =>
    new DockerNotOwned({ resource, owner: describeOwner(owner) }).message;

  const respond = (conn: ProxyConnection, request: Request, status: number, message: string) =>
    Effect.promise(async (): Promise<Outcome> => {
      // An unread body would be read as the next request; the connection ends instead.
      const close = !request.bodyRead && request.framing.kind !== "none";
      await conn.respond(errorResponse(status, message, close)).catch(() => undefined);
      if (close) conn.clientSocket.end();
      return close ? "done" : "next";
    });
  const refuse = (conn: ProxyConnection, request: Request, message: string) =>
    respond(conn, request, 403, message);

  /** Resolves when the client's socket closes: a held request's caller stopped waiting. */
  const clientGone = (conn: ProxyConnection) =>
    Effect.callback<void>((resume) => {
      const socket = conn.clientSocket;
      if (socket.destroyed || socket.readableEnded) {
        resume(Effect.void);
        return;
      }
      // The server is half-open, so a client that died shows as `end` before any `close`.
      const onGone = () => resume(Effect.void);
      socket.once("end", onGone);
      socket.once("close", onGone);
      return Effect.sync(() => {
        socket.off("end", onGone);
        socket.off("close", onGone);
      });
    });

  const POLICY_RULES = new Set<string>(DockerPolicyRuleSchema.literals);

  /**
   * Decides a policy verdict, holding the request on Ask while the thread asks. `evaluate` runs
   * again once allowed, outside any lock: an answer passes only while the socket is still bound
   * and the rules ask for nothing beyond what was approved. The final verdict, or the refusal.
   */
  const decide = Effect.fnUntraced(function* (
    session: Session,
    evaluate: Effect.Effect<DockerPolicy.DockerPolicyVerdict>,
    request: {
      readonly operation: string;
      readonly resource: string;
      /** The call and its body: what makes a later request "the same request". */
      readonly key: string;
      /** The client's connection; a Solve is interrupted through its signal instead. */
      readonly conn?: ProxyConnection;
    },
  ) {
    const { threadId } = session.bound;
    const verdict = yield* evaluate;
    if (verdict.kind === "allow") return { verdict } as const;
    const breaks = verdict.findings.map((finding) => finding.detail);
    if (verdict.kind === "refuse") {
      const [first] = verdict.findings;
      const message = new DockerPolicyRefusal({
        rule: first?.rule ?? "policy",
        detail: `${request.operation} was refused by the Docker rules: it would ${breaks.join("; ")}.`,
      }).message;
      yield* approvals.notice(threadId, message);
      return { refusal: message } as const;
    }
    const asking = approvals.ask({
      threadId,
      projectId: session.bound.projectId,
      detail: {
        operation: request.operation,
        resource: request.resource,
        ...(verdict.findings[0] === undefined ? {} : { rule: verdict.findings[0].rule }),
        breaks,
      },
      key: `${threadId}\u0000${request.key}`,
      needs: breaks,
      allowance: {
        kind: "rules",
        rules: verdict.findings
          .map((finding) => finding.rule)
          .filter((rule): rule is DockerPolicyRule => POLICY_RULES.has(rule)),
        bindRoots: verdict.askedBinds,
      },
    });
    const answer =
      request.conn === undefined
        ? yield* asking
        : yield* Effect.raceFirst(
            asking,
            clientGone(request.conn).pipe(
              Effect.as({ kind: "refused", message: DOCKER_APPROVAL_WAITING } as const),
            ),
          );
    if (answer.kind === "refused") {
      if (answer.message !== DOCKER_APPROVAL_WAITING && !answer.message.includes("socket closed")) {
        yield* approvals.notice(threadId, answer.message);
      }
      return { refusal: answer.message } as const;
    }
    if (bound.get(threadId) !== session.bound) {
      return {
        refusal: `Noli: the thread's Docker socket closed before ${request.operation}.`,
      } as const;
    }
    const again = yield* evaluate;
    if (again.kind === "refuse") {
      const message = `Noli: ${request.operation} was refused by the Docker rules after the answer: it would ${again.findings.map((finding) => finding.detail).join("; ")}.`;
      yield* approvals.notice(threadId, message);
      return { refusal: message } as const;
    }
    if (again.kind === "ask") {
      const beyond = again.findings.filter((finding) => !breaks.includes(finding.detail));
      if (beyond.length > 0) {
        return {
          refusal: `Noli: ${request.operation} now needs more than was approved (it would ${beyond.map((finding) => finding.detail).join("; ")}); run it again to ask.`,
        } as const;
      }
      return {
        verdict: {
          kind: "allow",
          bindRoots: again.bindRoots,
        } satisfies DockerPolicy.DockerPolicyVerdict,
      } as const;
    }
    return { verdict: again } as const;
  });

  /** What makes a later request the same: its method, path, query and body. */
  const requestKey = (request: Request, body: string) =>
    `${request.head.method} ${request.path}?${request.query.toString()}\u0000${sha256(body)}`;

  /** Settles a policy verdict: the allowing verdict, or the refusal already sent. */
  const settle = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
    evaluate: Effect.Effect<DockerPolicy.DockerPolicyVerdict>,
    operation: string,
    resource: string,
    body = "",
  ) {
    const decided = yield* decide(session, evaluate, {
      operation,
      resource,
      key: requestKey(request, body),
      conn,
    });
    if ("refusal" in decided) {
      return { refused: yield* refuse(conn, request, decided.refusal) } as const;
    }
    return { verdict: decided.verdict } as const;
  });

  const forward = (
    conn: ProxyConnection,
    request: Request,
    options: {
      readonly path?: string;
      readonly query?: URLSearchParams;
      readonly body?: Buffer;
      readonly mode?: ResponseMode;
    } = {},
  ) =>
    Effect.promise(async () => {
      const query = options.query ?? request.query;
      const search = query.toString();
      const target = `${request.prefix}${options.path ?? request.path}${search === "" ? "" : `?${search}`}`;
      const body =
        options.body !== undefined
          ? ({ kind: "buffer", data: options.body } as const)
          : request.bodyRead || request.framing.kind === "none"
            ? ({ kind: "none" } as const)
            : ({ kind: "stream", framing: request.framing } as const);
      request.bodyRead = true;
      return conn.forward({ ...request.head, target }, body, options.mode ?? { kind: "pass" });
    });
  /** Sends a held create answer, after its rows are written. */
  const release = (conn: ProxyConnection) => Effect.promise(() => conn.release());
  const outcomeOf = (result: { readonly finished: boolean }): Outcome =>
    result.finished ? "done" : "next";
  const pass = (conn: ProxyConnection, request: Request, mode?: ResponseMode) =>
    forward(conn, request, mode === undefined ? {} : { mode }).pipe(Effect.map(outcomeOf));

  /** The request's JSON body, or the 413 / 400 already sent. */
  const readJson = Effect.fnUntraced(function* (conn: ProxyConnection, request: Request) {
    const raw = yield* Effect.promise(() => conn.readBody(request.framing, JSON_BODY_MAX_BYTES));
    if (raw === null) {
      return {
        refused: yield* respond(conn, request, 413, "Noli: request bodies are limited to 1 MiB."),
      } as const;
    }
    request.bodyRead = true;
    if (raw.length === 0) return { body: {} as Json } as const;
    const parsed = parseJson(raw);
    if (parsed === null || typeof parsed !== "object") {
      return {
        refused: yield* respond(conn, request, 400, "Noli: the request body isn't JSON."),
      } as const;
    }
    return { body: parsed as Json } as const;
  });

  const writeRow = (row: DockerResources.DockerResourceRow) =>
    resources
      .record(row)
      .pipe(
        Effect.catch((cause) =>
          Effect.logWarning("Could not record a Docker resource; it stays the user's.", cause),
        ),
      );

  const newRow = (
    session: Session,
    kind: DockerResources.DockerRowKind,
    dockerId: string,
    fields: Partial<DockerResources.DockerResourceRow> = {},
  ): DockerResources.DockerResourceRow => ({
    engineId: session.engineId,
    kind,
    dockerId,
    createdAtMs: session.nowMs,
    owner: {
      kind: "thread",
      threadId: session.bound.threadId,
      projectId: session.bound.projectId,
    },
    origin: "agent",
    adopted: false,
    shared: false,
    keep: null,
    stoppedBy: null,
    removeAfterMs: null,
    tags: [],
    startChecked: false,
    bindRoots: [],
    updatedAtMs: session.nowMs,
    ...fields,
  });

  /** Client `codes.noli.*` labels are dropped; the proxy's say what made the resource. */
  const stampLabels = (session: Session, labels: unknown, extra: Record<string, string> = {}) => ({
    ...Object.fromEntries(
      Object.entries(record(labels)).filter(
        ([key, value]) => !NOLI_LABEL.test(key) && typeof value === "string",
      ),
    ),
    "codes.noli.environment": environmentId,
    "codes.noli.owner": "thread",
    "codes.noli.project": session.bound.projectId,
    "codes.noli.thread": session.bound.threadId,
    "codes.noli.origin": "agent",
    ...extra,
  });

  const policyContext = Effect.fnUntraced(function* (
    session: Session,
    sources: ReadonlyArray<string>,
    extraRoots: ReadonlyArray<string> = [],
  ) {
    const thread = yield* threadRoots(session.bound.threadId);
    const resolved = yield* policyFor(session.bound.projectId);
    const roots = [...(thread?.roots ?? []), ...resolved.allowedBindRoots, ...extraRoots];
    const paths = yield* Effect.promise(() => resolveAll([...sources, ...roots]));
    const sockets = yield* Effect.promise(() => engineSocketSet(session.engineSocket));
    const addresses = machineAddresses();
    return {
      rules: resolved.rules,
      context: {
        rules: resolved.rules,
        allowedRoots: [...new Set(roots.map((root) => paths.get(root) ?? root))],
        ownSocketPath: session.bound.socketPath,
        engineSockets: sockets,
        resolvedPaths: paths,
        reachable: addresses.reachable,
      } satisfies DockerPolicy.DockerPolicyContext,
      ipv6Loopback: addresses.ipv6Loopback,
    };
  });

  /**
   * Bind sources a container's config names that now lead outside what it may mount: the
   * roots recorded at its create, the thread's worktree and project root, the project's
   * allowed roots, and the thread's own socket; never an engine socket.
   */
  const bindViolations = Effect.fnUntraced(function* (
    containerJson: Json,
    row: DockerResources.DockerResourceRow,
    engineSocket: string,
  ) {
    const sources = DockerPolicy.dockerContainerBindSources(containerJson);
    if (sources.length === 0) return [];
    const thread = row.owner.kind === "thread" ? yield* threadRoots(row.owner.threadId) : null;
    const project = yield* projects
      .get(row.owner.projectId)
      .pipe(Effect.orElseSucceed(() => Option.none()));
    const resolved = yield* policyFor(row.owner.projectId);
    const roots = [
      ...row.bindRoots,
      ...(thread?.roots ?? []),
      ...(Option.isSome(project) ? [project.value.workspaceRoot] : []),
      ...resolved.allowedBindRoots,
    ];
    const paths = yield* Effect.promise(() => resolveAll([...sources, ...roots]));
    const sockets = yield* Effect.promise(() => engineSocketSet(engineSocket));
    return DockerPolicy.recheckBinds(sources, {
      allowedRoots: roots.map((root) => paths.get(root) ?? root),
      ownSocketPath: row.owner.kind === "thread" ? socketPath(row.owner.threadId) : "",
      engineSockets: sockets,
      resolvedPaths: paths,
    });
  });

  const reduceList = (session: Session, kind: "container" | "volume" | "network", body: Buffer) => {
    const parsed = parseJson(body);
    const reduce = (item: unknown) => {
      const json = record(item);
      if (kind === "container") {
        if (inScope(session, rowOf(session, "container", text(json.Id))?.owner)) return item;
        return {
          Names: json.Names,
          Image: json.Image,
          State: json.State,
          Status: json.Status,
          Ports: json.Ports,
        };
      }
      if (kind === "network") {
        if (BUILT_IN_NETWORKS.has(text(json.Name)) || json.Name === "host") return item;
        return inScope(session, rowOf(session, "network", text(json.Id))?.owner)
          ? item
          : { Name: json.Name };
      }
      const row = rowOf(session, "volume", text(json.Name));
      return row !== undefined &&
        row.createdAtMs === timeMs(json.CreatedAt) &&
        inScope(session, row.owner)
        ? item
        : { Name: json.Name };
    };
    if (kind === "volume") {
      const list = record(parsed);
      return Buffer.from(
        toJsonText({
          ...list,
          Volumes: Array.isArray(list.Volumes) ? list.Volumes.map(reduce) : list.Volumes,
        }),
      );
    }
    return Buffer.from(toJsonText(Array.isArray(parsed) ? parsed.map(reduce) : parsed));
  };

  const ownImageNamed = (session: Session, name: string) => {
    for (const row of session.rows.values()) {
      if (row.kind === "image" && row.tags.includes(name) && inScope(session, row.owner)) {
        return true;
      }
    }
    return false;
  };

  /** Events of the thread's scope only; a container's own labels count while its row lands. */
  const eventInScope = (session: Session, line: string) => {
    const event = record(parseJson(Buffer.from(line)));
    const actor = record(event.Actor);
    const id = text(actor.ID);
    const attributes = record(actor.Attributes);
    const containerInScope = (containerId: string) =>
      inScope(session, rowOf(session, "container", containerId)?.owner);
    switch (text(event.Type)) {
      case "container":
        return (
          containerInScope(id) ||
          (attributes["codes.noli.thread"] === session.bound.threadId &&
            attributes["codes.noli.environment"] === environmentId)
        );
      case "network":
        return (
          inScope(session, rowOf(session, "network", id)?.owner) ||
          (BUILT_IN_NETWORKS.has(text(attributes.name)) &&
            containerInScope(text(attributes.container)))
        );
      case "volume":
        return (
          inScope(session, rowOf(session, "volume", id)?.owner) ||
          containerInScope(text(attributes.container))
        );
      case "image":
        return (
          inScope(session, rowOf(session, "image", id)?.owner) ||
          ownImageNamed(session, tagName(text(attributes.name) || id) ?? "")
        );
      default:
        return false;
    }
  };

  /** Volumes it names that exist outside the scope refuse it; missing ones Noli creates first. */
  const createVolumeWithNonce = Effect.fnUntraced(function* (session: Session, body: Json) {
    const nonce = NodeCrypto.randomBytes(16).toString("hex");
    const answer = yield* session.docker.send("create volume", "POST", "/volumes/create", {
      ...body,
      Labels: stampLabels(session, body.Labels, { "codes.noli.nonce": nonce }),
    });
    const json = record(answer.body);
    // Docker silently returns an existing volume of that name; only one it made carries the nonce.
    if (answer.status === 201 && record(json.Labels)["codes.noli.nonce"] === nonce) {
      yield* writeRow(
        newRow(session, "volume", text(json.Name), { createdAtMs: timeMs(json.CreatedAt) }),
      );
    }
    return answer;
  });

  const containerCreate = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
  ) {
    const read = yield* readJson(conn, request);
    if ("refused" in read) return read.refused;
    const body = read.body;
    const facts = DockerPolicy.dockerCreateFacts(body);
    const name = request.query.get("name") ?? "";
    const label = name === "" ? `a container from ${text(body.Image)}` : `container ${name}`;
    let ipv6Loopback = false;
    const evaluate = policyContext(session, facts.binds).pipe(
      Effect.map((policy) => {
        ipv6Loopback = policy.ipv6Loopback;
        return DockerPolicy.evaluateContainerCreate(body, policy.context);
      }),
    );
    const settled = yield* settle(
      session,
      conn,
      request,
      evaluate,
      `creating ${label}`,
      label,
      toJsonText(body),
    );
    if ("refused" in settled) return settled.refused;
    const verdict = settled.verdict;

    for (const ref of facts.containers) {
      const found = yield* resolve(session, "container", ref);
      if (found !== null) {
        const row = ownerOf(session, "container", found);
        if (!inScope(session, row?.owner)) {
          return yield* refuse(
            conn,
            request,
            notOwned(`container ${found.name}`, row?.owner ?? null),
          );
        }
      }
    }
    for (const ref of facts.networks) {
      const found = yield* resolve(session, "network", ref);
      if (found !== null && !BUILT_IN_NETWORKS.has(found.name)) {
        const row = ownerOf(session, "network", found);
        if (!inScope(session, row?.owner)) {
          return yield* refuse(
            conn,
            request,
            notOwned(`network ${found.name}`, row?.owner ?? null),
          );
        }
      }
    }
    const missing: Array<string> = [];
    for (const volume of facts.volumes) {
      const found = yield* resolve(session, "volume", volume);
      if (found === null) {
        missing.push(volume);
        continue;
      }
      const row = ownerOf(session, "volume", found);
      if (!inScope(session, row?.owner)) {
        return yield* refuse(conn, request, notOwned(`volume ${volume}`, row?.owner ?? null));
      }
    }
    // A named volume Docker would make implicitly is made here, so it is recorded as the thread's.
    for (const volume of missing) yield* createVolumeWithNonce(session, { Name: volume });

    const rewritten = record(DockerPolicy.bindPortsToLoopback(body, ipv6Loopback));
    const outgoing = { ...rewritten, Labels: stampLabels(session, rewritten.Labels) };
    // Docker reads only `name` and `platform` from the query; dockerode repeats the body there.
    const query = new URLSearchParams();
    for (const key of ["name", "platform"]) {
      const value = request.query.get(key);
      if (value !== null) query.set(key, value);
    }
    const startedMs = session.nowMs;
    const result = yield* forward(conn, request, {
      query,
      body: Buffer.from(toJsonText(outgoing)),
      mode: { kind: "capture" },
    });
    const id = text(record(parseJson(result.body)).Id);
    if (result.status !== 201 || id === "") {
      yield* release(conn);
      return outcomeOf(result);
    }

    const inspect = yield* session.docker.send(
      "inspect container",
      "GET",
      INSPECT_PATHS.container(id),
    );
    const json = record(inspect.body);
    yield* writeRow(
      newRow(session, "container", id, {
        createdAtMs: timeMs(json.Created) || startedMs,
        startChecked: facts.restarts && facts.binds.length > 0,
        bindRoots: verdict.kind === "allow" ? verdict.bindRoots : [],
      }),
    );
    // Its anonymous volumes are the thread's too: made by this create, so new and unrecorded.
    const named = new Set(facts.volumes);
    for (const mount of Array.isArray(json.Mounts) ? json.Mounts.map(record) : []) {
      const volume = text(mount.Name);
      if (mount.Type !== "volume" || volume === "" || named.has(volume)) continue;
      if (rowOf(session, "volume", volume) !== undefined) continue;
      const found = yield* resolve(session, "volume", volume);
      if (
        found !== null &&
        record(found.json.Labels)["com.docker.volume.anonymous"] !== undefined &&
        found.createdAtMs >= startedMs - 2000
      ) {
        yield* writeRow(newRow(session, "volume", volume, { createdAtMs: found.createdAtMs }));
      }
    }
    yield* release(conn);
    return outcomeOf(result);
  });

  const volumeCreate = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
  ) {
    const read = yield* readJson(conn, request);
    if ("refused" in read) return read.refused;
    const name = text(read.body.Name);
    const settled = yield* settle(
      session,
      conn,
      request,
      policyFor(session.bound.projectId).pipe(
        Effect.map(({ rules }) => DockerPolicy.evaluateVolumeCreate(read.body, rules)),
      ),
      `creating volume ${name}`,
      `volume ${name}`,
      toJsonText(read.body),
    );
    if ("refused" in settled) return settled.refused;
    const answer = yield* createVolumeWithNonce(session, read.body);
    const body = Buffer.from(toJsonText(answer.body ?? {}));
    yield* Effect.promise(() =>
      conn.respond(
        Buffer.concat([
          Buffer.from(
            `HTTP/1.1 ${answer.status} ${answer.status === 201 ? "Created" : "Error"}\r\nContent-Type: application/json\r\nContent-Length: ${body.length}\r\n\r\n`,
          ),
          body,
        ]),
      ),
    );
    return "next" as const;
  });

  const networkCreate = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
  ) {
    const read = yield* readJson(conn, request);
    if ("refused" in read) return read.refused;
    const outgoing = { ...read.body, Labels: stampLabels(session, read.body.Labels) };
    const result = yield* forward(conn, request, {
      body: Buffer.from(toJsonText(outgoing)),
      mode: { kind: "capture" },
    });
    const id = text(record(parseJson(result.body)).Id);
    if (result.status === 201 && id !== "") yield* writeRow(newRow(session, "network", id));
    yield* release(conn);
    return outcomeOf(result);
  });

  /**
   * May the thread put `name` on an image? Only when it names nothing now, is a recorded tag of
   * an image in its scope, or is one of its tag-only names. Null when allowed, else the owner.
   */
  const tagClaim = Effect.fnUntraced(function* (session: Session, name: string) {
    const current = yield* resolve(session, "image", name);
    if (current === null) return { allowed: true, currentId: null } as const;
    if (ownImageNamed(session, name)) return { allowed: true, currentId: current.id } as const;
    const tagOnly = rowOf(session, "tag", DockerResources.dockerTagRowId(current.id, name));
    if (tagOnly !== undefined && inScope(session, tagOnly.owner)) {
      return { allowed: true, currentId: current.id } as const;
    }
    return {
      allowed: false,
      currentId: current.id,
      owner: rowOf(session, "image", current.id)?.owner ?? null,
    } as const;
  });

  /** Records `name` as the thread's on `imageId`: in its row when in scope, else tag-only. */
  const recordTag = Effect.fnUntraced(function* (session: Session, imageId: string, name: string) {
    for (const row of session.rows.values()) {
      if (row.kind === "tag" && DockerResources.parseDockerTagRowId(row.dockerId).name === name) {
        if (inScope(session, row.owner)) {
          yield* resources
            .remove(session.engineId, [{ kind: "tag", dockerId: row.dockerId }])
            .pipe(Effect.ignore);
        }
      }
    }
    const image = rowOf(session, "image", imageId);
    if (image !== undefined && inScope(session, image.owner)) {
      if (!image.tags.includes(name)) {
        yield* resources
          .update(session.engineId, "image", imageId, { tags: [...image.tags, name] })
          .pipe(Effect.ignore);
      }
      return;
    }
    yield* writeRow(newRow(session, "tag", DockerResources.dockerTagRowId(imageId, name)));
  });

  /** Puts `name` on `imageId` under both turns; the refusal message, or null when tagged. */
  const applyTag = Effect.fnUntraced(function* (session: Session, imageId: string, name: string) {
    return yield* resources.withTurns(
      session.engineId,
      [`image:${imageId}`, `name:${name}`],
      Effect.gen(function* () {
        const claim = yield* tagClaim(session, name);
        if (claim.currentId === imageId) return null;
        if (!claim.allowed) return notOwned(`the tag ${name}`, claim.owner ?? null);
        const colon = name.lastIndexOf(":");
        const query = new URLSearchParams({
          repo: name.slice(0, colon),
          tag: name.slice(colon + 1),
        });
        const answer = yield* session.docker.send(
          "tag image",
          "POST",
          `/images/${encodeURIComponent(imageId)}/tag?${query}`,
        );
        if (answer.status !== 201) {
          return `Noli: Docker could not tag ${name}: ${text(record(answer.body).message)}`;
        }
        yield* recordTag(session, imageId, name);
        return null;
      }),
    );
  });

  /** Images the inventory holds now, to tell a build's or pull's new image from a reused one. */
  const imageIdsNow = (session: Session) => {
    const ids = new Set<string>();
    for (const entry of session.view.entries.values())
      if (entry.kind === "image") ids.add(entry.id);
    return ids;
  };

  /** A build's or pull's image: new is the thread's; another thread's is marked shared. */
  const claimImage = Effect.fnUntraced(function* (
    session: Session,
    imageId: string,
    existedBefore: boolean,
    tags: ReadonlyArray<string>,
  ) {
    const row = rowOf(session, "image", imageId);
    if (!existedBefore && row === undefined) {
      yield* writeRow(newRow(session, "image", imageId, { tags }));
      return;
    }
    if (row !== undefined && row.owner.kind === "thread" && !inScope(session, row.owner)) {
      if (!row.shared) {
        yield* resources
          .update(session.engineId, "image", imageId, { shared: true })
          .pipe(Effect.ignore);
      }
    }
    for (const tag of tags) yield* recordTag(session, imageId, tag);
  });

  const pull = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
  ) {
    const key = normalizeImageReference(
      request.query.get("fromImage") ?? "",
      request.query.get("tag") ?? "",
    );
    if (key === null) {
      return yield* refuse(
        conn,
        request,
        "Noli: pulling every tag of an image isn't allowed; pull each tag by name.",
      );
    }
    const byDigest = key.includes("@");
    // The tag lands in the stream's last moments with nothing before it, so the pull holds its
    // name's turn for the whole request.
    return yield* resources.withTurns(
      session.engineId,
      [`name:${key}`],
      Effect.gen(function* () {
        const claim = byDigest ? null : yield* tagClaim(session, key);
        const before = imageIdsNow(session);
        const watch = yield* resources.watchNames(session.engineId, [key]);
        // The stream's end waits for the row, so what the client does next finds it.
        const result = yield* forward(conn, request, {
          mode: { kind: "lines", filter: (line) => line },
        }).pipe(Effect.ensuring(Effect.sync(() => watch.release())));
        if (result.status === 200) {
          const pulled = yield* resolve(session, "image", key);
          if (pulled !== null && session.view.state.listed) {
            const recordable = claim?.allowed === true && !watch.taggedOutside();
            yield* claimImage(
              session,
              pulled.id,
              before.has(pulled.id),
              recordable && claim?.currentId !== pulled.id ? [key] : [],
            );
          }
        }
        if (result.linesOpen) {
          yield* Effect.promise(() => conn.endLines([]));
          return "next" as const;
        }
        return outcomeOf(result);
      }),
    );
  });

  const build = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
  ) {
    if (request.query.get("version") === "2") {
      return yield* refuse(
        conn,
        request,
        "Noli: BuildKit builds over /build aren't supported through this socket; build with docker buildx (the default) or the classic builder.",
      );
    }
    const settled = yield* settle(
      session,
      conn,
      request,
      policyFor(session.bound.projectId).pipe(
        Effect.map(({ rules }) => DockerPolicy.evaluateBuild(request.query, rules)),
      ),
      "this build",
      "build",
    );
    if ("refused" in settled) return settled.refused;
    const tags: Array<string> = [];
    for (const tag of request.query.getAll("t")) {
      const name = tagName(tag);
      if (name === null || name.includes("@")) {
        return yield* refuse(conn, request, `Noli: ${tag} isn't a tag a build can apply.`);
      }
      tags.push(name);
    }
    const query = new URLSearchParams(request.query);
    query.delete("t");
    const labels = (() => {
      try {
        return JSON.parse(request.query.get("labels") ?? "{}") as unknown;
      } catch {
        return {};
      }
    })();
    query.set("labels", toJsonText(stampLabels(session, labels)));
    const before = imageIdsNow(session);
    let imageId = "";
    let failed = false;
    const result = yield* forward(conn, request, {
      query,
      mode: {
        kind: "lines",
        filter: (line) => {
          const json = record(parseJson(Buffer.from(line)));
          const id = text(record(json.aux).ID);
          if (id !== "") imageId = id;
          if (json.error !== undefined || json.errorDetail !== undefined) failed = true;
          return line;
        },
      },
    });
    if (!result.linesOpen) return outcomeOf(result);
    const extra: Array<string> = [];
    if (!failed && imageId !== "") {
      yield* claimImage(session, imageId, before.has(imageId), []);
      // Tags are applied by the proxy with the tag rule, so a build can't take one of yours.
      for (const tag of tags) {
        const refusal = yield* applyTag(session, imageId, tag);
        if (refusal !== null) {
          extra.push(toJsonText({ errorDetail: { message: refusal }, error: refusal }));
          break;
        }
        extra.push(toJsonText({ stream: `Successfully tagged ${tag}\n` }));
      }
    }
    yield* Effect.promise(() => conn.endLines(extra));
    return "next" as const;
  });

  const imageTag = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
    ref: string,
  ) {
    const source = yield* resolve(session, "image", ref);
    if (source === null) return yield* pass(conn, request);
    const row = ownerOf(session, "image", source);
    if (!inScope(session, row?.owner)) {
      return yield* refuse(conn, request, notOwned(`image ${ref}`, row?.owner ?? null));
    }
    const name = normalizeImageReference(
      request.query.get("repo") ?? "",
      request.query.get("tag") || "latest",
    );
    if (name === null || name.includes("@")) return yield* pass(conn, request);
    const refusal = yield* applyTag(session, source.id, name);
    if (refusal !== null) return yield* refuse(conn, request, refusal);
    yield* Effect.promise(() =>
      conn.respond(Buffer.from("HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n")),
    );
    return "next" as const;
  });

  /**
   * By name, only one of the thread's recorded tags; by ID, only when every tag it has is
   * recorded, untagging all but one first. Always `noprune=true&force=false`.
   */
  const imageRemove = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
    ref: string,
  ) {
    const image = yield* resolve(session, "image", ref);
    if (image === null) return yield* pass(conn, request);
    const row = ownerOf(session, "image", image);
    if (!inScope(session, row?.owner) || row === null) {
      return yield* refuse(conn, request, notOwned(`image ${ref}`, row?.owner ?? null));
    }
    if (row.keep !== null) {
      return yield* refuse(conn, request, `Noli: image ${ref} is kept; ask the user.`);
    }
    const query = new URLSearchParams({ noprune: "true", force: "false" });
    const repoTags = (Array.isArray(image.json.RepoTags) ? image.json.RepoTags : [])
      .map(text)
      .filter((tag) => tag !== "" && tag !== "<none>:<none>");
    const byId = image.id.replace(/^sha256:/, "").startsWith(ref.replace(/^sha256:/, ""));
    if (!byId) {
      const name = tagName(ref) ?? ref;
      if (!row.tags.includes(name)) {
        return yield* refuse(
          conn,
          request,
          `Noli: the tag ${name} isn't one this thread made, so it can't remove it.`,
        );
      }
      return yield* resources.withTurns(
        session.engineId,
        [`image:${image.id}`, `name:${name}`],
        Effect.gen(function* () {
          const now = yield* resolve(session, "image", name);
          if (now?.id !== image.id)
            return yield* refuse(conn, request, `Noli: ${name} moved; try again.`);
          return outcomeOf(yield* forward(conn, request, { query }));
        }),
      );
    }
    const foreign = repoTags.filter((tag) => !row.tags.includes(tag));
    if (foreign.length > 0) {
      return yield* refuse(
        conn,
        request,
        `Noli: image ${ref} has other tags (${foreign.join(", ")}), so it can't be removed.`,
      );
    }
    return yield* resources.withTurns(
      session.engineId,
      [`image:${image.id}`, ...repoTags.map((tag) => `name:${tag}`)],
      Effect.gen(function* () {
        // Docker removes an image by ID only with one name left; the others are untagged first.
        for (const tag of repoTags.slice(1)) {
          const now = yield* resolve(session, "image", tag);
          if (now?.id !== image.id) continue;
          yield* session.docker.send("untag image", "DELETE", `/images/${tag}?${query}`);
        }
        return outcomeOf(yield* forward(conn, request, { path: `/images/${image.id}`, query }));
      }),
    );
  });

  /** The container a path names, when it is in the thread's scope; else the refusal sent. */
  const ownContainer = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
    ref: string,
  ) {
    const found = yield* resolve(session, "container", ref);
    if (found === null) return { missing: true } as const;
    const row = ownerOf(session, "container", found);
    if (!inScope(session, row?.owner) || row === null) {
      return {
        refused: yield* refuse(
          conn,
          request,
          notOwned(`container ${found.name}`, row?.owner ?? null),
        ),
      } as const;
    }
    return { found, row } as const;
  });

  const containerStart = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
    ref: string,
  ) {
    const own = yield* ownContainer(session, conn, request, ref);
    if ("missing" in own) return yield* pass(conn, request);
    if ("refused" in own) return own.refused;
    // Docker resolves bind sources again on every start: one swapped for a symlink since create
    // could now lead outside.
    const outside = yield* bindViolations(own.found.json, own.row, session.engineSocket);
    if (outside.length > 0) {
      return yield* refuse(
        conn,
        request,
        `Noli: ${own.found.name} mounts ${outside.join(", ")}, which now leads outside what it may mount, so it wasn't started.`,
      );
    }
    return yield* pass(conn, request);
  });

  const containerRemove = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
    ref: string,
  ) {
    const own = yield* ownContainer(session, conn, request, ref);
    if ("missing" in own) return yield* pass(conn, request);
    if ("refused" in own) return own.refused;
    if (own.row.keep !== null) {
      return yield* refuse(
        conn,
        request,
        `Noli: container ${own.found.name} is kept; ask the user.`,
      );
    }
    const wantsVolumes = /^(1|true)$/i.test(request.query.get("v") ?? "");
    const query = new URLSearchParams(request.query);
    query.set("v", "false");
    const result = yield* forward(conn, request, { query });
    if (!wantsVolumes || result.status !== 204) return outcomeOf(result);
    // Only its anonymous volumes the thread owns and nobody kept; one still in use stays.
    for (const mount of Array.isArray(own.found.json.Mounts)
      ? own.found.json.Mounts.map(record)
      : []) {
      const name = text(mount.Name);
      if (mount.Type !== "volume" || name === "") continue;
      const volume = yield* resolve(session, "volume", name);
      if (volume === null) continue;
      const row = ownerOf(session, "volume", volume);
      if (
        row === null ||
        row.keep !== null ||
        !inScope(session, row.owner) ||
        record(volume.json.Labels)["com.docker.volume.anonymous"] === undefined
      ) {
        continue;
      }
      yield* session.docker.send("remove volume", "DELETE", INSPECT_PATHS.volume(name));
    }
    return outcomeOf(result);
  });

  const containerUpdate = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
    ref: string,
  ) {
    const own = yield* ownContainer(session, conn, request, ref);
    if ("missing" in own) return yield* pass(conn, request);
    if ("refused" in own) return own.refused;
    const result = yield* forward(conn, request);
    if (result.status === 200) {
      // A new restart policy changes whether Docker may start it on its own.
      const inspect = yield* session.docker.send(
        "inspect container",
        "GET",
        INSPECT_PATHS.container(own.found.id),
      );
      const facts = DockerPolicy.dockerCreateFacts({
        HostConfig: record(record(inspect.body).HostConfig),
      });
      yield* resources
        .update(session.engineId, "container", own.found.id, {
          startChecked: facts.restarts && facts.binds.length > 0,
        })
        .pipe(Effect.ignore);
    }
    return outcomeOf(result);
  });

  const execCreate = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
    ref: string,
  ) {
    const own = yield* ownContainer(session, conn, request, ref);
    if ("refused" in own) return own.refused;
    const read = yield* readJson(conn, request);
    if ("refused" in read) return read.refused;
    if (!("missing" in own)) {
      const settled = yield* settle(
        session,
        conn,
        request,
        policyFor(session.bound.projectId).pipe(
          Effect.map(({ rules }) => DockerPolicy.evaluateExecCreate(read.body, rules)),
        ),
        `running a command in ${own.found.name}`,
        `container ${own.found.name}`,
        `${own.found.id}\u0000${toJsonText(read.body)}`,
      );
      if ("refused" in settled) return settled.refused;
    }
    const result = yield* forward(conn, request, {
      body: Buffer.from(toJsonText(read.body)),
      mode: { kind: "capture" },
    });
    const id = text(record(parseJson(result.body)).Id);
    if (id !== "" && !("missing" in own)) session.bound.execs.set(id, own.found.id);
    yield* release(conn);
    return outcomeOf(result);
  });

  /** An exec belongs to its container: the scope check is the container's. */
  const execCall = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
    execId: string,
    mode: ResponseMode,
  ) {
    let containerId = session.bound.execs.get(execId);
    if (containerId === undefined) {
      const answer = yield* session.docker.send(
        "inspect exec",
        "GET",
        `/exec/${encodeURIComponent(execId)}/json`,
      );
      if (answer.status !== 200) return yield* pass(conn, request, mode);
      containerId = text(record(answer.body).ContainerID);
    }
    const own = yield* ownContainer(session, conn, request, containerId);
    if ("refused" in own) return own.refused;
    return yield* pass(conn, request, mode);
  });

  /** Inspect a network or volume: Docker's own 404 lets compose create it; another's is named. */
  const networkOrVolume = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
    kind: "network" | "volume",
    ref: string,
    write: boolean,
  ) {
    const found = yield* resolve(session, kind, ref);
    if (found === null) return yield* pass(conn, request);
    if (kind === "network" && BUILT_IN_NETWORKS.has(found.name) && !write) {
      return yield* pass(conn, request);
    }
    const row = ownerOf(session, kind, found);
    if (!inScope(session, row?.owner) || row === null) {
      return yield* refuse(conn, request, notOwned(`${kind} ${found.name}`, row?.owner ?? null));
    }
    if (write && request.head.method === "DELETE" && row.keep !== null) {
      return yield* refuse(conn, request, `Noli: ${kind} ${found.name} is kept; ask the user.`);
    }
    return yield* pass(conn, request);
  });

  const networkConnect = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
    ref: string,
  ) {
    const read = yield* readJson(conn, request);
    if ("refused" in read) return read.refused;
    const network = yield* resolve(session, "network", ref);
    if (network !== null && !BUILT_IN_NETWORKS.has(network.name)) {
      const row = ownerOf(session, "network", network);
      if (!inScope(session, row?.owner)) {
        return yield* refuse(
          conn,
          request,
          notOwned(`network ${network.name}`, row?.owner ?? null),
        );
      }
    }
    const container = text(read.body.Container);
    if (container !== "") {
      const own = yield* ownContainer(session, conn, request, container);
      if ("refused" in own) return own.refused;
    }
    return outcomeOf(yield* forward(conn, request, { body: Buffer.from(toJsonText(read.body)) }));
  });

  /** Once a passed `Solve` is built: its image's row, then its names by the tag rule. */
  const finishSolve = Effect.fnUntraced(function* (
    thread: BoundThread,
    imageExporter: boolean,
    names: ReadonlyArray<string>,
    asked: ReadonlyArray<string>,
    before: ReadonlySet<string>,
    response: Readonly<Record<string, string>>,
  ) {
    const passed = {
      kind: "pass",
      add: asked.length > 0 ? { "image.name": asked.join(",") } : {},
    } as const;
    const refused = (message: string) => ({ kind: "refuse", message }) as const;
    if (!imageExporter) return passed;
    const session = yield* sessionFor(thread);
    if (session === null) {
      return names.length > 0
        ? refused(
            "Noli: the build finished, but the engine stopped answering before it was tagged.",
          )
        : passed;
    }
    // The image store's ID: the config digest with the classic store, the index's with containerd.
    let image: Resolved | null = null;
    for (const digest of [
      response["containerimage.config.digest"],
      response["containerimage.digest"],
    ]) {
      if (image === null && digest !== undefined && digest !== "") {
        image = yield* resolve(session, "image", digest);
      }
    }
    if (image === null) {
      return names.length > 0
        ? refused(`Noli: the build finished, but its image couldn't be found to tag it.`)
        : passed;
    }
    yield* claimImage(session, image.id, before.has(image.id), []);
    for (const name of names) {
      const refusal = yield* applyTag(session, image.id, name);
      if (refusal !== null) return refused(refusal);
    }
    return passed;
  });

  /** A BuildKit `Solve`, checked like `build`: its outputs, its names and its entitlements. */
  const checkSolve = Effect.fnUntraced(function* (
    thread: BoundThread,
    solve: DockerBuildKit.BuildKitSolve,
    message: Buffer,
  ) {
    const refused = (text: string) => ({ kind: "refuse", message: text }) as const;
    const outputs = DockerBuildKit.solveOutputRefusal(solve);
    if (outputs !== null) return refused(outputs);
    const asked = DockerBuildKit.solveImageNames(solve);
    const names: Array<string> = [];
    for (const raw of asked) {
      const name = tagName(raw);
      if (name === null || name.includes("@")) {
        return refused(`Noli: ${raw} isn't a tag a build can apply.`);
      }
      names.push(name);
    }
    const session = yield* sessionFor(thread);
    if (session === null) return refused("Noli: the Docker engine isn't answering.");
    const decided = yield* decide(
      session,
      policyFor(thread.projectId).pipe(
        Effect.map(({ rules }) =>
          DockerPolicy.evaluateSolveEntitlements(solve.entitlements, rules),
        ),
      ),
      {
        operation: "this build",
        resource: "build",
        key: `solve\u0000${sha256(DockerBuildKit.solveIdentity(solve))}`,
      },
    );
    if ("refusal" in decided) return refused(decided.refusal);
    const before = imageIdsNow(session);
    const imageExporter = DockerBuildKit.solveHasImageExporter(solve);
    return {
      kind: "pass",
      // Names come off: Noli applies them itself once the build ends, by the tag rule.
      message: names.length > 0 ? DockerBuildKit.solveWithoutImageNames(message) : message,
      finish: (response: Readonly<Record<string, string>>) =>
        runPromise(finishSolve(thread, imageExporter, names, asked, before, response)),
    } as const;
  });

  /** BuildKit's `/grpc`: never piped unread; Noli speaks HTTP/2 to both sides. */
  const grpc = (session: Session, conn: ProxyConnection, request: Request) =>
    pass(conn, request, {
      kind: "upgrade",
      relay: (client, engine) =>
        DockerBuildKit.relayGrpc(client, engine, {
          threadId: session.bound.threadId,
          state: buildkit,
          checkSolve: (solve, message, signal) =>
            runPromise(
              checkSolve(session.bound, solve, message).pipe(
                Effect.tapCause((cause) =>
                  Effect.logWarning("Could not check a BuildKit build.", cause),
                ),
              ),
              { signal },
            ),
        }),
    });

  /** BuildKit's `/session` (files, secrets, credentials from the client): piped as bytes. */
  const buildSession = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
  ) {
    const id =
      request.head.headers.find(
        ([name]) => name.toLowerCase() === "x-docker-expose-session-uuid",
      )?.[1] ?? "";
    if (id === "") return yield* refuse(conn, request, "Noli: a BuildKit session needs its ID.");
    const close = () => conn.destroy();
    const refusal = buildkit.openSession(session.bound.threadId, id, close);
    if (refusal !== null) return yield* refuse(conn, request, refusal);
    return yield* pass(conn, request, { kind: "hijack" }).pipe(
      Effect.ensuring(Effect.sync(() => buildkit.closeSession(id, close))),
    );
  });

  const PRUNE =
    "Noli: prune isn't available through this socket; the docker_cleanup tool removes what this thread made.";

  const route = Effect.fnUntraced(function* (
    session: Session,
    conn: ProxyConnection,
    request: Request,
  ) {
    const { method } = request.head;
    const path = request.path;
    const param = (pattern: RegExp) => {
      const match = pattern.exec(path);
      return match === null ? null : decodeURIComponent(match[1]!);
    };
    const is = (verb: string | ReadonlyArray<string>, pattern: RegExp) =>
      (typeof verb === "string" ? verb === method : verb.includes(method)) && pattern.test(path);

    if (/\/prune$/.test(path)) return yield* refuse(conn, request, PRUNE);
    if (is("POST", /^\/grpc$/)) return yield* grpc(session, conn, request);
    if (is("POST", /^\/session$/)) return yield* buildSession(session, conn, request);

    if (is("GET", /^\/containers\/json$/)) {
      return yield* pass(conn, request, {
        kind: "rewrite",
        transform: (body) => reduceList(session, "container", body),
      });
    }
    if (is("GET", /^\/volumes$/)) {
      return yield* pass(conn, request, {
        kind: "rewrite",
        transform: (body) => reduceList(session, "volume", body),
      });
    }
    if (is("GET", /^\/networks$/)) {
      return yield* pass(conn, request, {
        kind: "rewrite",
        transform: (body) => reduceList(session, "network", body),
      });
    }
    if (is("GET", /^\/images\/json$/)) return yield* pass(conn, request);
    if (is("GET", /^\/events$/)) {
      return yield* pass(conn, request, {
        kind: "lines",
        filter: (line) => (line.trim() !== "" && eventInScope(session, line) ? line : null),
      });
    }
    if (is("POST", /^\/containers\/create$/)) return yield* containerCreate(session, conn, request);
    if (is("POST", /^\/volumes\/create$/)) return yield* volumeCreate(session, conn, request);
    if (is("POST", /^\/networks\/create$/)) return yield* networkCreate(session, conn, request);
    if (is("POST", /^\/build$/)) return yield* build(session, conn, request);
    if (is("POST", /^\/images\/create$/)) {
      if (request.query.has("fromSrc")) {
        return yield* refuse(
          conn,
          request,
          "Noli: importing images isn't allowed through this socket.",
        );
      }
      return yield* pull(session, conn, request);
    }
    if (is("POST", /^\/images\/load$/)) {
      return yield* refuse(
        conn,
        request,
        "Noli: loading images isn't allowed through this socket: their tags can't be checked first.",
      );
    }
    if (is(["GET", "HEAD"], /^\/images\/.+\/(json|history)$/)) return yield* pass(conn, request);
    const tagged = is("POST", /^\/images\/.+\/tag$/) ? param(/^\/images\/(.+)\/tag$/) : null;
    if (tagged !== null) return yield* imageTag(session, conn, request, tagged);
    const removedImage = is("DELETE", /^\/images\/.+$/) ? param(/^\/images\/(.+)$/) : null;
    if (removedImage !== null) return yield* imageRemove(session, conn, request, removedImage);

    const container = param(/^\/containers\/([^/]+)(?:\/[^/]+)?$/);
    if (container !== null && container !== "json" && container !== "create") {
      const action = path.split("/")[3] ?? "";
      if (method === "DELETE" && action === "") {
        return yield* containerRemove(session, conn, request, container);
      }
      if (method === "POST" && (action === "start" || action === "restart")) {
        return yield* containerStart(session, conn, request, container);
      }
      if (method === "POST" && action === "update") {
        return yield* containerUpdate(session, conn, request, container);
      }
      if (method === "POST" && action === "exec") {
        return yield* execCreate(session, conn, request, container);
      }
      const reads = new Set(["json", "logs", "top", "stats", "export"]);
      const allowed =
        (method === "GET" && reads.has(action)) ||
        (["GET", "HEAD", "PUT"].includes(method) && action === "archive") ||
        (method === "POST" &&
          ["wait", "resize", "attach", "stop", "kill", "pause", "unpause", "rename"].includes(
            action,
          ));
      if (allowed) {
        const own = yield* ownContainer(session, conn, request, container);
        if ("refused" in own) return own.refused;
        return yield* pass(conn, request, action === "attach" ? { kind: "hijack" } : undefined);
      }
    }

    const exec = param(/^\/exec\/([^/]+)\/(?:start|resize|json)$/);
    if (exec !== null) {
      const action = path.split("/")[3];
      if ((method === "POST" && action !== "json") || (method === "GET" && action === "json")) {
        return yield* execCall(
          session,
          conn,
          request,
          exec,
          action === "start" ? { kind: "hijack" } : { kind: "pass" },
        );
      }
    }

    const network = param(/^\/networks\/([^/]+)$/);
    if (network !== null && (method === "GET" || method === "DELETE")) {
      return yield* networkOrVolume(
        session,
        conn,
        request,
        "network",
        network,
        method === "DELETE",
      );
    }
    const connected = param(/^\/networks\/([^/]+)\/(?:connect|disconnect)$/);
    if (connected !== null && method === "POST") {
      return yield* networkConnect(session, conn, request, connected);
    }
    const volume = param(/^\/volumes\/([^/]+)$/);
    if (volume !== null && (method === "GET" || method === "DELETE")) {
      return yield* networkOrVolume(session, conn, request, "volume", volume, method === "DELETE");
    }

    return yield* refuse(
      conn,
      request,
      `Noli: ${method} ${path} isn't available through this thread's Docker socket.`,
    );
  });

  const sessionFor = Effect.fnUntraced(function* (thread: BoundThread) {
    const view = yield* inventory.ready.pipe(
      Effect.timeoutOption(ENGINE_WAIT),
      Effect.flatMap((ready) =>
        Option.isSome(ready) ? Effect.succeed(ready.value) : inventory.view,
      ),
    );
    const status = view.state.engine;
    if (status?.status !== "connected") return null;
    const docker = yield* connectionFor(status).pipe(Effect.orElseSucceed(() => null));
    if (docker === null) return null;
    const rows = yield* resources.rows(status.engine.id);
    const { agentProjectScope } = yield* policyFor(thread.projectId);
    return {
      docker,
      engineId: status.engine.id,
      product: status.engine.product,
      engineSocket: status.endpoint.socketPath,
      rows,
      view,
      bound: thread,
      projectScope: agentProjectScope,
      nowMs: yield* Clock.currentTimeMillis,
    } satisfies Session;
  });

  const handle = Effect.fnUntraced(function* (
    thread: BoundThread,
    conn: ProxyConnection,
    head: RequestHead,
  ) {
    const url = new URL(head.target, "http://docker");
    const prefix = /^\/v\d+(?:\.\d+)?(?=\/)/.exec(url.pathname)?.[0] ?? "";
    const request: Request = {
      head: { ...head, headers: withoutHeaders(head.headers, []) },
      prefix,
      path: url.pathname.slice(prefix.length) || "/",
      query: url.searchParams,
      framing: requestFraming(head),
      bodyRead: false,
    };
    const method = head.method;
    if (
      ((method === "GET" || method === "HEAD") && request.path === "/_ping") ||
      (method === "GET" && (request.path === "/version" || request.path === "/info"))
    ) {
      return yield* pass(conn, request);
    }
    const session = yield* sessionFor(thread);
    if (session === null) {
      return yield* respond(conn, request, 502, "Noli: the Docker engine isn't answering.");
    }
    return yield* route(session, conn, request);
  });

  /** One client connection: requests in order until it ends or is hijacked. */
  const serve = Effect.fn("DockerProxy.serve")(function* (
    thread: BoundThread,
    socket: NodeNet.Socket,
    engineSocket: string,
  ) {
    const conn = new ProxyConnection(socket, engineSocket);
    yield* Effect.gen(function* () {
      for (;;) {
        const head = yield* Effect.tryPromise({
          try: () => conn.nextRequest(),
          catch: (cause) => new DockerProxyConnectionError({ cause }),
        });
        if (head === null) return;
        if ((yield* handle(thread, conn, head)) === "done") return;
      }
    }).pipe(
      Effect.catchCause((cause) => Effect.logDebug("A Docker proxy connection ended.", cause)),
      Effect.ensuring(Effect.sync(() => conn.destroy())),
    );
  });

  const accept = (thread: BoundThread) => (socket: NodeNet.Socket) => {
    socket.on("error", () => socket.destroy());
    const fiber = runFork(
      Effect.gen(function* () {
        const view = yield* inventory.ready.pipe(Effect.timeoutOption(ENGINE_WAIT));
        const status = Option.isSome(view) ? view.value.state.engine : null;
        if (status?.status !== "connected") {
          socket.end(errorResponse(502, "Noli: the Docker engine isn't answering.", true));
          return;
        }
        yield* serve(thread, socket, status.endpoint.socketPath);
      }),
    );
    thread.fibers.add(fiber);
    fiber.addObserver(() => thread.fibers.delete(fiber));
  };

  const close = Effect.fn("DockerProxy.close")(function* (thread: BoundThread) {
    // Open connections are interrupted below, so the server's close doesn't wait on them.
    thread.server.close();
    yield* Fiber.interruptAll([...thread.fibers]);
    yield* Scope.close(thread.scope, Exit.void);
    yield* Effect.promise(() =>
      NodeFSP.rm(thread.socketPath, { force: true }).catch(() => undefined),
    );
  });

  const listen = (path: string, thread: Omit<BoundThread, "server">) =>
    Effect.tryPromise({
      try: async () => {
        await NodeFSP.mkdir(NodePath.dirname(path), { recursive: true, mode: 0o700 });
        await NodeFSP.chmod(NodePath.dirname(NodePath.dirname(path)), 0o700);
        await NodeFSP.chmod(NodePath.dirname(path), 0o700);
        await NodeFSP.rm(path, { force: true });
        const server = NodeNet.createServer({ allowHalfOpen: true });
        const whole = { ...thread, server } as BoundThread;
        server.on("connection", accept(whole));
        await new Promise<void>((resolve, reject) => {
          server.once("error", reject);
          server.listen(path, () => {
            server.off("error", reject);
            resolve();
          });
        });
        server.on("error", () => undefined);
        await NodeFSP.chmod(path, 0o600);
        return whole;
      },
      catch: (cause) => new DockerProxyBindError({ threadId: thread.threadId, cause }),
    });

  /** The engine as soon as it is listed, or as it stands after a short wait. */
  const engineNow = Effect.scoped(
    inventory.acquire.pipe(
      Effect.andThen(inventory.ready.pipe(Effect.timeoutOption(BIND_ENGINE_WAIT))),
      Effect.flatMap((ready) =>
        Option.isSome(ready) ? Effect.succeed(ready.value) : inventory.view,
      ),
      Effect.map((view) => view.state.engine),
    ),
  );

  const open = Effect.fnUntraced(function* (threadId: ThreadId, projectId: ProjectId) {
    const path = socketPath(threadId);
    const scope = yield* Scope.make();
    // The engine is watched while any socket is bound.
    yield* inventory.acquire.pipe(Scope.provide(scope));
    return yield* listen(path, {
      threadId,
      projectId,
      socketPath: path,
      scope,
      holders: new Set(),
      fibers: new Set(),
      execs: new Map(),
    }).pipe(Effect.onError(() => Scope.close(scope, Exit.void)));
  });

  const hold = Effect.fn("DockerProxy.hold")(function* (threadId: ThreadId, holder: string) {
    const current = yield* settings.getSettings.pipe(Effect.orElseSucceed(() => null));
    if (current !== null && !current.dockerPolicy.agentSockets) return null;
    // Waited for outside the lock, so one slow engine doesn't hold up other threads' sessions.
    const engineStatus = yield* engineNow;
    if (engineStatus?.status !== "connected") return null;
    const thread = yield* threadRoots(threadId);
    // Terminals that belong to no thread (sign-in terminals) get no socket.
    if (thread === null) return null;
    const path = yield* binding
      .withPermit(
        Effect.gen(function* () {
          const opened = bound.get(threadId) ?? (yield* open(threadId, thread.projectId));
          bound.set(threadId, opened);
          opened.holders.add(holder);
          return opened.socketPath;
        }),
      )
      .pipe(
        Effect.catchTags({
          DockerProxyBindError: (error) =>
            Effect.logWarning("Could not open a thread's Docker socket.", error).pipe(
              Effect.as(null),
            ),
        }),
      );
    if (path === null) return null;
    return {
      socketPath: path,
      environment: dockerAgentEnvironment(engineStatus.engine.product, path),
    } satisfies DockerProxyBinding;
  });

  /** With the lock held: the socket goes, then the thread's held requests are cancelled. */
  const closeBound = Effect.fnUntraced(function* (thread: BoundThread) {
    bound.delete(thread.threadId);
    thread.holders.clear();
    yield* close(thread);
    yield* approvals.closeThread(thread.threadId);
  });

  const releaseHolder = Effect.fn("DockerProxy.release")(
    function* (threadId: ThreadId, holder: string) {
      const thread = bound.get(threadId);
      if (thread === undefined || !thread.holders.delete(holder) || thread.holders.size > 0) {
        return;
      }
      yield* closeBound(thread);
    },
    (effect) => binding.withPermit(effect),
  );

  const unbind = Effect.fn("DockerProxy.unbind")(
    function* (threadId: ThreadId) {
      const thread = bound.get(threadId);
      if (thread !== undefined) yield* closeBound(thread);
    },
    (effect) => binding.withPermit(effect),
  );

  yield* Effect.addFinalizer(() =>
    Effect.forEach([...bound.values()], close, { discard: true }).pipe(
      Effect.andThen(Effect.sync(() => bound.clear())),
    ),
  );

  /** The watcher saw a container with `start_checked` start: its binds are checked again. */
  const recheckStart = Effect.fnUntraced(function* (start: {
    readonly engineId: string;
    readonly id: string;
  }) {
    const view = yield* inventory.view;
    const status = view.state.engine;
    if (status?.status !== "connected" || status.engine.id !== start.engineId) return;
    const row = (yield* resources.rows(start.engineId)).get(
      DockerResources.dockerRowKey("container", start.id),
    );
    if (row === undefined || !row.startChecked) return;
    const docker = yield* connectionFor(status);
    const inspect = yield* docker.send(
      "inspect container",
      "GET",
      INSPECT_PATHS.container(start.id),
    );
    if (inspect.status !== 200) return;
    const json = record(inspect.body);
    const outside = yield* bindViolations(json, row, status.endpoint.socketPath);
    if (outside.length === 0) return;
    yield* docker.send("stop container", "POST", `/containers/${start.id}/stop`);
    const notice: DockerProxyNotice = {
      kind: "stoppedForBind",
      owner: row.owner,
      containerId: start.id,
      containerName: text(json.Name).replace(/^\//, ""),
      sources: outside,
    };
    yield* Effect.logWarning("Stopped a Docker container whose bind mount now leads outside.", {
      containerId: start.id,
      sources: outside.length,
    });
    yield* PubSub.publish(notices, notice);
    if (row.owner.kind === "thread") {
      yield* approvals.notice(
        row.owner.threadId,
        `Stopped container ${notice.containerName}: it mounts ${outside.join(", ")}, which now leads outside what it may mount.`,
      );
    }
  });

  yield* inventory.startsToCheck.pipe(
    Stream.runForEach((start) =>
      recheckStart(start).pipe(
        Effect.catchCause((cause) => Effect.logWarning("Could not recheck a Docker start.", cause)),
      ),
    ),
    Effect.forkScoped,
  );

  // Docker can restart a `start_checked` container on its own, so the watcher runs while any
  // row has it, and stops with nothing else holding it once none does.
  const checking = yield* Effect.gen(function* () {
    const changes = yield* resources.subscribeChanges;
    let hold: Scope.Closeable | null = null;
    for (;;) {
      const needed = yield* resources.anyStartChecked.pipe(
        Effect.orElseSucceed(() => hold !== null),
      );
      if (needed && hold === null) {
        hold = yield* Scope.make();
        yield* inventory.acquire.pipe(Scope.provide(hold));
      } else if (!needed && hold !== null) {
        yield* Scope.close(hold, Exit.void);
        hold = null;
      }
      yield* PubSub.takeAll(changes);
    }
  }).pipe(Effect.scoped, Effect.forkScoped);
  void checking;

  return DockerProxy.of({
    hold,
    release: releaseHolder,
    unbind,
    socketPath,
    boundSocket: (threadId) => bound.get(threadId)?.socketPath ?? null,
    notices: Stream.fromPubSub(notices),
  });
});

export const layer = Layer.effect(DockerProxy, make);

/** Every agent and terminal of a thread gets its id, and its socket while Docker is on. */
export const layerAgentThreadEnvironment = Layer.effect(
  AgentThreadEnvironment.AgentThreadEnvironment,
  Effect.gen(function* () {
    const proxy = yield* DockerProxy;
    return AgentThreadEnvironment.AgentThreadEnvironment.of({
      hold: Effect.fn("AgentThreadEnvironment.hold")(function* (threadId, holder) {
        const binding = yield* proxy.hold(threadId, holder);
        return { [PortScanner.AGENT_THREAD_ENV]: threadId, ...binding?.environment };
      }),
      release: proxy.release,
    });
  }),
);
