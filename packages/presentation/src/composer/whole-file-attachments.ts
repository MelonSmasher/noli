import type { ImageAttachment } from "@melonsmasher/noli-contracts";
import { encodeBase64 } from "./base64";
import { contextReferenceSource, formatContextDelivery, parseContextReferences, type ContextReference } from "./context-references";
import { literalAt } from "./composer-references";
import { IMAGE_TYPES, MAX_IMAGE_BYTES, MAX_IMAGES } from "./image-limits";

export const MAX_TEXT_FILE_BYTES = 120 * 1024;
export const MAX_BINARY_FILE_BYTES = 90 * 1024;
export const MAX_CAPTURED_FILE_BYTES = 512 * 1024;
const encoder = new TextEncoder();

/** What the composer reads from a picked or pasted file; a DOM `File` satisfies it. */
export interface DraftFile {
  readonly name: string;
  readonly type: string;
  readonly size: number;
  arrayBuffer(): Promise<ArrayBuffer>;
}

/** Host image decoding (desktop: FileReader + Image); called only for files that passed validation. */
export type ReadDraftImage<F extends DraftFile> = (file: F) => Promise<ImageAttachment>;

export interface DraftFileAdditions { images: ImageAttachment[]; references: ContextReference[] }

/** Validate the entire batch before loading any bytes. */
export function validateDraftFiles(files: readonly DraftFile[], imageCount: number): void {
  let addedImages = 0;
  for (const file of files) {
    if (file.type.startsWith("image/")) {
      if (!IMAGE_TYPES.includes(file.type)) throw new Error(`${file.name}: use PNG, JPEG, WebP or GIF images.`);
      if (file.size > MAX_IMAGE_BYTES) throw new Error(`${file.name}: images must be 5 MiB or smaller.`);
      if (!file.size) throw new Error(`${file.name}: the image is empty.`);
      addedImages++;
    } else if (file.size > MAX_TEXT_FILE_BYTES) {
      throw new Error(`${file.name}: text files must be 120 KiB or smaller; binary files must be 90 KiB or smaller.`);
    }
  }
  if (imageCount + addedImages > MAX_IMAGES) throw new Error(`Attach up to ${MAX_IMAGES} images per message.`);
}

/** Complete strict UTF-8 only; invalid encoding and non-whitespace controls stay binary. */
function textContents(bytes: Uint8Array): string | null {
  if (bytes.some(byte => byte < 32 && byte !== 9 && byte !== 10 && byte !== 13 || byte === 127)) return null;
  try { return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes); }
  catch { return null; }
}

export async function readWholeFile(file: DraftFile): Promise<ContextReference> {
  validateDraftFiles([file], 0);
  if (file.type.startsWith("image/")) throw new Error(`${file.name}: images use the image attachment lane.`);
  const bytes = new Uint8Array(await file.arrayBuffer());
  const text = textContents(bytes);
  if (text === null && bytes.length > MAX_BINARY_FILE_BYTES) throw new Error(`${file.name}: binary files must be 90 KiB or smaller.`);
  let content: string;
  if (text !== null) content = text;
  // Encoded whole: retain every byte without truncation.
  else content = encodeBase64(bytes);
  const name = file.name || "Attached file";
  const reference: ContextReference = {
    version: 1, kind: "attachment", label: name, mode: "captured", source: { path: name },
    text: `File: ${JSON.stringify(name)}\nMIME type: ${JSON.stringify(file.type || "application/octet-stream")}\nSize: ${bytes.length} bytes\nEncoding: ${text === null ? "base64" : "utf-8"}\n\n${content}`,
  };
  // Includes metadata, escaping, and JSON overhead, not just the file bytes.
  contextReferenceSource(reference);
  return reference;
}

export async function readDraftFiles<F extends DraftFile>(files: readonly F[], imageCount: number, readImage: ReadDraftImage<F>): Promise<DraftFileAdditions> {
  validateDraftFiles(files, imageCount);
  const read = await Promise.all(files.map(async file => IMAGE_TYPES.includes(file.type)
    ? { kind: "image" as const, image: await readImage(file) }
    : { kind: "reference" as const, reference: await readWholeFile(file) }));
  return {
    images: read.flatMap(item => item.kind === "image" ? [item.image] : []),
    references: read.flatMap(item => item.kind === "reference" ? [item.reference] : []),
  };
}

/** Merge against the latest captured draft, never the text from before async reads. */
export function mergeDraftFiles(text: string, images: ImageAttachment[], additions: DraftFileAdditions): { text: string; images: ImageAttachment[] } {
  if (images.length + additions.images.length > MAX_IMAGES) throw new Error(`Attach up to ${MAX_IMAGES} images per message.`);
  const sources = additions.references.map(contextReferenceSource);
  if (sources.length && literalAt(text, text.length)) throw new Error("Close the code literal before attaching files.");
  const prefix = `${text}${text && !/\s$/.test(text) ? " " : ""}`;
  const nextText = sources.length ? `${prefix}${sources.join(" ")} ` : text;
  const references = parseContextReferences(nextText);
  let start = prefix.length;
  for (const source of sources) {
    if (!references.some(reference => reference.start === start && reference.source === source)) throw new Error("Close the code literal before attaching files.");
    start += source.length + 1;
  }
  const capturedBytes = references
    .filter(({ reference }) => reference.kind === "attachment" && reference.mode === "captured" && !reference.source.attachmentId)
    .reduce((size, { reference }) => size + encoder.encode(JSON.stringify(reference)).length, 0);
  if (capturedBytes > MAX_CAPTURED_FILE_BYTES) throw new Error("Captured file attachments exceed 512 KiB. Remove an attachment first.");
  // Delivery retains the encoded source, so both source and expanded contents count.
  formatContextDelivery(nextText);
  return { text: nextText, images: [...images, ...additions.images] };
}
