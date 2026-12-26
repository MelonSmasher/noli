// oxlint-disable effecttsgo/node-builtin-import -- Docker answers HTTP over a Unix socket or a Windows pipe, which needs node:http; a context name is hashed and discovery joins paths synchronously.
import {
  DOCKER_ENDPOINT_CANDIDATES_MAX,
  DockerEngineId,
  DockerEngineUnavailable,
  DockerRequestError,
  type DockerEndpoint,
  type DockerEngineInfo,
  type DockerEngineProduct,
} from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import type * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import * as NodeCrypto from "node:crypto";
import * as NodeHttp from "node:http";
import * as NodeNet from "node:net";
import * as NodePath from "node:path";

/** The newest API whose shapes Noli reads; an older daemon is spoken to in its own version. */
const DOCKER_CLIENT_API_VERSION = "1.47";
const REQUEST_TIMEOUT_MS = 30_000;
const PIPE_PROBE_TIMEOUT_MS = 2_000;
/**
 * Bodies are parsed on the event loop, at about 4 ms per MiB. A heavy daemon's largest (disk use,
 * ~1,000 resources) is 1.5 MiB; past this one (~3,000 containers) the engine shows unavailable.
 */
const MAX_RESPONSE_BYTES = 8 * 1024 * 1024;

/** One line of `/events`. Only container events carry labels in `Actor.Attributes`. */
export interface DockerEvent {
  readonly type: string;
  readonly action: string;
  readonly actorId: string;
  readonly attributes: Readonly<Record<string, string>>;
}

export interface DockerConnection {
  readonly endpoint: DockerEndpoint;
  readonly info: DockerEngineInfo;
  /** The engine machine's CPUs and memory from `/info` (the VM's under Docker Desktop and the like). */
  readonly machine: { readonly cpus: number; readonly memoryBytes: number };
  /** `/info` lists the rootless security option. */
  readonly rootless: boolean;
  /** `/info` says it runs Windows containers. */
  readonly windowsContainers: boolean;
  /** A JSON read; a status of 300 or more fails with `DockerRequestError`. */
  readonly get: (
    operation: string,
    path: string,
  ) => Effect.Effect<unknown, DockerEngineUnavailable | DockerRequestError>;
  /**
   * Any call with an optional JSON body, answering Docker's status and JSON (null when the body
   * is empty or not JSON) whatever the status.
   */
  readonly send: (
    operation: string,
    method: string,
    path: string,
    body?: unknown,
  ) => Effect.Effect<{ readonly status: number; readonly body: unknown }, DockerEngineUnavailable>;
  /**
   * Any call with a raw body (`images/load`), or a HEAD, answering Docker's status, headers and
   * body bytes.
   */
  readonly call: (
    operation: string,
    method: string,
    path: string,
    body?: { readonly bytes: Uint8Array; readonly contentType: string },
  ) => Effect.Effect<
    {
      readonly status: number;
      readonly headers: NodeHttp.IncomingHttpHeaders;
      readonly bytes: Buffer;
    },
    DockerEngineUnavailable
  >;
  /** A GET answering Docker's status and the body's bytes as they came (logs are not JSON). */
  readonly read: (
    operation: string,
    path: string,
  ) => Effect.Effect<{ readonly status: number; readonly bytes: Buffer }, DockerEngineUnavailable>;
  /**
   * A GET whose body streams for as long as the scope (followed logs), opened once the daemon
   * has answered; a status of 300 or more fails with `DockerRequestError`.
   */
  readonly openStream: (
    operation: string,
    path: string,
  ) => Effect.Effect<
    Stream.Stream<Uint8Array, DockerEngineUnavailable>,
    DockerEngineUnavailable | DockerRequestError,
    Scope.Scope
  >;
  /** Opens `/events` and resolves once the daemon has answered, so nothing after it is missed. */
  readonly openEvents: (
    types: ReadonlyArray<string>,
  ) => Effect.Effect<
    Stream.Stream<DockerEvent, DockerEngineUnavailable>,
    DockerEngineUnavailable | DockerRequestError,
    Scope.Scope
  >;
}

export interface DockerDiscovery {
  /** Sockets found, in discovery order; the engine setting may name one of them. */
  readonly candidates: ReadonlyArray<DockerEndpoint>;
  readonly selected: DockerEndpoint | null;
}

export class DockerEngine extends Context.Service<
  DockerEngine,
  {
    /** `setting` is the server's `dockerEngine`; empty picks the first socket found. */
    readonly discover: (setting: string) => Effect.Effect<DockerDiscovery>;
    readonly connect: (
      endpoint: DockerEndpoint,
    ) => Effect.Effect<DockerConnection, DockerEngineUnavailable | DockerRequestError>;
  }
>()("noli/docker/DockerEngine") {}

const unixSocketPath = (host: string | undefined): string | null => {
  const match = host === undefined ? null : /^unix:\/\/(\/.+)$/.exec(host.trim());
  return match?.[1] ?? null;
};

/**
 * Where to look, in order: `DOCKER_HOST`, the current context's endpoint, then the sockets that
 * Docker, rootless Docker, Docker Desktop, Colima and OrbStack create. Only Unix sockets count.
 */
export function dockerEndpointCandidates(input: {
  readonly dockerHost: string | undefined;
  readonly contextHost: string | undefined;
  readonly home: string;
  readonly xdgRuntimeDir: string | undefined;
}): ReadonlyArray<DockerEndpoint> {
  const env = unixSocketPath(input.dockerHost);
  const context = unixSocketPath(input.contextHost);
  const known = [
    "/var/run/docker.sock",
    ...(input.xdgRuntimeDir ? [NodePath.join(input.xdgRuntimeDir, "docker.sock")] : []),
    NodePath.join(input.home, ".docker/run/docker.sock"),
    NodePath.join(input.home, ".colima/default/docker.sock"),
    NodePath.join(input.home, ".orbstack/run/docker.sock"),
  ];
  const all: Array<DockerEndpoint> = [
    ...(env === null ? [] : [{ socketPath: env, source: "env" as const }]),
    ...(context === null ? [] : [{ socketPath: context, source: "context" as const }]),
    ...known.map((socketPath) => ({ socketPath, source: "known" as const })),
  ];
  const seen = new Set<string>();
  return all.filter(({ socketPath }) => !seen.has(socketPath) && seen.add(socketPath));
}

const WINDOWS_PIPES = ["docker_engine", "dockerDesktopLinuxEngine", "dockerDesktopWindowsEngine"];

/** This machine's pipe a `npipe:` host names; one on another machine is no local engine. */
export function windowsPipePath(host: string | undefined): string | null {
  const match = /^npipe:(?:\/\/)?[\\/]{2}\.[\\/]pipe[\\/]([^\\/:*?"<>|]+)$/i.exec(
    host?.trim() ?? "",
  );
  return match === null ? null : `\\\\.\\pipe\\${match[1]}`;
}

/** A pipe path reaches other machines too (`\\\\server\\pipe\\…`), and Docker is never a remote route. */
const isLocalPipe = (path: string) => /^\\\\\.\\pipe\\[^\\/]+$/i.test(path);

/** The same places on Windows, where engines listen on named pipes; Docker Desktop has its own. */
export function dockerPipeCandidates(input: {
  readonly dockerHost: string | undefined;
  readonly contextHost: string | undefined;
}): ReadonlyArray<DockerEndpoint> {
  const env = windowsPipePath(input.dockerHost);
  const context = windowsPipePath(input.contextHost);
  const all: Array<DockerEndpoint> = [
    ...(env === null ? [] : [{ socketPath: env, source: "env" as const }]),
    ...(context === null ? [] : [{ socketPath: context, source: "context" as const }]),
    ...WINDOWS_PIPES.map((name) => ({
      socketPath: `\\\\.\\pipe\\${name}`,
      source: "known" as const,
    })),
  ];
  const seen = new Set<string>();
  return all.filter(({ socketPath }) => {
    const name = socketPath.toLowerCase();
    return !seen.has(name) && seen.add(name);
  });
}

/** The setting wins even when its socket is missing, so a chosen engine never silently changes. */
export function selectDockerEndpoint(
  setting: string,
  found: ReadonlyArray<DockerEndpoint>,
): DockerEndpoint | null {
  if (setting !== "") {
    return (
      found.find(({ socketPath }) => socketPath === setting) ?? {
        socketPath: setting,
        source: "setting",
      }
    );
  }
  return found[0] ?? null;
}

/** Docker Desktop is identified on a Mac and on Windows; on Linux it is untested, so unknown. */
export function dockerEngineProduct(
  info: { readonly operatingSystem: string; readonly name: string; readonly osType: string },
  hostPlatform: NodeJS.Platform,
): DockerEngineProduct {
  if (info.operatingSystem === "Docker Desktop") {
    return hostPlatform === "linux" ? "unknown" : "desktop";
  }
  if (info.operatingSystem === "OrbStack") return "orbstack";
  if (info.name === "colima" || info.name.startsWith("colima-")) return "colima";
  return hostPlatform === "linux" && info.osType === "linux" ? "linux" : "unknown";
}

const versionParts = (version: string) => version.split(".").map((part) => Number(part) || 0);
const compareVersions = (left: string, right: string) => {
  const [a = 0, b = 0] = versionParts(left);
  const [c = 0, d = 0] = versionParts(right);
  return a - c || b - d;
};

/** Ours, lowered to the daemon's newest, raised to its oldest. */
export function negotiateApiVersion(daemon: {
  readonly apiVersion: string;
  readonly minApiVersion: string;
}): string {
  if (daemon.apiVersion !== "" && compareVersions(daemon.apiVersion, DOCKER_CLIENT_API_VERSION) < 0)
    return daemon.apiVersion;
  if (
    daemon.minApiVersion !== "" &&
    compareVersions(daemon.minApiVersion, DOCKER_CLIENT_API_VERSION) > 0
  )
    return daemon.minApiVersion;
  return DOCKER_CLIENT_API_VERSION;
}

/**
 * A Node request reports its end through several events (an error, a response's end, a timeout's
 * destroy); the first settles the call and the rest are dropped.
 */
const settleOnce = <A>(resume: (effect: A) => void) => {
  let settled = false;
  return (effect: A) => {
    if (settled) return;
    settled = true;
    resume(effect);
  };
};

const jsonPayload = (value: unknown) => Buffer.from(JSON.stringify(value) ?? "null");
const record = (value: unknown): Record<string, unknown> =>
  typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
const text = (value: unknown): string => (typeof value === "string" ? value : "");

function parseDockerEvent(line: string): DockerEvent | null {
  let value: unknown;
  try {
    value = JSON.parse(line);
  } catch {
    return null;
  }
  const event = record(value);
  const actor = record(event.Actor);
  const attributes: Record<string, string> = {};
  for (const [key, attribute] of Object.entries(record(actor.Attributes))) {
    if (typeof attribute === "string") attributes[key] = attribute;
  }
  const type = text(event.Type);
  const action = text(event.Action);
  const actorId = text(actor.ID);
  return type === "" || action === "" ? null : { type, action, actorId, attributes };
}

const make = Effect.gen(function* () {
  const fileSystem = yield* FileSystem.FileSystem;
  // Reused for every short request; idle sockets close after the timeout, so none stay at rest.
  const agent = yield* Effect.acquireRelease(
    Effect.sync(() => new NodeHttp.Agent({ keepAlive: true, maxSockets: 4, timeout: 10_000 })),
    (agent) => Effect.sync(() => agent.destroy()),
  );

  const readJsonFile = (path: string) =>
    fileSystem.readFileString(path).pipe(
      Effect.map((raw): unknown => JSON.parse(raw)),
      Effect.orElseSucceed((): unknown => null),
    );

  const isSocket = (path: string) =>
    fileSystem.stat(path).pipe(
      Effect.map((info) => info.type === "Socket"),
      Effect.orElseSucceed(() => false),
    );

  /** Something listens on the pipe, even if it lets this user no further. */
  const isPipe = (path: string) =>
    Effect.callback<boolean>((resume) => {
      const probe = NodeNet.connect({ path, timeout: PIPE_PROBE_TIMEOUT_MS });
      const settle = (present: boolean) => {
        probe.destroy();
        resume(Effect.succeed(present));
      };
      probe.once("connect", () => settle(true));
      probe.once("timeout", () => settle(true));
      probe.once("error", (error: NodeJS.ErrnoException) => settle(error.code !== "ENOENT"));
      return Effect.sync(() => probe.destroy());
    });

  /** The current context's Docker endpoint, as the CLI resolves it. */
  const contextHost = Effect.fnUntraced(function* (env: NodeJS.ProcessEnv, home: string) {
    const configDir = env.DOCKER_CONFIG?.trim() || NodePath.join(home, ".docker");
    const name =
      env.DOCKER_CONTEXT?.trim() ||
      text(record(yield* readJsonFile(NodePath.join(configDir, "config.json"))).currentContext);
    if (name === "" || name === "default") return undefined;
    const digest = NodeCrypto.createHash("sha256").update(name).digest("hex");
    const meta = record(
      yield* readJsonFile(NodePath.join(configDir, "contexts/meta", digest, "meta.json")),
    );
    return text(record(record(meta.Endpoints).docker).Host) || undefined;
  });

  const discover = Effect.fn("DockerEngine.discover")(function* (setting: string) {
    const windows = yield* HostProcess.isWindows;
    const env = yield* HostProcess.Environment;
    const home = yield* HostProcess.HomeDirectory;
    const named = { dockerHost: env.DOCKER_HOST, contextHost: yield* contextHost(env, home) };
    const all = windows
      ? dockerPipeCandidates(named)
      : dockerEndpointCandidates({ ...named, home, xdgRuntimeDir: env.XDG_RUNTIME_DIR });
    const present = yield* Effect.forEach(
      all,
      ({ socketPath }) => (windows ? isPipe(socketPath) : isSocket(socketPath)),
      { concurrency: "unbounded" },
    );
    const candidates = all
      .filter((_, index) => present[index])
      .slice(0, DOCKER_ENDPOINT_CANDIDATES_MAX);
    return { candidates, selected: selectDockerEndpoint(setting, candidates) };
  });

  const request = (socketPath: string, operation: string, path: string) =>
    Effect.callback<unknown, DockerEngineUnavailable | DockerRequestError>((resumeOnce) => {
      const resume = settleOnce(resumeOnce);
      const unreadable = () =>
        resume(Effect.fail(new DockerRequestError({ operation, status: 0 })));
      const outgoing = NodeHttp.request(
        {
          socketPath,
          path,
          method: "GET",
          agent,
          timeout: REQUEST_TIMEOUT_MS,
          headers: { host: "docker" },
        },
        (response) => {
          const status = response.statusCode ?? 0;
          const chunks: Array<Buffer> = [];
          let bytes = 0;
          response.on("data", (chunk: Buffer) => {
            bytes += chunk.length;
            if (bytes > MAX_RESPONSE_BYTES) {
              unreadable();
              outgoing.destroy(new Error("Docker's answer is too large"));
              return;
            }
            chunks.push(chunk);
          });
          response.once("error", unreadable);
          response.once("end", () => {
            if (status >= 300) {
              resume(Effect.fail(new DockerRequestError({ operation, status })));
              return;
            }
            try {
              resume(Effect.succeed(JSON.parse(Buffer.concat(chunks).toString("utf8"))));
            } catch {
              unreadable();
            }
          });
        },
      );
      outgoing.once("timeout", () => outgoing.destroy(new Error("Docker didn't answer in time")));
      outgoing.once("error", () =>
        resume(Effect.fail(new DockerEngineUnavailable({ endpoint: socketPath }))),
      );
      outgoing.end();
      return Effect.sync(() => outgoing.destroy());
    });

  const exchange = (socketPath: string, method: string, path: string, body: unknown) =>
    exchangeBytes(
      socketPath,
      method,
      path,
      body === undefined
        ? undefined
        : { bytes: jsonPayload(body), contentType: "application/json" },
    ).pipe(
      Effect.map(({ status, bytes }) => {
        let parsed: unknown = null;
        try {
          const raw = bytes.toString("utf8");
          parsed = raw === "" ? null : JSON.parse(raw);
        } catch {
          parsed = null;
        }
        return { status, body: parsed };
      }),
    );

  const exchangeBytes = (
    socketPath: string,
    method: string,
    path: string,
    body: { readonly bytes: Uint8Array; readonly contentType: string } | undefined,
  ) =>
    Effect.callback<
      {
        readonly status: number;
        readonly headers: NodeHttp.IncomingHttpHeaders;
        readonly bytes: Buffer;
      },
      DockerEngineUnavailable
    >((resumeOnce) => {
      const resume = settleOnce(resumeOnce);
      const unavailable = () =>
        resume(Effect.fail(new DockerEngineUnavailable({ endpoint: socketPath })));
      const payload = body?.bytes;
      const outgoing = NodeHttp.request(
        {
          socketPath,
          path,
          method,
          agent,
          timeout: REQUEST_TIMEOUT_MS,
          headers: {
            host: "docker",
            ...(body === undefined
              ? {}
              : { "content-type": body.contentType, "content-length": body.bytes.length }),
          },
        },
        (response) => {
          const status = response.statusCode ?? 0;
          const chunks: Array<Buffer> = [];
          let bytes = 0;
          response.on("data", (chunk: Buffer) => {
            bytes += chunk.length;
            if (bytes > MAX_RESPONSE_BYTES) {
              unavailable();
              outgoing.destroy(new Error("Docker's answer is too large"));
              return;
            }
            chunks.push(chunk);
          });
          response.once("error", unavailable);
          response.once("end", () =>
            resume(
              Effect.succeed({ status, headers: response.headers, bytes: Buffer.concat(chunks) }),
            ),
          );
        },
      );
      outgoing.once("timeout", () => outgoing.destroy(new Error("Docker didn't answer in time")));
      outgoing.once("error", unavailable);
      outgoing.end(payload);
      return Effect.sync(() => outgoing.destroy());
    });

  const openStreamAt = (socketPath: string, operation: string, path: string) =>
    Effect.acquireRelease(
      Effect.callback<NodeHttp.IncomingMessage, DockerEngineUnavailable | DockerRequestError>(
        (resume) => {
          // A stream that lives as long as its reader, so it never holds a pooled socket.
          const outgoing = NodeHttp.request(
            { socketPath, path, method: "GET", agent: false, headers: { host: "docker" } },
            (response) => {
              const status = response.statusCode ?? 0;
              if (status >= 300) {
                response.resume();
                outgoing.destroy();
                resume(Effect.fail(new DockerRequestError({ operation, status })));
                return;
              }
              resume(Effect.succeed(response));
            },
          );
          outgoing.once("error", () =>
            resume(Effect.fail(new DockerEngineUnavailable({ endpoint: socketPath }))),
          );
          outgoing.end();
          return Effect.sync(() => outgoing.destroy());
        },
      ),
      (response) => Effect.sync(() => response.destroy()),
    ).pipe(
      Effect.map((response) =>
        Stream.fromAsyncIterable(
          response as AsyncIterable<Uint8Array>,
          () => new DockerEngineUnavailable({ endpoint: socketPath }),
        ),
      ),
    );

  const openEventsAt = (socketPath: string, path: string) =>
    openStreamAt(socketPath, "events", path).pipe(
      Effect.map((bytes) =>
        bytes.pipe(
          Stream.decodeText,
          Stream.splitLines,
          Stream.map(parseDockerEvent),
          Stream.filter((event): event is DockerEvent => event !== null),
        ),
      ),
    );

  const connect = Effect.fn("DockerEngine.connect")(function* (endpoint: DockerEndpoint) {
    const { socketPath } = endpoint;
    if ((yield* HostProcess.isWindows) && !isLocalPipe(socketPath)) {
      return yield* new DockerEngineUnavailable({ endpoint: socketPath });
    }
    const version = record(yield* request(socketPath, "version", "/version"));
    const apiVersion = negotiateApiVersion({
      apiVersion: text(version.ApiVersion),
      minApiVersion: text(version.MinAPIVersion),
    });
    const prefix = `/v${apiVersion}`;
    const info = record(yield* request(socketPath, "info", `${prefix}/info`));
    const id = text(info.ID).trim();
    if (id === "") return yield* new DockerRequestError({ operation: "info", status: 0 });
    const name = text(info.Name);
    const operatingSystem = text(info.OperatingSystem);
    const engine: DockerEngineInfo = {
      id: DockerEngineId.make(id),
      name,
      product: dockerEngineProduct(
        { operatingSystem, name, osType: text(info.OSType) },
        yield* HostProcess.Platform,
      ),
      operatingSystem,
      architecture: text(info.Architecture),
      serverVersion: text(info.ServerVersion) || text(version.Version),
      apiVersion,
    };
    const count = (value: unknown) =>
      typeof value === "number" && Number.isFinite(value) && value > 0 ? Math.floor(value) : 0;
    const connection: DockerConnection = {
      endpoint,
      info: engine,
      machine: { cpus: count(info.NCPU), memoryBytes: count(info.MemTotal) },
      rootless: (Array.isArray(info.SecurityOptions) ? info.SecurityOptions : []).some((option) =>
        text(option).includes("name=rootless"),
      ),
      windowsContainers: text(info.OSType) === "windows",
      get: (operation, path) => request(socketPath, operation, `${prefix}${path}`),
      send: (operation, method, path, body) =>
        exchange(socketPath, method, `${prefix}${path}`, body).pipe(
          Effect.withSpan("DockerEngine.send", { attributes: { operation } }),
        ),
      call: (operation, method, path, body) =>
        exchangeBytes(socketPath, method, `${prefix}${path}`, body).pipe(
          Effect.withSpan("DockerEngine.call", { attributes: { operation } }),
        ),
      read: (operation, path) =>
        exchangeBytes(socketPath, "GET", `${prefix}${path}`, undefined).pipe(
          Effect.withSpan("DockerEngine.read", { attributes: { operation } }),
        ),
      openStream: (operation, path) => openStreamAt(socketPath, operation, `${prefix}${path}`),
      openEvents: (types) =>
        openEventsAt(
          socketPath,
          `${prefix}/events?filters=${encodeURIComponent(JSON.stringify({ type: types }))}`,
        ),
    };
    return connection;
  });

  return DockerEngine.of({ discover, connect });
});

export const layer = Layer.effect(DockerEngine, make);
