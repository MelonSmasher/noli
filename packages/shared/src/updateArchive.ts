// @effect-diagnostics nodeBuiltinImport:off -- Unpacking a gzip tar stream needs node:zlib and file descriptors at the adapter boundary.
/**
 * Unpacks an update `.tar.gz` below one accepted top-level folder: no absolute paths, no `..`,
 * no links leaving that folder, no writes through links. Strict mode (managed tools) refuses all
 * links and duplicates, caps entries and sizes, and keeps files owner-only and fsynced.
 * Refusals throw `UpdateArchiveError` with a stable code; callers word them.
 */
import * as NodeFS from "node:fs";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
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
function archiveSegments(raw: string): ReadonlyArray<string> | null {
  if (raw.startsWith("/")) throw refuse("absolute_path", raw);
  const segments = raw.split("/").filter((part) => part !== "" && part !== ".");
  if (segments.includes("..")) throw refuse("parent_path", raw);
  return segments.length === 0 ? null : segments;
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
 * top-level folder it holds, which `acceptTop` must accept. `strict` turns on strict mode.
 */
export async function extractUpdateArchive(
  archivePath: string,
  destination: string,
  acceptTop: (name: string) => boolean,
  strict?: StrictArchiveLimits,
): Promise<string> {
  const source = NodeFS.createReadStream(archivePath).pipe(NodeZlib.createGunzip());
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
      }

      const segments = archiveSegments(path);
      // AppleDouble metadata from macOS tar is not part of the payload.
      if (segments === null || segments.some((segment) => segment.startsWith("._"))) {
        await reader.skip(size + padding);
        continue;
      }
      const top = segments[0]!;
      if (!acceptTop(top) || (root !== null && root !== top)) throw refuse("top_folder", path);
      root = top;
      const relative = segments.join("/");
      if (strict !== undefined) {
        if (seen.has(relative)) throw refuse("duplicate_entry", relative);
        seen.add(relative);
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
  }
  if (root === null) throw refuse("empty");
  return NodePath.join(destination, root);
}
