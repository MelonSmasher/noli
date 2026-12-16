// oxlint-disable effecttsgo/node-builtin-import -- These tests write real `.tar.gz` fixtures and inspect the unpacked files on disk.
import * as NodeFS from "node:fs";
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeZlib from "node:zlib";

import { afterEach, describe, expect, it } from "@effect/vitest";

import { extractUpdateArchive, extractUpdateZip, STRICT_ARCHIVE_LIMITS } from "./updateArchive.ts";

interface Entry {
  readonly name: string;
  readonly type?: "0" | "1" | "2" | "5" | "x";
  readonly body?: string | Buffer;
  readonly mode?: number;
  readonly link?: string;
  /** A header size that differs from the body, to claim more than is sent. */
  readonly size?: number;
}

function header(entry: Entry, size: number): Buffer {
  const block = Buffer.alloc(512);
  block.write(entry.name, 0, 100, "utf8");
  block.write(`${(entry.mode ?? 0o644).toString(8).padStart(7, "0")}\0`, 100);
  block.write("0000000\0", 108);
  block.write("0000000\0", 116);
  block.write(`${size.toString(8).padStart(11, "0")}\0`, 124);
  block.write("00000000000\0", 136);
  block.fill(" ", 148, 156);
  block.write(entry.type ?? "0", 156);
  block.write(entry.link ?? "", 157, 100, "utf8");
  block.write("ustar\0", 257);
  block.write("00", 263);
  let sum = 0;
  for (const byte of block) sum += byte;
  block.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148);
  return block;
}

function tarGz(entries: ReadonlyArray<Entry>): Buffer {
  const parts: Array<Buffer> = [];
  for (const entry of entries) {
    const body = Buffer.from(entry.body ?? "");
    parts.push(header(entry, entry.size ?? body.length), body);
    parts.push(Buffer.alloc((512 - (body.length % 512)) % 512));
  }
  parts.push(Buffer.alloc(1024));
  return NodeZlib.gzipSync(Buffer.concat(parts));
}

const roots: Array<string> = [];
afterEach(async () => {
  for (const root of roots.splice(0)) await NodeFSP.rm(root, { recursive: true, force: true });
});

async function unpack(entries: ReadonlyArray<Entry>, strict = STRICT_ARCHIVE_LIMITS) {
  const root = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-archive-"));
  roots.push(root);
  const archive = NodePath.join(root, "payload.tar.gz");
  await NodeFSP.writeFile(archive, tarGz(entries));
  const destination = NodePath.join(root, "out");
  await NodeFSP.mkdir(destination);
  return {
    root,
    destination,
    extract: () => extractUpdateArchive(archive, destination, (top) => top === "package", strict),
  };
}

describe("extractUpdateArchive in strict mode", () => {
  it("unpacks files owner-only and keeps the exec bit as 0700", async () => {
    const { destination, extract } = await unpack([
      { name: "package/", type: "5", mode: 0o755 },
      { name: "package/bin/tool", body: "#!/bin/sh\n", mode: 0o755 },
      { name: "package/README", body: "read me", mode: 0o644 },
    ]);
    expect(await extract()).toBe(NodePath.join(destination, "package"));
    const mode = (path: string) => NodeFS.statSync(NodePath.join(destination, path)).mode & 0o777;
    expect(mode("package")).toBe(0o700);
    expect(mode("package/bin")).toBe(0o700);
    expect(mode("package/bin/tool")).toBe(0o700);
    expect(mode("package/README")).toBe(0o600);
  });

  it("refuses symbolic and hard links, even inside the package, and writes nothing through them", async () => {
    const symlink = await unpack([{ name: "package/tool", type: "2", link: "../../escape" }]);
    await expect(symlink.extract()).rejects.toMatchObject({ code: "link", path: "package/tool" });
    expect(NodeFS.existsSync(NodePath.join(symlink.root, "escape"))).toBe(false);

    const inside = await unpack([
      { name: "package/real", body: "x" },
      { name: "package/alias", type: "2", link: "real" },
    ]);
    await expect(inside.extract()).rejects.toMatchObject({ code: "link" });

    const hard = await unpack([
      { name: "package/real", body: "x" },
      { name: "package/copy", type: "1", link: "package/real" },
    ]);
    await expect(hard.extract()).rejects.toMatchObject({ code: "link" });
  });

  it("keeps the default mode's links for desktop updates", async () => {
    const { destination, root } = await unpack([]);
    const archive = NodePath.join(root, "links.tar.gz");
    await NodeFSP.writeFile(
      archive,
      tarGz([
        { name: "package/real", body: "x" },
        { name: "package/alias", type: "2", link: "real" },
      ]),
    );
    await extractUpdateArchive(archive, destination, (top) => top === "package");
    expect(NodeFS.readlinkSync(NodePath.join(destination, "package/alias"))).toBe("real");
  });

  it("refuses a duplicated path", async () => {
    const file = await unpack([
      { name: "package/package.json", body: "{}" },
      { name: "package/package.json", body: "{}" },
    ]);
    await expect(file.extract()).rejects.toMatchObject({
      code: "duplicate_entry",
      path: "package/package.json",
    });
    const folder = await unpack([
      { name: "package/", type: "5" },
      { name: "package/", type: "5" },
    ]);
    await expect(folder.extract()).rejects.toMatchObject({ code: "duplicate_entry" });
  });

  it("refuses more than 4,096 entries", async () => {
    // AppleDouble entries are skipped without touching the disk but still count.
    const entries = Array.from({ length: 4097 }, (_, index) => ({ name: `package/._${index}` }));
    const { extract } = await unpack(entries);
    await expect(extract()).rejects.toMatchObject({ code: "entry_limit" });
  });

  it("refuses a file over 1 GiB from its header, before reading it", async () => {
    const { extract, destination } = await unpack([
      { name: "package/huge", size: STRICT_ARCHIVE_LIMITS.fileBytes + 1 },
    ]);
    await expect(extract()).rejects.toMatchObject({ code: "file_limit", path: "package/huge" });
    expect(NodeFS.existsSync(NodePath.join(destination, "package/huge"))).toBe(false);
  });

  it("refuses more bytes in total than the limit", async () => {
    const { extract } = await unpack(
      [
        { name: "package/a", body: "12345678" },
        { name: "package/b", body: "12345678" },
      ],
      { entries: 10, fileBytes: 8, totalBytes: 12 },
    );
    await expect(extract()).rejects.toMatchObject({ code: "total_limit" });
  });

  it("refuses an oversized extended header without reading it into memory", async () => {
    const { extract } = await unpack([
      { name: "pax", type: "x", size: 1024 * 1024 },
      { name: "package/a", body: "x" },
    ]);
    await expect(extract()).rejects.toMatchObject({ code: "bad_extended_header" });
  });
});

describe("extractUpdateArchive without a top folder", () => {
  it("unpacks root-level entries in strict mode only", async () => {
    const { root, destination } = await unpack([]);
    const archive = NodePath.join(root, "rootless.tar.gz");
    await NodeFSP.writeFile(
      archive,
      tarGz([
        { name: "codex-package.json", body: "{}" },
        { name: "bin/codex", body: "#!/bin/sh\n", mode: 0o755 },
      ]),
    );
    await expect(extractUpdateArchive(archive, destination, null)).rejects.toMatchObject({
      code: "top_folder",
    });
    expect(await extractUpdateArchive(archive, destination, null, STRICT_ARCHIVE_LIMITS)).toBe(
      destination,
    );
    expect(NodeFS.statSync(NodePath.join(destination, "bin/codex")).mode & 0o777).toBe(0o700);
  });
});

interface ZipEntry {
  readonly name: string;
  readonly body?: string;
  /** Unix type and permission bits. */
  readonly mode?: number;
  readonly crc?: number;
  /** A declared size that differs from the body. */
  readonly size?: number;
}

function zip(entries: ReadonlyArray<ZipEntry>): Buffer {
  const locals: Array<Buffer> = [];
  const centrals: Array<Buffer> = [];
  let offset = 0;
  for (const entry of entries) {
    const body = Buffer.from(entry.body ?? "");
    const data = NodeZlib.deflateRawSync(body);
    const name = Buffer.from(entry.name);
    const crc = entry.crc ?? NodeZlib.crc32(body);
    const size = entry.size ?? body.length;
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(8, 8);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(data.length, 18);
    local.writeUInt32LE(size, 22);
    local.writeUInt16LE(name.length, 26);
    const central = Buffer.alloc(46);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE((3 << 8) | 20, 4);
    central.writeUInt16LE(8, 10);
    central.writeUInt32LE(crc, 16);
    central.writeUInt32LE(data.length, 20);
    central.writeUInt32LE(size, 24);
    central.writeUInt16LE(name.length, 28);
    central.writeUInt32LE(((entry.mode ?? 0o100644) << 16) >>> 0, 38);
    central.writeUInt32LE(offset, 42);
    locals.push(local, name, data);
    centrals.push(central, name);
    offset += local.length + name.length + data.length;
  }
  const directory = Buffer.concat(centrals);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(entries.length, 8);
  end.writeUInt16LE(entries.length, 10);
  end.writeUInt32LE(directory.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...locals, directory, end]);
}

async function unzip(entries: ReadonlyArray<ZipEntry>) {
  const { root, destination } = await unpack([]);
  const archive = NodePath.join(root, "payload.zip");
  await NodeFSP.writeFile(archive, zip(entries));
  return {
    destination,
    extract: () =>
      extractUpdateZip(archive, destination, (top) => top === "package", STRICT_ARCHIVE_LIMITS),
  };
}

describe("extractUpdateZip", () => {
  it("unpacks deflated entries owner-only, keeping the exec bit as 0700", async () => {
    const { destination, extract } = await unzip([
      { name: "package/bin/gh", body: "#!/bin/sh\n", mode: 0o100755 },
      { name: "package/LICENSE", body: "MIT" },
      { name: "__MACOSX/package/._LICENSE", body: "resource fork" },
    ]);
    expect(await extract()).toBe(NodePath.join(destination, "package"));
    const stat = (path: string) => NodeFS.statSync(NodePath.join(destination, path));
    expect(stat("package/bin/gh").mode & 0o777).toBe(0o700);
    expect(NodeFS.readFileSync(NodePath.join(destination, "package/LICENSE"), "utf8")).toBe("MIT");
    expect(stat("package/LICENSE").mode & 0o777).toBe(0o600);
    expect(NodeFS.existsSync(NodePath.join(destination, "__MACOSX"))).toBe(false);
  });

  it("refuses links, duplicates, other top folders, bad checksums and lying sizes", async () => {
    const cases: ReadonlyArray<readonly [ReadonlyArray<ZipEntry>, string]> = [
      [[{ name: "package/gh", body: "../../escape", mode: 0o120777 }], "link"],
      [
        [
          { name: "package/gh", body: "a" },
          { name: "package/gh", body: "b" },
        ],
        "duplicate_entry",
      ],
      [[{ name: "other/gh", body: "a" }], "top_folder"],
      [[{ name: "package/../escape", body: "a" }], "parent_path"],
      [[{ name: "package/gh", body: "abc", crc: 1 }], "bad_checksum"],
      [[{ name: "package/gh", body: "a longer body than declared", size: 4 }], "bad_size"],
    ];
    for (const [entries, code] of cases) {
      const { extract } = await unzip(entries);
      await expect(extract()).rejects.toMatchObject({ code });
    }
  });
});
