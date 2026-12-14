import type { ScopedThreadRef } from "@noli/contracts";
import { T, useGT } from "gt-react";
import { ScanSearchIcon } from "lucide-react";

import { readComposerDraftPrompt, useComposerDraftStore } from "../composerDraftStore";
import { composerFloatingLayerProps } from "../components/chat/composerEventScope";
import { Button } from "../components/ui/button";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../components/ui/menu";
import { SharedTooltipTrigger } from "../components/ui/shared-tooltip";
import { type RoleActionEntry, useRoleActions } from "./useRoleActions";

/** The composer's review menu for `threadRef`; nothing without a thread. */
export function ComposerRoleActions(props: { readonly threadRef: ScopedThreadRef | null }) {
  const actions = useRoleActions(props.threadRef);
  if (props.threadRef === null || actions.length === 0) return null;
  return <ComposerRoleActionsMenu threadRef={props.threadRef} actions={actions} />;
}

/**
 * A started action sends what the composer holds as its note, then clears the prompt; anything
 * attached stays for the next message.
 */
export function ComposerRoleActionsMenu(props: {
  readonly threadRef: ScopedThreadRef;
  readonly actions: ReadonlyArray<RoleActionEntry>;
}) {
  const gt = useGT();
  const { threadRef, actions } = props;

  return (
    <div className="me-2">
      <Menu>
        <SharedTooltipTrigger
          render={
            <MenuTrigger
              render={
                <Button type="button" variant="ghost" size="icon-sm" aria-label={gt`Review`} />
              }
            />
          }
          label={
            <>
              <T>Review changes or ask a council. What you typed goes along as a note.</T>
            </>
          }
        >
          <ScanSearchIcon />
        </SharedTooltipTrigger>
        <MenuPopup align="start" {...composerFloatingLayerProps}>
          {actions.map((entry) => (
            <MenuItem
              key={entry.action}
              disabled={entry.disabledReason !== null}
              className="items-start"
              onClick={async () => {
                const note = readComposerDraftPrompt(threadRef) ?? "";
                // Text typed while the turn was sending stays for the next message.
                if ((await entry.run(note)) && readComposerDraftPrompt(threadRef) === note) {
                  useComposerDraftStore.getState().setPrompt(threadRef, "");
                }
              }}
            >
              <entry.icon className="mt-0.5" />
              <span className="flex min-w-0 flex-col">
                <span>{entry.title}</span>
                {entry.disabledReason === null ? null : (
                  <span className="max-w-64 whitespace-normal text-secondary-label text-xs">
                    {entry.disabledReason}
                  </span>
                )}
              </span>
            </MenuItem>
          ))}
        </MenuPopup>
      </Menu>
    </div>
  );
}
