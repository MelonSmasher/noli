import { useAtomValue } from "@effect/atom-react";
import {
  type EnvironmentId,
  FLEET_POLICY_DOMAIN,
  type FleetDesiredValue,
  type FleetPeerStatus,
  type FleetView,
} from "@noli/contracts";
import { useGT } from "gt-react";
import { useState } from "react";

import { fleet } from "~/mesh/fleet";
import { useAtomCommand } from "~/state/use-atom-command";
import { RelativeTime } from "../RelativeTime";
import { Button } from "../ui/button";
import { Switch } from "../ui/switch";
import { usePrimaryEnvironmentId } from "~/state/environments";
import { useFleetView } from "./FleetScopeMarker";
import { SettingsRow } from "./settingsLayout";

function PeerSyncText({ peer }: { readonly peer: FleetPeerStatus }) {
  const gt = useGT();
  switch (peer.problem) {
    case "key_changed":
      return gt`Its fleet key changed. Approve the new key to keep syncing.`;
    case "not_allowed":
      return gt`It does not share its settings with this machine.`;
    case "probe_failed":
      return gt`It needs a newer Noli to share settings.`;
    case "group_mismatch":
      return gt`It belongs to a different fleet.`;
    case "recovering":
      return gt`It is recovering its shared settings.`;
    case "unreachable":
      return gt`Offline. Settings sync once it is back.`;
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

/** The sync line and the shared-settings switch for one paired machine, once it is a fleet peer. */
export function FleetPeerSync({ transport }: { readonly transport: string }) {
  const environmentId = usePrimaryEnvironmentId();
  const view = useFleetView(environmentId);
  if (environmentId === null || view === null) return null;
  return <PeerSync environmentId={environmentId} view={view} transport={transport} />;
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
  const canManage = useAtomValue(fleet.setGrant.permissionAtom(environmentId));
  const setGrant = useAtomCommand(fleet.setGrant);
  const approveKey = useAtomCommand(fleet.approveKey);
  const [pending, setPending] = useState(false);
  const peer = view.status.peers.find((candidate) => candidate.transport === transport);
  if (peer === undefined) return null;
  const granted =
    view.grants.find(
      (grant) => grant.transport === transport && grant.domain === FLEET_POLICY_DOMAIN,
    )?.granted ?? true;
  const run = async (action: () => Promise<unknown>) => {
    setPending(true);
    await action();
    setPending(false);
  };
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
      <span>
        <PeerSyncText peer={peer} />
      </span>
      {peer.problem === "key_changed" && canManage ? (
        <Button
          size="xs"
          variant="outline"
          disabled={pending}
          onClick={() => void run(() => approveKey({ environmentId, input: { transport } }))}
        >
          {gt`Approve new key`}
        </Button>
      ) : null}
      <label className="inline-flex items-center gap-1.5">
        <Switch
          size="sm"
          checked={granted}
          disabled={pending || !canManage}
          onCheckedChange={(checked) =>
            void run(() =>
              setGrant({
                environmentId,
                input: { transport, domain: FLEET_POLICY_DOMAIN, granted: Boolean(checked) },
              }),
            )
          }
        />
        {gt`Share settings`}
      </label>
    </div>
  );
}

const valueLabel = (desired: FleetDesiredValue, gt: ReturnType<typeof useGT>) => {
  if (desired.mode === "default") return gt`The default`;
  if (desired.mode === "inherit") return gt`The shared value`;
  if (typeof desired.value === "boolean") return desired.value ? gt`On` : gt`Off`;
  const text = typeof desired.value === "string" ? desired.value : JSON.stringify(desired.value);
  return text.length > 80 ? `${text.slice(0, 79)}…` : text;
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
  return view.conflicts.map((conflict) => (
    <SettingsRow
      key={`${conflict.scope}:${conflict.setting}`}
      title={gt`Machines disagree on ${{ setting: conflict.setting }}`}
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
              <span className="font-medium">{valueLabel(candidate.desired, gt)}</span>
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
  ));
}
