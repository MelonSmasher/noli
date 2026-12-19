import { DOCKER_VOLUME_LIST_ENTRIES_MAX, DOCKER_VOLUME_PREVIEW_BYTES_MAX } from "@noli/contracts";
import { describe, expect, it } from "@effect/vitest";

import { isDockerHelperContainer } from "./DockerResources.ts";
import {
  DockerFileReader,
  DockerListingReader,
  dockerVolumePathParts,
} from "./DockerVolumeFiles.ts";

type TarItem = readonly [name: string, type: "0" | "2" | "5", data?: string, link?: string];

/** A tar as Docker's archive endpoint writes it: ustar headers, padded data, two end blocks. */
function tar(items: ReadonlyArray<TarItem>, end = true): Buffer {
  const parts: Array<Buffer> = [];
  for (const [name, type, data = "", link = ""] of items) {
    const body = Buffer.from(data);
    const header = Buffer.alloc(512);
    header.write(name, 0, 100);
    header.write("0000644\0", 100);
    header.write("0000000\0", 108);
    header.write("0000000\0", 116);
    header.write(`${body.length.toString(8).padStart(11, "0")}\0`, 124);
    header.write("00000000000\0", 136);
    header.write("        ", 148);
    header.write(type, 156);
    header.write(link, 157, 100);
    header.write("ustar\0", 257);
    header.write("00", 263);
    let sum = 0;
    for (const byte of header) sum += byte;
    header.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148);
    parts.push(header, body, Buffer.alloc((512 - (body.length % 512)) % 512));
  }
  if (end) parts.push(Buffer.alloc(1024));
  return Buffer.concat(parts);
}

/** Feeds bytes in small reads, as a socket would, until the reader has what it needs. */
const feed = (reader: { push: (chunk: Uint8Array) => boolean }, bytes: Buffer) => {
  for (let at = 0; at < bytes.length; at += 700) {
    if (!reader.push(bytes.subarray(at, at + 700))) return;
  }
};

describe("Docker volume files", () => {
  it("refuses paths that could leave the volume or follow a final link", () => {
    expect(dockerVolumePathParts("")).toEqual([]);
    expect(dockerVolumePathParts("data/app.log")).toEqual(["data", "app.log"]);
    for (const path of ["/etc", "../x", "a/../b", "a/./b", "dir/", "a//b", "a\u0000b"]) {
      expect(dockerVolumePathParts(path)).toBeNull();
    }
  });

  it("lists a folder's direct entries, with links as links, and knows a cut-off archive", () => {
    const archive = tar([
      ["data/", "5"],
      ["data/a.txt", "0", "hello"],
      ["data/deep/", "5"],
      ["data/deep/inner.txt", "0", "x"],
      ["data/etc", "2", "", "/etc"],
    ]);
    const whole = new DockerListingReader();
    feed(whole, archive);
    expect(whole.complete).toBe(true);
    expect(whole.entries).toEqual([
      { name: "a.txt", type: "file", sizeBytes: 5 },
      { name: "deep", type: "folder" },
      { name: "etc", type: "link", target: "/etc" },
    ]);
    // Docker answered 200 but the folder changed mid-walk: no end blocks.
    const cut = new DockerListingReader();
    feed(cut, archive.subarray(0, archive.length - 1024 - 512));
    expect(cut.complete).toBe(false);
    expect(cut.cutShort).toBe(false);
  });

  it("stops a big folder at the entry cap and says it was cut short", () => {
    const items: Array<TarItem> = [["big/", "5"]];
    for (let index = 0; index <= DOCKER_VOLUME_LIST_ENTRIES_MAX; index += 1) {
      items.push([`big/f${String(index).padStart(4, "0")}`, "0", "x"]);
    }
    const reader = new DockerListingReader();
    feed(reader, tar(items));
    expect(reader.entries).toHaveLength(DOCKER_VOLUME_LIST_ENTRIES_MAX);
    expect(reader.cutShort).toBe(true);
  });

  it("previews text up to the cap, and an early end as changed", () => {
    const small = new DockerFileReader("a.txt");
    feed(small, tar([["a.txt", "0", "héllo\n"]]));
    expect(small.content()).toEqual({ _tag: "text", text: "héllo\n", truncated: false });

    const big = new DockerFileReader("big.log");
    feed(big, tar([["big.log", "0", "y".repeat(DOCKER_VOLUME_PREVIEW_BYTES_MAX + 10)]]));
    const content = big.content();
    expect(content._tag === "text" && content.truncated).toBe(true);

    const binary = new DockerFileReader("b.bin");
    feed(binary, tar([["b.bin", "0", "\u0000\u0001"]]));
    expect(binary.content()).toEqual({ _tag: "binary" });

    // The path became a folder (or another name) under the read.
    const swapped = new DockerFileReader("a.txt");
    feed(swapped, tar([["a.txt/", "5"]]));
    expect(swapped.content()).toEqual({ _tag: "changed" });
  });

  it("hides a helper by its recorded ID, or by name and shape before its ID is known", () => {
    const imageId = `sha256:${"a".repeat(64)}`;
    const listItem = {
      Id: "c1",
      Names: ["/noli-volume-files-1"],
      ImageID: imageId,
      State: "created",
      HostConfig: { NetworkMode: "none" },
      Mounts: [{ Type: "volume", Name: "data", Destination: "/v", RW: false }],
    };
    const pending = {
      rows: new Map([
        [
          "noli-volume-files-1",
          {
            engineId: "e",
            name: "noli-volume-files-1",
            volumeName: "data",
            volumeCreatedAtMs: 0,
            containerId: null,
            createdAtMs: 0,
          },
        ],
      ]),
      ids: new Set<string>(),
      imageId,
    };
    expect(isDockerHelperContainer(pending, listItem)).toBe(true);
    // The same name on anything else (writable, another volume, started) is not hidden.
    expect(isDockerHelperContainer(pending, { ...listItem, State: "running" })).toBe(false);
    expect(
      isDockerHelperContainer(pending, {
        ...listItem,
        Mounts: [{ Type: "volume", Name: "data", Destination: "/v", RW: true }],
      }),
    ).toBe(false);
    expect(
      isDockerHelperContainer(
        { rows: new Map(), ids: new Set(["c1"]), imageId },
        { Id: "c1", Names: ["/anything"] },
      ),
    ).toBe(true);
  });
});
