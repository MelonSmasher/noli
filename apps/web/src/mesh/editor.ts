import { thrownErrorMessage } from "@noli/client-runtime/errors";
import { MeshError, type MeshOpenInEditorInput, type MeshOpenTerminalInput } from "@noli/contracts";
import * as Cause from "effect/Cause";
import type * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import * as Exit from "effect/Exit";
import { getMessages, msg } from "gt-react";

import { toastManager } from "~/components/ui/toast";
import { requestConfirmDialog } from "~/confirmDialog";
import type { MessageResolver } from "~/i18n/messages";

import * as MeshApi from "./api";
import { withSshConsent } from "./sshConsent";

const isMeshError = Schema.is(MeshError);

/** A failed editor or terminal launch on a paired machine, worded for the user. */
export class MeshEditorError extends Schema.TaggedError<MeshEditorError>()("MeshEditorError", {
  detail: Schema.String,
}) {
  override get message(): string {
    return this.detail;
  }
}

const describeFailure = (cause: Cause.Cause<unknown>, m: MessageResolver): string => {
  const error = Cause.squash(cause);
  if (isMeshError(error) && error.reason === "chat_only") {
    return m(msg("This machine allows chat only from this device."));
  }
  if (isMeshError(error) && error.reason === "ssh_unsupported") {
    return m(msg("Noli on that machine does not serve SSH. Update it there, then try again."));
  }
  return thrownErrorMessage(error, m) ?? m(msg("This machine's server did not answer."));
};

/** Through this machine's server, asking before Noli puts its lines at the top of `~/.ssh/config`. */
const openWithConsent = async (
  open: Effect.Effect<unknown, MeshError>,
): Promise<Exit.Exit<void, MeshEditorError>> => {
  const exit = await withSshConsent(open, {
    needsConsent: (error) => isMeshError(error) && error.reason === "ssh_config_consent",
    ask: async () => {
      const m = await getMessages();
      return (
        requestConfirmDialog(
          m(
            msg(
              "To reach paired machines, editors and terminals need Noli's SSH aliases. Add a few lines for them at the top of ~/.ssh/config?",
            ),
          ),
        ) ?? false
      );
    },
    addLines: MeshApi.refreshSsh,
  });
  if (exit !== "declined" && Exit.isSuccess(exit)) return Exit.void;
  const m = await getMessages();
  if (exit === "declined") {
    return Exit.fail(
      new MeshEditorError({
        detail: m(msg("Noli left ~/.ssh/config unchanged, so it cannot reach that machine.")),
      }),
    );
  }
  return Exit.fail(new MeshEditorError({ detail: describeFailure(exit.cause, m) }));
};

/** Opens a file or folder on a paired machine through this machine's server. */
export const openOverMesh = (input: MeshOpenInEditorInput) =>
  openWithConsent(MeshApi.openInEditor(input));

/** {@link openOverMesh}, false with a toast on failure. */
export async function openInEditorOverMesh(input: MeshOpenInEditorInput): Promise<boolean> {
  const exit = await openOverMesh(input);
  if (Exit.isSuccess(exit)) return true;
  const m = await getMessages();
  toastManager.add({
    type: "error",
    title: m(msg("Could not open the editor")),
    description: describeFailure(exit.cause, m),
  });
  return false;
}

/** Opens a terminal here with a login shell in a folder on a paired machine; false with a toast on failure. */
export async function openTerminalOverMesh(input: MeshOpenTerminalInput): Promise<boolean> {
  const exit = await openWithConsent(MeshApi.openTerminal(input));
  if (Exit.isSuccess(exit)) return true;
  const m = await getMessages();
  toastManager.add({
    type: "error",
    title: m(msg("Could not open the terminal")),
    description: describeFailure(exit.cause, m),
  });
  return false;
}
