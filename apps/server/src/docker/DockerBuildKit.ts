// oxlint-disable effecttsgo/node-builtin-import, effecttsgo/global-date, effecttsgo/global-timers -- the BuildKit relay runs in Node's HTTP/2 callbacks, outside the Effect runtime.
import * as NodeCrypto from "node:crypto";
import * as NodeHttp2 from "node:http2";
import type * as NodeNet from "node:net";
import type * as NodeStream from "node:stream";

import { DOCKER_APPROVAL_WAITING } from "./DockerApprovals.ts";

/**
 * BuildKit's `/grpc` as Noli relays it: both hops terminated as HTTP/2, every call read, a fixed
 * set of methods allowed and `Solve` checked before the daemon sees it. Gateway calls, `Status`
 * and sessions are bound to their `Solve` by thread; a held `Solve` holds them too.
 */

const CONTROL = "/moby.buildkit.v1.Control/";
const GATEWAY = "/moby.buildkit.v1.frontend.LLBBridge/";
const SOLVE = `${CONTROL}Solve`;
const STATUS = `${CONTROL}Status`;
const SESSION = `${CONTROL}Session`;
const PING = `${GATEWAY}Ping`;
const RETURN = `${GATEWAY}Return`;
const PASSED = new Set([
  `${CONTROL}Info`,
  `${CONTROL}ListWorkers`,
  "/opentelemetry.proto.collector.trace.v1.TraceService/Export",
]);
const HISTORY =
  "Noli: build history covers every build on this engine, so it isn't available through this socket.";
const REFUSALS: Readonly<Record<string, string>> = {
  [`${CONTROL}DiskUsage`]:
    "Noli: this thread may not read the build cache (docker buildx du is refused here).",
  [`${CONTROL}Prune`]:
    "Noli: pruning the build cache isn't available through this socket; the docker_cleanup tool removes what this thread made.",
  [`${CONTROL}ListenBuildHistory`]: HISTORY,
  [`${CONTROL}UpdateBuildHistory`]: HISTORY,
};
const CONTENT =
  "Noli: BuildKit's content store holds every build's blobs, so it isn't readable through this socket.";

/** A gateway call or `Status` waits this long for its `Solve`; a session for a build naming it. */
export const BUILDKIT_BIND_WAIT_MS = 30_000;
/** Decided builds remembered so late calls for them are refused at once. */
const SETTLED_BUILDS_KEPT = 1024;
/** BuildKit's own receive limit. */
const MESSAGE_MAX_BYTES = 16 * 1024 * 1024;
const CLIENT_EXPORTERS = new Set(["local", "tar", "docker", "oci"]);
const CACHE_EXPORTERS = new Set(["inline", "local"]);
/** Go's `strconv.ParseBool` false values; anything else BuildKit reads as true or rejects. */
const GO_FALSE = new Set(["0", "f", "F", "false", "FALSE", "False"]);
const HOP_HEADERS = new Set([
  "connection",
  "keep-alive",
  "transfer-encoding",
  "upgrade",
  "http2-settings",
]);
const GRPC = "application/grpc";
const { NGHTTP2_CANCEL, NGHTTP2_INTERNAL_ERROR, NGHTTP2_FLAG_END_STREAM } = NodeHttp2.constants;

interface ProtoField {
  readonly field: number;
  readonly value: Buffer | number;
}

function readVarint(buf: Buffer, offset: number): readonly [number, number] {
  let value = 0;
  let scale = 1;
  let at = offset;
  for (;;) {
    const byte = buf[at];
    if (byte === undefined || scale > 2 ** 63) throw new Error("bad protobuf varint");
    at += 1;
    value += (byte & 0x7f) * scale;
    if ((byte & 0x80) === 0) return [value, at];
    scale *= 128;
  }
}

function protoFields(buf: Buffer): ReadonlyArray<ProtoField> {
  const fields: Array<ProtoField> = [];
  let at = 0;
  while (at < buf.length) {
    const [tag, afterTag] = readVarint(buf, at);
    const field = Math.floor(tag / 8);
    at = afterTag;
    switch (tag % 8) {
      case 0: {
        const [value, next] = readVarint(buf, at);
        fields.push({ field, value });
        at = next;
        break;
      }
      case 1:
        at += 8;
        break;
      case 2: {
        const [length, next] = readVarint(buf, at);
        if (next + length > buf.length) throw new Error("bad protobuf length");
        fields.push({ field, value: buf.subarray(next, next + length) });
        at = next + length;
        break;
      }
      case 5:
        at += 4;
        break;
      default:
        throw new Error("unsupported protobuf wire type");
    }
  }
  if (at !== buf.length) throw new Error("truncated protobuf");
  return fields;
}

const bytesOf = (fields: ReadonlyArray<ProtoField>, field: number) =>
  fields.flatMap((item) =>
    item.field === field && Buffer.isBuffer(item.value) ? [item.value] : [],
  );
const stringOf = (fields: ReadonlyArray<ProtoField>, field: number) =>
  bytesOf(fields, field).at(-1)?.toString("utf8") ?? "";
const boolOf = (fields: ReadonlyArray<ProtoField>, field: number) =>
  fields.some((item) => item.field === field && item.value === 1);

function mapOf(entries: ReadonlyArray<Buffer>): Record<string, string> {
  const out: Record<string, string> = {};
  for (const entry of entries) {
    const fields = protoFields(entry);
    out[stringOf(fields, 1)] = stringOf(fields, 2);
  }
  return out;
}

function varint(value: number): Buffer {
  const bytes: Array<number> = [];
  let rest = value;
  while (rest > 127) {
    bytes.push((rest % 128) | 128);
    rest = Math.floor(rest / 128);
  }
  bytes.push(rest);
  return Buffer.from(bytes);
}
const lengthField = (field: number, data: Buffer) =>
  Buffer.concat([varint(field * 8 + 2), varint(data.length), data]);
const stringField = (field: number, value: string) => lengthField(field, Buffer.from(value));
const mapEntry = (field: number, key: string, value: string) =>
  lengthField(field, Buffer.concat([stringField(1, key), stringField(2, value)]));

/** gRPC's length-prefixed message, uncompressed. */
export const grpcFrame = (message: Buffer) => {
  const head = Buffer.alloc(5);
  head.writeUInt32BE(message.length, 1);
  return Buffer.concat([head, message]);
};

/** The one message of a unary body; null when compressed or cut short. */
function grpcMessage(body: Buffer): Buffer | null {
  if (body.length < 5 || body[0] !== 0) return null;
  const length = body.readUInt32BE(1);
  return body.length === 5 + length ? body.subarray(5) : null;
}

export interface BuildKitExporter {
  readonly type: string;
  readonly attrs: Readonly<Record<string, string>>;
}

export interface BuildKitSolve {
  readonly ref: string;
  readonly session: string;
  readonly internal: boolean;
  /** `ExporterDeprecated` and `Exporters`; buildx sends both with the same content. */
  readonly exporters: ReadonlyArray<BuildKitExporter>;
  readonly frontendAttrs: Readonly<Record<string, string>>;
  readonly cacheExports: ReadonlyArray<BuildKitExporter>;
  /** The older single registry cache export. */
  readonly cacheExportRef: string;
  readonly entitlements: ReadonlyArray<string>;
  /** The client's session would name the exporters, out of Noli's sight. */
  readonly sessionExporter: boolean;
  /**
   * What the build runs, hashed: its LLB `Definition`, `Frontend`, `FrontendInputs` and
   * `SourcePolicy`, as sent (an LLB definition names its sessions, so it never repeats).
   */
  readonly program: string;
}

const exporterOf = (entry: Buffer): BuildKitExporter => {
  const fields = protoFields(entry);
  return { type: stringOf(fields, 1), attrs: mapOf(bytesOf(fields, 2)) };
};

export function decodeSolveRequest(message: Buffer): BuildKitSolve {
  const fields = protoFields(message);
  const deprecated = stringOf(fields, 3);
  const cache = protoFields(bytesOf(fields, 8).at(-1) ?? Buffer.alloc(0));
  return {
    ref: stringOf(fields, 1),
    session: stringOf(fields, 5),
    internal: boolOf(fields, 11),
    exporters: [
      ...(deprecated === "" ? [] : [{ type: deprecated, attrs: mapOf(bytesOf(fields, 4)) }]),
      ...bytesOf(fields, 13).map(exporterOf),
    ],
    frontendAttrs: mapOf(bytesOf(fields, 7)),
    cacheExports: bytesOf(cache, 4).map(exporterOf),
    cacheExportRef: stringOf(cache, 1),
    entitlements: bytesOf(fields, 9).map((value) => value.toString("utf8")),
    sessionExporter: boolOf(fields, 14),
    program: NodeCrypto.createHash("sha256")
      .update(
        JSON.stringify([
          bytesOf(fields, 2).map((value) => value.toString("base64")),
          stringOf(fields, 6),
          // A map: its entries arrive in no fixed order.
          bytesOf(fields, 10)
            .map((value) => value.toString("base64"))
            .toSorted(),
          bytesOf(fields, 12).map((value) => value.toString("base64")),
        ]),
      )
      .digest("hex"),
  };
}

/** The sessions a `Solve` uses: its own and any shared one (`local-sessionid:<name>`). */
export const solveSessions = (solve: BuildKitSolve): ReadonlyArray<string> => [
  ...new Set(
    [
      solve.session,
      ...Object.entries(solve.frontendAttrs)
        .filter(([key]) => key.startsWith("local-sessionid:"))
        .map(([, value]) => value),
    ].filter((id) => id !== ""),
  ),
];

/**
 * What makes a later Solve "the same build" for a late Allow once: everything but its ref and the
 * session IDs, which every client run picks anew.
 */
export function solveIdentity(solve: BuildKitSolve): string {
  const sessions = solveSessions(solve);
  // Protobuf maps arrive in no fixed order.
  const sorted = (attrs: Readonly<Record<string, string>>) =>
    Object.entries(attrs)
      .filter(([key]) => !key.startsWith("local-sessionid:"))
      .map(([key, value]) => [key, sessions.reduce((text, id) => text.replaceAll(id, ""), value)])
      .toSorted(([a], [b]) => (a! < b! ? -1 : a! > b! ? 1 : 0));
  const exporters = (list: ReadonlyArray<BuildKitExporter>) =>
    list.map((exporter) => [exporter.type, sorted(exporter.attrs)]);
  return JSON.stringify([
    solve.program,
    sorted(solve.frontendAttrs),
    exporters(solve.exporters),
    exporters(solve.cacheExports),
    solve.cacheExportRef,
    [...solve.entitlements].toSorted(),
  ]);
}

/** The names the daemon's image exporter would put on the image (comma-joined in `name`). */
export const solveImageNames = (solve: BuildKitSolve): ReadonlyArray<string> => [
  ...new Set(
    solve.exporters
      .filter((exporter) => exporter.type === "moby")
      .flatMap((exporter) => (exporter.attrs.name ?? "").split(","))
      .map((name) => name.trim())
      .filter((name) => name !== ""),
  ),
];

export const solveHasImageExporter = (solve: BuildKitSolve) =>
  solve.exporters.some((exporter) => exporter.type === "moby");

const goTrue = (value: string | undefined) => value !== undefined && !GO_FALSE.has(value);

/**
 * Where a build's results may go: the daemon's image store without a push, the client's own
 * outputs, and caches kept inline or on the client. Null when allowed, else the refusal.
 */
export function solveOutputRefusal(solve: BuildKitSolve): string | null {
  if (solve.sessionExporter) {
    return "Noli: a build whose exporters come from the client's session isn't available through this socket.";
  }
  for (const exporter of solve.exporters) {
    if (exporter.type === "moby") {
      if (goTrue(exporter.attrs.push) || goTrue(exporter.attrs["push-by-digest"])) {
        return "Noli: pushing images isn't available through this socket; build here and push from your own shell.";
      }
    } else if (!CLIENT_EXPORTERS.has(exporter.type)) {
      return `Noli: the ${exporter.type} build output isn't available through this socket.`;
    }
  }
  if (solve.cacheExportRef !== "") {
    return "Noli: exporting the build cache to a registry isn't available through this socket.";
  }
  for (const cache of solve.cacheExports) {
    if (!CACHE_EXPORTERS.has(cache.type)) {
      return `Noli: exporting the build cache to ${cache.type} isn't available through this socket; use inline or local.`;
    }
  }
  return null;
}

function withoutNameAttr(entries: ReadonlyArray<Buffer>, field: number) {
  return entries.flatMap((entry) =>
    stringOf(protoFields(entry), 1) === "name" ? [] : [lengthField(field, entry)],
  );
}

/**
 * The `Solve` re-encoded without the image exporter's `name`, so Noli applies the names itself
 * with the tag rule once the build ends. Every other field is copied as it came.
 */
export function solveWithoutImageNames(message: Buffer): Buffer {
  const fields = protoFields(message);
  const deprecatedIsImage = stringOf(fields, 3) === "moby";
  const parts: Array<Buffer> = [];
  let at = 0;
  while (at < message.length) {
    const start = at;
    const [tag, afterTag] = readVarint(message, at);
    at = afterTag;
    const wire = tag % 8;
    let value: Buffer | null = null;
    if (wire === 0) at = readVarint(message, at)[1];
    else if (wire === 1) at += 8;
    else if (wire === 5) at += 4;
    else {
      const [length, next] = readVarint(message, at);
      value = message.subarray(next, next + length);
      at = next + length;
    }
    const field = Math.floor(tag / 8);
    if (value !== null && field === 4 && deprecatedIsImage) {
      if (stringOf(protoFields(value), 1) === "name") continue;
    } else if (value !== null && field === 13) {
      const exporter = protoFields(value);
      if (stringOf(exporter, 1) === "moby") {
        parts.push(
          lengthField(
            13,
            Buffer.concat([stringField(1, "moby"), ...withoutNameAttr(bytesOf(exporter, 2), 2)]),
          ),
        );
        continue;
      }
    }
    parts.push(message.subarray(start, at));
  }
  return Buffer.concat(parts);
}

export const decodeSolveResponse = (message: Buffer): Readonly<Record<string, string>> =>
  mapOf(bytesOf(protoFields(message), 1));

type BuildState = "held" | "passed" | "refused" | "ended";

/** What a call bound to a build learns: its state, or that it isn't the thread's. */
export type BuildKitBuildView =
  | { readonly state: "unseen" | "foreign" }
  | { readonly state: BuildState; readonly message: string };

interface Build {
  readonly threadId: string;
  state: BuildState;
  message: string;
  readonly sessions: ReadonlyArray<string>;
}

interface SessionClaim {
  readonly threadId: string;
  /** A build that passed named it: it stays open for as long as the client keeps it. */
  named: boolean;
  /** Held or running builds that name it. */
  readonly builds: Set<string>;
  readonly open: Map<() => void, ReturnType<typeof setTimeout>>;
}

export interface BuildKitPong {
  readonly headers: NodeHttp2.OutgoingHttpHeaders;
  readonly data: Buffer;
}

/**
 * Every build ref and session ID seen on this server's thread sockets. BuildKit refuses a reused
 * ref daemon-wide, so the first thread to name a ref or session ID owns it.
 */
export class BuildKitState {
  private readonly builds = new Map<string, Build>();
  private readonly sessions = new Map<string, SessionClaim>();
  private readonly waiters = new Map<string, Set<() => void>>();
  /** The daemon's last `Pong`: it lists only its frontends, LLB caps and workers. */
  pong: BuildKitPong | null = null;

  view(threadId: string, ref: string): BuildKitBuildView {
    const build = this.builds.get(ref);
    if (build === undefined) return { state: "unseen" };
    if (build.threadId !== threadId) return { state: "foreign" };
    return { state: build.state, message: build.message };
  }

  /**
   * Waits until `done` accepts the build's view. An unseen build gives up after `timeoutMs`; once
   * its `Solve` is seen it waits with it, however long that is held.
   */
  async wait(
    threadId: string,
    ref: string,
    timeoutMs: number,
    signal: AbortSignal,
    done: (view: BuildKitBuildView) => boolean,
  ): Promise<BuildKitBuildView> {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      const view = this.view(threadId, ref);
      if (done(view) || view.state === "foreign" || signal.aborted) return view;
      const remaining = view.state === "unseen" ? deadline - Date.now() : Number.POSITIVE_INFINITY;
      if (remaining <= 0) return view;
      await new Promise<void>((resolve) => {
        const set = this.waiters.get(ref) ?? new Set();
        this.waiters.set(ref, set);
        const wake = () => {
          clearTimeout(timer);
          signal.removeEventListener("abort", wake);
          set.delete(wake);
          if (set.size === 0 && this.waiters.get(ref) === set) this.waiters.delete(ref);
          resolve();
        };
        const timer = Number.isFinite(remaining) ? setTimeout(wake, remaining) : undefined;
        signal.addEventListener("abort", wake, { once: true });
        set.add(wake);
      });
    }
  }

  private notify(ref: string) {
    for (const wake of this.waiters.get(ref) ?? []) wake();
  }

  /** A `Solve` arrives: held until decided. The refusal, or null. */
  begin(threadId: string, ref: string, sessions: ReadonlyArray<string>): string | null {
    if (ref === "") return "Noli: a build needs its ref.";
    if (this.builds.has(ref)) return "Noli: that build ref was already used.";
    for (const id of sessions) {
      const claim = this.sessions.get(id);
      if (claim !== undefined && claim.threadId !== threadId) {
        return "Noli: this build names a BuildKit session from another thread's Docker socket.";
      }
    }
    for (const id of sessions) this.claim(threadId, id).builds.add(ref);
    this.builds.set(ref, { threadId, state: "held", message: "", sessions });
    this.notify(ref);
    return null;
  }

  pass(ref: string) {
    const build = this.builds.get(ref);
    if (build?.state !== "held") return;
    build.state = "passed";
    for (const id of build.sessions) {
      const claim = this.sessions.get(id);
      if (claim !== undefined) claim.named = true;
    }
    this.notify(ref);
  }

  refuse(ref: string, message: string) {
    this.settle(ref, "refused", message);
  }

  end(ref: string) {
    this.settle(ref, "ended", "");
  }

  private settle(ref: string, state: "refused" | "ended", message: string) {
    const build = this.builds.get(ref);
    if (build === undefined || build.state === "refused" || build.state === "ended") return;
    build.state = state;
    build.message = message;
    for (const id of build.sessions) {
      const claim = this.sessions.get(id);
      claim?.builds.delete(ref);
      if (claim !== undefined) this.drop(id, claim);
    }
    // Most recently settled last, so the oldest go first.
    this.builds.delete(ref);
    this.builds.set(ref, build);
    let settled = 0;
    for (const entry of this.builds.values()) {
      if (entry.state === "refused" || entry.state === "ended") settled += 1;
    }
    for (const [key, entry] of this.builds) {
      if (settled <= SETTLED_BUILDS_KEPT) break;
      if (entry.state === "held" || entry.state === "passed") continue;
      this.builds.delete(key);
      settled -= 1;
    }
    this.notify(ref);
  }

  private claim(threadId: string, id: string): SessionClaim {
    const existing = this.sessions.get(id);
    if (existing !== undefined) return existing;
    const claim: SessionClaim = { threadId, named: false, builds: new Set(), open: new Map() };
    this.sessions.set(id, claim);
    return claim;
  }

  private drop(id: string, claim: SessionClaim) {
    if (claim.open.size === 0 && claim.builds.size === 0) this.sessions.delete(id);
  }

  /**
   * A session opens (`/session` or `Control.Session`). It serves only what its client offers, so
   * it opens freely, and `close` ends it unless a passed or held build names it within 30 s.
   */
  openSession(threadId: string, id: string, close: () => void): string | null {
    const existing = this.sessions.get(id);
    if (existing !== undefined && existing.threadId !== threadId) {
      return "Noli: that BuildKit session belongs to another thread's Docker socket.";
    }
    const claim = this.claim(threadId, id);
    const timer = setTimeout(() => {
      if (!claim.named && claim.builds.size === 0) close();
    }, BUILDKIT_BIND_WAIT_MS);
    timer.unref?.();
    claim.open.set(close, timer);
    return null;
  }

  closeSession(id: string, close: () => void) {
    const claim = this.sessions.get(id);
    if (claim === undefined) return;
    clearTimeout(claim.open.get(close));
    claim.open.delete(close);
    this.drop(id, claim);
  }
}

export type SolveDecision =
  | { readonly kind: "refuse"; readonly message: string }
  | {
      readonly kind: "pass";
      /** The request as the daemon should get it. */
      readonly message: Buffer;
      /** Once the daemon built it: a refusal, or entries added to its `ExporterResponse`. */
      readonly finish: (
        exporterResponse: Readonly<Record<string, string>>,
      ) => Promise<
        | { readonly kind: "refuse"; readonly message: string }
        | { readonly kind: "pass"; readonly add: Readonly<Record<string, string>> }
      >;
    };

export interface GrpcRelayOptions {
  readonly threadId: string;
  readonly state: BuildKitState;
  /**
   * Decides a `Solve`. While it runs the build is held, and so are the calls bound to it. The
   * signal aborts when the client stops waiting.
   */
  readonly checkSolve: (
    solve: BuildKitSolve,
    message: Buffer,
    signal: AbortSignal,
  ) => Promise<SolveDecision>;
}

const noop = () => undefined;

/** Node joins repeated fields with ", "; gRPC metadata keeps each (`followpaths`). */
type CallHeaders = Record<string, string | Array<string>>;

function headersFromRaw(raw: ReadonlyArray<string>, pseudo: (name: string) => boolean) {
  const out: CallHeaders = {};
  for (let index = 0; index + 1 < raw.length; index += 2) {
    const name = raw[index]!.toLowerCase();
    const value = raw[index + 1]!;
    if (HOP_HEADERS.has(name) || (name.startsWith(":") && !pseudo(name))) continue;
    const existing = out[name];
    out[name] = existing === undefined || name.startsWith(":") ? value : [existing, value].flat();
  }
  return out;
}
const requestHeaders = (raw: ReadonlyArray<string>) => headersFromRaw(raw, () => true);
const responseHeaders = (headers: NodeHttp2.IncomingHttpHeaders, raw?: ReadonlyArray<string>) =>
  raw === undefined
    ? Object.fromEntries(
        Object.entries(headers).filter(([name]) => name === ":status" || !name.startsWith(":")),
      )
    : headersFromRaw(raw, (name) => name === ":status");
const trailerHeaders = (headers: NodeHttp2.IncomingHttpHeaders) =>
  Object.fromEntries(Object.entries(headers).filter(([name]) => !name.startsWith(":")));

const firstValue = (value: string | ReadonlyArray<string> | undefined) =>
  (typeof value === "string" ? value : value?.[0]) ?? "";

/** A gRPC error the CLI prints as it is: code 7 (PermissionDenied) and the message. */
function refuseCall(stream: NodeHttp2.ServerHttp2Stream, message: string) {
  if (stream.closed || stream.destroyed) return;
  if (stream.headersSent) {
    stream.close(NGHTTP2_CANCEL);
    return;
  }
  stream.respond(
    {
      ":status": 200,
      "content-type": GRPC,
      "grpc-status": "7",
      "grpc-message": encodeURIComponent(message),
    },
    { endStream: true },
  );
  stream.resume();
}

/** Ends a call with nothing to say: a refused build's `Status`, so its `Solve`'s message wins. */
function endCall(stream: NodeHttp2.ServerHttp2Stream) {
  if (stream.closed || stream.destroyed || stream.headersSent) return;
  stream.respond({ ":status": 200, "content-type": GRPC, "grpc-status": "0" }, { endStream: true });
  stream.resume();
}

function readAll(stream: NodeHttp2.ServerHttp2Stream): Promise<Buffer | null> {
  return new Promise((resolve) => {
    const chunks: Array<Buffer> = [];
    let size = 0;
    const onData = (chunk: Buffer) => {
      size += chunk.length;
      if (size > MESSAGE_MAX_BYTES + 5) {
        stream.off("data", onData);
        resolve(null);
        return;
      }
      chunks.push(chunk);
    };
    stream.on("data", onData);
    stream.once("end", () => resolve(Buffer.concat(chunks)));
    stream.once("close", () => resolve(null));
  });
}

/** Aborts when the client closes the call. */
function closedSignal(stream: NodeHttp2.ServerHttp2Stream): AbortSignal {
  const controller = new AbortController();
  if (stream.closed) controller.abort();
  else stream.once("close", () => controller.abort());
  return controller.signal;
}

interface UnaryReply {
  readonly headers: NodeHttp2.OutgoingHttpHeaders;
  readonly data: Buffer;
  readonly trailers: NodeHttp2.OutgoingHttpHeaders;
  /** Headers and status in one frame, no body. */
  readonly trailersOnly: boolean;
}

const grpcStatusOf = (reply: UnaryReply) =>
  String((reply.trailersOnly ? reply.headers : reply.trailers)["grpc-status"] ?? "");

/** One unary call to the daemon, its answer read whole; null when the call broke off. */
function unary(
  upstream: NodeHttp2.ClientHttp2Session,
  headers: NodeHttp2.OutgoingHttpHeaders,
  body: Buffer,
  signal?: AbortSignal,
): Promise<UnaryReply | null> {
  return new Promise((resolve) => {
    let up: NodeHttp2.ClientHttp2Stream;
    try {
      up = upstream.request(headers);
    } catch {
      resolve(null);
      return;
    }
    up.on("error", noop);
    let head: NodeHttp2.OutgoingHttpHeaders | null = null;
    let trailers: NodeHttp2.OutgoingHttpHeaders = {};
    let trailersOnly = false;
    const chunks: Array<Buffer> = [];
    up.on("response", (received, flags, raw?: ReadonlyArray<string>) => {
      head = responseHeaders(received, raw);
      trailersOnly = (flags & NGHTTP2_FLAG_END_STREAM) !== 0;
    });
    up.on("trailers", (received) => {
      trailers = trailerHeaders(received);
    });
    up.on("data", (chunk: Buffer) => chunks.push(chunk));
    up.on("close", () => {
      resolve(
        head === null || up.rstCode !== NodeHttp2.constants.NGHTTP2_NO_ERROR
          ? null
          : { headers: head, data: Buffer.concat(chunks), trailers, trailersOnly },
      );
    });
    signal?.addEventListener("abort", () => up.close(NGHTTP2_CANCEL), { once: true });
    up.end(body);
  });
}

function reply(stream: NodeHttp2.ServerHttp2Stream, answer: UnaryReply, data = answer.data) {
  if (stream.closed || stream.destroyed) return;
  if (answer.trailersOnly) {
    stream.respond(answer.headers, { endStream: true });
    return;
  }
  stream.respond(answer.headers, { waitForTrailers: true });
  stream.once("wantTrailers", () => stream.sendTrailers(answer.trailers));
  stream.end(data);
}

/** Relays one call as it streams, both ways; `body` when the request was already read. */
function forwardCall(
  upstream: NodeHttp2.ClientHttp2Session,
  stream: NodeHttp2.ServerHttp2Stream,
  headers: NodeHttp2.OutgoingHttpHeaders,
  body: Buffer | null,
) {
  if (stream.closed || stream.destroyed) return;
  let up: NodeHttp2.ClientHttp2Stream;
  try {
    up = upstream.request(headers);
  } catch {
    stream.close(NGHTTP2_INTERNAL_ERROR);
    return;
  }
  up.on("error", noop);
  let trailers: NodeHttp2.OutgoingHttpHeaders = {};
  let ended = false;
  if (body === null) stream.pipe(up);
  else up.end(body);
  up.on("response", (received, flags, raw?: ReadonlyArray<string>) => {
    if (stream.closed || stream.destroyed) return;
    const head = responseHeaders(received, raw);
    if ((flags & NGHTTP2_FLAG_END_STREAM) !== 0) {
      ended = true;
      stream.respond(head, { endStream: true });
      up.resume();
      return;
    }
    // Node may emit DATA before `response`; it waits in the stream until this pipe.
    stream.respond(head, { waitForTrailers: true });
    up.pipe(stream);
  });
  up.on("trailers", (received) => {
    trailers = trailerHeaders(received);
  });
  up.on("end", () => {
    ended = true;
  });
  stream.on("wantTrailers", () => stream.sendTrailers(trailers));
  up.on("close", () => {
    if (!ended && !stream.closed) stream.close(up.rstCode || NGHTTP2_INTERNAL_ERROR);
  });
  stream.on("close", () => {
    if (!up.closed) up.close(NGHTTP2_CANCEL);
  });
}

const randomRef = () => `noli${NodeCrypto.randomBytes(12).toString("hex")}`;

/**
 * Relays one upgraded `/grpc` connection until either side closes it. The CLI is the HTTP/2
 * client of `client`; the daemon serves on `engine`.
 */
export function relayGrpc(
  client: NodeStream.Duplex,
  engine: NodeStream.Duplex,
  options: GrpcRelayOptions,
) {
  const { threadId, state } = options;
  const settings = {
    initialWindowSize: 4 * 1024 * 1024,
    maxFrameSize: 1024 * 1024,
    maxHeaderListSize: 1024 * 1024,
  };
  const upstream = NodeHttp2.connect("http://docker", {
    createConnection: () => engine,
    settings,
    maxSessionMemory: 64,
  });
  upstream.on("error", noop);

  let probing: Promise<BuildKitPong | null> | null = null;
  /** buildx's probe build: an empty internal `Solve` the relay finishes itself with `Return`. */
  const probePong = () => {
    probing ??= (async () => {
      const ref = randomRef();
      const call = (path: string, extra: NodeHttp2.OutgoingHttpHeaders = {}) => ({
        ":method": "POST",
        ":path": path,
        "content-type": GRPC,
        te: "trailers",
        ...extra,
      });
      const bound = { "buildkit-controlapi-buildid": ref };
      const solve = unary(
        upstream,
        call(SOLVE),
        grpcFrame(Buffer.concat([stringField(1, ref), Buffer.from([11 * 8, 1])])),
      );
      const pong = await unary(upstream, call(PING, bound), grpcFrame(Buffer.alloc(0)));
      await unary(upstream, call(RETURN, bound), grpcFrame(Buffer.from([0x0a, 0x00])));
      await solve;
      if (pong !== null && grpcStatusOf(pong) === "0") {
        state.pong = { headers: pong.headers, data: pong.data };
      }
      probing = null;
      return state.pong;
    })();
    return probing;
  };

  const answerPing = (stream: NodeHttp2.ServerHttp2Stream, pong: BuildKitPong) =>
    reply(stream, {
      headers: pong.headers,
      data: pong.data,
      trailers: { "grpc-status": "0" },
      trailersOnly: false,
    });

  const solve = async (stream: NodeHttp2.ServerHttp2Stream, headers: CallHeaders) => {
    const body = await readAll(stream);
    const message = body === null ? null : grpcMessage(body);
    if (message === null) {
      return refuseCall(stream, "Noli: this build request couldn't be read.");
    }
    let request: BuildKitSolve;
    try {
      request = decodeSolveRequest(message);
    } catch {
      return refuseCall(stream, "Noli: this build request couldn't be read.");
    }
    const begun = state.begin(threadId, request.ref, solveSessions(request));
    if (begun !== null) return refuseCall(stream, begun);
    const signal = closedSignal(stream);
    const decision = await options.checkSolve(request, message, signal).catch(
      () =>
        ({
          kind: "refuse",
          message: signal.aborted
            ? DOCKER_APPROVAL_WAITING
            : "Noli: this build couldn't be checked.",
        }) as const,
    );
    if (decision.kind === "refuse" || signal.aborted) {
      state.refuse(
        request.ref,
        decision.kind === "refuse" ? decision.message : DOCKER_APPROVAL_WAITING,
      );
      return decision.kind === "refuse" ? refuseCall(stream, decision.message) : undefined;
    }
    state.pass(request.ref);
    const answer = await unary(upstream, headers, grpcFrame(decision.message), signal);
    state.end(request.ref);
    if (answer === null) {
      if (!stream.closed) stream.close(NGHTTP2_INTERNAL_ERROR);
      return;
    }
    const response = grpcStatusOf(answer) === "0" ? grpcMessage(answer.data) : null;
    if (response === null) return reply(stream, answer);
    let exporterResponse: Readonly<Record<string, string>>;
    try {
      exporterResponse = decodeSolveResponse(response);
    } catch {
      return reply(stream, answer);
    }
    const finished = await decision.finish(exporterResponse).catch(
      () =>
        ({
          kind: "refuse",
          message: "Noli: the build finished, but recording it failed.",
        }) as const,
    );
    if (finished.kind === "refuse") return refuseCall(stream, finished.message);
    const added = Object.entries(finished.add).map(([key, value]) => mapEntry(1, key, value));
    reply(stream, answer, grpcFrame(Buffer.concat([response, ...added])));
  };

  /** `Status` names its build in its body; it waits with a held build and ends with a refused one. */
  const status = async (stream: NodeHttp2.ServerHttp2Stream, headers: CallHeaders) => {
    const body = await readAll(stream);
    const message = body === null ? null : grpcMessage(body);
    let ref = "";
    try {
      ref = message === null ? "" : stringOf(protoFields(message), 1);
    } catch {
      ref = "";
    }
    if (body === null || ref === "")
      return refuseCall(stream, "Noli: that build isn't this thread's.");
    const view = await state.wait(
      threadId,
      ref,
      BUILDKIT_BIND_WAIT_MS,
      closedSignal(stream),
      (seen) => seen.state !== "unseen" && seen.state !== "held",
    );
    if (view.state === "refused") return endCall(stream);
    if (view.state === "passed" || view.state === "ended") {
      return forwardCall(upstream, stream, headers, body);
    }
    refuseCall(stream, "Noli: that build isn't this thread's.");
  };

  /** Gateway calls carry their build in `buildkit-controlapi-buildid` and run only once it passed. */
  const gateway = async (
    stream: NodeHttp2.ServerHttp2Stream,
    headers: CallHeaders,
    path: string,
  ) => {
    const ref = firstValue(headers["buildkit-controlapi-buildid"]);
    if (ref === "") return refuseCall(stream, "Noli: a BuildKit gateway call needs its build.");
    const signal = closedSignal(stream);
    let view = state.view(threadId, ref);
    if (path === PING) {
      // buildx gives Ping 15 s; while the build waits for an answer, Noli answers it.
      if (view.state === "unseen" && state.pong !== null) return answerPing(stream, state.pong);
      view = await state.wait(threadId, ref, BUILDKIT_BIND_WAIT_MS, signal, (seen) => {
        return seen.state !== "unseen";
      });
      if (view.state === "held") {
        const pong = state.pong ?? (await probePong());
        if (pong !== null) return answerPing(stream, pong);
      }
    }
    if (view.state !== "foreign" && !(path === PING && view.state === "unseen")) {
      view = await state.wait(
        threadId,
        ref,
        BUILDKIT_BIND_WAIT_MS,
        signal,
        (seen) => seen.state !== "unseen" && seen.state !== "held",
      );
    }
    if (view.state === "refused") return refuseCall(stream, view.message);
    if (view.state === "ended") return refuseCall(stream, "Noli: that build has finished.");
    if (view.state !== "passed") {
      return refuseCall(stream, "Noli: no build of this thread's matches this gateway call.");
    }
    if (path !== PING) return forwardCall(upstream, stream, headers, null);
    const body = await readAll(stream);
    if (body === null) return;
    const answer = await unary(upstream, headers, body, signal);
    if (answer === null) {
      if (!stream.closed) stream.close(NGHTTP2_INTERNAL_ERROR);
      return;
    }
    if (grpcStatusOf(answer) === "0") state.pong = { headers: answer.headers, data: answer.data };
    reply(stream, answer);
  };

  /** bake and compose share one context session as a `Control.Session` stream. */
  const session = (stream: NodeHttp2.ServerHttp2Stream, headers: CallHeaders) => {
    const id = firstValue(headers["x-docker-expose-session-uuid"]);
    if (id === "") return refuseCall(stream, "Noli: a BuildKit session needs its ID.");
    const close = () => {
      if (!stream.closed) stream.close(NGHTTP2_CANCEL);
    };
    const refusal = state.openSession(threadId, id, close);
    if (refusal !== null) return refuseCall(stream, refusal);
    stream.once("close", () => state.closeSession(id, close));
    forwardCall(upstream, stream, headers, null);
  };

  const route = (
    stream: NodeHttp2.ServerHttp2Stream,
    rawHeaders: ReadonlyArray<string>,
  ): Promise<void> | void => {
    const headers = requestHeaders(rawHeaders);
    const path = firstValue(headers[":path"]);
    if (path === SOLVE) return solve(stream, headers);
    if (path === STATUS) return status(stream, headers);
    if (path === SESSION) return session(stream, headers);
    if (path.startsWith(GATEWAY)) return gateway(stream, headers, path);
    if (PASSED.has(path)) return forwardCall(upstream, stream, headers, null);
    const method = path.split("/").filter(Boolean).join(".");
    refuseCall(
      stream,
      REFUSALS[path] ??
        (path.startsWith("/containerd.services.content.v1.Content/")
          ? CONTENT
          : `Noli: BuildKit's ${method} isn't available through this thread's Docker socket.`),
    );
  };

  return new Promise<void>((resolve) => {
    let finished = false;
    let downstream: NodeHttp2.ServerHttp2Session | null = null;
    // buildx opens and closes two connections per build before any preface; clients also end
    // sessions abruptly. Both are ordinary closes.
    const finish = () => {
      if (finished) return;
      finished = true;
      downstream?.destroy();
      upstream.destroy();
      client.destroy();
      engine.destroy();
      resolve();
    };
    upstream.once("close", finish);
    client.once("close", finish);
    // HTTP/2 never half-closes, and the proxy's sockets are half-open: an end is a client gone.
    client.once("end", finish);
    const server = NodeHttp2.createServer({ settings, maxSessionMemory: 64 });
    server.on("session", (opened) => {
      downstream = opened;
      opened.on("error", noop);
      opened.once("close", finish);
    });
    server.on("stream", (stream, _headers, _flags, rawHeaders) => {
      stream.on("error", noop);
      void Promise.resolve()
        .then(() => route(stream, rawHeaders))
        .catch(() => {
          if (!stream.closed) stream.close(NGHTTP2_INTERNAL_ERROR);
        });
    });
    // Node's HTTP/2 server takes any duplex as a connection; its types name only sockets.
    server.emit("connection", client as unknown as NodeNet.Socket);
  });
}
