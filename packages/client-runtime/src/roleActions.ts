import {
  anyAccountDriverOf,
  type ModelSelection,
  resolveRoutingRole,
  type RoutingPolicy,
  type ServerProvider,
} from "@noli/contracts";

/** The turns that start a review or a council on the open thread. */
export const ROLE_ACTIONS = ["review", "council"] as const;
export type RoleAction = (typeof ROLE_ACTIONS)[number];

const ROLE_ACTION_SKILLS: Record<RoleAction, string> = {
  review: "review-loop",
  council: "council",
};

const COUNCIL_SEATS = ["council-1", "council-2", "council-3"] as const;

/** Why an action cannot start, for the client to word. */
export type RoleActionBlock =
  | "review-unset"
  | "council-seat-unset"
  | "council-seats-share-provider";

export type RoleActionBlocks = Record<RoleAction, RoleActionBlock | null>;

/**
 * Why each action cannot start under the thread's environment settings, or null when it can.
 * Review needs the review role or a main model it inherits (never Auto); a council needs all
 * three seats on three providers, a provider being the harness an account belongs to.
 */
export function roleActionBlocks(input: {
  readonly policy: RoutingPolicy;
  readonly defaultModelSelection: ModelSelection | null;
  readonly providers: ReadonlyArray<Pick<ServerProvider, "instanceId" | "driver">>;
}): RoleActionBlocks {
  const resolve = (role: "review" | (typeof COUNCIL_SEATS)[number]) =>
    resolveRoutingRole(input.policy, input.defaultModelSelection, role);
  const seats = COUNCIL_SEATS.map((role) => resolve(role)?.selection);
  const providers = new Set(
    seats.flatMap((selection) =>
      selection === undefined
        ? []
        : [
            anyAccountDriverOf(selection.instanceId) ??
              input.providers.find((provider) => provider.instanceId === selection.instanceId)
                ?.driver ??
              selection.instanceId,
          ],
    ),
  );
  return {
    review: resolve("review") === undefined ? "review-unset" : null,
    council: seats.includes(undefined)
      ? "council-seat-unset"
      : providers.size < seats.length
        ? "council-seats-share-provider"
        : null,
  };
}

/** The message an action sends: its skill token, then the user's note when there is one. */
export function roleActionTurnText(action: RoleAction, note = ""): string {
  const trimmed = note.trim();
  const token = `$${ROLE_ACTION_SKILLS[action]}`;
  return trimmed.length === 0 ? token : `${token} ${trimmed}`;
}
