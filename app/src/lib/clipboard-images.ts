import { invoke, isTauri } from "@tauri-apps/api/core";

/** Use files first; some webviews expose images only as DataTransfer items. */
export function clipboardImageFiles(data: DataTransfer | null): File[] {
  const files = Array.from(data?.files ?? []).filter(file => file.type.startsWith("image/"));
  if (files.length) return files;
  return Array.from(data?.items ?? [])
    .filter(item => item.kind === "file" && item.type.startsWith("image/"))
    .map(item => item.getAsFile())
    .filter((file): file is File => file !== null);
}

/** Tauri uses ArrayBuffer over the custom protocol and number[] over postMessage. */
export function nativeClipboardImageFiles(bytes: ArrayBuffer | number[]): File[] {
  const png = Array.isArray(bytes) ? Uint8Array.from(bytes) : new Uint8Array(bytes);
  return png.byteLength === 0 ? [] : [new File([png], "Clipboard image.png", { type: "image/png" })];
}

/** Raw PNG bytes from the shell; an empty buffer means no image. */
export async function readNativeClipboardImage(): Promise<File[]> {
  if (!isTauri()) return [];
  return nativeClipboardImageFiles(await invoke<ArrayBuffer | number[]>("clipboard_image"));
}
