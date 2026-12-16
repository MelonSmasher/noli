import type { EnvironmentId } from "@noli/contracts";
import { errorDisplayMessage } from "@noli/client-runtime/errors";
import { resolveAssetUrl } from "@noli/client-runtime/state/assets";
import { attachmentUploadError } from "@noli/client-runtime/state/attachment-uploads";
import {
  deletePendingAttachmentUpload,
  runAttachmentUploadCycle,
} from "@noli/client-runtime/state/attachments";
import * as Effect from "effect/Effect";
import { msg } from "gt-react";

import type { MessageResolver } from "../i18n/messages";
import { appAtomRegistry } from "../rpc/atomRegistry";
import { attachmentEnvironment } from "../state/attachments";
import { readPreparedConnection } from "../state/session";

export type SkillUploadResult =
  | { readonly ok: true; readonly attachmentId: string }
  | { readonly ok: false; readonly message: string };

async function postFile(input: {
  readonly url: string;
  readonly file: File;
  readonly mimeType: string;
  readonly signal: AbortSignal;
  readonly resolve: MessageResolver;
}): Promise<void> {
  const response = await fetch(input.url, {
    method: "POST",
    headers: { "Content-Type": input.mimeType },
    body: input.file,
    signal: input.signal,
  });
  if (!response.ok) {
    throw new Error(input.resolve(msg`Upload rejected (${{ status: response.status }})`));
  }
}

/**
 * Sends a skill file through the signed attachment upload route of the machine that installs it,
 * local or remote; the install then names the attachment.
 */
export async function uploadSkillFile(input: {
  readonly environmentId: EnvironmentId;
  readonly file: File;
  readonly mimeType: string;
  readonly resolve: MessageResolver;
}): Promise<SkillUploadResult> {
  const { environmentId, file, mimeType, resolve } = input;
  const result = await Effect.runPromise(
    runAttachmentUploadCycle({
      registry: appAtomRegistry,
      createUploadUrl: attachmentEnvironment.createUploadUrl,
      remove: attachmentEnvironment.remove,
      environmentId,
      upload: { type: "file", name: file.name, mimeType, sizeBytes: file.size },
      resolveUploadUrl: (relativeUrl) => {
        const connection = readPreparedConnection(environmentId);
        return connection ? resolveAssetUrl(connection.httpBaseUrl, relativeUrl) : null;
      },
      transport: (url) =>
        Effect.tryPromise({
          try: (signal) => postFile({ url, file, mimeType, signal, resolve }),
          catch: attachmentUploadError,
        }),
    }),
  );
  if (result.status === "uploaded") return { ok: true, attachmentId: result.attachmentId };
  if (result.attachmentId !== null) {
    deletePendingAttachmentUpload({
      registry: appAtomRegistry,
      remove: attachmentEnvironment.remove,
      environmentId,
      attachmentId: result.attachmentId,
    });
  }
  if (result.step === "mint") {
    return {
      ok: false,
      message: errorDisplayMessage(result.error, resolve) ?? resolve(msg("Upload could not start")),
    };
  }
  if (result.step === "resolve-url") return { ok: false, message: resolve(msg("Not connected")) };
  return {
    ok: false,
    message: errorDisplayMessage(result.error, resolve) ?? resolve(msg("Upload failed")),
  };
}
