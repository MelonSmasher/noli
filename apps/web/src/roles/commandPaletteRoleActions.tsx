import type { ScopedThreadRef } from "@noli/contracts";

import { ITEM_ICON_CLASS, type CommandPaletteActionItem } from "../components/CommandPalette.logic";
import { useRoleActions } from "./useRoleActions";

/** "Review changes" and "Council review" on the open thread, as palette rows. */
export function useCommandPaletteRoleActions(
  threadRef: ScopedThreadRef | null,
): Array<CommandPaletteActionItem> {
  return useRoleActions(threadRef).map((entry) => ({
    kind: "action",
    value: `role-action:${entry.action}`,
    searchTerms: entry.searchTerms,
    title: entry.title,
    icon: <entry.icon className={ITEM_ICON_CLASS} />,
    ...(entry.disabledReason === null
      ? {}
      : { disabled: true, description: entry.disabledReason, descriptionBelow: true }),
    run: async () => {
      await entry.run();
    },
  }));
}
