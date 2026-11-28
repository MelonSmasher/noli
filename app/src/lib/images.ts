import type { ImageAttachment } from "@melonsmasher/noli-contracts";
import { IMAGE_TYPES, MAX_IMAGE_BYTES } from "@melonsmasher/noli-presentation/composer";

export async function readImage(file: File): Promise<ImageAttachment> {
  if (!IMAGE_TYPES.includes(file.type)) throw new Error("Use PNG, JPEG, WebP or GIF images.");
  if (file.size > MAX_IMAGE_BYTES) throw new Error(`${file.name}: images must be 5 MiB or smaller.`);
  if (file.size === 0) throw new Error(`${file.name}: the image is empty.`);
  const url = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(new Error(`Could not read ${file.name}.`));
    reader.readAsDataURL(file);
  });
  const image = new Image();
  image.src = url;
  try { await image.decode(); } catch { throw new Error(`${file.name}: the image cannot be decoded.`); }
  return { name: file.name || "Clipboard image", mime_type: file.type, data: url.slice(url.indexOf(",") + 1) };
}
