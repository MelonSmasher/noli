import { MeshError, type MeshOpenInEditorInput } from "@noli/contracts";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import * as Exit from "effect/Exit";
import { msg } from "gt-react";

import { toastManager } from "~/components/ui/toast";
import { m } from "~/i18n/messages";

import * as MeshApi from "./api";

const isMeshError = Schema.is(MeshError);

/** A failed editor launch on a paired machine, worded for the user. */
export class MeshEditorError extends Schema.TaggedError<MeshEditorError>()("MeshEditorError", {
  detail: Schema.String,
}) {
  override get message(): string {
    return this.detail;
  }
}

const describeFailure = (cause: Cause.Cause<unknown>): string => {
  const error = Cause.squash(cause);
  return isMeshError(error) && error.reason === "chat_only"
    ? m(msg("This machine allows chat only from this device."))
    : error instanceof Error
      ? error.message
      : m(msg("This machine's server did not answer."));
};

/** Opens a file or folder on a paired machine through this machine's server. */
export const openOverMesh = (
  input: MeshOpenInEditorInput,
): Promise<Exit.Exit<void, MeshEditorError>> =>
  Effect.runPromiseExit(MeshApi.openInEditor(input)).then((exit) =>
    Exit.isSuccess(exit)
      ? Exit.void
      : Exit.fail(new MeshEditorError({ detail: describeFailure(exit.cause) })),
  );

/** {@link openOverMesh}, false with a toast on failure. */
export async function openInEditorOverMesh(input: MeshOpenInEditorInput): Promise<boolean> {
  const exit = await openOverMesh(input);
  if (Exit.isSuccess(exit)) return true;
  toastManager.add({
    type: "error",
    title: m(msg("Could not open the editor")),
    description: describeFailure(exit.cause),
  });
  return false;
}
