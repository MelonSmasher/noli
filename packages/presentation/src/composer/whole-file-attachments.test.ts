import { expect, test } from "bun:test";
import { contextReferenceSource, formatContextDelivery, parseContextReferences, type ContextReference } from "./context-references";
import type { ImageAttachment } from "@melonsmasher/noli-contracts";
import { MAX_IMAGE_BYTES } from "./image-limits";
import { MAX_BINARY_FILE_BYTES, MAX_CAPTURED_FILE_BYTES, MAX_TEXT_FILE_BYTES, mergeDraftFiles, readDraftFiles, readWholeFile, validateDraftFiles } from "./whole-file-attachments";

const noImages = async (file: File): Promise<ImageAttachment> => { throw new Error(`unexpected image read: ${file.name}`); };

const encoder = new TextEncoder();

function snapshot(size: number, label = "file"): ContextReference {
  const reference: ContextReference = { version: 1, kind: "attachment", label, mode: "captured", source: { path: label }, text: "" };
  reference.text = "a".repeat(size - encoder.encode(JSON.stringify(reference)).length);
  return reference;
}

test("UTF8 capture preserves BOM, unicode, line endings and complete contents", async () => {
  const contents = "\ufeffhéllo 😀\r\n\tend\n";
  const file = new File([contents], "résumé [draft].txt", { type: "text/plain" });
  const reference = await readWholeFile(file);
  const roundtrip = parseContextReferences(contextReferenceSource(reference))[0]!.reference;
  expect(roundtrip).toEqual(reference);
  expect(roundtrip.text.split("\n\n").slice(1).join("\n\n")).toBe(contents);
  expect(roundtrip.text).toContain(`Size: ${encoder.encode(contents).length} bytes`);
  expect(roundtrip.source.path).toBe(file.name);
});

test("valid UTF8 uses text regardless of MIME, with inclusive 120KiB raw limit", async () => {
  const reference = await readWholeFile(new File(["a".repeat(MAX_TEXT_FILE_BYTES)], "data.bin", { type: "application/octet-stream" }));
  expect(reference.text).toContain("Encoding: utf-8");
  expect(reference.text.endsWith("a".repeat(MAX_TEXT_FILE_BYTES))).toBe(true);
  await expect(readWholeFile(new File(["a".repeat(MAX_TEXT_FILE_BYTES + 1)], "too-big.txt"))).rejects.toThrow("120 KiB");
});

test("binary bytes are complete base64, including control bytes and invalid UTF8", async () => {
  for (const bytes of [new Uint8Array([0, 1, 2, 10, 13, 127, 128, 255]), new Uint8Array([0xc3, 0x28]), new Uint8Array([0xe2, 0x82])]) {
    const reference = await readWholeFile(new File([bytes], "raw.bin", { type: "text/plain" }));
    expect(reference.text).toContain("Encoding: base64");
    const decoded = Uint8Array.from(atob(reference.text.split("\n\n")[1]!), char => char.charCodeAt(0));
    expect(decoded).toEqual(bytes);
  }
});

test("90KiB binary boundary is inclusive and never truncated", async () => {
  const bytes = new Uint8Array(MAX_BINARY_FILE_BYTES);
  bytes[bytes.length - 1] = 255;
  const reference = await readWholeFile(new File([bytes], "raw.bin"));
  expect(atob(reference.text.split("\n\n")[1]!).length).toBe(MAX_BINARY_FILE_BYTES);
  await expect(readWholeFile(new File([new Uint8Array(MAX_BINARY_FILE_BYTES + 1)], "too-big.bin"))).rejects.toThrow("90 KiB");
});

test("empty nonimage file remains a complete captured file", async () => {
  const reference = await readWholeFile(new File([], "empty.txt"));
  expect(reference.text).toContain("Size: 0 bytes\nEncoding: utf-8\n\n");
});

test("JSON escaping and metadata count toward each 128KiB record limit", async () => {
  await expect(readWholeFile(new File(["\n".repeat(MAX_TEXT_FILE_BYTES)], "escaped.txt"))).rejects.toThrow("128 KiB");
  expect(() => contextReferenceSource(snapshot(128 * 1024))).not.toThrow();
  expect(() => contextReferenceSource(snapshot(128 * 1024 + 1))).toThrow("128 KiB");
});

test("oversize and unsupported images fail preflight without reading any batch bytes", async () => {
  let reads = 0;
  const valid = new File(["hello"], "valid.txt");
  Object.defineProperty(valid, "arrayBuffer", { value: async () => { reads++; return encoder.encode("hello").buffer; } });
  for (const invalid of [
    new File([new Uint8Array(MAX_TEXT_FILE_BYTES + 1)], "huge.txt"),
    new File(["svg"], "drawing.svg", { type: "image/svg+xml" }),
    new File([new Uint8Array(MAX_IMAGE_BYTES + 1)], "huge.png", { type: "image/png" }),
    new File([], "empty.png", { type: "image/png" }),
  ]) await expect(readDraftFiles([valid, invalid], 0, async file => { reads++; return noImages(file); })).rejects.toThrow();
  expect(reads).toBe(0);
});

test("nonimages do not consume four-image slots and unsupported images never become base64 files", () => {
  expect(() => validateDraftFiles([new File(["text"], "notes.txt")], 4)).not.toThrow();
  expect(() => validateDraftFiles([new File(["png"], "image.png", { type: "image/png" })], 4)).toThrow("4 images");
  expect(() => validateDraftFiles([new File(["svg"], "drawing.svg", { type: "image/svg+xml" })], 0)).toThrow("PNG");
});


test("deferred file reads merge with current text and preserve existing chip contents", async () => {
  const existing = contextReferenceSource(snapshot(256, "old"));
  const gate = Promise.withResolvers<ArrayBufferLike>();
  const file = new File(["new bytes"], "new.txt");
  Object.defineProperty(file, "arrayBuffer", { value: () => gate.promise });
  const pending = readDraftFiles([file], 0, noImages);
  const current = `${existing} concurrent typing`;
  gate.resolve(encoder.encode("new bytes").buffer);
  const merged = mergeDraftFiles(current, [], await pending);
  expect(merged.text.startsWith(`${existing} concurrent typing `)).toBe(true);
  expect(parseContextReferences(merged.text).map(item => item.reference.label)).toEqual(["old", "new.txt"]);
});

test("file insertion rejects unfinished code without hiding bytes or bypassing bounds", async () => {
  const reference = await readWholeFile(new File(["exact file bytes"], "notes.txt"));
  const existing = contextReferenceSource(snapshot(256, "existing"));
  for (const text of ["```\nwork in progress", "`unfinished", "~~~\nunfinished", `${existing} \n\`\`\`\nunfinished`, "trailing escape\\"]) {
    expect(() => mergeDraftFiles(text, [], { images: [], references: [reference] })).toThrow("Close the code literal");
  }
  const merged = mergeDraftFiles("```\nfinished\n```\n", [], { images: [], references: [reference] });
  expect(parseContextReferences(merged.text)[0]!.reference.text).toContain("exact file bytes");
  expect(formatContextDelivery(merged.text)).toContain("Encoding: utf-8\n\nexact file bytes");
});

test("atomic backtick file labels do not prevent subsequent file capture", async () => {
  const first = await readWholeFile(new File(["first bytes"], "a`b.txt"));
  const second = await readWholeFile(new File(["second bytes"], "notes.txt"));
  const initial = mergeDraftFiles("", [], { images: [], references: [first] });
  const merged = mergeDraftFiles(initial.text, [], { images: [], references: [second] });
  expect(parseContextReferences(merged.text).map(item => item.reference.label)).toEqual(["a`b.txt", "notes.txt"]);
  expect(formatContextDelivery(merged.text)).toContain("second bytes");
  expect(() => mergeDraftFiles(`${initial.text}\`unfinished`, [], { images: [], references: [second] })).toThrow("Close the code literal");
});

test("aggregate captured JSON counts all distinct files, independent of per-file bounds", () => {
  const references = Array.from({ length: 5 }, (_, index) => snapshot(110 * 1024, `file-${index}`));
  const before = references.slice(0, 4).map(contextReferenceSource).join(" ");
  expect(() => mergeDraftFiles(before, [], { images: [], references: [references[4]!] })).toThrow("512 KiB");
  const merged = mergeDraftFiles("", [], { images: [], references: references.slice(0, 3) });
  expect(parseContextReferences(merged.text).map(item => item.reference.label)).toEqual(["file-0", "file-1", "file-2"]);
});

test("captured file aggregate excludes unrelated context and byte-backed image chips", () => {
  const unrelated = Array.from({ length: 3 }, (_, index) => ({ ...snapshot(100 * 1024, `quote-${index}`), kind: "quote" as const }));
  const image = { ...snapshot(100 * 1024, "image"), source: { attachmentId: "sha256:image" } };
  const before = [...unrelated, image].map(contextReferenceSource).join(" ");
  const merged = mergeDraftFiles(before, [], { images: [], references: [snapshot(100 * 1024, "new")] });
  expect(parseContextReferences(merged.text).at(-1)!.reference.label).toBe("new");
});

test("file IO rejection exposes no partial batch to commit", async () => {
  const broken = new File(["unreadable"], "broken.txt");
  Object.defineProperty(broken, "arrayBuffer", { value: () => Promise.reject(new Error("read failed")) });
  await expect(readDraftFiles([new File(["ok"], "good.txt"), broken], 0, noImages)).rejects.toThrow("read failed");
});

test("supported images go to the host image reader; everything else is captured as a file", async () => {
  const decoded: string[] = [];
  const readImage = async (file: File): Promise<ImageAttachment> => { decoded.push(file.name); return { name: file.name, mime_type: file.type, data: "AA==" }; };
  const additions = await readDraftFiles([
    new File(["png"], "shot.png", { type: "image/png" }),
    new File(["notes"], "notes.txt", { type: "text/plain" }),
    new File(["gif"], "anim.gif", { type: "image/gif" }),
  ], 0, readImage);
  expect(decoded).toEqual(["shot.png", "anim.gif"]);
  expect(additions.images.map(image => image.name)).toEqual(["shot.png", "anim.gif"]);
  expect(additions.references.map(reference => reference.label)).toEqual(["notes.txt"]);
  await expect(readDraftFiles([new File(["png"], "shot.png", { type: "image/png" })], 4, readImage)).rejects.toThrow("4 images");
  expect(decoded).toEqual(["shot.png", "anim.gif"]);
});

test("expanded delivery includes encoded chip overhead and fails before merging images or text", () => {
  const reference = snapshot(120 * 1024);
  reference.text = "😀".repeat(Math.floor(reference.text.length / 4));
  const images = [{ name: "existing.png", mime_type: "image/png", data: "AA==" }];
  const additions = { images: [{ name: "new.png", mime_type: "image/png", data: "AQ==" }], references: [reference] };
  const original = "x".repeat(1024 * 1024 - 300 * 1024);
  expect(() => mergeDraftFiles(original, images, additions)).toThrow("1 MiB");
  expect(images.length).toBe(1);
});

test("exact expanded delivery boundary is inclusive including encoded source", () => {
  const reference = snapshot(256);
  const token = `${contextReferenceSource(reference)} `;
  const fixed = encoder.encode(formatContextDelivery(token)).length;
  const exact = "a".repeat(1024 * 1024 - fixed - 1);
  const merged = mergeDraftFiles(exact, [], { images: [], references: [reference] });
  expect(encoder.encode(formatContextDelivery(merged.text)).length).toBe(1024 * 1024);
  expect(() => mergeDraftFiles(`${exact}a`, [], { images: [], references: [reference] })).toThrow("1 MiB");
});
