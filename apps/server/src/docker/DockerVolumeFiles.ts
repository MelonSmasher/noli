// oxlint-disable effecttsgo/node-builtin-import -- helper names are random and the empty image's tar names its parts by digest.
import {
  DOCKER_VOLUME_LIST_BYTES_MAX,
  DOCKER_VOLUME_LIST_ENTRIES_MAX,
  DOCKER_VOLUME_LIST_STREAM_MAX,
  DOCKER_VOLUME_LIST_WITHIN_MS,
  DOCKER_VOLUME_PREVIEW_BYTES_MAX,
  DockerActionRefused,
  DockerEngineUnavailable,
  type DockerOwnershipError,
  type DockerVolumeEntry,
  type DockerVolumeEntryType,
  type DockerVolumeFile,
  type DockerVolumeFileContent,
  type DockerVolumeFilesInput,
  type DockerVolumeListing,
  type DockerVolumeRef,
} from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FiberMap from "effect/FiberMap";
import * as FiberSet from "effect/FiberSet";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import * as NodeCrypto from "node:crypto";

import * as DockerEngine from "./DockerEngine.ts";
import * as DockerInventory from "./DockerInventory.ts";
import * as DockerResources from "./DockerResources.ts";

/** A helper nobody asked anything of for this long is removed (a Mesh client may just vanish). */
const IDLE_AFTER = Duration.minutes(2);
/** A removal that failed is tried again, backing off to this. */
const RETRY_MAX = Duration.minutes(30);
/** A request waits at most this long for the engine to be listed. */
const ENGINE_WAIT = Duration.seconds(10);
/** A path that exists in no image: if anything ever starts a helper, the start fails. */
const NEVER_STARTED_CMD = "/noli-helper-never-started";
/** Pax and long-name records are a few hundred bytes; anything far larger is not Docker's. */
const TAR_META_MAX = 1024 * 1024;
const BLOCK = 512;

const record = (value: unknown): Record<string, unknown> =>
  typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
const text = (value: unknown): string => (typeof value === "string" ? value : "");
const timeMs = (value: unknown): number => {
  const parsed = Date.parse(text(value));
  return Number.isNaN(parsed) ? 0 : parsed;
};

/**
 * A path inside the volume as its parts, or null when refused: it must be relative, with no `.`,
 * `..` or empty parts (so no trailing slash, which would follow a final link) and no NUL.
 */
export function dockerVolumePathParts(path: string): ReadonlyArray<string> | null {
  if (path === "") return [];
  if (path.includes("\u0000")) return null;
  const parts = path.split("/");
  return parts.every((part) => part !== "" && part !== "." && part !== "..") ? parts : null;
}

/** The empty image's platform from `/info`'s `Architecture`; null leaves it unnamed. */
export function dockerHelperArchitecture(architecture: string): "arm64" | "amd64" | null {
  if (architecture === "aarch64" || architecture === "arm64") return "arm64";
  if (architecture === "x86_64" || architecture === "amd64") return "amd64";
  return null;
}

const sha256 = (bytes: Uint8Array) => NodeCrypto.createHash("sha256").update(bytes).digest("hex");

function tarHeader(name: string, size: number, type: "0" | "5"): Buffer {
  const header = Buffer.alloc(BLOCK);
  header.write(name, 0, 100, "utf8");
  header.write(type === "5" ? "0000755\0" : "0000644\0", 100);
  header.write("0000000\0", 108);
  header.write("0000000\0", 116);
  header.write(`${size.toString(8).padStart(11, "0")}\0`, 124);
  header.write("00000000000\0", 136);
  header.write("        ", 148);
  header.write(type, 156);
  header.write("ustar\0", 257);
  header.write("00", 263);
  let sum = 0;
  for (const byte of header) sum += byte;
  header.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148);
  return header;
}

function tarOf(entries: ReadonlyArray<readonly [string, Buffer | null]>): Buffer {
  const parts: Array<Buffer> = [];
  for (const [name, data] of entries) {
    if (data === null) {
      parts.push(tarHeader(name, 0, "5"));
      continue;
    }
    parts.push(tarHeader(name, data.length, "0"), data);
    const pad = (BLOCK - (data.length % BLOCK)) % BLOCK;
    if (pad > 0) parts.push(Buffer.alloc(pad));
  }
  parts.push(Buffer.alloc(BLOCK * 2));
  return Buffer.concat(parts);
}

/**
 * The helper's image as a `docker save` tar: one empty layer and a config with no volumes, no
 * command and no tag. The bytes depend only on the platform, so every environment on a daemon
 * loads the same image.
 */
export function dockerHelperImageTar(architecture: "arm64" | "amd64" | null): Buffer {
  const layer = tarOf([]);
  const layerSha = sha256(layer);
  const config = Buffer.from(
    JSON.stringify({
      ...(architecture === null ? {} : { architecture }),
      os: "linux",
      config: {},
      rootfs: { type: "layers", diff_ids: [`sha256:${layerSha}`] },
    }),
  );
  const configSha = sha256(config);
  return tarOf([
    [`${configSha}.json`, config],
    [`${layerSha}/`, null],
    [`${layerSha}/layer.tar`, layer],
    [
      "manifest.json",
      Buffer.from(
        JSON.stringify([
          { Config: `${configSha}.json`, RepoTags: null, Layers: [`${layerSha}/layer.tar`] },
        ]),
      ),
    ],
  ]);
}

/** The ID in `images/load`'s answer; on the containerd store it is not the config digest. */
export function dockerLoadedImageId(body: string): string | null {
  return /Loaded image ID: (sha256:[0-9a-f]{64})/.exec(body)?.[1] ?? null;
}

const MODE_DIR = 2 ** 31;
const MODE_SYMLINK = 2 ** 27;
const MODE_TYPE = [2 ** 31, 2 ** 27, 2 ** 26, 2 ** 25, 2 ** 24, 2 ** 21, 2 ** 19];
const hasBit = (mode: number, bit: number) => Math.floor(mode / bit) % 2 === 1;

export interface DockerPathStat {
  readonly type: DockerVolumeEntryType;
  readonly size: number;
  readonly modifiedAtMs: number | null;
}

/** `X-Docker-Container-Path-Stat`: base64 JSON with Go's `os.FileMode`; a final link is lstat'ed. */
export function dockerPathStat(header: string | undefined): DockerPathStat | null {
  if (header === undefined) return null;
  let json: Record<string, unknown>;
  try {
    json = record(JSON.parse(Buffer.from(header, "base64").toString("utf8")));
  } catch {
    return null;
  }
  const mode = typeof json.mode === "number" ? json.mode : -1;
  if (mode < 0) return null;
  const modified = Date.parse(text(json.mtime).replace(/(\.\d{3})\d+/, "$1"));
  return {
    type: hasBit(mode, MODE_DIR)
      ? "folder"
      : hasBit(mode, MODE_SYMLINK)
        ? "link"
        : MODE_TYPE.some((bit) => hasBit(mode, bit))
          ? "other"
          : "file",
    size: typeof json.size === "number" && json.size >= 0 ? Math.floor(json.size) : 0,
    modifiedAtMs: Number.isNaN(modified) ? null : modified,
  };
}

export interface DockerTarEntry {
  readonly name: string;
  readonly type: DockerVolumeEntryType;
  /** Bytes of data that follow; 0 for a hard link, whose size is its target's. */
  readonly size: number;
  readonly hardLink: boolean;
  readonly linkName: string;
}

const cString = (bytes: Buffer, start: number, length: number) => {
  const field = bytes.subarray(start, start + length);
  const end = field.indexOf(0);
  return (end === -1 ? field : field.subarray(0, end)).toString("utf8");
};
const tarNumber = (bytes: Buffer, start: number, length: number) => {
  const field = bytes.subarray(start, start + length);
  // GNU base-256 for values that don't fit in octal.
  if ((field[0]! & 0x80) !== 0) {
    let value = field[0]! & 0x7f;
    for (const byte of field.subarray(1)) value = value * 256 + byte;
    return value;
  }
  const parsed = Number.parseInt(cString(bytes, start, length).trim() || "0", 8);
  return Number.isNaN(parsed) ? -1 : parsed;
};
const checksumOk = (header: Buffer) => {
  let sum = 0;
  for (let index = 0; index < BLOCK; index += 1) {
    sum += index >= 148 && index < 156 ? 32 : header[index]!;
  }
  return sum === tarNumber(header, 148, 8);
};

function paxRecords(data: Buffer): Record<string, string> {
  const records: Record<string, string> = {};
  let offset = 0;
  while (offset < data.length) {
    const space = data.indexOf(32, offset);
    if (space === -1) break;
    const length = Number.parseInt(data.subarray(offset, space).toString("utf8"), 10);
    if (!(length > 0) || offset + length > data.length) break;
    const field = data.subarray(space + 1, offset + length - 1).toString("utf8");
    const equals = field.indexOf("=");
    if (equals > 0) records[field.slice(0, equals)] = field.slice(equals + 1);
    offset += length;
  }
  return records;
}

/**
 * Reads a tar stream as it arrives: headers (ustar, pax and GNU long names) become entries, and
 * an entry's data is skipped unless `onEntry` asks for it. `push` answers false once the archive
 * ended or a callback stopped it.
 */
export class DockerTarReader {
  /** Both end-of-archive blocks arrived. */
  ended = false;
  /** A header was not a tar header. */
  broken = false;
  private pending: Buffer = Buffer.alloc(0);
  private remaining = 0;
  private padding = 0;
  private capture: "data" | "skip" | "pax" | "longName" | "longLink" = "skip";
  private captured: Array<Buffer> = [];
  private pax: Record<string, string> = {};
  private longName: string | null = null;
  private longLink: string | null = null;
  private zeroBlocks = 0;
  private stopped = false;

  private readonly onEntry: (entry: DockerTarEntry) => "skip" | "data" | "stop";
  private readonly onData: (bytes: Buffer) => boolean;

  constructor(
    onEntry: (entry: DockerTarEntry) => "skip" | "data" | "stop",
    onData: (bytes: Buffer) => boolean = () => true,
  ) {
    this.onEntry = onEntry;
    this.onData = onData;
  }

  /** The stream stopped inside an entry, its padding or between the two end blocks. */
  get midway(): boolean {
    return this.remaining > 0 || this.padding > 0 || this.pending.length > 0 || this.zeroBlocks > 0;
  }

  push(chunk: Uint8Array): boolean {
    if (this.stopped || this.ended || this.broken) return false;
    const bytes =
      this.pending.length > 0 ? Buffer.concat([this.pending, chunk]) : Buffer.from(chunk);
    let offset = 0;
    this.pending = Buffer.alloc(0);
    while (offset < bytes.length) {
      if (this.remaining > 0) {
        const take = Math.min(this.remaining, bytes.length - offset);
        const part = bytes.subarray(offset, offset + take);
        offset += take;
        this.remaining -= take;
        if (this.capture === "data") {
          if (!this.onData(part)) return this.stop();
        } else if (this.capture !== "skip") {
          this.captured.push(Buffer.from(part));
        }
        if (this.remaining === 0) this.finishCapture();
        continue;
      }
      if (this.padding > 0) {
        const skip = Math.min(this.padding, bytes.length - offset);
        offset += skip;
        this.padding -= skip;
        continue;
      }
      if (bytes.length - offset < BLOCK) {
        this.pending = Buffer.from(bytes.subarray(offset));
        break;
      }
      const header = bytes.subarray(offset, offset + BLOCK);
      offset += BLOCK;
      if (header.every((byte) => byte === 0)) {
        this.zeroBlocks += 1;
        if (this.zeroBlocks >= 2) {
          this.zeroBlocks = 0;
          this.ended = true;
          return false;
        }
        continue;
      }
      this.zeroBlocks = 0;
      if (!checksumOk(header)) {
        this.broken = true;
        return false;
      }
      if (this.header(header) === "stop") return this.stop();
    }
    return true;
  }

  private stop() {
    this.stopped = true;
    return false;
  }

  private header(header: Buffer): "go" | "stop" {
    const type = String.fromCharCode(header[156] || 48);
    let size = tarNumber(header, 124, 12);
    if (size < 0) {
      this.broken = true;
      return "stop";
    }
    const meta = type === "x" || type === "g" || type === "L" || type === "K";
    if (meta) {
      if (size > TAR_META_MAX) {
        this.broken = true;
        return "stop";
      }
      this.capture =
        type === "x" ? "pax" : type === "L" ? "longName" : type === "K" ? "longLink" : "skip";
      this.captured = [];
      this.remaining = size;
      this.padding = (BLOCK - (size % BLOCK)) % BLOCK;
      if (size === 0) this.finishCapture();
      return "go";
    }
    const prefix = cString(header, 257, 6) === "ustar" ? cString(header, 345, 155) : "";
    const plainName = cString(header, 0, 100);
    const name =
      this.pax.path ?? this.longName ?? (prefix === "" ? plainName : `${prefix}/${plainName}`);
    const linkName = this.pax.linkpath ?? this.longLink ?? cString(header, 157, 100);
    const paxSize = Number(this.pax.size);
    if (this.pax.size !== undefined && Number.isFinite(paxSize) && paxSize >= 0) size = paxSize;
    this.pax = {};
    this.longName = null;
    this.longLink = null;
    const entry: DockerTarEntry = {
      name,
      type:
        type === "0" || type === "7" || type === "1"
          ? "file"
          : type === "5"
            ? "folder"
            : type === "2"
              ? "link"
              : "other",
      size,
      hardLink: type === "1",
      linkName,
    };
    const wanted = this.onEntry(entry);
    if (wanted === "stop") return "stop";
    this.capture = wanted;
    this.remaining = size;
    this.padding = (BLOCK - (size % BLOCK)) % BLOCK;
    return "go";
  }

  private finishCapture() {
    const data = Buffer.concat(this.captured);
    this.captured = [];
    if (this.capture === "pax") this.pax = paxRecords(data);
    else if (this.capture === "longName") this.longName = cString(data, 0, data.length);
    else if (this.capture === "longLink") this.longLink = cString(data, 0, data.length);
    this.capture = "skip";
  }
}

/** A folder's archive read down to its direct entries, within the listing caps. */
export class DockerListingReader {
  readonly entries: Array<DockerVolumeEntry> = [];
  /** A cap stopped it. */
  cutShort = false;
  private base: string | null = null;
  private wrong = false;
  private encoded = 2;
  private streamed = 0;
  private readonly reader = new DockerTarReader((entry) => this.entry(entry));

  /** Feeds Docker's bytes; false once it has what it can use. */
  push(chunk: Uint8Array): boolean {
    this.streamed += chunk.length;
    if (!this.reader.push(chunk)) return false;
    if (this.streamed >= DOCKER_VOLUME_LIST_STREAM_MAX) {
      this.cutShort = true;
      return false;
    }
    return true;
  }

  /** The archive ended as a folder's archive does. */
  get complete(): boolean {
    return this.reader.ended && !this.wrong && this.base !== null;
  }

  private entry(entry: DockerTarEntry): "skip" | "stop" {
    if (this.base === null) {
      if (entry.type !== "folder") {
        this.wrong = true;
        return "stop";
      }
      this.base = entry.name.replace(/\/+$/, "");
      return "skip";
    }
    if (!entry.name.startsWith(`${this.base}/`)) {
      this.wrong = true;
      return "stop";
    }
    const name = entry.name.slice(this.base.length + 1).replace(/\/+$/, "");
    if (name === "" || name.includes("/")) return "skip";
    if (this.entries.length >= DOCKER_VOLUME_LIST_ENTRIES_MAX) {
      this.cutShort = true;
      return "stop";
    }
    const item: DockerVolumeEntry = {
      name,
      type: entry.type,
      ...(entry.type === "file" && !entry.hardLink ? { sizeBytes: entry.size } : {}),
      ...(entry.type === "link" ? { target: entry.linkName } : {}),
    };
    this.encoded += JSON.stringify(item).length + 1;
    if (this.encoded > DOCKER_VOLUME_LIST_BYTES_MAX) {
      this.cutShort = true;
      return "stop";
    }
    this.entries.push(item);
    return "skip";
  }
}

/** One file's archive read to its first `DOCKER_VOLUME_PREVIEW_BYTES_MAX` bytes. */
export class DockerFileReader {
  /** The file is longer than the preview; the read stopped there. */
  truncated = false;
  private size = -1;
  private got = 0;
  private wrong = false;
  private readonly chunks: Array<Buffer> = [];
  private readonly reader: DockerTarReader;

  constructor(name: string) {
    this.reader = new DockerTarReader(
      (entry) => {
        if (this.size >= 0 || entry.type !== "file" || entry.hardLink || entry.name !== name) {
          this.wrong = true;
          return "stop";
        }
        this.size = entry.size;
        return "data";
      },
      (bytes) => {
        const room = DOCKER_VOLUME_PREVIEW_BYTES_MAX - this.got;
        const part = bytes.subarray(0, room);
        this.chunks.push(Buffer.from(part));
        this.got += part.length;
        if (this.got >= DOCKER_VOLUME_PREVIEW_BYTES_MAX && this.size > this.got) {
          this.truncated = true;
          return false;
        }
        return true;
      },
    );
  }

  push(chunk: Uint8Array): boolean {
    return this.reader.push(chunk);
  }

  get ended(): boolean {
    return this.reader.ended;
  }

  /** What the preview shows: text, a binary's size, or that the file changed under the read. */
  content(): DockerVolumeFileContent {
    const whole = this.reader.ended && !this.wrong && this.size === this.got;
    if (!this.truncated && !whole) return { _tag: "changed" };
    const bytes = Buffer.concat(this.chunks);
    if (bytes.includes(0)) return { _tag: "binary" };
    try {
      // A cut file may end inside a character; streaming leaves that tail undecoded.
      const decoded = new TextDecoder("utf-8", { fatal: true }).decode(bytes, {
        stream: this.truncated,
      });
      return { _tag: "text", text: decoded, truncated: this.truncated };
    } catch {
      return { _tag: "binary" };
    }
  }
}

interface Helper {
  readonly name: string;
  readonly id: string;
}

/** A volume open in some dialog: one live helper, and at most one being removed. */
interface Open {
  readonly key: string;
  readonly engineId: string;
  readonly volume: string;
  readonly createdAtMs: number;
  readonly lock: Semaphore.Semaphore;
  live: Helper | null;
  retiring: Helper | null;
  /** Done once the retiring helper's removal has answered. */
  retired: Deferred.Deferred<void> | null;
  users: number;
}

export class DockerVolumeFiles extends Context.Service<
  DockerVolumeFiles,
  {
    readonly list: (
      input: DockerVolumeFilesInput,
    ) => Effect.Effect<DockerVolumeListing, DockerOwnershipError>;
    readonly read: (
      input: DockerVolumeFilesInput,
    ) => Effect.Effect<DockerVolumeFile, DockerOwnershipError>;
    /** The dialog closed: answers at once and removes the volume's helper after. */
    readonly close: (volume: DockerVolumeRef) => Effect.Effect<void>;
    /**
     * Before a volume is removed (by hand, Prune, Clean up or a rule): removes every helper with
     * a row for it, retiring ones included, so Docker doesn't refuse the volume as in use.
     */
    readonly removeHelpers: (
      docker: DockerEngine.DockerConnection,
      volume: string,
    ) => Effect.Effect<void>;
  }
>()("noli/docker/DockerVolumeFiles") {}

const refused = (reason: string) => new DockerActionRefused({ reason });

const make = Effect.gen(function* () {
  const engine = yield* DockerEngine.DockerEngine;
  const inventory = yield* DockerInventory.DockerInventory;
  const resources = yield* DockerResources.DockerResources;
  const windowsHost = yield* HostProcess.isWindows;
  const background = yield* FiberSet.make<void, never>();
  const idle = yield* FiberMap.make<string, void, never>();
  // Helper creates, image loads and the reconcile at start, one at a time per server.
  const creating = yield* Semaphore.make(1);
  const reconciled = new Set<string>();
  const opens = new Map<string, Open>();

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

  const removeContainer = Effect.fnUntraced(function* (
    docker: DockerEngine.DockerConnection,
    name: string,
    id: string,
  ) {
    const answer = yield* docker
      .send("remove volume helper", "DELETE", `/containers/${encodeURIComponent(id)}?force=1`)
      .pipe(Effect.orElseSucceed(() => ({ status: 0, body: null })));
    if (answer.status !== 204 && answer.status !== 404) {
      yield* Effect.logWarning("Could not remove a Docker volume helper.", {
        status: answer.status,
        message: text(record(answer.body).message),
      });
      return false;
    }
    yield* resources
      .removeHelper(docker.info.id, name)
      .pipe(
        Effect.catch((cause) =>
          Effect.logWarning("Could not forget a removed Docker volume helper.", cause),
        ),
      );
    return true;
  });

  /** A row with no ID: its container goes only if it has the helper's shape, by the ID seen. */
  const removeUnconfirmed = Effect.fnUntraced(function* (
    docker: DockerEngine.DockerConnection,
    row: DockerResources.DockerHelperRow,
    atStart: boolean,
  ) {
    const helpers = yield* resources.helpers(docker.info.id);
    const found = yield* docker
      .send("inspect volume helper", "GET", `/containers/${encodeURIComponent(row.name)}/json`)
      .pipe(Effect.orElseSucceed(() => ({ status: 0, body: null })));
    const shaped =
      found.status === 200 &&
      DockerResources.hasDockerHelperShape(found.body, row.volumeName, helpers.imageId);
    if (shaped) return yield* removeContainer(docker, row.name, text(record(found.body).Id));
    // Only at start is no create in flight, so only then is a missing or foreign name settled.
    if (atStart && (found.status === 404 || found.status === 200)) {
      yield* resources.removeHelper(docker.info.id, row.name).pipe(Effect.ignore);
      return true;
    }
    return false;
  });

  const removeRow = (
    docker: DockerEngine.DockerConnection,
    row: DockerResources.DockerHelperRow,
    atStart: boolean,
  ) =>
    row.containerId === null
      ? removeUnconfirmed(docker, row, atStart)
      : removeContainer(docker, row.name, row.containerId);

  /** Helpers left from before this server started go before any new one is made. */
  const reconcileOnce = (docker: DockerEngine.DockerConnection) =>
    Effect.suspend(() => {
      if (reconciled.has(docker.info.id)) return Effect.void;
      return Effect.gen(function* () {
        reconciled.add(docker.info.id);
        const helpers = yield* resources.helpers(docker.info.id);
        for (const row of Array.from(helpers.rows.values())) yield* removeRow(docker, row, true);
      });
    });

  yield* inventory.reconciled.pipe(
    Stream.runForEach((engineId) =>
      Effect.gen(function* () {
        if (reconciled.has(engineId)) return;
        // Published after the listing, just before the engine shows as connected.
        const status = (yield* inventory.ready).state.engine;
        if (status?.status !== "connected" || status.engine.id !== engineId) return;
        const docker = yield* connectionFor(status);
        yield* creating.withPermit(reconcileOnce(docker));
      }).pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("Could not remove leftover Docker volume helpers.", cause),
        ),
      ),
    ),
    Effect.forkScoped,
  );

  const engineState = Effect.gen(function* () {
    yield* inventory.acquire;
    const view = yield* inventory.ready.pipe(
      Effect.timeoutOption(ENGINE_WAIT),
      Effect.flatMap((ready) =>
        Option.isSome(ready) ? Effect.succeed(ready.value) : inventory.view,
      ),
    );
    const status = view.state.engine;
    if (status?.status !== "connected") {
      return yield* new DockerEngineUnavailable({
        endpoint: status?.status === "unavailable" ? status.endpoint.socketPath : null,
      });
    }
    const docker = yield* connectionFor(status).pipe(
      Effect.tapError((cause) =>
        Effect.logWarning("Could not connect to the Docker engine.", cause),
      ),
      Effect.mapError(() => new DockerEngineUnavailable({ endpoint: status.endpoint.socketPath })),
    );
    // Phase 0 proved reads stay inside the helper only on these engines; rootless and Docker
    // Desktop on Windows are unproven.
    if (docker.info.product === "unknown" || docker.rootless || windowsHost) {
      return yield* refused(
        "Noli: browsing volumes isn't available on this Docker engine yet; only rootful Docker on Linux, Docker Desktop on a Mac, Colima and OrbStack are proven safe for it.",
      );
    }
    return { view, docker };
  });

  /** The volume must be a thread's or project's, the same one the client saw. */
  const checkVolume = (view: DockerInventory.DockerInventoryView, ref: DockerVolumeRef) => {
    const createdAtMs = DateTime.toEpochMillis(ref.createdAt);
    const entry = view.entries.get(DockerInventory.dockerEntryKey("volume", ref.name));
    if (entry === undefined || entry.createdAtMs !== createdAtMs) {
      return Effect.fail(refused(`Noli: the volume ${ref.name} is gone or was made again.`));
    }
    if (entry.owner.kind === "user") {
      return Effect.fail(refused(`Noli: only a thread's or project's volume can be browsed.`));
    }
    return Effect.succeed(createdAtMs);
  };

  const volumeCreatedAt = (docker: DockerEngine.DockerConnection, name: string) =>
    docker
      .send("inspect volume", "GET", `/volumes/${encodeURIComponent(name)}`)
      .pipe(
        Effect.map((answer) =>
          answer.status === 200
            ? { createdAtMs: timeMs(record(answer.body).CreatedAt), json: record(answer.body) }
            : null,
        ),
      );

  const openFor = (engineId: string, volume: string, createdAtMs: number) => {
    const key = `${engineId}\u0000${volume}\u0000${createdAtMs}`;
    const existing = opens.get(key);
    if (existing !== undefined) return existing;
    const open: Open = {
      key,
      engineId,
      volume,
      createdAtMs,
      lock: Semaphore.makeUnsafe(1),
      live: null,
      retiring: null,
      retired: null,
      users: 0,
    };
    opens.set(key, open);
    return open;
  };
  const forgetIfDone = (open: Open) => {
    if (open.users === 0 && open.live === null && open.retiring === null) {
      if (opens.get(open.key) === open) opens.delete(open.key);
    }
  };

  /**
   * After an archive stream closed before its end, the helper goes in the background: Docker
   * Desktop keeps walking for up to 10 s and holds the helper meanwhile. With one already going,
   * the live one stays and the next request waits behind the walk.
   */
  const retire = (open: Open, helper: Helper, docker: DockerEngine.DockerConnection) =>
    Effect.suspend(() => {
      if (open.live?.id !== helper.id || open.retiring !== null) return Effect.void;
      const retired = Deferred.makeUnsafe<void>();
      open.live = null;
      open.retiring = helper;
      open.retired = retired;
      return FiberSet.run(background)(
        removeContainer(docker, helper.name, helper.id).pipe(
          Effect.asVoid,
          Effect.ensuring(
            Effect.suspend(() => {
              if (open.retiring === helper) {
                open.retiring = null;
                open.retired = null;
              }
              forgetIfDone(open);
              return Deferred.done(retired, Exit.void);
            }),
          ),
        ),
      ).pipe(Effect.asVoid);
    });

  /**
   * Streams a helper's archive of `path` into `consume` at full speed, within `withinMs`.
   * Answers whether the read was stopped before Docker's end (then the helper is retired).
   */
  const readArchive = Effect.fn("DockerVolumeFiles.readArchive")(function* (
    docker: DockerEngine.DockerConnection,
    open: Open,
    helper: Helper,
    path: string,
    consume: (chunk: Uint8Array) => boolean,
    ended: () => boolean,
  ) {
    let opened = false;
    let finished = false;
    yield* Effect.addFinalizer(() =>
      opened && !finished ? retire(open, helper, docker) : Effect.void,
    );
    const stream = yield* docker
      .openStream(
        "read volume",
        `/containers/${helper.id}/archive?path=${encodeURIComponent(path)}`,
      )
      .pipe(
        Effect.catchTags({
          DockerRequestError: (error) =>
            Effect.fail(
              error.status === 404 ? refused("Noli: that file or folder no longer exists.") : error,
            ),
        }),
      );
    opened = true;
    let stoppedEarly = false;
    const done = yield* stream.pipe(
      Stream.runForEachWhile((chunk) =>
        Effect.sync(() => {
          if (consume(chunk)) return true;
          stoppedEarly = !ended();
          return false;
        }),
      ),
      // A dropped connection reads as an archive that ended early.
      Effect.catchTags({ DockerEngineUnavailable: () => Effect.void }),
      Effect.timeoutOption(Duration.millis(DOCKER_VOLUME_LIST_WITHIN_MS)),
    );
    finished = Option.isSome(done) && !stoppedEarly;
    return { timedOut: Option.isNone(done) };
  }, Effect.scoped);

  const listThrough = Effect.fnUntraced(function* (
    docker: DockerEngine.DockerConnection,
    open: Open,
    helper: Helper,
    parts: ReadonlyArray<string>,
  ) {
    const reader = new DockerListingReader();
    const { timedOut } = yield* readArchive(
      docker,
      open,
      helper,
      [DockerResources.DOCKER_HELPER_MOUNT, ...parts].join("/"),
      (chunk) => reader.push(chunk),
      () => reader.complete,
    );
    const cutShort = reader.cutShort || timedOut;
    return {
      path: parts.join("/"),
      entries: reader.entries,
      cutShort,
      changed: !cutShort && !reader.complete,
    } satisfies DockerVolumeListing;
  });

  const loadImage = Effect.fnUntraced(function* (docker: DockerEngine.DockerConnection) {
    const answer = yield* docker.call("load helper image", "POST", "/images/load?quiet=1", {
      bytes: dockerHelperImageTar(dockerHelperArchitecture(docker.info.architecture)),
      contentType: "application/x-tar",
    });
    const id = answer.status === 200 ? dockerLoadedImageId(answer.bytes.toString("utf8")) : null;
    if (id === null) {
      yield* Effect.logWarning("Docker did not load the volume helper image.", {
        status: answer.status,
      });
      return yield* refused("Noli: Docker could not load the empty image volume files need.");
    }
    yield* resources
      .setHelperImage(docker.info.id, id)
      .pipe(Effect.mapError(() => refused("Noli could not record its helper image.")));
    return id;
  });

  const createHelper = Effect.fnUntraced(function* (
    docker: DockerEngine.DockerConnection,
    open: Open,
  ) {
    yield* reconcileOnce(docker);
    const helpers = yield* resources.helpers(docker.info.id);
    let imageId = helpers.imageId ?? (yield* loadImage(docker));
    const name = `noli-volume-files-${NodeCrypto.randomBytes(8).toString("hex")}`;
    yield* resources
      .recordHelper({
        engineId: docker.info.id,
        name,
        volumeName: open.volume,
        volumeCreatedAtMs: open.createdAtMs,
        containerId: null,
        createdAtMs: yield* Clock.currentTimeMillis,
      })
      .pipe(Effect.mapError(() => refused("Noli could not record the volume's helper.")));
    const create = (image: string) =>
      docker.send("create volume helper", "POST", `/containers/create?name=${name}`, {
        Image: image,
        Cmd: [NEVER_STARTED_CMD],
        NetworkDisabled: true,
        HostConfig: {
          NetworkMode: "none",
          Mounts: [
            {
              Type: "volume",
              Source: open.volume,
              Target: DockerResources.DOCKER_HELPER_MOUNT,
              ReadOnly: true,
              VolumeOptions: { NoCopy: true },
            },
          ],
        },
      });
    let answer = yield* create(imageId);
    // Something removed the image; Noli never does. Load it again.
    if (answer.status === 404 && /image/i.test(text(record(answer.body).message))) {
      imageId = yield* loadImage(docker);
      answer = yield* create(imageId);
    }
    const id = text(record(answer.body).Id);
    if (answer.status !== 201 || id === "") {
      yield* resources.removeHelper(docker.info.id, name).pipe(Effect.ignore);
      return yield* refused(
        `Noli: Docker refused the volume's helper: ${text(record(answer.body).message) || `HTTP ${answer.status}`}.`,
      );
    }
    yield* resources
      .setHelperContainer(docker.info.id, name, id)
      .pipe(Effect.mapError(() => refused("Noli could not record the volume's helper.")));
    return { name, id } satisfies Helper;
  });

  /**
   * The volume went just before the create, and Docker made an empty one of that name for the
   * helper: list its root, always remove the helper, and remove the volume only if it was empty
   * and is still that unlabelled `local` volume without options that nothing else uses.
   */
  const settleStray = Effect.fnUntraced(function* (
    docker: DockerEngine.DockerConnection,
    open: Open,
    helper: Helper,
    createdAtMs: number,
  ) {
    const listing = yield* listThrough(docker, open, helper, []).pipe(Effect.option);
    const removed = yield* removeContainer(docker, helper.name, helper.id);
    const empty =
      Option.isSome(listing) &&
      listing.value.entries.length === 0 &&
      !listing.value.cutShort &&
      !listing.value.changed;
    if (!removed || !empty) return;
    const now = yield* volumeCreatedAt(docker, open.volume);
    const bare = (value: unknown) =>
      value === null || value === undefined || Object.keys(record(value)).length === 0;
    if (
      now === null ||
      now.createdAtMs !== createdAtMs ||
      now.json.Driver !== "local" ||
      !bare(now.json.Options) ||
      !bare(now.json.Labels)
    ) {
      return;
    }
    // Docker's volume names are `[a-zA-Z0-9][a-zA-Z0-9_.-]*`: nothing to escape.
    const users = yield* docker.get(
      "list volume users",
      `/containers/json?all=1&filters=${encodeURIComponent(`{"volume":["${open.volume}"]}`)}`,
    );
    if (!Array.isArray(users) || users.length > 0) return;
    yield* docker.send(
      "remove empty volume",
      "DELETE",
      `/volumes/${encodeURIComponent(open.volume)}`,
    );
  });

  /** One request on an open volume: its turn, a recheck of identity, and a live helper. */
  const withHelper = Effect.fn("DockerVolumeFiles.withHelper")(function* <A>(
    ref: DockerVolumeRef,
    use: (
      docker: DockerEngine.DockerConnection,
      open: Open,
      helper: Helper,
    ) => Effect.Effect<A, DockerOwnershipError>,
  ) {
    const { view, docker } = yield* engineState;
    const createdAtMs = yield* checkVolume(view, ref);
    const open = openFor(docker.info.id, ref.name, createdAtMs);
    open.users += 1;
    return yield* open.lock
      .withPermit(
        Effect.gen(function* () {
          const now = yield* volumeCreatedAt(docker, ref.name);
          if (now === null || now.createdAtMs !== createdAtMs) {
            return yield* refused(`Noli: the volume ${ref.name} is gone or was made again.`);
          }
          if (open.live === null) {
            const helper = yield* creating.withPermit(createHelper(docker, open));
            const after = yield* volumeCreatedAt(docker, ref.name);
            if (after === null || after.createdAtMs !== createdAtMs) {
              if (after !== null) yield* settleStray(docker, open, helper, after.createdAtMs);
              else yield* removeContainer(docker, helper.name, helper.id);
              return yield* refused(`Noli: the volume ${ref.name} is gone.`);
            }
            open.live = helper;
          }
          return yield* use(docker, open, open.live);
        }),
      )
      .pipe(
        Effect.ensuring(
          Effect.suspend(() => {
            open.users -= 1;
            forgetIfDone(open);
            return FiberMap.run(
              idle,
              open.key,
              Effect.sleep(IDLE_AFTER).pipe(Effect.andThen(dispose(open.key))),
            ).pipe(Effect.asVoid);
          }),
        ),
      );
  }, Effect.scoped);

  /** Refuses a link in any part of the path and anything that isn't `want` at its end. */
  const checkParts = Effect.fnUntraced(function* (
    docker: DockerEngine.DockerConnection,
    helper: Helper,
    parts: ReadonlyArray<string>,
    want: "folder" | "file",
  ) {
    let stat: DockerPathStat | null = null;
    for (let index = 1; index <= parts.length; index += 1) {
      const path = [DockerResources.DOCKER_HELPER_MOUNT, ...parts.slice(0, index)].join("/");
      const answer = yield* docker.call(
        "check volume path",
        "HEAD",
        `/containers/${helper.id}/archive?path=${encodeURIComponent(path)}`,
      );
      if (answer.status === 404) {
        return yield* refused("Noli: that file or folder no longer exists.");
      }
      const header = answer.headers["x-docker-container-path-stat"];
      stat = dockerPathStat(typeof header === "string" ? header : undefined);
      if (answer.status !== 200 || stat === null) {
        return yield* refused(`Noli: Docker could not read that path (HTTP ${answer.status}).`);
      }
      if (stat.type === "link") return yield* refused("Noli: links in a volume aren't opened.");
      const last = index === parts.length;
      if (!last && stat.type !== "folder") {
        return yield* refused("Noli: that file or folder no longer exists.");
      }
      if (last && stat.type !== want) {
        return yield* refused(
          want === "folder" ? "Noli: that is not a folder." : "Noli: only files can be previewed.",
        );
      }
    }
    return stat;
  });

  const pathParts = (path: string) => {
    const parts = dockerVolumePathParts(path);
    return parts === null
      ? Effect.fail(refused("Noli: a path inside a volume is relative, with no `..`."))
      : Effect.succeed(parts);
  };

  const list = Effect.fn("DockerVolumeFiles.list")(function* (input: DockerVolumeFilesInput) {
    const parts = yield* pathParts(input.path);
    return yield* withHelper(input.volume, (docker, open, helper) =>
      Effect.gen(function* () {
        yield* checkParts(docker, helper, parts, "folder");
        return yield* listThrough(docker, open, helper, parts);
      }),
    );
  });

  const read = Effect.fn("DockerVolumeFiles.read")(function* (input: DockerVolumeFilesInput) {
    const parts = yield* pathParts(input.path);
    if (parts.length === 0) return yield* refused("Noli: only files can be previewed.");
    return yield* withHelper(input.volume, (docker, open, helper) =>
      Effect.gen(function* () {
        const stat = yield* checkParts(docker, helper, parts, "file");
        const reader = new DockerFileReader(parts.at(-1)!);
        yield* readArchive(
          docker,
          open,
          helper,
          [DockerResources.DOCKER_HELPER_MOUNT, ...parts].join("/"),
          (chunk) => reader.push(chunk),
          () => reader.ended,
        );
        return {
          path: parts.join("/"),
          sizeBytes: stat?.size ?? 0,
          modifiedAt: stat?.modifiedAtMs == null ? null : DateTime.makeUnsafe(stat.modifiedAtMs),
          content: reader.content(),
        } satisfies DockerVolumeFile;
      }),
    );
  });

  /**
   * Removes an open volume's live helper once nothing waits on it; answers whether none is left.
   * The inventory is held for it, since its connection may have closed while the helper sat idle.
   */
  const closeOpen = Effect.fn("DockerVolumeFiles.closeOpen")(
    function* (key: string) {
      const open = opens.get(key);
      if (open === undefined) return true;
      const done = yield* open.lock.withPermit(
        Effect.gen(function* () {
          const helper = open.live;
          if (helper === null) return true;
          yield* inventory.acquire;
          const ready = yield* inventory.ready.pipe(Effect.timeoutOption(ENGINE_WAIT));
          const status = Option.isSome(ready) ? ready.value.state.engine : null;
          if (status?.status !== "connected" || status.engine.id !== open.engineId) return false;
          const docker = yield* connectionFor(status);
          return yield* Effect.uninterruptible(
            removeContainer(docker, helper.name, helper.id).pipe(
              Effect.tap((removed) =>
                Effect.sync(() => {
                  if (removed) open.live = null;
                }),
              ),
            ),
          );
        }).pipe(Effect.scoped),
      );
      forgetIfDone(open);
      return done;
    },
    Effect.catchCause((cause) =>
      Effect.logWarning("Could not remove a Docker volume helper.", cause).pipe(Effect.as(false)),
    ),
  );

  /** Closes an open volume, trying again with backoff until its helper is gone. */
  const dispose = Effect.fn("DockerVolumeFiles.dispose")(function* (key: string) {
    let retry = IDLE_AFTER;
    while (!(yield* closeOpen(key))) {
      yield* Effect.sleep(retry);
      retry = Duration.min(Duration.times(retry, 2), RETRY_MAX);
    }
  });

  const close = Effect.fn("DockerVolumeFiles.close")(function* (ref: DockerVolumeRef) {
    const createdAtMs = DateTime.toEpochMillis(ref.createdAt);
    for (const open of opens.values()) {
      if (open.volume !== ref.name || open.createdAtMs !== createdAtMs) continue;
      // Replaces its idle wait; a request that ends after this waits idle again.
      yield* FiberMap.run(idle, open.key, dispose(open.key));
    }
  });

  const removeHelpers = Effect.fn("DockerVolumeFiles.removeHelpers")(
    function* (docker: DockerEngine.DockerConnection, volume: string) {
      const helpers = yield* resources.helpers(docker.info.id);
      const forVolume = [...opens.values()].filter(
        (open) => open.engineId === docker.info.id && open.volume === volume,
      );
      // Each open volume's turn, so no create lands between this and the volume's removal.
      const sweep = Effect.gen(function* () {
        // A second DELETE while Docker removes a retiring helper is refused; wait for that one.
        for (const open of forVolume)
          if (open.retired !== null) yield* Deferred.await(open.retired);
        const rows = [...helpers.rows.values()].filter((row) => row.volumeName === volume);
        for (const row of rows) yield* removeRow(docker, row, false);
        for (const open of forVolume) {
          if (open.live !== null && !helpers.rows.has(open.live.name)) open.live = null;
        }
      });
      yield* forVolume.reduceRight<Effect.Effect<void>>(
        (inner, open) => open.lock.withPermit(inner),
        sweep,
      );
    },
    Effect.catchCause((cause) =>
      Effect.logWarning("Could not remove a volume's Docker helpers.", cause),
    ),
  );

  return DockerVolumeFiles.of({ list, read, close, removeHelpers });
});

export const layer = Layer.effect(DockerVolumeFiles, make);
