import { useAtomValue } from "@effect/atom-react";
import { AsyncResult } from "effect/reactivity";
import { T, useGT, useMessages, Var } from "gt-react";
import { useState } from "react";

import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Switch } from "../components/ui/switch";
import { SettingsRow, SettingsSection } from "../components/settings/settingsLayout";
import { useNowMinute } from "../hooks/useNowMinute";
import { randomUUID } from "../lib/utils";
import { environmentAtomList, environmentIdsKey } from "../state/environmentAtomList";
import { useEnvironments, usePrimaryEnvironmentId } from "../state/environments";
import { serverEnvironment } from "../state/server";
import { useAtomCommand } from "../state/use-atom-command";
import { formatRelativeTimeLabel } from "../timestampFormat";
import {
  lastManagedToolsCheck,
  managedToolGroups,
  managedToolProgressLabel,
  type ManagedToolRow,
  type ManagedToolsMachine,
  type ManagedToolUpdateTarget,
} from "./managedTools.logic";

// Each family drops its subscription once the section unmounts (`idleTtlMs: 0`).
const managedToolsStatesAtom = environmentAtomList("web-managed-tools-states", (environmentId) =>
  serverEnvironment.managedToolsState({ environmentId, input: {} }),
);
// Install, rollback and cancel all need `environment:maintain`.
const managedToolsMaintainAtom = environmentAtomList(
  "web-managed-tools-maintain",
  serverEnvironment.installManagedTool.permissionAtom,
);
const managedToolsSettingsWriteAtom = environmentAtomList(
  "web-managed-tools-settings-write",
  serverEnvironment.updateSettings.permissionAtom,
);

/** Keys the requests this window has in flight, one per tool per machine. */
const pendingKey = (target: Pick<ManagedToolUpdateTarget, "environmentId" | "tool">) =>
  `${target.environmentId}:${target.tool}`;

/** Settings > About: the server-managed tools on this machine and on every connected one. */
export function ManagedToolsSettingsSection() {
  const gt = useGT();
  const messages = useMessages();
  const now = Date.parse(`${useNowMinute()}:00Z`);
  const { environments } = useEnvironments();
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const served = environments
    .filter(
      (environment) =>
        environment.connection.phase === "connected" &&
        environment.serverConfig?.environment.capabilities.managedTools === true,
    )
    .toSorted(
      (a, b) =>
        Number(b.environmentId === primaryEnvironmentId) -
        Number(a.environmentId === primaryEnvironmentId),
    );
  const idsKey = environmentIdsKey(served.map((environment) => environment.environmentId));
  const states = useAtomValue(managedToolsStatesAtom(idsKey));
  const maintain = useAtomValue(managedToolsMaintainAtom(idsKey));
  const settingsWrite = useAtomValue(managedToolsSettingsWriteAtom(idsKey));
  const check = useAtomCommand(serverEnvironment.checkManagedTools, gt`Check for tool updates`);
  const install = useAtomCommand(serverEnvironment.installManagedTool, gt`Install tool`);
  const rollback = useAtomCommand(serverEnvironment.rollbackManagedTool, gt`Roll back tool`);
  const cancel = useAtomCommand(serverEnvironment.cancelManagedTool, gt`Cancel tool update`);
  const updateSettings = useAtomCommand(
    serverEnvironment.updateSettings,
    gt`Change automatic tool checks`,
  );
  const [pending, setPending] = useState<ReadonlySet<string>>(new Set());
  const [checking, setChecking] = useState(false);

  const machines: ManagedToolsMachine[] = served.map((environment, index) => {
    const result = states[index];
    return {
      environmentId: environment.environmentId,
      label:
        environment.environmentId === primaryEnvironmentId
          ? gt`${{ machine: environment.label }} (this machine)`
          : environment.label,
      state: result !== undefined && AsyncResult.isSuccess(result) ? result.value : null,
      canMaintain: maintain[index] === true,
    };
  });
  if (machines.length === 0) return null;
  const multipleMachines = machines.length > 1;
  const groups = managedToolGroups(machines, messages);
  const reporting = machines.filter((machine) => machine.state !== null);
  const automatic = reporting.map((machine) => machine.state?.automaticChecks === true);
  const automaticChecked = automatic.length > 0 && automatic.every(Boolean);
  const automaticMixed = automatic.some(Boolean) && !automaticChecked;
  const writableIds = served.flatMap((environment, index) =>
    settingsWrite[index] === true ? [environment.environmentId] : [],
  );
  const lastChecked = lastManagedToolsCheck(machines);
  const anyChecking =
    checking || reporting.some((machine) => machine.state?.tools.some((tool) => tool.checking));

  const track = async (key: string, run: () => Promise<unknown>) => {
    setPending((current) => new Set(current).add(key));
    await run();
    setPending((current) => {
      const next = new Set(current);
      next.delete(key);
      return next;
    });
  };
  const installOffer = (target: ManagedToolUpdateTarget) =>
    track(pendingKey(target), () =>
      install({
        environmentId: target.environmentId,
        input: { tool: target.tool, offerId: target.offerId, operationId: randomUUID() },
      }),
    );
  const checkAll = async () => {
    setChecking(true);
    await Promise.all(
      machines.map((machine) => check({ environmentId: machine.environmentId, input: {} })),
    );
    setChecking(false);
  };

  return (
    <SettingsSection id="managed-tools" title={gt`Tools`}>
      <SettingsRow
        title={gt`Check for tool updates`}
        description={
          anyChecking
            ? gt`Checking for updates…`
            : lastChecked === null
              ? gt`Not checked yet.`
              : gt`Last checked ${{
                  time: formatRelativeTimeLabel(new Date(lastChecked).toISOString(), now, messages),
                }}.`
        }
        control={
          <Button
            size="sm"
            variant="outline"
            disabled={anyChecking}
            onClick={() => void checkAll()}
          >
            <T>Check now</T>
          </Button>
        }
      />
      <SettingsRow
        title={gt`Check automatically`}
        description={gt`Look for new releases of the tools Noli runs. A release installs only when you choose it.`}
        status={automaticMixed ? gt`Mixed across machines` : undefined}
        control={
          <Switch
            checked={automaticChecked}
            disabled={writableIds.length === 0}
            onCheckedChange={(checked) =>
              void Promise.all(
                writableIds.map((environmentId) =>
                  updateSettings({
                    environmentId,
                    input: { patch: { managedToolChecks: Boolean(checked) } },
                  }),
                ),
              )
            }
            aria-label={gt`Check for tool updates automatically`}
          />
        }
      />
      {groups.map((group) => (
        <SettingsRow
          key={group.tool}
          title={
            <span className="flex items-center gap-1.5">
              {group.label}
              {group.skewed ? (
                <Badge variant="warning" size="sm">
                  <T>Versions differ</T>
                </Badge>
              ) : null}
            </span>
          }
          description={
            group.skewed
              ? gt`Machines run different versions. A sign-in saved by a newer version may not load in an older one.`
              : undefined
          }
          control={
            multipleMachines && group.updateAll.length > 0 ? (
              <Button
                size="sm"
                variant="outline"
                disabled={group.updateAll.some((target) => pending.has(pendingKey(target)))}
                // Each machine installs the offer it published itself.
                onClick={() => void Promise.all(group.updateAll.map(installOffer))}
              >
                <T>Update all machines</T>
              </Button>
            ) : null
          }
        >
          <ul className="divide-y divide-border/60 pb-2">
            {group.rows.map((row) => (
              <ManagedToolMachineRow
                key={row.environmentId}
                row={row}
                showMachine={multipleMachines}
                busy={pending.has(
                  pendingKey({ environmentId: row.environmentId, tool: group.tool }),
                )}
                onInstall={(offerId) =>
                  void installOffer({ environmentId: row.environmentId, tool: group.tool, offerId })
                }
                onRollback={() =>
                  void track(
                    pendingKey({ environmentId: row.environmentId, tool: group.tool }),
                    () =>
                      rollback({ environmentId: row.environmentId, input: { tool: group.tool } }),
                  )
                }
                onCancel={() =>
                  void cancel({ environmentId: row.environmentId, input: { tool: group.tool } })
                }
              />
            ))}
          </ul>
        </SettingsRow>
      ))}
    </SettingsSection>
  );
}

function ManagedToolMachineRow(props: {
  readonly row: ManagedToolRow;
  readonly showMachine: boolean;
  readonly busy: boolean;
  readonly onInstall: (offerId: string) => void;
  readonly onRollback: () => void;
  readonly onCancel: () => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const { row } = props;
  const { status } = row;
  const offer = status.offer;
  const installed = status.active?.version ?? null;
  const disabled = props.busy || !row.canMaintain;
  return (
    <li className="flex flex-wrap items-center justify-between gap-x-4 gap-y-1.5 py-2 text-xs">
      <div className="flex min-w-0 flex-col gap-0.5">
        <span className="text-foreground">
          {props.showMachine ? `${row.machineLabel}: ` : ""}
          {installed === null
            ? gt`Not installed`
            : status.installation === "damaged"
              ? gt`Version ${{ version: installed }} is damaged`
              : gt`Version ${{ version: installed }}`}
        </span>
        {row.running ? (
          <span className="text-muted-foreground" role="status">
            {managedToolProgressLabel(row.running, messages)}
          </span>
        ) : offer && row.action !== null ? (
          <span className="text-muted-foreground">
            {row.action === "repair"
              ? gt`Reinstall ${{ version: offer.version }} to repair it.`
              : gt`Version ${{ version: offer.version }} is available.`}
          </span>
        ) : null}
        {row.failure ? (
          <span className="text-destructive-foreground" role="alert">
            {row.failure}
          </span>
        ) : null}
        {status.checkError ? (
          <span className="text-destructive-foreground" role="alert">
            <T>
              Could not check for updates: <Var>{status.checkError}</Var>
            </T>
          </span>
        ) : null}
      </div>
      <div className="flex flex-wrap items-center gap-2">
        {row.running ? (
          <Button size="xs" variant="outline" disabled={!row.canMaintain} onClick={props.onCancel}>
            <T>Cancel</T>
          </Button>
        ) : null}
        {offer && row.action !== null ? (
          <Button size="xs" disabled={disabled} onClick={() => props.onInstall(offer.id)}>
            {row.action === "install" ? (
              <T>Install</T>
            ) : row.action === "repair" ? (
              <T>Repair</T>
            ) : (
              <T>Update</T>
            )}
          </Button>
        ) : null}
        {row.canRollback && status.previous ? (
          <Button size="xs" variant="ghost" disabled={disabled} onClick={props.onRollback}>
            <T>
              Roll back to <Var>{status.previous.version}</Var>
            </T>
          </Button>
        ) : null}
      </div>
    </li>
  );
}
