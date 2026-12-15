// oxlint-disable effecttsgo/node-builtin-import -- Unpacking a gzip tar stream needs node:zlib and file descriptors at the adapter boundary.
/**
 * Unpacks an update `.tar.gz` below one accepted top-level folder: no absolute paths, no `..`,
 * no links leaving that folder, no writes through links. Strict mode (managed tools) refuses all
 * links and duplicates, caps entries and sizes, and keeps files owner-only and fsynced.
 * Refusals throw `UpdateArchiveError` with a stable code; callers word them.
 */
import * as NodeFS from "node:fs";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import * as NodeStream from "node:stream";
import * as NodeStreamPromises from "node:stream/promises";
import * as NodeZlib from "node:zlib";

import * as Schema from "effect/Schema";

const UpdateArchiveErrorCode = Schema.Literals([
  "truncated",
  "bad_header",
  "bad_extended_header",
  "bad_checksum",
  "bad_size",
  "absolute_path",
  "parent_path",
  "link_write",
  /** An entry outside the one accepted top-level folder. */
  "top_folder",
  "replaces_file",
  "link_outside",
  "bad_hard_link",
  "unsupported_entry",
  /** No entry below an accepted top-level folder. */
  "empty",
  /** Strict mode: a symbolic or hard link. */
  "link",
  /** Strict mode: a path that appears twice. */
  "duplicate_entry",
  /** Strict mode: more entries than allowed. */
  "entry_limit",
  /** Strict mode: one file larger than allowed. */
  "file_limit",
  /** Strict mode: more bytes in total than allowed. */
  "total_limit",
  /** Opt-in: a path with more components than allowed. */
  "depth_limit",
  /** Opt-in: more unpacked bytes per archive byte than allowed. */
  "ratio_limit",
  /** Opt-in: a path with `\`, `:` or a control character. */
  "bad_path",
]);
type UpdateArchiveErrorCode = typeof UpdateArchiveErrorCode.Type;

export class UpdateArchiveError extends Schema.TaggedError<UpdateArchiveError>()(
  "UpdateArchiveError",
  {
    code: UpdateArchiveErrorCode,
    /** The archive path of the refused entry, when one is to blame. */
    path: Schema.NullOr(Schema.String),
  },
) {
  override get message(): string {
    return this.path === null
      ? `Update archive refused: ${this.code}`
      : `Update archive refused: ${this.code} (${this.path})`;
  }
}

export const isUpdateArchiveError = Schema.is(UpdateArchiveError);

const refuse = (code: UpdateArchiveErrorCode, path: string | null = null) =>
  new UpdateArchiveError({ code, path });

/** Reads exact byte counts from a chunk stream. */
class ChunkReader {
  private buffer: Buffer = Buffer.alloc(0);
  private done = false;
  private readonly iterator: AsyncIterator<Buffer>;

  constructor(iterator: AsyncIterator<Buffer>) {
    this.iterator = iterator;
  }

  private async fill(): Promise<boolean> {
    if (this.done) return false;
    const next = await this.iterator.next();
    if (next.done === true) {
      this.done = true;
      return false;
    }
    this.buffer = this.buffer.length === 0 ? next.value : Buffer.concat([this.buffer, next.value]);
    return true;
  }

  /** Null only at a clean end of input. */
  async read(size: number): Promise<Buffer | null> {
    while (this.buffer.length < size) {
      if (!(await this.fill())) {
        if (this.buffer.length === 0) return null;
        throw refuse("truncated");
      }
    }
    const out = this.buffer.subarray(0, size);
    this.buffer = this.buffer.subarray(size);
    return out;
  }

  async *take(size: number): AsyncGenerator<Buffer> {
    let left = size;
    while (left > 0) {
      if (this.buffer.length === 0 && !(await this.fill())) throw refuse("truncated");
      const part = this.buffer.subarray(0, Math.min(left, this.buffer.length));
      this.buffer = this.buffer.subarray(part.length);
      left -= part.length;
      yield part;
    }
  }

  async skip(size: number): Promise<void> {
    for await (const _ of this.take(size));
  }
}

const cString = (block: Buffer, start: number, length: number) => {
  const field = block.subarray(start, start + length);
  const end = field.indexOf(0);
  return field.subarray(0, end === -1 ? field.length : end).toString("utf8");
};

const octal = (block: Buffer, start: number, length: number) => {
  const text = cString(block, start, length).trim();
  if (!/^[0-7]*$/.test(text)) throw refuse("bad_header");
  return text === "" ? 0 : Number.parseInt(text, 8);
};

function checksumMatches(block: Buffer): boolean {
  let sum = 0;
  for (let index = 0; index < 512; index++) {
    sum += index >= 148 && index < 156 ? 32 : block[index]!;
  }
  return sum === octal(block, 148, 8);
}

/** `<length> <key>=<value>\n` records. */
function parsePax(data: Buffer): Record<string, string> {
  const records: Record<string, string> = {};
  let offset = 0;
  while (offset < data.length) {
    const space = data.indexOf(0x20, offset);
    if (space === -1) break;
    const length = Number(data.subarray(offset, space).toString("utf8"));
    if (!Number.isInteger(length) || length <= 0 || offset + length > data.length) {
      throw refuse("bad_extended_header");
    }
    const record = data.subarray(space + 1, offset + length - 1).toString("utf8");
    const equals = record.indexOf("=");
    if (equals > 0) records[record.slice(0, equals)] = record.slice(equals + 1);
    offset += length;
  }
  return records;
}

/** Archive-relative segments, or null for the archive root itself. */
function archiveSegments(raw: string, limits?: StrictArchiveLimits): ReadonlyArray<string> | null {
  if (raw.startsWith("/")) throw refuse("absolute_path", raw);
  if (limits?.portablePaths === true && /[\\:\u0000-\u001f\u007f]/u.test(raw)) {
    throw refuse("bad_path", raw);
  }
  const segments = raw.split("/").filter((part) => part !== "" && part !== ".");
  if (segments.includes("..")) throw refuse("parent_path", raw);
  if (limits?.depth !== undefined && segments.length > limits.depth) {
    throw refuse("depth_limit", raw);
  }
  return segments.length === 0 ? null : segments;
}

/** AppleDouble files always; with `portablePaths`, Finder's `__MACOSX` and `.DS_Store` too. */
const isFinderMetadata = (segments: ReadonlyArray<string>, limits?: StrictArchiveLimits) =>
  segments.some((segment) => segment.startsWith("._")) ||
  (limits?.portablePaths === true &&
    (segments[0] === "__MACOSX" || segments.at(-1) === ".DS_Store"));

/** The most bytes an archive may unpack to under `expansionRatio`. */
async function expansionCap(
  archivePath: string,
  limits: StrictArchiveLimits | undefined,
): Promise<number> {
  if (limits?.expansionRatio === undefined) return Number.POSITIVE_INFINITY;
  const { size } = await NodeFSP.stat(archivePath);
  return Math.max(size, 1) * limits.expansionRatio;
}

/** Creates every parent below `root` and refuses to write through a link. */
async function prepareParents(
  root: string,
  segments: ReadonlyArray<string>,
  mode: number,
): Promise<void> {
  let current = root;
  for (const segment of segments.slice(0, -1)) {
    current = NodePath.join(current, segment);
    const stat = await NodeFSP.lstat(current).catch(() => null);
    if (stat === null) await NodeFSP.mkdir(current, { mode });
    else if (!stat.isDirectory()) throw refuse("link_write", segments.join("/"));
  }
}

export interface StrictArchiveLimits {
  readonly entries: number;
  readonly fileBytes: number;
  readonly totalBytes: number;
  /** Opt-in: most path components an entry may have. */
  readonly depth?: number;
  /** Opt-in: most unpacked bytes per byte of the archive file. */
  readonly expansionRatio?: number;
  /** Opt-in: refuse `\`, `:` and control characters in paths; skip Finder metadata. */
  readonly portablePaths?: boolean;
  /** Opt-in: the tar is not gzipped. */
  readonly plainTar?: boolean;
  /** Ignore a redundant zero-byte hard link without ever materializing it. */
  readonly omitHardLink?: { readonly name: string; readonly target: string };
}

export const STRICT_ARCHIVE_LIMITS: StrictArchiveLimits = {
  entries: 4096,
  fileBytes: 1024 ** 3,
  totalBytes: 2 * 1024 ** 3,
};

// Extended headers are read into memory; a real path or link name fits well below this.
const STRICT_EXTENDED_HEADER_BYTES = 64 * 1024;

/**
 * Unpacks `archivePath` into the empty folder `destination` and returns the path of the single
 * top-level folder it holds, which `acceptTop` must accept. `strict` turns on strict mode; only
 * strict mode accepts a null `acceptTop`, for archives whose entries sit at the root, and then
 * returns `destination` itself.
 */
export async function extractUpdateArchive(
  archivePath: string,
  destination: string,
  acceptTop: ((name: string) => boolean) | null,
  strict?: StrictArchiveLimits,
): Promise<string> {
  if (acceptTop === null && strict === undefined) throw refuse("top_folder");
  const cap = await expansionCap(archivePath, strict);
  const file = NodeFS.createReadStream(archivePath);
  const source = strict?.plainTar === true ? file : file.pipe(NodeZlib.createGunzip());
  const reader = new ChunkReader((source as AsyncIterable<Buffer>)[Symbol.asyncIterator]());
  const files = new Set<string>();
  const seen = new Set<string>();
  let entries = 0;
  let total = 0;
  let root: string | null = null;
  let pax: Record<string, string> = {};
  let longName: string | null = null;
  let longLink: string | null = null;
  try {
    for (;;) {
      const header = await reader.read(512);
      if (header === null) throw refuse("truncated");
      if (header.every((byte) => byte === 0)) break;
      if (!checksumMatches(header)) throw refuse("bad_checksum");
      const type = String.fromCharCode(header[156]!);
      const ustar = cString(header, 257, 6).startsWith("ustar");
      const prefix = ustar ? cString(header, 345, 155) : "";
      const headerName = cString(header, 0, 100);
      const path = pax.path ?? longName ?? (prefix === "" ? headerName : `${prefix}/${headerName}`);
      const link = pax.linkpath ?? longLink ?? cString(header, 157, 100);
      const size = pax.size === undefined ? octal(header, 124, 12) : Number(pax.size);
      if (!Number.isSafeInteger(size) || size < 0) throw refuse("bad_size");
      const padding = (512 - (size % 512)) % 512;

      if (type === "x" || type === "L" || type === "K") {
        if (strict !== undefined && size > STRICT_EXTENDED_HEADER_BYTES) {
          throw refuse("bad_extended_header");
        }
        const data = (await reader.read(size + padding)) ?? Buffer.alloc(0);
        const body = data.subarray(0, size);
        if (type === "x") Object.assign(pax, parsePax(body));
        else if (type === "L") longName = cString(body, 0, body.length);
        else longLink = cString(body, 0, body.length);
        continue;
      }
      pax = {};
      longName = null;
      longLink = null;
      if (type === "g") {
        await reader.skip(size + padding);
        continue;
      }
      if (strict !== undefined) {
        entries += 1;
        if (entries > strict.entries) throw refuse("entry_limit");
        total += size;
        if (total > strict.totalBytes) throw refuse("total_limit");
        if (total > cap) throw refuse("ratio_limit");
      }

      const segments = archiveSegments(path, strict);
      if (segments === null || isFinderMetadata(segments, strict)) {
        await reader.skip(size + padding);
        continue;
      }
      const top = segments[0]!;
      if (acceptTop !== null && (!acceptTop(top) || (root !== null && root !== top))) {
        throw refuse("top_folder", path);
      }
      root = top;
      const relative = segments.join("/");
      if (strict !== undefined) {
        if (seen.has(relative)) throw refuse("duplicate_entry", relative);
        seen.add(relative);
        if (
          type === "1" &&
          size === 0 &&
          strict.omitHardLink?.name === relative &&
          strict.omitHardLink.target === link &&
          files.has(link)
        )
          continue;
        if (type === "1" || type === "2") throw refuse("link", relative);
        if (size > strict.fileBytes) throw refuse("file_limit", relative);
      }
      const target = NodePath.join(destination, ...segments);
      await prepareParents(destination, segments, strict === undefined ? 0o755 : 0o700);
      const mode = octal(header, 100, 8) & 0o777;

      switch (type) {
        case "5": {
          const existing = await NodeFSP.lstat(target).catch(() => null);
          if (existing === null) {
            await NodeFSP.mkdir(target, { mode: strict === undefined ? mode | 0o700 : 0o700 });
          } else if (!existing.isDirectory()) throw refuse("replaces_file", relative);
          await reader.skip(size + padding);
          break;
        }
        case "0":
        case "\0":
        case "7": {
          const handle = await NodeFSP.open(
            target,
            "wx",
            strict === undefined ? mode | 0o600 : 0o600,
          );
          try {
            for await (const part of reader.take(size)) await handle.write(part);
            if (strict !== undefined) {
              // The open mode is narrowed by the umask; set the owner-only mode explicitly.
              await handle.chmod((mode & 0o111) === 0 ? 0o600 : 0o700);
              await handle.sync();
            }
          } finally {
            await handle.close();
          }
          await reader.skip(padding);
          files.add(relative);
          break;
        }
        case "2": {
          if (link.startsWith("/")) throw refuse("link_outside", relative);
          const resolved = NodePath.posix.normalize(
            NodePath.posix.join(NodePath.posix.dirname(relative), link),
          );
          // A link to the top folder itself would let `link/..` reach its parent.
          if (!resolved.startsWith(`${top}/`)) throw refuse("link_outside", relative);
          await NodeFSP.symlink(link, target);
          await reader.skip(size + padding);
          break;
        }
        case "1": {
          const linked = archiveSegments(link)?.join("/");
          if (linked === undefined || !files.has(linked)) throw refuse("bad_hard_link", relative);
          await NodeFSP.link(NodePath.join(destination, ...linked.split("/")), target);
          await reader.skip(size + padding);
          break;
        }
        default:
          throw refuse("unsupported_entry", relative);
      }
    }
  } finally {
    source.destroy();
    file.destroy();
  }
  if (root === null) throw refuse("empty");
  return acceptTop === null ? destination : NodePath.join(destination, root);
}

const ZIP_END = 0x06054b50;
const ZIP_CENTRAL = 0x02014b50;
const ZIP_LOCAL = 0x04034b50;
const ZIP_END_BYTES = 22;
const ZIP_MAX_COMMENT = 0xffff;
const UNIX_TYPE_MASK = 0o170000;
const UNIX_REGULAR = 0o100000;
const UNIX_DIRECTORY = 0o040000;

interface ZipEntry {
  readonly name: string;
  readonly method: number;
  readonly crc: number;
  readonly compressedSize: number;
  readonly size: number;
  readonly localOffset: number;
  readonly directory: boolean;
  readonly mode: number;
}

/** The central directory, refusing encryption, ZIP64, multi-disk archives and links. */
async function zipEntries(
  handle: NodeFSP.FileHandle,
  limits: StrictArchiveLimits,
): Promise<{ readonly entries: ReadonlyArray<ZipEntry>; readonly directoryStart: number }> {
  const { size } = await handle.stat();
  const tailLength = Math.min(size, ZIP_END_BYTES + ZIP_MAX_COMMENT);
  const tail = Buffer.alloc(tailLength);
  await handle.read(tail, 0, tailLength, size - tailLength);
  let end = -1;
  for (let index = tailLength - ZIP_END_BYTES; index >= 0; index--) {
    if (tail.readUInt32LE(index) === ZIP_END) {
      end = index;
      break;
    }
  }
  if (end === -1) throw refuse("truncated");
  const count = tail.readUInt16LE(end + 10);
  const directorySize = tail.readUInt32LE(end + 12);
  const directoryStart = tail.readUInt32LE(end + 16);
  if (
    tail.readUInt16LE(end + 4) !== 0 ||
    tail.readUInt16LE(end + 6) !== 0 ||
    tail.readUInt16LE(end + 8) !== count ||
    count === 0xffff ||
    directoryStart === 0xffffffff
  ) {
    throw refuse("unsupported_entry");
  }
  if (count > limits.entries) throw refuse("entry_limit");
  if (directoryStart + directorySize > size - tailLength + end) throw refuse("truncated");
  const directory = Buffer.alloc(directorySize);
  await handle.read(directory, 0, directorySize, directoryStart);
  const entries: Array<ZipEntry> = [];
  let offset = 0;
  for (let index = 0; index < count; index++) {
    if (offset + 46 > directory.length || directory.readUInt32LE(offset) !== ZIP_CENTRAL) {
      throw refuse("bad_header");
    }
    const madeBy = directory.readUInt16LE(offset + 4);
    const flags = directory.readUInt16LE(offset + 8);
    const nameLength = directory.readUInt16LE(offset + 28);
    const next = offset + 46 + nameLength + directory.readUInt16LE(offset + 30);
    const following = next + directory.readUInt16LE(offset + 32);
    if (following > directory.length) throw refuse("bad_header");
    const name = directory.subarray(offset + 46, offset + 46 + nameLength).toString("utf8");
    const compressedSize = directory.readUInt32LE(offset + 20);
    const entrySize = directory.readUInt32LE(offset + 24);
    const localOffset = directory.readUInt32LE(offset + 42);
    if ((flags & 1) !== 0) throw refuse("unsupported_entry", name);
    if ([compressedSize, entrySize, localOffset].includes(0xffffffff)) {
      throw refuse("unsupported_entry", name);
    }
    const mode = madeBy >> 8 === 3 ? directory.readUInt32LE(offset + 38) >>> 16 : 0;
    const type = mode & UNIX_TYPE_MASK;
    const directoryEntry = name.endsWith("/");
    if (type !== 0 && type !== (directoryEntry ? UNIX_DIRECTORY : UNIX_REGULAR)) {
      throw refuse(type === 0o120000 ? "link" : "unsupported_entry", name);
    }
    const method = directory.readUInt16LE(offset + 10);
    if (method !== 0 && method !== 8) throw refuse("unsupported_entry", name);
    entries.push({
      name,
      method,
      crc: directory.readUInt32LE(offset + 16),
      compressedSize,
      size: entrySize,
      localOffset,
      directory: directoryEntry,
      mode,
    });
    offset = following;
  }
  return { entries, directoryStart };
}

/** Positional reads leave the shared archive handle open for the next entry. */
async function* compressedChunks(
  handle: NodeFSP.FileHandle,
  start: number,
  length: number,
): AsyncGenerator<Buffer> {
  let position = start;
  let left = length;
  while (left > 0) {
    const buffer = Buffer.alloc(Math.min(64 * 1024, left));
    const { bytesRead } = await handle.read(buffer, 0, buffer.length, position);
    if (bytesRead === 0) throw refuse("truncated");
    position += bytesRead;
    left -= bytesRead;
    yield buffer.subarray(0, bytesRead);
  }
}

async function writeZipEntry(
  handle: NodeFSP.FileHandle,
  entry: ZipEntry,
  directoryStart: number,
  target: string,
): Promise<void> {
  const local = Buffer.alloc(30);
  await handle.read(local, 0, 30, entry.localOffset);
  if (local.readUInt32LE(0) !== ZIP_LOCAL) throw refuse("bad_header", entry.name);
  const start = entry.localOffset + 30 + local.readUInt16LE(26) + local.readUInt16LE(28);
  if (start + entry.compressedSize > directoryStart) throw refuse("truncated", entry.name);
  const output = await NodeFSP.open(target, "wx", 0o600);
  try {
    let written = 0;
    let crc = 0;
    const consume = async (source: AsyncIterable<Buffer>) => {
      for await (const chunk of source) {
        written += chunk.byteLength;
        // The declared size was checked against the limits; never inflate past it.
        if (written > entry.size) throw refuse("bad_size", entry.name);
        crc = NodeZlib.crc32(chunk, crc);
        await output.write(chunk);
      }
    };
    if (entry.compressedSize > 0) {
      const chunks = compressedChunks(handle, start, entry.compressedSize);
      try {
        if (entry.method === 8) {
          await NodeStreamPromises.pipeline(
            NodeStream.Readable.from(chunks),
            NodeZlib.createInflateRaw(),
            consume,
          );
        } else {
          await consume(chunks);
        }
      } catch (error) {
        if (isUpdateArchiveError(error)) throw error;
        throw refuse("truncated", entry.name);
      }
    }
    if (written !== entry.size) throw refuse("bad_size", entry.name);
    if (crc !== entry.crc) throw refuse("bad_checksum", entry.name);
    await output.chmod((entry.mode & 0o111) === 0 ? 0o600 : 0o700);
    await output.sync();
  } finally {
    await output.close();
  }
}

/**
 * Strict mode for a `.zip`, which some publishers ship for macOS: the same path, top-folder,
 * link, duplicate and size rules as `extractUpdateArchive`, stored or deflated entries only.
 */
export async function extractUpdateZip(
  archivePath: string,
  destination: string,
  acceptTop: ((name: string) => boolean) | null,
  limits: StrictArchiveLimits,
): Promise<string> {
  const cap = await expansionCap(archivePath, limits);
  const handle = await NodeFSP.open(archivePath, "r");
  try {
    const { entries, directoryStart } = await zipEntries(handle, limits);
    const seen = new Set<string>();
    let total = 0;
    let root: string | null = null;
    for (const entry of entries) {
      const segments = archiveSegments(entry.name, limits);
      // macOS resource forks are not part of the payload.
      if (segments === null || segments[0] === "__MACOSX" || isFinderMetadata(segments, limits)) {
        continue;
      }
      const top = segments[0]!;
      if (acceptTop !== null && (!acceptTop(top) || (root !== null && root !== top))) {
        throw refuse("top_folder", entry.name);
      }
      root = top;
      const relative = segments.join("/");
      if (seen.has(relative)) throw refuse("duplicate_entry", relative);
      seen.add(relative);
      if (entry.size > limits.fileBytes) throw refuse("file_limit", relative);
      total += entry.size;
      if (total > limits.totalBytes) throw refuse("total_limit");
      if (total > cap) throw refuse("ratio_limit");
      const target = NodePath.join(destination, ...segments);
      await prepareParents(destination, segments, 0o700);
      if (entry.directory) {
        const existing = await NodeFSP.lstat(target).catch(() => null);
        if (existing === null) await NodeFSP.mkdir(target, { mode: 0o700 });
        else if (!existing.isDirectory()) throw refuse("replaces_file", relative);
      } else {
        await writeZipEntry(handle, entry, directoryStart, target);
      }
    }
    if (root === null) throw refuse("empty");
    return acceptTop === null ? destination : NodePath.join(destination, root);
  } finally {
    await handle.close();
  }
}
