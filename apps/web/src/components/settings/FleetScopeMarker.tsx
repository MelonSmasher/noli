import { useAtomValue } from "@effect/atom-react";
import {
  type EnvironmentId,
  FLEET_PORTABLE_SETTINGS,
  type FleetPortableSetting,
  type FleetView,
  type ServerSettings,
} from "@noli/contracts";
import { AsyncResult } from "effect/reactivity";
import { useGT } from "gt-react";
import { useState } from "react";

import { fleet, fleetViewAtomFor } from "~/mesh/fleet";
import { usePrimaryEnvironmentId } from "~/state/environments";
import { useAtomCommand } from "~/state/use-atom-command";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";

const PORTABLE: ReadonlySet<string> = new Set(FLEET_PORTABLE_SETTINGS);

/** This machine's fleet view while mounted; null until it arrives or without a primary server. */
export function useFleetView(environmentId: EnvironmentId | null): FleetView | null {
  return AsyncResult.getOrElse(useAtomValue(fleetViewAtomFor(environmentId)), () => null);
}

/**
 * Whether a replicated setting follows the fleet or stays on this machine, with a way to switch.
 * Shown only for this machine's own settings, once it belongs to a fleet.
 */
export function FleetScopeMarker({
  settingKeys,
}: {
  readonly settingKeys: readonly (keyof ServerSettings)[];
}) {
  const environmentId = usePrimaryEnvironmentId();
  const setting = settingKeys.find((key): key is FleetPortableSetting => PORTABLE.has(key));
  if (setting === undefined || environmentId === null) return null;
  return <ScopeMarker environmentId={environmentId} setting={setting} />;
}

function ScopeMarker({
  environmentId,
  setting,
}: {
  readonly environmentId: EnvironmentId;
  readonly setting: FleetPortableSetting;
}) {
  const gt = useGT();
  const view = useFleetView(environmentId);
  const canSwitch = useAtomValue(fleet.setScope.permissionAtom(environmentId));
  const setScope = useAtomCommand(fleet.setScope);
  const [pending, setPending] = useState(false);
  if (view === null || view.status.group === null) return null;
  const machineOnly = view.machineSettings.includes(setting);
  return (
    <SharedTooltipTrigger
      label={
        machineOnly
          ? gt`Kept on this machine. Select to share it across machines again.`
          : gt`Shared across machines. Select to keep this machine's value for itself.`
      }
      render={
        <button
          type="button"
          className="rounded-sm text-3xs text-muted-foreground underline-offset-2 hover:underline disabled:no-underline"
          disabled={pending || !canSwitch}
          onClick={async () => {
            setPending(true);
            await setScope({
              environmentId,
              input: { setting, scope: machineOnly ? "fleet" : "machine" },
            });
            setPending(false);
          }}
        />
      }
    >
      {machineOnly ? gt`This machine only` : gt`Shared across machines`}
    </SharedTooltipTrigger>
  );
}
