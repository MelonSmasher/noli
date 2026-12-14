import { useAtomValue } from "@effect/atom-react";
import {
  type AccountRecord,
  accountInstanceId,
  type EnvironmentId,
  type ServerProvider,
} from "@noli/contracts";
import { AsyncResult, Atom } from "effect/reactivity";

import { fleet } from "../mesh/fleet";
import { accounts } from "../state/accounts";
import { waitingFleetAccounts } from "./firstRunSteps.logic";

/** How long a shared sign-in may take to arrive before the first run suggests signing in here. */
const FLEET_SIGN_IN_PATIENCE_MS = 120_000;

// Kept alive from the first time this client sees the account waiting, so every view shares one
// clock and a remount does not restart it.
const patienceOverAtom = Atom.family((key: string) =>
  Atom.make((get) => {
    const timer = setTimeout(() => get.setSelf(true), FLEET_SIGN_IN_PATIENCE_MS);
    get.addFinalizer(() => clearTimeout(timer));
    return false;
  }).pipe(Atom.keepAlive, Atom.withLabel(`first-run:fleet-sign-in-patience:${key}`)),
);

export interface WaitingFleetAccount {
  readonly account: AccountRecord;
  /** The shared sign-in is overdue, so signing in here is offered instead. */
  readonly patienceOver: boolean;
}

const NO_ACCOUNTS: ReadonlyArray<AccountRecord> = [];

const waitingFleetAccountsAtom = Atom.family((environmentId: EnvironmentId) =>
  Atom.make((get): ReadonlyArray<WaitingFleetAccount> => {
    const list =
      AsyncResult.getOrElse(get(accounts.list({ environmentId, input: {} })), () => null)
        ?.accounts ?? NO_ACCOUNTS;
    const view = AsyncResult.getOrElse(get(fleet.view({ environmentId, input: {} })), () => null);
    return waitingFleetAccounts(list, (view?.status.group ?? null) !== null).map((account) => ({
      account,
      patienceOver: get(patienceOverAtom(`${environmentId}:${account.id}`)),
    }));
  }).pipe(Atom.withLabel(`first-run:waiting-fleet-accounts:${environmentId}`)),
);

/** Accounts another machine shared whose sign-in has not reached this one yet. */
export const useWaitingFleetAccounts = (environmentId: EnvironmentId) =>
  useAtomValue(waitingFleetAccountsAtom(environmentId));

interface WelcomeAgentGroups {
  readonly firstClass: ReadonlyArray<ServerProvider>;
  readonly found: ReadonlyArray<ServerProvider>;
  readonly available: ReadonlyArray<ServerProvider>;
}

/**
 * The Welcome page's agents without the instances of accounts still waiting for a shared sign-in,
 * so they offer no sign-in of their own until the patience ends; the first run explains the wait.
 */
export function useWithoutWaitingFleetAgents<Groups extends WelcomeAgentGroups>(
  environmentId: EnvironmentId,
  groups: Groups,
): Groups {
  const waiting = useWaitingFleetAccounts(environmentId);
  const hidden = new Set<string>(
    waiting.flatMap(({ account, patienceOver }) =>
      patienceOver ? [] : [accountInstanceId(account.id)],
    ),
  );
  if (hidden.size === 0) return groups;
  const shown = (provider: ServerProvider) => !hidden.has(provider.instanceId);
  return {
    ...groups,
    firstClass: groups.firstClass.filter(shown),
    found: groups.found.filter(shown),
    available: groups.available.filter(shown),
  };
}
