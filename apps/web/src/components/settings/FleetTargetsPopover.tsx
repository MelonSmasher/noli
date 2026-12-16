import { useAtomValue } from "@effect/atom-react";
import type { EnvironmentId, FleetSetTargetsInput, FleetView } from "@noli/contracts";
import { AsyncResult } from "effect/reactivity";
import { useGT } from "gt-react";
import { type RefObject, useState } from "react";

import { cn } from "~/lib/utils";
import { fleet } from "~/mesh/fleet";
import { useMeshPresence } from "~/mesh/presence";
import { meshTransportOnline } from "~/mesh/presence.logic";
import { meshStatusAtomFor } from "~/mesh/state";
import { usePrimaryEnvironmentId } from "~/state/environments";
import { useAtomCommand } from "~/state/use-atom-command";
import { RelativeTime } from "../RelativeTime";
import { Checkbox } from "../ui/checkbox";
import { Popover, PopoverPopup, PopoverTitle } from "../ui/popover";

interface FleetMachine {
  readonly author: string;
  readonly name: string;
  /** How this machine reaches it; none for this machine itself. */
  readonly transports: ReadonlyArray<string>;
  readonly lastExchangeMs: number | null;
}

/** This machine first, then each paired machine with a fleet key, once even when it dials both ways. */
function fleetMachines(view: FleetView, thisMachine: string): readonly FleetMachine[] {
  const machines = new Map<string, FleetMachine>();
  if (view.author !== undefined) {
    machines.set(view.author, {
      author: view.author,
      name: thisMachine,
      transports: [],
      lastExchangeMs: null,
    });
  }
  for (const peer of view.status.peers) {
    if (peer.author === null) continue;
    const known = machines.get(peer.author);
    if (known?.transports.length === 0) continue;
    const exchanges = [known?.lastExchangeMs ?? null, peer.lastExchangeMs].filter(
      (value) => value !== null,
    );
    machines.set(peer.author, {
      author: peer.author,
      name: known?.name ?? peer.name,
      transports: [...(known?.transports ?? []), peer.transport],
      lastExchangeMs: exchanges.length === 0 ? null : Math.max(...exchanges),
    });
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
  const meshStatus = AsyncResult.getOrElse(
    useAtomValue(meshStatusAtomFor(usePrimaryEnvironmentId())),
    () => null,
  );
  const presence = useMeshPresence();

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
          {machines.map((machine) => {
            const online =
              machine.transports.length === 0 ||
              machine.transports.some((transport) =>
                meshTransportOnline(meshStatus, presence, transport),
              );
            return (
              <li key={machine.author}>
                <label className="flex items-center gap-2 text-sm">
                  <Checkbox
                    aria-label={machine.name}
                    checked={!except.includes(machine.author)}
                    disabled={!canSet}
                    onCheckedChange={(checked) => void toggle(machine.author, checked)}
                  />
                  <span
                    role="img"
                    aria-label={online ? gt`Online` : gt`Not connected now`}
                    className={cn(
                      "size-1.5 shrink-0 rounded-full",
                      online ? "bg-success" : "bg-muted-foreground/40",
                    )}
                  />
                  <span className="min-w-0 truncate">{machine.name}</span>
                  {online || machine.lastExchangeMs === null ? null : (
                    <span className="shrink-0 text-xs text-muted-foreground">
                      {gt`Synced`}{" "}
                      <RelativeTime timestamp={new Date(machine.lastExchangeMs).toISOString()} />
                    </span>
                  )}
                  {overriding.has(machine.author) ? (
                    <span className="ms-auto shrink-0 text-xs text-muted-foreground">
                      {gt`Keeps its own value`}
                    </span>
                  ) : null}
                </label>
              </li>
            );
          })}
        </ul>
      </PopoverPopup>
    </Popover>
  );
}
