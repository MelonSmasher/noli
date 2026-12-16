import { useAtomValue } from "@effect/atom-react";
import {
  ROLE_ACTIONS,
  type RoleAction,
  type RoleActionBlock,
  type RoleActionBlocks,
  roleActionBlocks,
  roleActionTurnText,
} from "@noli/client-runtime/role-actions";
import type { EnvironmentId, ScopedThreadRef } from "@noli/contracts";
import { Atom } from "effect/reactivity";
import { useGT } from "gt-react";
import { type LucideIcon, ScanSearchIcon, UsersRoundIcon } from "lucide-react";

import { newMessageId } from "~/lib/utils";
import { readThreadShell } from "../state/entities";
import { serverEnvironment } from "../state/server";
import { threadEnvironment } from "../state/threads";
import { useOrchestrationCommand } from "../state/use-orchestration-command";

export interface RoleActionEntry {
  readonly action: RoleAction;
  readonly title: string;
  readonly icon: LucideIcon;
  readonly searchTerms: ReadonlyArray<string>;
  /** Set when the action cannot start; the entry shows it instead of starting. */
  readonly disabledReason: string | null;
  /** Sends the action's turn on the thread; resolves whether it was sent. */
  readonly run: (note?: string) => Promise<boolean>;
}

const ICONS: Record<RoleAction, LucideIcon> = {
  review: ScanSearchIcon,
  council: UsersRoundIcon,
};

const SEARCH_TERMS: Record<RoleAction, ReadonlyArray<string>> = {
  review: ["review", "review changes", "code review", "review-loop"],
  council: ["council", "council review", "second opinion", "review"],
};

// Null until the environment's settings arrive, so nothing is offered before they are known.
const roleActionBlocksAtom = Atom.family((environmentId: EnvironmentId) =>
  Atom.make((get) => {
    const settings = get(serverEnvironment.settingsValueAtom(environmentId));
    if (settings === null) return null;
    return roleActionBlocks({
      policy: settings.accountRouting,
      defaultModelSelection: settings.defaultModelSelection,
      providers: get(serverEnvironment.providersValueAtom(environmentId)) ?? [],
    });
  }).pipe(Atom.withLabel(`web-role-action-blocks:${environmentId}`)),
);
const NO_ROLE_ACTION_BLOCKS_ATOM = Atom.make<RoleActionBlocks | null>(null).pipe(
  Atom.withLabel("web-role-action-blocks:none"),
);

/**
 * "Review changes" and "Council review" for `threadRef`, or none without a thread. Each sends a
 * plain turn naming its skill, so remote environments work the same as local ones.
 */
export function useRoleActions(threadRef: ScopedThreadRef | null): ReadonlyArray<RoleActionEntry> {
  const gt = useGT();
  const blocks = useAtomValue(
    threadRef === null ? NO_ROLE_ACTION_BLOCKS_ATOM : roleActionBlocksAtom(threadRef.environmentId),
  );
  const startTurn = useOrchestrationCommand(threadEnvironment.startTurn);
  if (threadRef === null || blocks === null) return [];

  const titles: Record<RoleAction, string> = {
    review: gt`Review changes`,
    council: gt`Council review`,
  };
  const reasons: Record<RoleActionBlock, string> = {
    "review-unset": gt`Choose a review model or a main model in Settings to review changes.`,
    "council-seat-unset": gt`Set all three council seats in Settings to start a council.`,
    "council-seats-share-provider": gt`Two council seats use the same provider. Give each seat its own provider in Settings.`,
  };
  const run = async (action: RoleAction, note?: string) => {
    const thread = readThreadShell(threadRef);
    if (thread === null) return false;
    const sent = await startTurn({
      environmentId: threadRef.environmentId,
      input: {
        threadId: threadRef.threadId,
        message: {
          messageId: newMessageId(),
          role: "user",
          text: roleActionTurnText(action, note),
          attachments: [],
        },
        runtimeMode: thread.runtimeMode,
        interactionMode: thread.interactionMode,
        createdAt: new Date().toISOString(),
      },
    });
    return sent._tag === "Success";
  };
  return ROLE_ACTIONS.map((action) => {
    const block = blocks[action];
    return {
      action,
      title: titles[action],
      icon: ICONS[action],
      searchTerms: SEARCH_TERMS[action],
      disabledReason: block === null ? null : reasons[block],
      run: (note) => run(action, note),
    };
  });
}
