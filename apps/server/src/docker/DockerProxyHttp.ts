// oxlint-disable effecttsgo/node-builtin-import -- byte-level HTTP/1.1 over Node sockets; an h2c upgrade hands them to Node's HTTP/2 as duplexes.
import * as NodeNet from "node:net";
import * as NodeStream from "node:stream";

/**
 * Byte-level HTTP/1.1 for the Docker proxy: one client connection, one engine connection, requests
 * answered in order. Docker clients don't pipeline, and a hijacked call (`attach`, `exec/start`)
 * turns both connections into raw byte pipes once Docker answers it.
 */

const HEAD_END = Buffer.from("\r\n\r\n");
const CRLF = Buffer.from("\r\n");
const HEAD_MAX_BYTES = 64 * 1024;
const LINE_MAX_BYTES = 4096;
/** A reader stops taking bytes beyond this until they are consumed. */
const HIGH_WATER_BYTES = 1024 * 1024;
/** A rewritten list is parsed on the event loop, at about 4 ms per MiB (~3,000 containers here). */
const REWRITE_MAX_BYTES = 8 * 1024 * 1024;
/** What a captured response (a create's answer) keeps for the proxy to read. */
const CAPTURE_MAX_BYTES = 1024 * 1024;
const LAST_CHUNK = Buffer.from("0\r\n\r\n");

export type Header = readonly [name: string, value: string];

export interface RequestHead {
  readonly method: string;
  readonly target: string;
  readonly version: string;
  readonly headers: ReadonlyArray<Header>;
}

interface ResponseHead {
  readonly version: string;
  readonly status: number;
  readonly reason: string;
  readonly headers: ReadonlyArray<Header>;
}

export type BodyFraming =
  | { readonly kind: "none" }
  | { readonly kind: "length"; readonly length: number }
  | { readonly kind: "chunked" }
  /** The body runs until the connection closes. */
  | { readonly kind: "close" };

const protocolError = (reason: string) => new Error(`Docker proxy: ${reason}`);

const headerValue = (headers: ReadonlyArray<Header>, name: string): string | undefined => {
  const lower = name.toLowerCase();
  return headers.find(([key]) => key.toLowerCase() === lower)?.[1];
};

export const withoutHeaders = (headers: ReadonlyArray<Header>, names: ReadonlyArray<string>) => {
  const drop = new Set(names.map((name) => name.toLowerCase()));
  return headers.filter(([key]) => !drop.has(key.toLowerCase()));
};

function parseHeaders(lines: ReadonlyArray<string>): ReadonlyArray<Header> {
  const headers: Array<Header> = [];
  for (const line of lines) {
    const colon = line.indexOf(":");
    if (colon <= 0) throw protocolError("malformed header");
    headers.push([line.slice(0, colon).trim(), line.slice(colon + 1).trim()]);
  }
  return headers;
}

function parseRequestHead(raw: Buffer): RequestHead {
  const [start = "", ...lines] = raw.toString("latin1").split("\r\n");
  const [method, target, version] = start.split(" ");
  if (!method || !target || !version?.startsWith("HTTP/1.")) {
    throw protocolError("malformed request line");
  }
  return { method, target, version, headers: parseHeaders(lines) };
}

function parseResponseHead(raw: Buffer): ResponseHead {
  const [start = "", ...lines] = raw.toString("latin1").split("\r\n");
  const match = /^(HTTP\/1\.\d) (\d{3})(?: (.*))?$/.exec(start);
  if (match === null) throw protocolError("malformed status line");
  return {
    version: match[1]!,
    status: Number(match[2]),
    reason: match[3] ?? "",
    headers: parseHeaders(lines),
  };
}

const serializeHeaders = (headers: ReadonlyArray<Header>) =>
  headers.map(([name, value]) => `${name}: ${value}\r\n`).join("");

const serializeRequestHead = (head: RequestHead) =>
  Buffer.from(
    `${head.method} ${head.target} ${head.version}\r\n${serializeHeaders(head.headers)}\r\n`,
    "latin1",
  );

const serializeResponseHead = (head: ResponseHead) =>
  Buffer.from(
    `${head.version} ${head.status} ${head.reason}\r\n${serializeHeaders(head.headers)}\r\n`,
    "latin1",
  );

const isChunked = (headers: ReadonlyArray<Header>) =>
  /chunked/i.test(headerValue(headers, "transfer-encoding") ?? "");

/** Every value of a header, across repeated lines and comma lists. */
const headerValues = (headers: ReadonlyArray<Header>, name: string) =>
  headers
    .filter(([key]) => key.toLowerCase() === name)
    .flatMap(([, value]) => value.split(","))
    .map((value) => value.trim());

/**
 * The request body's framing, or null when its framing headers disagree. A request framed two
 * ways (both headers, repeated lengths, another coding) could be read one way here and another
 * by the daemon on the same connection, so it is refused rather than guessed.
 */
export function requestFraming(head: RequestHead): BodyFraming | null {
  const codings = headerValues(head.headers, "transfer-encoding");
  const lengths = headerValues(head.headers, "content-length");
  if (codings.length > 0) {
    return lengths.length === 0 && codings.length === 1 && codings[0]!.toLowerCase() === "chunked"
      ? { kind: "chunked" }
      : null;
  }
  if (lengths.length === 0) return { kind: "none" };
  if (lengths.length > 1 || !/^\d{1,15}$/.test(lengths[0]!)) return null;
  const length = Number(lengths[0]);
  return length === 0 ? { kind: "none" } : { kind: "length", length };
}

/** The framing header the proxy itself parsed: the only one the daemon sees. */
const framingHeaders = (framing: BodyFraming): ReadonlyArray<Header> =>
  framing.kind === "chunked"
    ? [["Transfer-Encoding", "chunked"]]
    : framing.kind === "length"
      ? [["Content-Length", String(framing.length)]]
      : [];

function responseFraming(method: string, head: ResponseHead): BodyFraming {
  if (method === "HEAD" || head.status === 204 || head.status === 304 || head.status < 200) {
    return { kind: "none" };
  }
  if (isChunked(head.headers)) return { kind: "chunked" };
  const declared = headerValue(head.headers, "content-length");
  if (declared === undefined) return { kind: "close" };
  const length = Number(declared);
  return length === 0 ? { kind: "none" } : { kind: "length", length };
}

export const encodeChunk = (data: Buffer) =>
  Buffer.concat([Buffer.from(`${data.length.toString(16)}\r\n`), data, CRLF]);

/** A Docker-shaped error every client prints: `{"message": "…"}`. */
export function errorResponse(status: number, message: string, close: boolean): Buffer {
  const body = Buffer.from(JSON.stringify({ message }));
  const reason =
    {
      400: "Bad Request",
      403: "Forbidden",
      404: "Not Found",
      413: "Payload Too Large",
      502: "Bad Gateway",
    }[status] ?? "Error";
  return Buffer.concat([
    Buffer.from(
      `HTTP/1.1 ${status} ${reason}\r\nContent-Type: application/json\r\nContent-Length: ${body.length}\r\n${close ? "Connection: close\r\n" : ""}\r\n`,
    ),
    body,
  ]);
}

/** Pulls bytes from a socket on demand, pausing it while unread bytes pile up. */
class SocketReader {
  private buffer: Buffer = Buffer.alloc(0);
  private ended = false;
  private wake: (() => void) | null = null;
  private readonly onData = (chunk: Buffer) => {
    this.buffer = this.buffer.length === 0 ? chunk : Buffer.concat([this.buffer, chunk]);
    if (this.buffer.length > HIGH_WATER_BYTES) this.socket.pause();
    this.notify();
  };
  private readonly onEnd = () => {
    this.ended = true;
    this.notify();
  };

  readonly socket: NodeStream.Duplex;

  constructor(socket: NodeStream.Duplex) {
    this.socket = socket;
    socket.on("data", this.onData);
    socket.on("end", this.onEnd);
    socket.on("close", this.onEnd);
  }

  get atEnd(): boolean {
    return this.ended && this.buffer.length === 0;
  }

  private notify() {
    const wake = this.wake;
    this.wake = null;
    wake?.();
  }

  /** Waits for more bytes; false once the peer has ended and nothing more will come. */
  private async fill(): Promise<boolean> {
    if (this.ended) return false;
    const before = this.buffer.length;
    this.socket.resume();
    await new Promise<void>((resolve) => {
      this.wake = resolve;
    });
    return this.buffer.length > before;
  }

  private take(length: number): Buffer {
    const taken = this.buffer.subarray(0, length);
    this.buffer = this.buffer.subarray(length);
    return taken;
  }

  /** The next head, without its blank line; null when the peer ends between messages. */
  async readHead(): Promise<Buffer | null> {
    for (;;) {
      while (this.buffer.length >= 2 && this.buffer[0] === 13 && this.buffer[1] === 10) {
        this.take(2);
      }
      const end = this.buffer.indexOf(HEAD_END);
      if (end >= 0) {
        const head = this.take(end);
        this.take(HEAD_END.length);
        return head;
      }
      if (this.buffer.length > HEAD_MAX_BYTES) throw protocolError("head too large");
      if (!(await this.fill()) && this.ended) {
        if (this.buffer.length === 0) return null;
        throw protocolError("connection ended inside a head");
      }
    }
  }

  async readLine(): Promise<string> {
    for (;;) {
      const end = this.buffer.indexOf(CRLF);
      if (end >= 0) {
        const line = this.take(end).toString("latin1");
        this.take(CRLF.length);
        return line;
      }
      if (this.buffer.length > LINE_MAX_BYTES) throw protocolError("line too long");
      if (!(await this.fill()) && this.ended) {
        throw protocolError("connection ended inside a line");
      }
    }
  }

  /** Up to `max` bytes, at least one; null at the end. */
  async readSome(max: number): Promise<Buffer | null> {
    while (this.buffer.length === 0) {
      if (!(await this.fill()) && this.ended && this.buffer.length === 0) return null;
    }
    return this.take(Math.min(max, this.buffer.length));
  }

  /** Hands what is buffered to a raw pipe and stops reading. */
  release(): Buffer {
    this.socket.off("data", this.onData);
    this.socket.off("end", this.onEnd);
    this.socket.off("close", this.onEnd);
    const rest = this.buffer;
    this.buffer = Buffer.alloc(0);
    return rest;
  }
}

/** The body's bytes as they arrive, without framing. */
async function* bodyChunks(reader: SocketReader, framing: BodyFraming): AsyncGenerator<Buffer> {
  switch (framing.kind) {
    case "none":
      return;
    case "length": {
      let remaining = framing.length;
      while (remaining > 0) {
        const chunk = await reader.readSome(Math.min(remaining, 64 * 1024));
        if (chunk === null) throw protocolError("body ended early");
        remaining -= chunk.length;
        yield chunk;
      }
      return;
    }
    case "chunked":
      for (;;) {
        const size = Number.parseInt((await reader.readLine()).split(";")[0]!.trim(), 16);
        if (!Number.isSafeInteger(size) || size < 0) throw protocolError("bad chunk");
        if (size === 0) {
          while ((await reader.readLine()) !== "") {
            // Trailers are dropped.
          }
          return;
        }
        let remaining = size;
        while (remaining > 0) {
          const chunk = await reader.readSome(remaining);
          if (chunk === null) throw protocolError("chunk ended early");
          remaining -= chunk.length;
          yield chunk;
        }
        if ((await reader.readLine()) !== "") throw protocolError("bad chunk end");
      }
    case "close":
      for (;;) {
        const chunk = await reader.readSome(64 * 1024);
        if (chunk === null) return;
        yield chunk;
      }
  }
}

async function readWholeBody(
  reader: SocketReader,
  framing: BodyFraming,
  max: number,
): Promise<Buffer | null> {
  const chunks: Array<Buffer> = [];
  let total = 0;
  for await (const chunk of bodyChunks(reader, framing)) {
    total += chunk.length;
    if (total > max) return null;
    chunks.push(chunk);
  }
  return Buffer.concat(chunks);
}

/** Writes with backpressure; rejects once the socket is gone. */
export function writeTo(socket: NodeStream.Duplex, data: Buffer): Promise<void> {
  if (socket.destroyed) return Promise.reject(protocolError("socket closed"));
  // Nothing to say, and to an engine behind a Windows pipe an empty write ends the request.
  if (data.length === 0) return Promise.resolve();
  if (socket.write(data)) return Promise.resolve();
  return new Promise((resolve, reject) => {
    const done = () => {
      socket.off("drain", done);
      socket.off("close", closed);
      resolve();
    };
    const closed = () => {
      socket.off("drain", done);
      socket.off("close", closed);
      reject(protocolError("socket closed"));
    };
    socket.on("drain", done);
    socket.on("close", closed);
  });
}

/**
 * A socket as a duplex that first yields bytes already read from it: Node's HTTP/2 reads a
 * socket's handle directly, so bytes put back with `unshift` would be lost.
 */
function socketDuplex(socket: NodeStream.Duplex, leftover: Buffer): NodeStream.Duplex {
  const duplex = new NodeStream.Duplex({
    allowHalfOpen: true,
    read() {
      socket.resume();
    },
    write(chunk: Buffer, _encoding, callback) {
      if (socket.write(chunk)) callback();
      else socket.once("drain", () => callback());
    },
    final(callback) {
      socket.end();
      callback();
    },
    destroy(error, callback) {
      socket.destroy();
      callback(error);
    },
  });
  if (leftover.length > 0) duplex.push(leftover);
  socket.on("data", (chunk: Buffer) => {
    if (!duplex.push(chunk)) socket.pause();
  });
  socket.on("end", () => duplex.push(null));
  socket.on("close", () => duplex.destroy());
  return duplex;
}

/** Splits a stream into lines, keeping a partial line for the next chunk. */
class LineSplitter {
  private rest = "";
  push(chunk: Buffer): ReadonlyArray<string> {
    const text = this.rest + chunk.toString("utf8");
    const lines = text.split("\n");
    this.rest = lines.pop() ?? "";
    return lines;
  }
  flush(): ReadonlyArray<string> {
    const rest = this.rest;
    this.rest = "";
    return rest.trim() === "" ? [] : [rest];
  }
}

export type ResponseMode =
  /**
   * Passed on as it arrives, headers first. `streaming`: an answer with no natural end (`logs -f`,
   * a live `stats`, `wait`), where a client that half-closes has left.
   */
  | { readonly kind: "pass"; readonly streaming?: boolean }
  /**
   * Read whole and held until `release`, so the proxy records what Docker made before the
   * client can use it (a create's answer: the CLI attaches the moment it has the ID).
   */
  | { readonly kind: "capture" }
  /** A 200 is read whole and rewritten (a list); anything else passes. */
  | { readonly kind: "rewrite"; readonly transform: (body: Buffer) => Buffer }
  /**
   * A 200 is passed on line by line, each through `filter` (null drops it); its end is held
   * until `endLines`, so the proxy can add lines once Docker has finished.
   */
  | {
      readonly kind: "lines";
      readonly filter: (line: string) => string | null;
      /** As for `pass`: `events` without `until`. */
      readonly streaming?: boolean;
    }
  /** A hijacked call: once Docker answers it, both connections become a raw byte pipe. */
  | { readonly kind: "hijack" }
  /**
   * An upgrade the proxy speaks itself (BuildKit's h2c `/grpc`): on Docker's 101 both
   * connections, with any bytes read past their heads, go to `relay` until it settles.
   */
  | {
      readonly kind: "upgrade";
      readonly relay: (client: NodeStream.Duplex, engine: NodeStream.Duplex) => Promise<void>;
    };

/** Whether both connections may become raw bytes once Docker answers. */
export const takesOver = (mode: ResponseMode) => mode.kind === "hijack" || mode.kind === "upgrade";

export type RequestBody =
  | { readonly kind: "none" }
  | { readonly kind: "buffer"; readonly data: Buffer }
  /** The client's own body, streamed in its own framing. */
  | { readonly kind: "stream"; readonly framing: BodyFraming };

interface ForwardResult {
  readonly status: number;
  /** Captured or rewritten bodies, as Docker sent them. */
  readonly body: Buffer | null;
  /** A `lines` response waits for `endLines`. */
  readonly linesOpen: boolean;
  /** The connection was hijacked or closed: no further request follows on it. */
  readonly finished: boolean;
}

interface EngineSide {
  readonly socket: NodeStream.Duplex;
  readonly reader: SocketReader;
}

/** One client connection to a thread's socket and its own connection to the engine. */
export class ProxyConnection {
  readonly client: SocketReader;
  private upstream: EngineSide | null = null;

  readonly clientSocket: NodeNet.Socket;
  private engineSocketPath: string;
  private held: Buffer | null = null;
  /** Reaches the engine for a call that takes the connection over, where `node:net` can't. */
  private readonly dialRaw: ((engineSocketPath: string) => NodeStream.Duplex) | null;

  constructor(
    clientSocket: NodeNet.Socket,
    engineSocketPath: string,
    dialRaw: ((engineSocketPath: string) => NodeStream.Duplex) | null = null,
  ) {
    this.clientSocket = clientSocket;
    this.engineSocketPath = engineSocketPath;
    this.dialRaw = dialRaw;
    clientSocket.on("error", () => clientSocket.destroy());
    this.client = new SocketReader(clientSocket);
  }

  async nextRequest(): Promise<RequestHead | null> {
    const raw = await this.client.readHead();
    return raw === null ? null : parseRequestHead(raw);
  }

  private async engine(mode: ResponseMode): Promise<EngineSide> {
    if (this.dialRaw !== null && takesOver(mode)) {
      this.closeEngine();
      const socket = this.dialRaw(this.engineSocketPath);
      socket.on("error", () => socket.destroy());
      this.upstream = { socket, reader: new SocketReader(socket) };
      return this.upstream;
    }
    if (this.upstream !== null && !this.upstream.reader.atEnd && !this.upstream.socket.destroyed) {
      return this.upstream;
    }
    this.upstream?.socket.destroy();
    const socket = await new Promise<NodeNet.Socket>((resolve, reject) => {
      const connecting = NodeNet.connect({ path: this.engineSocketPath, allowHalfOpen: true });
      connecting.once("connect", () => {
        connecting.off("error", reject);
        resolve(connecting);
      });
      connecting.once("error", reject);
    });
    socket.on("error", () => socket.destroy());
    this.upstream = { socket, reader: new SocketReader(socket) };
    return this.upstream;
  }

  /**
   * The engine the next request was checked against: after a switch, the open engine connection
   * is dropped so the request isn't forwarded to the engine it wasn't checked against.
   */
  useEngine(socketPath: string): void {
    if (socketPath === this.engineSocketPath) return;
    this.closeEngine();
    this.engineSocketPath = socketPath;
  }

  async respond(data: Buffer): Promise<void> {
    await writeTo(this.clientSocket, data);
  }

  /** Reads the request's body whole, or null when it is larger than `max`. */
  readBody(framing: BodyFraming, max: number): Promise<Buffer | null> {
    return readWholeBody(this.client, framing, max);
  }

  async forward(head: RequestHead, body: RequestBody, mode: ResponseMode): Promise<ForwardResult> {
    const engine = await this.engine(mode);
    const headers = [
      ...withoutHeaders(head.headers, ["content-length", "transfer-encoding"]),
      ...(body.kind === "buffer"
        ? ([["Content-Length", String(body.data.length)]] as const)
        : body.kind === "stream"
          ? framingHeaders(body.framing)
          : []),
    ];
    await writeTo(engine.socket, serializeRequestHead({ ...head, headers }));
    const sending = (async () => {
      if (body.kind === "buffer") {
        await writeTo(engine.socket, body.data);
      } else if (body.kind === "stream") {
        for await (const chunk of bodyChunks(this.client, body.framing)) {
          await writeTo(
            engine.socket,
            body.framing.kind === "chunked" ? encodeChunk(chunk) : chunk,
          );
        }
        if (body.framing.kind === "chunked") await writeTo(engine.socket, LAST_CHUNK);
      }
    })();
    // Docker may answer before the body is sent; a failure then must not go unheard.
    sending.catch(() => undefined);
    // A client that leaves mid-answer (a quiet `logs -f`) would otherwise hold the engine's
    // connection until the engine next writes. The server is half-open, so leaving shows as `end`,
    // but so does a client that half-closes after its request: `end` counts only for a streaming
    // call once its answer has begun. A full close counts always; a captured answer is read whole.
    const gone = () => engine.socket.destroy();
    const unwatch = () => {
      this.clientSocket.off("end", gone);
      this.clientSocket.off("close", gone);
    };
    const watching = mode.kind !== "capture";
    const streaming = (mode.kind === "pass" || mode.kind === "lines") && mode.streaming === true;
    const openEnded = () => {
      if (!watching || !streaming) return;
      if (this.clientSocket.readableEnded) gone();
      else this.clientSocket.on("end", gone);
    };
    if (watching) {
      if (this.clientSocket.destroyed) gone();
      this.clientSocket.on("close", gone);
    }
    try {
      const [, result] = await Promise.all([
        sending,
        this.answer(head, engine, mode, unwatch, openEnded),
      ]);
      return result;
    } finally {
      unwatch();
    }
  }

  private async answer(
    request: RequestHead,
    engine: EngineSide,
    mode: ResponseMode,
    /** Stops treating the client's `end` as leaving: a raw pipe's client half-closes for stdin. */
    piping: () => void,
    /** Starts treating the client's `end` as leaving, for an answer with no set length. */
    openEnded: () => void,
  ): Promise<ForwardResult> {
    let head: ResponseHead;
    for (;;) {
      const raw = await engine.reader.readHead();
      if (raw === null) throw protocolError("engine closed the connection");
      head = parseResponseHead(raw);
      if (head.status >= 200 || head.status === 101) break;
      await writeTo(this.clientSocket, serializeResponseHead(head));
    }
    const framing = responseFraming(request.method, head);
    const closes =
      framing.kind === "close" || /close/i.test(headerValue(head.headers, "connection") ?? "");

    if (
      mode.kind === "hijack" &&
      (head.status === 101 || (head.status === 200 && framing.kind === "close"))
    ) {
      piping();
      await writeTo(this.clientSocket, serializeResponseHead(head));
      await this.pipeRaw(engine);
      return { status: head.status, body: null, linesOpen: false, finished: true };
    }

    if (mode.kind === "upgrade" && head.status === 101) {
      piping();
      await writeTo(this.clientSocket, serializeResponseHead(head));
      // The daemon sends its HTTP/2 SETTINGS in the same read as its 101.
      const fromClient = this.client.release();
      const fromEngine = engine.reader.release();
      this.upstream = null;
      await mode.relay(
        socketDuplex(this.clientSocket, fromClient),
        socketDuplex(engine.socket, fromEngine),
      );
      return { status: head.status, body: null, linesOpen: false, finished: true };
    }

    if (framing.kind === "chunked" || framing.kind === "close") openEnded();

    if (mode.kind === "rewrite" && head.status === 200) {
      const whole = await readWholeBody(engine.reader, framing, REWRITE_MAX_BYTES);
      if (whole === null) {
        this.closeEngine();
        await writeTo(
          this.clientSocket,
          errorResponse(
            502,
            "Noli: this list is over 8 MiB, more than the Docker socket filters; ask for fewer resources (filters, or without --all).",
            true,
          ),
        );
        this.clientSocket.end();
        return { status: 502, body: null, linesOpen: false, finished: true };
      }
      const rewritten = mode.transform(whole);
      await writeTo(
        this.clientSocket,
        Buffer.concat([
          serializeResponseHead({
            ...head,
            headers: [
              ...withoutHeaders(head.headers, ["content-length", "transfer-encoding"]),
              ["Content-Length", String(rewritten.length)],
            ],
          }),
          rewritten,
        ]),
      );
      return this.after(closes, { status: 200, body: whole, linesOpen: false });
    }

    if (mode.kind === "lines" && head.status === 200) {
      await writeTo(
        this.clientSocket,
        serializeResponseHead({
          ...head,
          headers: [
            ...withoutHeaders(head.headers, ["content-length", "transfer-encoding"]),
            ["Transfer-Encoding", "chunked"],
          ],
        }),
      );
      const splitter = new LineSplitter();
      const send = async (lines: ReadonlyArray<string>) => {
        const kept = lines.flatMap((line) => {
          const next = mode.filter(line);
          return next === null ? [] : [`${next}\n`];
        });
        if (kept.length > 0)
          await writeTo(this.clientSocket, encodeChunk(Buffer.from(kept.join(""))));
      };
      for await (const chunk of bodyChunks(engine.reader, framing))
        await send(splitter.push(chunk));
      await send(splitter.flush());
      if (closes) this.closeEngine();
      return { status: 200, body: null, linesOpen: true, finished: false };
    }

    if (mode.kind === "capture") {
      const whole = await readWholeBody(engine.reader, framing, CAPTURE_MAX_BYTES);
      if (whole === null) throw protocolError("answer too large");
      this.held = Buffer.concat([
        serializeResponseHead({
          ...head,
          headers: [
            ...withoutHeaders(head.headers, ["content-length", "transfer-encoding"]),
            ["Content-Length", String(whole.length)],
          ],
        }),
        whole,
      ]);
      return this.after(closes, { status: head.status, body: whole, linesOpen: false });
    }

    // Passed on as it arrives: `wait` answers its headers at once and its body when the
    // container exits, and the CLI starts the container only after those headers.
    await writeTo(this.clientSocket, serializeResponseHead(head));
    for await (const chunk of bodyChunks(engine.reader, framing)) {
      await writeTo(this.clientSocket, framing.kind === "chunked" ? encodeChunk(chunk) : chunk);
    }
    if (framing.kind === "chunked") await writeTo(this.clientSocket, LAST_CHUNK);
    if (framing.kind === "close") {
      this.clientSocket.end();
      this.closeEngine();
      return { status: head.status, body: null, linesOpen: false, finished: true };
    }
    return this.after(closes, { status: head.status, body: null, linesOpen: false });
  }

  private after(closes: boolean, result: Omit<ForwardResult, "finished">): ForwardResult {
    if (closes) this.closeEngine();
    return { ...result, finished: false };
  }

  /** Sends a `capture` answer once the proxy has recorded what it made. */
  async release(): Promise<void> {
    const held = this.held;
    this.held = null;
    if (held !== null) await writeTo(this.clientSocket, held);
  }

  /** Ends a held `lines` response, after any lines the proxy adds. */
  async endLines(lines: ReadonlyArray<string>): Promise<void> {
    if (lines.length > 0) {
      await writeTo(
        this.clientSocket,
        encodeChunk(Buffer.from(lines.map((line) => `${line}\n`).join(""))),
      );
    }
    await writeTo(this.clientSocket, LAST_CHUNK);
  }

  private closeEngine() {
    this.upstream?.socket.destroy();
    this.upstream = null;
  }

  /**
   * Both ways as bytes, half-open: the CLI closes its sending side when stdin ends and still reads
   * the output, so each side's end only ends the other's writing.
   */
  private pipeRaw(engine: EngineSide): Promise<void> {
    const fromClient = this.client.release();
    const fromEngine = engine.reader.release();
    this.upstream = null;
    const client = this.clientSocket;
    const upstream = engine.socket;
    if (fromEngine.length > 0) client.write(fromEngine);
    if (fromClient.length > 0) upstream.write(fromClient);
    return new Promise((resolve) => {
      let open = 2;
      const closed = () => {
        open -= 1;
        if (open === 0) resolve();
      };
      // A side already destroyed (reset while the head was read) emits no further `close`.
      const onClose = (socket: NodeStream.Duplex, done: () => void) => {
        if (socket.destroyed) queueMicrotask(done);
        else socket.once("close", done);
      };
      onClose(client, () => {
        upstream.destroy();
        closed();
      });
      onClose(upstream, () => {
        if (!client.writableEnded) client.end();
        closed();
      });
      // An engine that already ended (a fast `exec … true`) ends the client through `pipe`,
      // which ends its destination at once for a source whose `end` was already emitted.
      client.pipe(upstream);
      upstream.pipe(client);
    });
  }

  destroy() {
    this.clientSocket.destroy();
    this.closeEngine();
  }
}
