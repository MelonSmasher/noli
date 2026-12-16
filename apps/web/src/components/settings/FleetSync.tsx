import { useAtomValue } from "@effect/atom-react";
import {
  type EnvironmentId,
  type FleetDesiredValue,
  type FleetPeerStatus,
  type FleetView,
  fleetMachineTransports,
  fleetPeerProblemExcludes,
} from "@noli/contracts";
import { Link } from "@tanstack/react-router";
import { Num, part, Plural, plural, T, useGT, Var } from "gt-react";
import { useState } from "react";

import { fleet } from "~/mesh/fleet";
import { useAtomCommand } from "~/state/use-atom-command";
import { RelativeTime } from "../RelativeTime";
import { Button } from "../ui/button";
import { usePrimaryEnvironmentId } from "~/state/environments";
import { fleetConflictRowId, useFleetView } from "./FleetScopeMarker";
import { MeshSharing } from "./MeshSharing";
import { SettingsRow } from "./settingsLayout";

function PeerSyncText({ peer }: { readonly peer: FleetPeerStatus }) {
  const gt = useGT();
  switch (peer.problem) {
    case "key_changed":
      return gt`Its fleet key changed. Approve the new key to keep syncing.`;
    case "not_allowed":
      // A server chose that when it approved this machine; here the choice was this machine's.
      return peer.direction === "server"
        ? gt`To share with it, choose "Full control and sharing" for this machine in that machine's Noli Mesh settings.`
        : gt`It does not share its settings with this machine.`;
    case "probe_failed":
      return gt`It needs a newer Noli to share settings.`;
    case "group_mismatch":
      return gt`It belongs to a different fleet.`;
    case "recovering":
      return gt`It is recovering its shared settings.`;
    case "unreachable":
      return gt`Settings sync when it next answers.`;
    case "invalid":
      return gt`The last sync failed. It retries on the next change.`;
    case "not_member":
      return gt`Not sharing settings yet.`;
    case null:
      return peer.lastExchangeMs === null ? (
        gt`Waiting for the first settings sync.`
      ) : (
        <>
          {gt`Settings synced`}{" "}
          <RelativeTime timestamp={new Date(peer.lastExchangeMs).toISOString()} />
        </>
      );
  }
}

/**
 * The sync line and the sharing switches for one paired machine, once it is a fleet peer. A
 * machine paired both ways syncs over either transport with one set of grants; this shows the
 * one that syncs.
 */
export function FleetPeerSync({ transport }: { readonly transport: string }) {
  const environmentId = usePrimaryEnvironmentId();
  const view = useFleetView(environmentId);
  if (environmentId === null || view === null) return null;
  const reaching = fleetMachineTransports(transport).flatMap(
    (candidate) => view.status.peers.find((peer) => peer.transport === candidate) ?? [],
  );
  const eligible = (peer: FleetPeerStatus) =>
    peer.author !== null && (peer.problem === null || !fleetPeerProblemExcludes(peer.problem));
  // One transport can be unreachable while the other syncs; show the one that synced last.
  const healthy = reaching
    .filter((peer) => peer.author !== null && peer.problem === null)
    .reduce<FleetPeerStatus | undefined>(
      (best, peer) =>
        best === undefined || (peer.lastExchangeMs ?? 0) > (best.lastExchangeMs ?? 0) ? peer : best,
      undefined,
    );
  const syncing =
    healthy ??
    reaching.find(eligible) ??
    reaching.find((peer) => peer.author !== null) ??
    reaching[0];
  // A key change waiting on the other transport still needs its approval shown here.
  const waitingKey = reaching.filter((peer) => peer !== syncing && peer.problem === "key_changed");
  return (
    <>
      <PeerSync
        environmentId={environmentId}
        view={view}
        transport={syncing?.transport ?? transport}
      />
      {waitingKey.map((peer) => (
        <PeerSync
          key={peer.transport}
          environmentId={environmentId}
          view={view}
          transport={peer.transport}
        />
      ))}
    </>
  );
}

/** Conflicts between machines' choices, as rows under Noli Mesh. */
export function FleetConflictRows() {
  const environmentId = usePrimaryEnvironmentId();
  const view = useFleetView(environmentId);
  if (environmentId === null || view === null) return null;
  return <FleetConflicts environmentId={environmentId} view={view} />;
}

function PeerSync({
  environmentId,
  view,
  transport,
}: {
  readonly environmentId: EnvironmentId;
  readonly view: FleetView;
  readonly transport: string;
}) {
  const gt = useGT();
  const canApprove = useAtomValue(fleet.approveKey.permissionAtom(environmentId));
  const approveKey = useAtomCommand(fleet.approveKey);
  const [pending, setPending] = useState(false);
  const peer = view.status.peers.find((candidate) => candidate.transport === transport);
  if (peer === undefined) return null;
  const run = async (action: () => Promise<unknown>) => {
    setPending(true);
    await action();
    setPending(false);
  };
  return (
    <>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <span>
          <PeerSyncText peer={peer} />
        </span>
        {peer.problem === "key_changed" && canApprove ? (
          <Button
            size="xs"
            variant="outline"
            disabled={pending}
            onClick={() =>
              void run(() =>
                approveKey({
                  environmentId,
                  input: {
                    transport,
                    ...(peer.pendingAuthor === undefined
                      ? {}
                      : { pendingAuthor: peer.pendingAuthor }),
                  },
                }),
              )
            }
          >
            {gt`Approve new key`}
          </Button>
        ) : null}
      </div>
      <MeshSharing environmentId={environmentId} view={view} transport={transport} />
      <UnpairedSourcesText peer={peer} />
    </>
  );
}

function UnpairedSourcesText({ peer }: { readonly peer: FleetPeerStatus }) {
  const gt = useGT();
  const count = peer.unpairedAccountSources ?? 0;
  if (count === 0) return null;
  return (
    <p className="mt-1.5">
      {gt`${plural(
        { count },
        {
          one: part`${{ machine: peer.name }} has accounts from a machine whose sharing does not reach this one. Update Noli on every machine, or pair this machine with the machine they came from.`,
          other: part`${{ machine: peer.name }} has accounts from ${{ count }} machines whose sharing does not reach this one. Update Noli on every machine, or pair this machine with the machines they came from.`,
        },
      )}`}
    </p>
  );
}

/**
 * Why this machine has no accounts when a paired machine holds some: they came from a machine
 * whose sharing does not reach this one, because one side runs an older version or this machine
 * was unpaired from it.
 */
export function FleetUnpairedAccountsHint({
  environmentId,
}: {
  readonly environmentId: EnvironmentId;
}) {
  const isPrimary = usePrimaryEnvironmentId() === environmentId;
  const view = useFleetView(isPrimary ? environmentId : null);
  const holder = view?.status.peers.find((peer) => (peer.unpairedAccountSources ?? 0) > 0);
  const count = holder?.unpairedAccountSources;
  if (holder === undefined || count === undefined) return null;
  return (
    <p className="mt-2">
      <T>
        <Plural
          n={count}
          one={
            <>
              <Var>{holder.name}</Var> has accounts from a machine whose sharing does not reach this
              one. To receive them, update Noli on every machine, or pair this machine with the
              machine they came from in{" "}
              <Link to="/settings/connections" className="underline underline-offset-2">
                Environments
              </Link>
              .
            </>
          }
        >
          <Var>{holder.name}</Var> has accounts from <Num>{count}</Num> machines whose sharing does
          not reach this one. To receive them, update Noli on every machine, or pair this machine
          with the machines they came from in{" "}
          <Link to="/settings/connections" className="underline underline-offset-2">
            Environments
          </Link>
          .
        </Plural>
      </T>
    </p>
  );
}

const valueLabel = (desired: FleetDesiredValue, gt: ReturnType<typeof useGT>) => {
  if (desired.mode === "default") return gt`The default`;
  if (desired.mode === "inherit") return gt`The shared value`;
  if (typeof desired.value === "boolean") return desired.value ? gt`On` : gt`Off`;
  const text = typeof desired.value === "string" ? desired.value : JSON.stringify(desired.value);
  return text.length > 80 ? `${text.slice(0, 79)}…` : text;
};

const TARGETS_PREFIX = "targets/";

/** A machine list chosen for a setting: every machine, or every machine but those it skips. */
const targetsLabel = (
  desired: FleetDesiredValue,
  machineName: (author: string) => string,
  gt: ReturnType<typeof useGT>,
) => {
  const value: unknown = desired.mode === "set" ? desired.value : null;
  const except =
    typeof value === "object" && value !== null && "except" in value && Array.isArray(value.except)
      ? value.except.filter((author): author is string => typeof author === "string")
      : [];
  return except.length === 0
    ? gt`Every machine`
    : gt`Every machine except ${{ machines: except.map(machineName).join(", ") }}`;
};

/** Machines that chose different values; the lower layer stays in effect until one is picked. */
function FleetConflicts({
  environmentId,
  view,
}: {
  readonly environmentId: EnvironmentId;
  readonly view: FleetView;
}) {
  const gt = useGT();
  const canResolve = useAtomValue(fleet.resolveConflict.permissionAtom(environmentId));
  const resolve = useAtomCommand(fleet.resolveConflict);
  const [pending, setPending] = useState(false);
  const peerNames = new Map(
    view.status.peers.flatMap((peer) => (peer.author === null ? [] : [[peer.author, peer.name]])),
  );
  const machineName = (author: string) =>
    author === view.author ? gt`This machine` : (peerNames.get(author) ?? author);
  return view.conflicts.map((conflict) => {
    const targetsOf = conflict.setting.startsWith(TARGETS_PREFIX)
      ? conflict.setting.slice(TARGETS_PREFIX.length)
      : null;
    return (
      <SettingsRow
        key={`${conflict.scope}:${conflict.setting}`}
        id={fleetConflictRowId(conflict)}
        title={
          targetsOf === null
            ? gt`Machines disagree on ${{ setting: conflict.setting }}`
            : gt`Machines disagree on which machines use ${{ setting: targetsOf }}`
        }
        description={
          conflict.scope === "fleet"
            ? gt`Each keeps its own value until you pick one for every machine.`
            : gt`This machine's own value has two versions; pick one.`
        }
      >
        <ul className="space-y-1 pb-2">
          {conflict.candidates.map((candidate) => (
            <li
              key={`${candidate.author}:${candidate.seq}`}
              className="flex items-center justify-between gap-3 text-xs"
            >
              <span className="min-w-0 truncate">
                <span className="font-medium">
                  {targetsOf === null
                    ? valueLabel(candidate.desired, gt)
                    : targetsLabel(candidate.desired, machineName, gt)}
                </span>
                <span className="text-muted-foreground">
                  {" · "}
                  {candidate.machine ?? gt`This machine`}
                </span>
              </span>
              <Button
                size="xs"
                variant="outline"
                disabled={pending || !canResolve}
                onClick={async () => {
                  setPending(true);
                  await resolve({
                    environmentId,
                    input: {
                      scope: conflict.scope,
                      setting: conflict.setting,
                      author: candidate.author,
                      seq: candidate.seq,
                    },
                  });
                  setPending(false);
                }}
              >
                {gt`Use this`}
              </Button>
            </li>
          ))}
        </ul>
      </SettingsRow>
    );
  });
}
