import * as NodeZlib from "node:zlib";

import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

import { detectSkillFormat, prepareSkill } from "./SkillPrepare.ts";

interface TarEntry {
  readonly name: string;
  /** 0 file, 2 symlink, 3 character device, 5 directory, g pax global header. */
  readonly type?: "0" | "2" | "3" | "5" | "g";
  readonly body?: string | Buffer;
  readonly link?: string;
}

function tarHeader(entry: TarEntry, size: number): Buffer {
  const block = Buffer.alloc(512);
  block.write(entry.name, 0, 100, "utf8");
  block.write("0000644\0", 100);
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

function tar(entries: ReadonlyArray<TarEntry>): Buffer {
  const parts: Array<Buffer> = [];
  for (const entry of entries) {
    const body = Buffer.from(entry.body ?? "");
    parts.push(
      tarHeader(entry, body.length),
      body,
      Buffer.alloc((512 - (body.length % 512)) % 512),
    );
  }
  parts.push(Buffer.alloc(1024));
  return Buffer.concat(parts);
}

interface ZipEntry {
  readonly name: string;
  readonly body?: string;
  readonly encrypted?: boolean;
}

function zip(entries: ReadonlyArray<ZipEntry>): Buffer {
  const locals: Array<Buffer> = [];
  const centrals: Array<Buffer> = [];
  let offset = 0;
  for (const entry of entries) {
    const body = Buffer.from(entry.body ?? "");
    const data = NodeZlib.deflateRawSync(body);
    const name = Buffer.from(entry.name);
    const crc = NodeZlib.crc32(body);
    const flags = entry.encrypted === true ? 1 : 0;
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(flags, 6);
    local.writeUInt16LE(8, 8);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(data.length, 18);
    local.writeUInt32LE(body.length, 22);
    local.writeUInt16LE(name.length, 26);
    const central = Buffer.alloc(46);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE((3 << 8) | 20, 4);
    central.writeUInt16LE(flags, 8);
    central.writeUInt16LE(8, 10);
    central.writeUInt32LE(crc, 16);
    central.writeUInt32LE(data.length, 20);
    central.writeUInt32LE(body.length, 24);
    central.writeUInt16LE(name.length, 28);
    central.writeUInt32LE((0o100644 << 16) >>> 0, 38);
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

const SKILL = "---\nname: my-skill\ndescription: Does a thing\n---\nSteps.\n";
const UNNAMED = "---\ndescription: No name here\n---\nSteps.\n";

/** Prepares `bytes` as an upload named `fileName`; the result or the refusal's message. */
const prepare = (bytes: Buffer, fileName = "skill.bin") =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const root = yield* fs.makeTempDirectoryScoped({ prefix: "noli-skill-prepare-" });
    const file = path.join(root, "upload");
    yield* fs.writeFile(file, bytes);
    const workDirectory = path.join(root, "work");
    yield* fs.makeDirectory(workDirectory);
    const result = yield* Effect.result(prepareSkill({ file, names: [fileName], workDirectory }));
    if (result._tag === "Failure") return { refused: result.failure.message } as const;
    const files = yield* fs.readDirectory(result.success.directory, { recursive: true });
    return { ...result.success, files: files.toSorted() } as const;
  });

const refusedWith = (bytes: Buffer, pattern: RegExp, fileName?: string) =>
  Effect.gen(function* () {
    const outcome = yield* prepare(bytes, fileName);
    expect("refused" in outcome ? outcome.refused : "accepted").toMatch(pattern);
  });

it.layer(NodeServices.layer)("prepareSkill", (it) => {
  it.effect("accepts one skill folder from a .tar.gz, a plain .tar and a .zip", () =>
    Effect.gen(function* () {
      const entries: ReadonlyArray<TarEntry> = [
        { name: "my-skill/", type: "5" },
        { name: "my-skill/SKILL.md", body: SKILL },
        { name: "my-skill/scripts/run.sh", body: "echo hi\n" },
      ];
      for (const bytes of [
        NodeZlib.gzipSync(tar(entries)),
        tar(entries),
        zip([
          { name: "my-skill/SKILL.md", body: SKILL },
          { name: "my-skill/scripts/run.sh", body: "echo hi\n" },
        ]),
      ]) {
        const outcome = yield* prepare(bytes);
        expect(outcome).toMatchObject({ name: "my-skill", description: "Does a thing" });
        expect("files" in outcome && outcome.files).toEqual([
          "SKILL.md",
          "scripts",
          "scripts/run.sh",
        ]);
      }
    }),
  );

  it.effect("names a lone SKILL.md and a root-level archive by frontmatter, and needs one", () =>
    Effect.gen(function* () {
      expect(yield* prepare(Buffer.from(SKILL), "SKILL.md")).toMatchObject({ name: "my-skill" });
      expect(yield* prepare(tar([{ name: "SKILL.md", body: SKILL }]))).toMatchObject({
        name: "my-skill",
      });
      yield* refusedWith(Buffer.from(UNNAMED), /needs a name/u, "SKILL.md");
      yield* refusedWith(tar([{ name: "SKILL.md", body: UNNAMED }]), /needs a name/u);
      yield* refusedWith(
        tar([{ name: "SKILL.md", body: "---\nname: ../escape\n---\n" }]),
        /letters, digits/u,
      );
    }),
  );

  it.effect("refuses paths that leave the folder or do not travel between systems", () =>
    Effect.gen(function* () {
      yield* refusedWith(tar([{ name: "my-skill/../../evil", body: "x" }]), /leaves its folder/u);
      yield* refusedWith(tar([{ name: "/etc/evil", body: "x" }]), /absolute path/u);
      yield* refusedWith(tar([{ name: "my-skill\\evil", body: "x" }]), /backslash/u);
      yield* refusedWith(tar([{ name: "my-skill/c:evil", body: "x" }]), /backslash, colon/u);
      yield* refusedWith(tar([{ name: "my-skill/a\u0007b", body: "x" }]), /control character/u);
      yield* refusedWith(zip([{ name: "my-skill/../evil", body: "x" }]), /leaves its folder/u);
    }),
  );

  it.effect("refuses links, devices, encrypted ZIP entries and duplicates", () =>
    Effect.gen(function* () {
      yield* refusedWith(
        tar([
          { name: "my-skill/SKILL.md", body: SKILL },
          { name: "my-skill/inside", type: "2", link: "SKILL.md" },
        ]),
        /contains a link/u,
      );
      yield* refusedWith(
        tar([
          { name: "my-skill/SKILL.md", body: SKILL },
          { name: "my-skill/tty", type: "3" },
        ]),
        /not a plain file/u,
      );
      yield* refusedWith(
        zip([{ name: "my-skill/SKILL.md", body: SKILL, encrypted: true }]),
        /encrypted/u,
      );
      yield* refusedWith(
        tar([
          { name: "my-skill/SKILL.md", body: SKILL },
          { name: "my-skill/SKILL.md", body: SKILL },
        ]),
        /same path twice/u,
      );
    }),
  );

  it.effect("refuses deep nesting and archives that expand too far", () =>
    Effect.gen(function* () {
      const deep = `my-skill/${"d/".repeat(23)}file`;
      yield* refusedWith(
        tar([
          { name: "my-skill/SKILL.md", body: SKILL },
          { name: deep, body: "x" },
        ]),
        /24 levels/u,
      );
      const bomb = NodeZlib.gzipSync(
        tar([
          { name: "my-skill/SKILL.md", body: SKILL },
          { name: "my-skill/zeros", body: Buffer.alloc(4 * 1024 * 1024) },
        ]),
      );
      yield* refusedWith(bomb, /expands too much/u);
    }),
  );

  it.effect("needs exactly one SKILL.md at the top of one folder", () =>
    Effect.gen(function* () {
      yield* refusedWith(
        tar([
          { name: "a/SKILL.md", body: SKILL },
          { name: "b/notes.txt", body: "x" },
        ]),
        /one skill folder/u,
      );
      yield* refusedWith(
        tar([
          { name: "a/SKILL.md", body: SKILL },
          { name: "a/nested/SKILL.md", body: SKILL },
        ]),
        /more than one SKILL\.md/u,
      );
      yield* refusedWith(tar([{ name: "a/notes.txt", body: "x" }]), /no SKILL\.md/u);
      yield* refusedWith(tar([{ name: "repo/skills/a/SKILL.md", body: SKILL }]), /top of/u);
    }),
  );

  it.effect("skips Finder metadata and a git archive's pax global header", () =>
    Effect.gen(function* () {
      const finder = yield* prepare(
        zip([
          { name: "my-skill/SKILL.md", body: SKILL },
          { name: "my-skill/.DS_Store", body: "finder" },
          { name: "__MACOSX/my-skill/._SKILL.md", body: "fork" },
          { name: "__MACOSX/my-skill/SKILL.md", body: SKILL },
        ]),
      );
      expect(finder).toMatchObject({ name: "my-skill", files: ["SKILL.md"] });

      // `git archive --prefix=my-skill/` writes the commit id in a global header first.
      const comment = "comment=0123456789abcdef0123456789abcdef01234567\n";
      const record = `${comment.length + 3} ${comment}`;
      const gitArchive = NodeZlib.gzipSync(
        tar([
          { name: "pax_global_header", type: "g", body: record },
          { name: "my-skill/", type: "5" },
          { name: "my-skill/SKILL.md", body: SKILL },
        ]),
      );
      expect(yield* prepare(gitArchive, "my-skill.tar.gz")).toMatchObject({
        name: "my-skill",
        files: ["SKILL.md"],
      });
    }),
  );
});

describe("detectSkillFormat", () => {
  it("trusts the content signature, then Content-Disposition, then the first named file", () => {
    const gzip = new Uint8Array([0x1f, 0x8b, 0x08]);
    expect(detectSkillFormat(gzip, { names: ["skill.zip"] })).toBe("tar.gz");
    const text = new TextEncoder().encode("---\nname: x\n---\n");
    expect(
      detectSkillFormat(text, {
        contentDisposition: 'attachment; filename="skill.tar"',
        names: ["https://example.invalid/SKILL.md"],
      }),
    ).toBe("tar");
    expect(
      detectSkillFormat(text, {
        names: ["https://example.invalid/download?id=1", "https://cdn.example.invalid/x/SKILL.md"],
      }),
    ).toBe("skill-md");
    expect(detectSkillFormat(text, { names: ["https://example.invalid/download"] })).toBeNull();
  });
});
