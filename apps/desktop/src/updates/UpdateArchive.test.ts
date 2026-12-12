// oxlint-disable effecttsgo/node-builtin-import -- These adapter tests unpack hand-built tar archives in a temp dir.
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeZlib from "node:zlib";

import { afterEach, describe, expect, it } from "vite-plus/test";

import { extractAppArchive } from "./UpdateArchive.ts";

const temps: Array<string> = [];
afterEach(async () => {
  for (const dir of temps.splice(0)) await NodeFSP.rm(dir, { recursive: true, force: true });
});

interface Entry {
  readonly name: string;
  readonly type: "0" | "2" | "5";
  readonly body?: string;
  readonly link?: string;
  readonly mode?: number;
}

const octal = (value: number, length: number) => `${value.toString(8).padStart(length - 1, "0")}\0`;

function header(entry: Entry, size: number): Buffer {
  const block = Buffer.alloc(512);
  block.write(entry.name, 0, 100);
  block.write(octal(entry.mode ?? (entry.type === "5" ? 0o755 : 0o644), 8), 100);
  block.write(octal(0, 8), 108);
  block.write(octal(0, 8), 116);
  block.write(octal(size, 12), 124);
  block.write(octal(0, 12), 136);
  block.write("        ", 148);
  block.write(entry.type, 156);
  block.write(entry.link ?? "", 157, 100);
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
    parts.push(header(entry, body.length), body, Buffer.alloc((512 - (body.length % 512)) % 512));
  }
  parts.push(Buffer.alloc(1024));
  return NodeZlib.gzipSync(Buffer.concat(parts));
}

async function unpack(entries: ReadonlyArray<Entry>) {
  const dir = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-update-archive-"));
  temps.push(dir);
  const archive = NodePath.join(dir, "payload");
  await NodeFSP.writeFile(archive, tarGz(entries));
  const destination = NodePath.join(dir, "out");
  await NodeFSP.mkdir(destination);
  return { dir, destination, extract: () => extractAppArchive(archive, destination) };
}

describe("extractAppArchive", () => {
  it("unpacks one bundle with its modes and internal links", async () => {
    const { destination, extract } = await unpack([
      { name: "Noli.app/", type: "5" },
      { name: "Noli.app/Contents/MacOS/Noli", type: "0", body: "binary", mode: 0o755 },
      { name: "Noli.app/Contents/Frameworks/A/Versions/A/Lib", type: "0", body: "lib" },
      { name: "Noli.app/Contents/Frameworks/A/Versions/Current", type: "2", link: "A" },
      { name: "._Noli.app", type: "0", body: "apple double" },
    ]);
    const bundle = await extract();
    expect(bundle).toBe(NodePath.join(destination, "Noli.app"));
    const binary = NodePath.join(bundle, "Contents", "MacOS", "Noli");
    expect(await NodeFSP.readFile(binary, "utf8")).toBe("binary");
    expect((await NodeFSP.stat(binary)).mode & 0o111).not.toBe(0);
    expect(
      await NodeFSP.readlink(
        NodePath.join(bundle, "Contents", "Frameworks", "A", "Versions", "Current"),
      ),
    ).toBe("A");
    expect(await NodeFSP.readdir(destination)).toEqual(["Noli.app"]);
  });

  it.each([
    ["an absolute path", [{ name: "/etc/Noli.app/x", type: "0", body: "x" }]],
    ["a parent path", [{ name: "Noli.app/../../escape", type: "0", body: "x" }]],
    ["a link outside the bundle", [{ name: "Noli.app/link", type: "2", link: "../.." }]],
    ["an absolute link", [{ name: "Noli.app/link", type: "2", link: "/etc" }]],
    ["a link to the bundle itself", [{ name: "Noli.app/self", type: "2", link: "." }]],
    [
      "a write through a link",
      [
        { name: "Noli.app/Contents/x", type: "0", body: "x" },
        { name: "Noli.app/inside", type: "2", link: "Contents" },
        { name: "Noli.app/inside/y", type: "0", body: "y" },
      ],
    ],
    [
      "two bundles",
      [
        { name: "Noli.app/x", type: "0", body: "x" },
        { name: "Other.app/x", type: "0", body: "x" },
      ],
    ],
    ["no bundle", [{ name: "Noli/x", type: "0", body: "x" }]],
  ] as const)("refuses %s", async (_, entries) => {
    const { dir, extract } = await unpack(entries);
    await expect(extract()).rejects.toThrow(/update archive/);
    expect(await NodeFSP.readdir(dir)).not.toContain("escape");
  });
});
