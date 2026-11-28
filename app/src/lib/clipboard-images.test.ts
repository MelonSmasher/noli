import { expect, test } from "bun:test";
import { clipboardImageFiles, nativeClipboardImageFiles } from "./clipboard-images";

const image = new File(["png"], "shot.png", { type: "image/png" });
const text = new File(["text"], "notes.txt", { type: "text/plain" });
function transfer(files: File[], items: { kind: string; type: string; getAsFile(): File | null }[]): DataTransfer {
  return { files, items } as unknown as DataTransfer;
}

test("an image exposed in files and items is attached once", () => {
  expect(clipboardImageFiles(transfer([text, image], [
    { kind: "file", type: image.type, getAsFile: () => image },
  ]))).toEqual([image]);
});

test("item-only images are recovered without treating text or null items as images", () => {
  expect(clipboardImageFiles(transfer([], [
    { kind: "string", type: "text/plain", getAsFile: () => text },
    { kind: "file", type: "image/png", getAsFile: () => null },
    { kind: "file", type: image.type, getAsFile: () => image },
  ]))).toEqual([image]);
  expect(clipboardImageFiles(null)).toEqual([]);
});

test("native PNG bytes survive custom protocol and postMessage transports", async () => {
  const bytes = [137, 80, 78, 71, 13, 10, 26, 10, 0, 255];
  for (const transport of [Uint8Array.from(bytes).buffer, bytes]) {
    const files = nativeClipboardImageFiles(transport);
    expect(files).toHaveLength(1);
    expect(files[0]!.type).toBe("image/png");
    expect(Array.from(new Uint8Array(await files[0]!.arrayBuffer()))).toEqual(bytes);
  }
  expect(nativeClipboardImageFiles(new ArrayBuffer(0))).toEqual([]);
  expect(nativeClipboardImageFiles([])).toEqual([]);
});
