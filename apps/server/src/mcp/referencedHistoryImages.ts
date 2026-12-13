import { PROVIDER_SEND_TURN_MAX_IMAGE_BYTES } from "@noli/contracts";
import { imageMimeTypeFromBytes } from "@noli/shared/image";
import * as Base64 from "effect/encoding/Base64";
import * as Predicate from "effect/Predicate";
import * as Result from "effect/Result";
import * as Schema from "effect/Schema";
import { McpSchema } from "effect/ai";

/** The bound on one result frame, as on a prompt. */
const MAX_FRAME_BYTES = 30 * 1024 * 1024;
const INVALID_IMAGE = "Invalid or unsupported history image";
const IMAGE_LIMIT = "History image transport limit exceeded; request fewer items";
const FRAME_LIMIT =
  "Referenced history exceeds the 30 MiB image transport limit; request fewer items.";

const isCallToolResult = Schema.is(McpSchema.CallToolResult);

interface HistoryImage {
  readonly itemId: string;
  readonly mimeType: string;
  readonly data?: string;
  readonly image_error?: string;
}

/**
 * A referenced `noli_thread_read` result with its images as native image content after the
 * text: each `images` entry keeps its metadata and names its block by `content_index`, or says
 * why it is missing in `image_error`. The base64 is never sent twice.
 */
export const nativeHistoryImages = <A>(result: A): A | McpSchema.CallToolResult => {
  if (
    !isCallToolResult(result) ||
    result.isError === true ||
    !Predicate.isObject(result.structuredContent) ||
    !Array.isArray(result.structuredContent.images)
  ) {
    return result;
  }
  const { images, ...page } = result.structuredContent as {
    readonly images: ReadonlyArray<HistoryImage>;
  };
  const blocks: Array<McpSchema.ImageContent> = [];
  let imageBytes = 0;
  const entries = images.map(({ data, image_error, ...entry }) => {
    if (image_error !== undefined || data === undefined) {
      return { ...entry, image_error: image_error ?? INVALID_IMAGE };
    }
    const bytes = Result.getOrUndefined(Base64.decode(data));
    const mimeType = bytes === undefined ? null : imageMimeTypeFromBytes(bytes);
    if (
      bytes === undefined ||
      mimeType === null ||
      bytes.length > PROVIDER_SEND_TURN_MAX_IMAGE_BYTES
    ) {
      return { ...entry, image_error: INVALID_IMAGE };
    }
    if (imageBytes + data.length > MAX_FRAME_BYTES) return { ...entry, image_error: IMAGE_LIMIT };
    imageBytes += data.length;
    blocks.push({ type: "image", data: bytes, mimeType });
    // Block zero is the text.
    return { ...entry, mimeType, content_index: blocks.length };
  });
  const metadata = { ...page, images: entries };
  const text = JSON.stringify(metadata);
  if (Buffer.byteLength(text) + imageBytes > MAX_FRAME_BYTES) {
    return new McpSchema.CallToolResult({
      isError: true,
      content: [{ type: "text", text: FRAME_LIMIT }],
    });
  }
  return new McpSchema.CallToolResult({
    isError: false,
    structuredContent: metadata,
    content: [{ type: "text", text }, ...blocks],
  });
};
