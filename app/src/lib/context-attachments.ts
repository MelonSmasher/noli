import type { ImageAttachment } from "@melonsmasher/noli-contracts";
import { parseContextReferences, IMAGE_TYPES, MAX_IMAGE_BYTES, MAX_IMAGES } from "@melonsmasher/noli-presentation/composer";

const imageIds = new WeakMap<ImageAttachment, Promise<string>>();

/** Byte identity survives filenames, saved drafts and editor undo. No bytes enter the token. */
export function contextImageId(image: ImageAttachment): Promise<string> {
  const cached = imageIds.get(image);
  if (cached) return cached;
  const pending = (async () => {
    if (!IMAGE_TYPES.includes(image.mime_type) || image.data.length > Math.ceil(MAX_IMAGE_BYTES / 3) * 4) throw new Error("Invalid or oversized context image.");
    const raw = atob(image.data);
    if (!raw.length || raw.length > MAX_IMAGE_BYTES) throw new Error("Invalid or oversized context image.");
    const mime = new TextEncoder().encode(`${image.mime_type}\n`);
    const bytes = new Uint8Array(mime.length + raw.length);
    bytes.set(mime);
    for (let index = 0; index < raw.length; index++) bytes[mime.length + index] = raw.charCodeAt(index);
    const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
    return `sha256:${Array.from(digest, byte => byte.toString(16).padStart(2, "0")).join("")}`;
  })();
  imageIds.set(image, pending);
  return pending;
}

function linkedImageIds(text: string): Set<string> {
  return new Set(parseContextReferences(text).filter(({ reference }) => reference.source.attachmentId).map(({ reference }) => reference.source.attachmentId!));
}

/** Delivery gate: inventories are not attachments until the matching bytes are selected. */
export async function validateContextImages(text: string, images: ImageAttachment[]): Promise<void> {
  const ids = new Set(await Promise.all(images.map(contextImageId)));
  for (const id of linkedImageIds(text)) {
    if (!ids.has(id)) throw new Error("This image context has no matching image bytes. Restore the original image or remove its context chip.");
  }
}

export interface ReconciledContextImages { text: string; images: ImageAttachment[] }

/** The parent retains availableImages per draft so chip undo can restore actual bytes. */
export async function reconcileContextImages(previousText: string, nextText: string, images: ImageAttachment[], availableImages: ImageAttachment[] = images): Promise<ReconciledContextImages> {
  const previous = linkedImageIds(previousText);
  const next = linkedImageIds(nextText);
  const currentIds = await Promise.all(images.map(contextImageId));
  const availableIds = await Promise.all(availableImages.map(contextImageId));
  // Promise.all preserves the exact input array length and order.
  const restored = images.filter((_, index) => !previous.has(currentIds[index]!) || next.has(currentIds[index]!));
  const retainedIds = new Set(await Promise.all(restored.map(contextImageId)));
  for (const id of next) {
    if (retainedIds.has(id)) continue;
    const index = availableIds.indexOf(id);
    if (index < 0) throw new Error("This image context has no matching image bytes. Restore the original image or remove its context chip.");
    // availableIds has the same length/order as availableImages; index >= 0 above.
    restored.push(availableImages[index]!);
    retainedIds.add(id);
  }
  if (restored.length > MAX_IMAGES) throw new Error(`A message supports at most ${MAX_IMAGES} images. Remove an image first.`);
  return { text: nextText, images: restored };
}

/** Thumbnail removal removes every chip for those exact bytes, never similarly named files. */
export async function removeContextImage(text: string, image: ImageAttachment): Promise<string> {
  const id = await contextImageId(image);
  let result = text;
  const references = parseContextReferences(text);
  for (const item of references.reverse()) {
    if (item.reference.source.attachmentId === id) result = result.slice(0, item.start) + result.slice(item.end);
  }
  return result;
}
