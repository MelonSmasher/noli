import {
  type AccountId,
  type AccountRecord,
  type AccountRenewer,
  type AccountsView,
  FLEET_SECRETS_DOMAIN,
  type FleetPeerStatus,
  type FleetSyncStatus,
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
/**
 * Why the holder's sign-ins do not reach this machine, from what this machine knows for certain:
 * its own Sign-ins switch, and what the holder offered at the last exchange. Nothing when the
 * holder is reached only through another machine, or before any exchange.
 */
export const renewerSharing = (
  holder: string,
  peers: ReadonlyArray<FleetPeerStatus>,
  sharesSignIns: (transport: string) => boolean,
): "off_here" | "off_there" | undefined => {
  const reaching = peers.filter((peer) => peer.author === holder);
  if (reaching.length === 0) return undefined;
  if (!reaching.some((peer) => sharesSignIns(peer.transport))) return "off_here";
  const known = reaching.flatMap((peer) => (peer.offers === undefined ? [] : [peer.offers]));
  return known.length > 0 && known.every((offers) => !offers.includes(FLEET_SECRETS_DOMAIN))
    ? "off_there"
    : undefined;
};

const sharingKey = (peers: ReadonlyArray<FleetPeerStatus>) =>
  peers
    .map((peer) => `${peer.transport}=${peer.author ?? ""}:${(peer.offers ?? ["?"]).join(",")}`)
    .join("|");

/**
 * The account list with the machine that renews each sign-in, the lease holder (§6.2), named as
 * this machine knows the peer. Sent again when the accounts, a peer's name, what a peer shares
 * or a lease change, never per fleet exchange.
 */
export const accountsViewChanges = (input: {
  readonly accounts: Stream.Stream<ReadonlyArray<AccountRecord>>;
  readonly fleetStatus: Stream.Stream<FleetSyncStatus>;
  readonly secretChanges: Stream.Stream<FleetSecretChange>;
  readonly refreshRight: (id: AccountId) => Effect.Effect<FleetRefreshRight, SqlError.SqlError>;
  /** This machine's Sign-ins switch for a transport. */
  readonly sharesSignIns: Effect.Effect<(transport: string) => boolean, SqlError.SqlError>;
}): Stream.Stream<AccountsView> =>
  input.accounts.pipe(
    Stream.zipLatest(
      input.fleetStatus.pipe(
        Stream.map((status) => ({
          names: new Map<string, string>([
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
          peers: status.peers,
        })),
        Stream.changesWith(
          (left, right) =>
            left.names.size === right.names.size &&
            [...left.names].every(([author, name]) => right.names.get(author) === name) &&
            sharingKey(left.peers) === sharingKey(right.peers),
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
    Stream.mapEffect(([[accounts, { names, peers }]]) =>
      Effect.gen(function* () {
        const sharesSignIns = yield* input.sharesSignIns.pipe(
          Effect.orElseSucceed(() => () => true),
        );
        const rows = yield* Effect.forEach(accounts, (account) =>
          input.refreshRight(account.id).pipe(
            Effect.map((right): readonly [string, AccountRenewer] => {
              if (right._tag === "Local") return [account.id, { kind: "this_machine" }];
              const sharing = renewerSharing(right.holder, peers, sharesSignIns);
              return [
                account.id,
                {
                  kind: "peer",
                  name: names.get(right.holder) ?? null,
                  ...(sharing === undefined ? {} : { sharing }),
                },
              ];
            }),
            // An unreadable lease leaves the account without a renewer rather than the list empty.
            Effect.option,
          ),
        );
        return {
          accounts,
          renewers: Object.fromEntries(
            rows.flatMap((row) => (row._tag === "Some" ? [row.value] : [])),
          ),
        };
      }),
    ),
  );
