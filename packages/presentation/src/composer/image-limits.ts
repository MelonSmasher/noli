import type { ImageAttachment } from "@melonsmasher/noli-contracts";

export const IMAGE_TYPES = ["image/png", "image/jpeg", "image/webp", "image/gif"];
export const MAX_IMAGE_BYTES = 5 * 1024 * 1024;
export const MAX_IMAGES = 4;

export function imageUrl(image: ImageAttachment): string {
  return `data:${image.mime_type};base64,${image.data}`;
}
