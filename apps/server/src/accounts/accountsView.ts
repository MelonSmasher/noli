import type {
  AccountId,
  AccountRecord,
  AccountRenewer,
  AccountsView,
  FleetSyncStatus,
} from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Stream from "effect/Stream";
import type * as SqlError from "effect/sql/SqlError";

import type { FleetRefreshRight, FleetSecretChange } from "../fleet/FleetSecretSync.ts";

/**
 * The account list with the machine that renews each sign-in, the lease holder (§6.2), named as
 * this machine knows the peer. Sent again when the accounts, a peer's name or a lease change,
 * never per fleet exchange.
 */
export const accountsViewChanges = (input: {
  readonly accounts: Stream.Stream<ReadonlyArray<AccountRecord>>;
  readonly fleetStatus: Stream.Stream<FleetSyncStatus>;
  readonly secretChanges: Stream.Stream<FleetSecretChange>;
  readonly refreshRight: (id: AccountId) => Effect.Effect<FleetRefreshRight, SqlError.SqlError>;
}): Stream.Stream<AccountsView> =>
  input.accounts.pipe(
    Stream.zipLatest(
      input.fleetStatus.pipe(
        Stream.map(
          (status): ReadonlyMap<string, string> =>
            new Map([
              // A machine relayed here renews as the machine that vouched for it names it.
              ...(status.relayed ?? []).flatMap((relayed) =>
                relayed.name.trim() === "" ? [] : [[relayed.author, relayed.name] as const],
              ),
              ...status.peers.flatMap((peer) =>
                peer.author === null || peer.name.trim() === ""
                  ? []
                  : [[peer.author, peer.name] as const],
              ),
            ]),
        ),
        Stream.changesWith(
          (left, right) =>
            left.size === right.size &&
            [...left].every(([author, name]) => right.get(author) === name),
        ),
      ),
    ),
    Stream.zipLatest(
      Stream.concat(
        Stream.succeed(undefined),
        input.secretChanges.pipe(
          Stream.filter((change) => change._tag === "LeaseChanged"),
          Stream.as(undefined),
        ),
      ),
    ),
    Stream.mapEffect(([[accounts, names]]) =>
      Effect.forEach(accounts, (account) =>
        input.refreshRight(account.id).pipe(
          Effect.map((right): readonly [string, AccountRenewer] => [
            account.id,
            right._tag === "Local"
              ? { kind: "this_machine" }
              : { kind: "peer", name: names.get(right.holder) ?? null },
          ]),
          // An unreadable lease leaves the account without a renewer rather than the list empty.
          Effect.option,
        ),
      ).pipe(
        Effect.map((rows) => ({
          accounts,
          renewers: Object.fromEntries(
            rows.flatMap((row) => (row._tag === "Some" ? [row.value] : [])),
          ),
        })),
      ),
    ),
  );
