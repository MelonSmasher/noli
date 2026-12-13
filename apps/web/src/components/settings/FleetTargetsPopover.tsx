import { useAtomValue } from "@effect/atom-react";
import type { EnvironmentId, FleetSetTargetsInput, FleetView } from "@noli/contracts";
import { useGT } from "gt-react";
import { type RefObject, useState } from "react";

import { fleet } from "~/mesh/fleet";
import { useAtomCommand } from "~/state/use-atom-command";
import { Checkbox } from "../ui/checkbox";
import { Popover, PopoverPopup, PopoverTitle } from "../ui/popover";

interface FleetMachine {
  readonly author: string;
  readonly name: string;
}

/** This machine first, then each paired machine with a fleet key, once even when it dials both ways. */
function fleetMachines(view: FleetView, thisMachine: string): readonly FleetMachine[] {
  const machines = new Map<string, FleetMachine>();
  if (view.author !== undefined) {
    machines.set(view.author, { author: view.author, name: thisMachine });
  }
  for (const peer of view.status.peers) {
    if (peer.author !== null && !machines.has(peer.author)) {
      machines.set(peer.author, { author: peer.author, name: peer.name });
    }
  }
  return [...machines.values()];
}

/**
 * One checkbox per fleet machine choosing which of them apply the fleet's value for a setting.
 * A change shows at once and reverts if the server refuses it.
 */
export function FleetTargetsPopover({
  environmentId,
  view,
  setting,
  open,
  onOpenChange,
  anchor,
}: {
  readonly environmentId: EnvironmentId;
  readonly view: FleetView;
  readonly setting: FleetSetTargetsInput["setting"];
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly anchor: RefObject<HTMLElement | null>;
}) {
  const gt = useGT();
  const canSet = useAtomValue(fleet.setTargets.permissionAtom(environmentId));
  const setTargets = useAtomCommand(fleet.setTargets);
  // Shown until the next view arrives, which carries the saved list.
  const [optimistic, setOptimistic] = useState<{
    readonly base: FleetView;
    readonly except: readonly string[];
  } | null>(null);
  const saved = view.targets?.find((target) => target.setting === setting)?.except ?? [];
  const except = optimistic !== null && optimistic.base === view ? optimistic.except : saved;
  const overriding = new Set(
    view.overrides?.find((override) => override.setting === setting)?.machines ?? [],
  );
  const machines = fleetMachines(view, gt`This machine`);

  const toggle = async (author: string, applies: boolean) => {
    const next = (
      applies ? except.filter((entry) => entry !== author) : [...except, author]
    ).toSorted();
    const attempt = { base: view, except: next };
    setOptimistic(attempt);
    const result = await setTargets({ environmentId, input: { setting, except: next } });
    if (result._tag === "Failure") {
      setOptimistic((current) => (current === attempt ? null : current));
    }
  };

  return (
    <Popover open={open} onOpenChange={onOpenChange}>
      <PopoverPopup align="start" width="sm" anchor={anchor}>
        <PopoverTitle>{gt`Machines that use the fleet value`}</PopoverTitle>
        <ul className="mt-3 space-y-2">
          {machines.map((machine) => (
            <li key={machine.author}>
              <label className="flex items-center gap-2 text-sm">
                <Checkbox
                  aria-label={machine.name}
                  checked={!except.includes(machine.author)}
                  disabled={!canSet}
                  onCheckedChange={(checked) => void toggle(machine.author, checked)}
                />
                <span className="min-w-0 truncate">{machine.name}</span>
                {overriding.has(machine.author) ? (
                  <span className="ms-auto shrink-0 text-xs text-muted-foreground">
                    {gt`Keeps its own value`}
                  </span>
                ) : null}
              </label>
            </li>
          ))}
        </ul>
      </PopoverPopup>
    </Popover>
  );
}
