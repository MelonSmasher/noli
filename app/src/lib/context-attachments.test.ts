import { expect, test } from "bun:test";
import { contextImageId, reconcileContextImages, removeContextImage } from "./context-attachments";
import { contextReferenceSource } from "@melonsmasher/noli-presentation/composer";
import type { ImageAttachment } from "@melonsmasher/noli-contracts";

test("image identities use bytes and MIME, not display names", async () => {
  const image: ImageAttachment = { name: "same.png", mime_type: "image/png", data: btoa("first") };
  expect(await contextImageId(image)).toBe(await contextImageId({ ...image, name: "renamed.png" }));
  expect(await contextImageId(image)).not.toBe(await contextImageId({ ...image, data: btoa("second") }));
  expect(await contextImageId(image)).not.toBe(await contextImageId({ ...image, mime_type: "image/jpeg" }));
});

test("chip deletion removes selected image and undo restores retained actual bytes", async () => {
  const image: ImageAttachment = { name: "picture.png", mime_type: "image/png", data: btoa("actual bytes") };
  const legacy: ImageAttachment = { name: "legacy.png", mime_type: "image/png", data: btoa("legacy bytes") };
  const token = contextReferenceSource({ version: 1, kind: "attachment", label: image.name, mode: "captured", text: "Image bytes attached", source: { attachmentId: await contextImageId(image) } });
  expect((await reconcileContextImages(token, "", [image, legacy], [image, legacy])).images).toEqual([legacy]);
  expect((await reconcileContextImages("", token, [legacy], [image, legacy])).images).toEqual([legacy, image]);
  await expect(reconcileContextImages("", token, [legacy])).rejects.toThrow("no matching image bytes");
});

test("thumbnail removal strips exact matching chips while same-name different bytes remain", async () => {
  const image: ImageAttachment = { name: "picture.png", mime_type: "image/png", data: btoa("first") };
  const other: ImageAttachment = { ...image, data: btoa("second") };
  const makeToken = async (value: ImageAttachment) => contextReferenceSource({ version: 1, kind: "attachment", label: value.name, mode: "captured", text: "Image bytes attached", source: { attachmentId: await contextImageId(value) } });
  const first = await makeToken(image);
  const second = await makeToken(other);
  expect(await removeContextImage(`before ${first} middle ${second} after`, image)).toBe(`before  middle ${second} after`);
});
