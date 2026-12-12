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

/** Opens a folder on a paired machine through this machine's server. False, with a toast, on failure. */
export async function openInEditorOverMesh(input: MeshOpenInEditorInput): Promise<boolean> {
  const exit = await Effect.runPromiseExit(MeshApi.openInEditor(input));
  if (Exit.isSuccess(exit)) return true;
  const error = Cause.squash(exit.cause);
  toastManager.add({
    type: "error",
    title: m(msg("Could not open the editor")),
    description:
      isMeshError(error) && error.reason === "chat_only"
        ? m(msg("This machine allows chat only from this device."))
        : error instanceof Error
          ? error.message
          : m(msg("This machine's server did not answer.")),
  });
  return false;
}
