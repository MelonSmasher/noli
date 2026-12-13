import { useAtomValue } from "@effect/atom-react";
import {
  type EnvironmentId,
  FLEET_PORTABLE_SETTINGS,
  type FleetConflictView,
  type FleetPortableSetting,
  fleetSettingProvenance,
  type FleetView,
  type ServerSettings,
} from "@noli/contracts";
import { useNavigate } from "@tanstack/react-router";
import { AsyncResult } from "effect/reactivity";
import { useGT } from "gt-react";
import { useRef, useState } from "react";

import { fleet, fleetViewAtomFor } from "~/mesh/fleet";
import { usePrimaryEnvironmentId } from "~/state/environments";
import { useAtomCommand } from "~/state/use-atom-command";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";
import { FleetTargetsPopover } from "./FleetTargetsPopover";

const PORTABLE: ReadonlySet<string> = new Set(FLEET_PORTABLE_SETTINGS);
// The view carries no lock state or default comparison; both only refine the non-fleet states.
const UNKNOWN_LOCAL_STATE = { managed: false, changed: false };
const MARKER_CLASS_NAME =
  "rounded-sm text-3xs text-muted-foreground underline-offset-2 hover:underline disabled:no-underline";

/** This machine's fleet view while mounted; null until it arrives or without a primary server. */
export function useFleetView(environmentId: EnvironmentId | null): FleetView | null {
  return AsyncResult.getOrElse(useAtomValue(fleetViewAtomFor(environmentId)), () => null);
}

/** The element id of a conflict's row under Noli Mesh, so a marker can link to it. */
export const fleetConflictRowId = (conflict: Pick<FleetConflictView, "scope" | "setting">) =>
  `fleet-conflict-${conflict.scope}-${conflict.setting.replaceAll("/", "-")}`;

/**
 * Where a setting's value on this machine comes from across the fleet, with a menu to keep this
 * machine's value, return to the fleet's, or choose the machines it applies to. Shown only for
 * this machine's own settings, once it belongs to a fleet.
 */
export function FleetScopeMarker({
  settingKeys,
}: {
  readonly settingKeys: readonly (keyof ServerSettings)[];
}) {
  const environmentId = usePrimaryEnvironmentId();
  if (environmentId === null || settingKeys.length === 0) return null;
  const setting = settingKeys.find((key): key is FleetPortableSetting => PORTABLE.has(key));
  return setting === undefined ? (
    <MachineOnlyMarker environmentId={environmentId} />
  ) : (
    <ScopeMarker environmentId={environmentId} setting={setting} />
  );
}

function MachineOnlyMarker({ environmentId }: { readonly environmentId: EnvironmentId }) {
  const gt = useGT();
  const view = useFleetView(environmentId);
  if (view === null || view.status.group === null) return null;
  return (
    <SharedTooltipTrigger
      label={gt`This setting is never shared across machines.`}
      render={<span className="text-3xs text-muted-foreground" />}
    >
      {gt`This machine only`}
    </SharedTooltipTrigger>
  );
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
  const [machinesOpen, setMachinesOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  if (view === null || view.status.group === null) return null;
  const provenance = fleetSettingProvenance(view, setting, UNKNOWN_LOCAL_STATE);
  const capable = view.capabilities?.targets === true;
  const conflict =
    provenance === "conflict"
      ? view.conflicts.find(
          (candidate) =>
            candidate.setting === setting || candidate.setting === `targets/${setting}`,
        )
      : undefined;
  const marker =
    provenance === "fleet"
      ? { text: gt`Fleet value`, label: gt`This machine uses the value shared across machines.` }
      : provenance === "override"
        ? {
            text: gt`Overridden here`,
            label: gt`This machine keeps its own value instead of the fleet's.`,
          }
        : provenance === "not-applied"
          ? {
              text: gt`Not applied on this machine`,
              label: gt`The fleet's value skips this machine, so it keeps its own.`,
            }
          : provenance === "conflict"
            ? {
                text: gt`Fleet conflict`,
                label: gt`Machines disagree on this setting. Pick a value under Noli Mesh.`,
              }
            : {
                text: gt`Shared across machines`,
                label: gt`Changes here are shared with every machine in the fleet.`,
              };
  const overridden = provenance === "override";
  return (
    <>
      <Menu>
        <SharedTooltipTrigger
          label={marker.label}
          render={
            <MenuTrigger
              ref={triggerRef}
              render={<button type="button" className={MARKER_CLASS_NAME} />}
            />
          }
        >
          {marker.text}
        </SharedTooltipTrigger>
        <MenuPopup align="start">
          {conflict === undefined ? null : <ConflictLink conflict={conflict} />}
          {provenance === "not-applied" ? null : (
            <MenuItem
              disabled={pending || !canSwitch}
              onClick={async () => {
                setPending(true);
                await setScope({
                  environmentId,
                  input: { setting, scope: overridden ? "fleet" : "machine" },
                });
                setPending(false);
              }}
            >
              {overridden ? gt`Use fleet value` : gt`Keep this machine's value`}
            </MenuItem>
          )}
          <MenuItem disabled={!capable} onClick={() => setMachinesOpen(true)}>
            <span className="flex flex-col">
              <span>{gt`Machines…`}</span>
              {capable ? null : (
                <span className="text-xs text-muted-foreground">
                  {gt`A paired machine needs updating before this can be shared.`}
                </span>
              )}
            </span>
          </MenuItem>
        </MenuPopup>
      </Menu>
      {capable ? (
        <FleetTargetsPopover
          environmentId={environmentId}
          view={view}
          setting={setting}
          open={machinesOpen}
          onOpenChange={setMachinesOpen}
          anchor={triggerRef}
        />
      ) : null}
    </>
  );
}

/** Mounted only while the menu is open, so the marker itself needs no router. */
function ConflictLink({ conflict }: { readonly conflict: FleetConflictView }) {
  const gt = useGT();
  const navigate = useNavigate();
  return (
    <MenuItem
      onClick={() =>
        void navigate({ to: "/settings/connections", hash: fleetConflictRowId(conflict) })
      }
    >
      {gt`Resolve the conflict`}
    </MenuItem>
  );
}
