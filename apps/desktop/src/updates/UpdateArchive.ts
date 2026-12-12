// @effect-diagnostics nodeBuiltinImport:off -- Unpacking a gzip tar stream needs node:zlib and file descriptors at the adapter boundary.
// @effect-diagnostics extendsNativeError:off -- Archive refusals are thrown inside promise code and surface only as install-error messages.
/**
 * Unpacks a macOS `.app.tar.gz` update without trusting its paths: only entries below one
 * top-level `*.app` folder, no absolute paths, no `..`, no links that leave the bundle and no
 * writes through links. The bundle's code signature is checked after this, so anything the
 * archive carries beyond these rules still has to match the signed bundle.
 */
import * as NodeFS from "node:fs";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import * as NodeZlib from "node:zlib";

import { msg } from "gt-i18n";

import { m } from "../i18n/messages.ts";

export class UpdateArchiveError extends Error {
  override readonly name = "UpdateArchiveError";
}

const truncated = () => m(msg("The update archive is truncated."));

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
        throw new UpdateArchiveError(truncated());
      }
    }
    const out = this.buffer.subarray(0, size);
    this.buffer = this.buffer.subarray(size);
    return out;
  }

  async *take(size: number): AsyncGenerator<Buffer> {
    let left = size;
    while (left > 0) {
      if (this.buffer.length === 0 && !(await this.fill())) {
        throw new UpdateArchiveError(truncated());
      }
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
  if (!/^[0-7]*$/.test(text)) {
    throw new UpdateArchiveError(m(msg("The update archive has a bad header.")));
  }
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
      throw new UpdateArchiveError(m(msg("The update archive has a bad extended header.")));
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
  if (raw.startsWith("/")) {
    throw new UpdateArchiveError(m(msg`The update archive has an absolute path: ${{ path: raw }}`));
  }
  const segments = raw.split("/").filter((part) => part !== "" && part !== ".");
  if (segments.includes("..")) {
    throw new UpdateArchiveError(
      m(msg`The update archive has a path outside the app: ${{ path: raw }}`),
    );
  }
  return segments.length === 0 ? null : segments;
}

/** Creates every parent below `root` and refuses to write through a link. */
async function prepareParents(root: string, segments: ReadonlyArray<string>): Promise<void> {
  let current = root;
  for (const segment of segments.slice(0, -1)) {
    current = NodePath.join(current, segment);
    const stat = await NodeFSP.lstat(current).catch(() => null);
    if (stat === null) await NodeFSP.mkdir(current, { mode: 0o755 });
    else if (!stat.isDirectory()) {
      throw new UpdateArchiveError(
        m(msg`The update archive writes through a link: ${{ path: segments.join("/") }}`),
      );
    }
  }
}

/**
 * Unpacks `archivePath` into the empty folder `destination` and returns the path of the single
 * `.app` bundle it holds.
 */
export async function extractAppArchive(archivePath: string, destination: string): Promise<string> {
  const source = NodeFS.createReadStream(archivePath).pipe(NodeZlib.createGunzip());
  const reader = new ChunkReader((source as AsyncIterable<Buffer>)[Symbol.asyncIterator]());
  const files = new Set<string>();
  let bundle: string | null = null;
  let pax: Record<string, string> = {};
  let longName: string | null = null;
  let longLink: string | null = null;
  try {
    for (;;) {
      const header = await reader.read(512);
      if (header === null) throw new UpdateArchiveError(truncated());
      if (header.every((byte) => byte === 0)) break;
      if (!checksumMatches(header)) {
        throw new UpdateArchiveError(m(msg("The update archive has a bad header checksum.")));
      }
      const type = String.fromCharCode(header[156]!);
      const ustar = cString(header, 257, 6).startsWith("ustar");
      const prefix = ustar ? cString(header, 345, 155) : "";
      const headerName = cString(header, 0, 100);
      const path = pax.path ?? longName ?? (prefix === "" ? headerName : `${prefix}/${headerName}`);
      const link = pax.linkpath ?? longLink ?? cString(header, 157, 100);
      const size = pax.size === undefined ? octal(header, 124, 12) : Number(pax.size);
      if (!Number.isSafeInteger(size) || size < 0) {
        throw new UpdateArchiveError(m(msg("The update archive has a bad entry size.")));
      }
      const padding = (512 - (size % 512)) % 512;

      if (type === "x" || type === "L" || type === "K") {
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

      const segments = archiveSegments(path);
      // AppleDouble metadata from macOS tar is not part of the signed bundle.
      if (segments === null || segments.some((segment) => segment.startsWith("._"))) {
        await reader.skip(size + padding);
        continue;
      }
      const top = segments[0]!;
      if (!top.endsWith(".app") || (bundle !== null && bundle !== top)) {
        throw new UpdateArchiveError(
          m(msg("The update archive must hold exactly one app bundle.")),
        );
      }
      bundle = top;
      const relative = segments.join("/");
      const target = NodePath.join(destination, ...segments);
      await prepareParents(destination, segments);
      const mode = octal(header, 100, 8) & 0o777;

      switch (type) {
        case "5": {
          const existing = await NodeFSP.lstat(target).catch(() => null);
          if (existing === null) await NodeFSP.mkdir(target, { mode: mode | 0o700 });
          else if (!existing.isDirectory()) {
            throw new UpdateArchiveError(
              m(msg`The update archive replaces a file with a folder: ${{ path: relative }}`),
            );
          }
          await reader.skip(size + padding);
          break;
        }
        case "0":
        case "\0":
        case "7": {
          const handle = await NodeFSP.open(target, "wx", mode | 0o600);
          try {
            for await (const part of reader.take(size)) await handle.write(part);
          } finally {
            await handle.close();
          }
          await reader.skip(padding);
          files.add(relative);
          break;
        }
        case "2": {
          if (link.startsWith("/")) {
            throw new UpdateArchiveError(
              m(msg`The update archive links outside the app: ${{ path: relative }}`),
            );
          }
          const resolved = NodePath.posix.normalize(
            NodePath.posix.join(NodePath.posix.dirname(relative), link),
          );
          // A link to the bundle itself would let `link/..` reach its parent.
          if (!resolved.startsWith(`${top}/`)) {
            throw new UpdateArchiveError(
              m(msg`The update archive links outside the app: ${{ path: relative }}`),
            );
          }
          await NodeFSP.symlink(link, target);
          await reader.skip(size + padding);
          break;
        }
        case "1": {
          const linked = archiveSegments(link)?.join("/");
          if (linked === undefined || !files.has(linked)) {
            throw new UpdateArchiveError(
              m(msg`The update archive has a bad hard link: ${{ path: relative }}`),
            );
          }
          await NodeFSP.link(NodePath.join(destination, ...linked.split("/")), target);
          await reader.skip(size + padding);
          break;
        }
        default:
          throw new UpdateArchiveError(
            m(msg`The update archive has an unsupported entry: ${{ path: relative }}`),
          );
      }
    }
  } finally {
    source.destroy();
  }
  if (bundle === null) {
    throw new UpdateArchiveError(m(msg("The update archive holds no app bundle.")));
  }
  return NodePath.join(destination, bundle);
}
