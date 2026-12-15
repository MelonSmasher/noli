import { useAtomValue } from "@effect/atom-react";
import type { EnvironmentId } from "@noli/contracts";
import { AsyncResult, Atom } from "effect/reactivity";
import { T, useGT, useMessages, Var } from "gt-react";
import { useState } from "react";

import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Switch } from "../components/ui/switch";
import { SettingsRow, SettingsSection } from "../components/settings/settingsLayout";
import { useSettingsScope } from "../components/settings/SettingsScopeContext";
import { EnvironmentScopeMenu } from "../components/settings/SettingsScopeSentence";
import type { SettingsScopeSearch } from "../components/settings/settingsScope";
import { useNowMinute } from "../hooks/useNowMinute";
import { randomUUID } from "../lib/utils";
import { environmentAtomList, environmentIdsKey } from "../state/environmentAtomList";
import {
  type EnvironmentPresentation,
  useEnvironments,
  usePrimaryEnvironmentId,
} from "../state/environments";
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
import { managedToolsStateAtom } from "./useManagedTool";

// Each family drops its subscription once the section unmounts (`idleTtlMs: 0`).
const managedToolsStatesAtom = environmentAtomList("web-managed-tools-states", (environmentId) =>
  Atom.make((get) =>
    get(
      managedToolsStateAtom(
        environmentId,
        get(serverEnvironment.configValueAtom(environmentId))?.environment?.capabilities
          .managedSourceControl === true,
      ),
    ),
  ),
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

type ManagedToolTarget = Pick<ManagedToolUpdateTarget, "environmentId" | "tool">;

/** Keys the requests this window has in flight, one per tool per machine. */
const pendingKey = (target: ManagedToolTarget) => `${target.environmentId}:${target.tool}`;

/**
 * Settings > About: the server-managed tools on every connected machine, or on the one the
 * settings scope's machine picks.
 */
export function ManagedToolsSettingsSection() {
  const gt = useGT();
  const { environments } = useEnvironments();
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const { search, selectScope } = useSettingsScope();
  const toolEnvironments = environments
    .filter((environment) => environment.serverConfig?.environment.capabilities.managedTools)
    .toSorted(
      (a, b) =>
        Number(b.environmentId === primaryEnvironmentId) -
        Number(a.environmentId === primaryEnvironmentId),
    );
  const served = toolEnvironments.filter(
    (environment) =>
      environment.connection.phase === "connected" &&
      (search.machine === undefined || environment.environmentId === search.machine),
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
  if (toolEnvironments.length === 0) return null;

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
  return (
    <ManagedToolsSettingsView
      machines={machines}
      environments={toolEnvironments}
      selectedMachine={search.machine}
      onSelectMachine={selectScope}
      writableIds={served.flatMap((environment, index) =>
        settingsWrite[index] === true ? [environment.environmentId] : [],
      )}
      onCheck={(environmentId) => check({ environmentId, input: {} })}
      onSetAutomatic={(environmentId, enabled) =>
        updateSettings({ environmentId, input: { patch: { managedToolChecks: enabled } } })
      }
      onInstall={(target) =>
        install({
          environmentId: target.environmentId,
          input: { tool: target.tool, offerId: target.offerId, operationId: randomUUID() },
        })
      }
      onRollback={(target) =>
        rollback({ environmentId: target.environmentId, input: { tool: target.tool } })
      }
      onCancel={(target) =>
        cancel({ environmentId: target.environmentId, input: { tool: target.tool } })
      }
    />
  );
}

export function ManagedToolsSettingsView(props: {
  /** The machines shown: every connected one, or the one picked. */
  readonly machines: ReadonlyArray<ManagedToolsMachine>;
  /** Every machine that manages tools, offered by the machine picker. */
  readonly environments: ReadonlyArray<EnvironmentPresentation>;
  readonly selectedMachine: string | undefined;
  readonly onSelectMachine: (next: SettingsScopeSearch) => void;
  /** Machines where this connection may turn automatic checks on or off. */
  readonly writableIds: ReadonlyArray<EnvironmentId>;
  readonly onCheck: (environmentId: EnvironmentId) => Promise<unknown>;
  readonly onSetAutomatic: (environmentId: EnvironmentId, enabled: boolean) => Promise<unknown>;
  readonly onInstall: (target: ManagedToolUpdateTarget) => Promise<unknown>;
  readonly onRollback: (target: ManagedToolTarget) => Promise<unknown>;
  readonly onCancel: (target: ManagedToolTarget) => Promise<unknown>;
}) {
  const gt = useGT();
  const messages = useMessages();
  const now = Date.parse(`${useNowMinute()}:00Z`);
  const [pending, setPending] = useState<ReadonlySet<string>>(new Set());
  const [checking, setChecking] = useState(false);
  const { machines, writableIds } = props;
  const multipleMachines = machines.length > 1;
  const groups = managedToolGroups(machines, messages);
  const reporting = machines.filter((machine) => machine.state !== null);
  const automatic = reporting.map((machine) => machine.state?.automaticChecks === true);
  const automaticChecked = automatic.length > 0 && automatic.every(Boolean);
  const automaticMixed = automatic.some(Boolean) && !automaticChecked;
  const lastChecked = lastManagedToolsCheck(machines);
  const anyChecking =
    checking || reporting.some((machine) => machine.state?.tools.some((tool) => tool.checking));

  const track = async (target: ManagedToolTarget, run: () => Promise<unknown>) => {
    const key = pendingKey(target);
    setPending((current) => new Set(current).add(key));
    await run();
    setPending((current) => {
      const next = new Set(current);
      next.delete(key);
      return next;
    });
  };
  const installOffer = (target: ManagedToolUpdateTarget) =>
    track(target, () => props.onInstall(target));
  const checkAll = async () => {
    setChecking(true);
    await Promise.all(machines.map((machine) => props.onCheck(machine.environmentId)));
    setChecking(false);
  };

  return (
    <SettingsSection
      id="managed-tools"
      title={gt`Tools`}
      headerAction={
        props.environments.length > 1 ? (
          <EnvironmentScopeMenu
            value={{ machine: props.selectedMachine }}
            groups={[]}
            environments={props.environments}
            singleEnvironment={false}
            onChange={props.onSelectMachine}
          />
        ) : null
      }
    >
      {machines.length === 0 ? (
        <p className="px-4 py-3 text-sm text-muted-foreground">
          {gt`Reconnect this machine to manage its tools.`}
        </p>
      ) : null}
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
            disabled={anyChecking || machines.length === 0}
            onClick={() => void checkAll()}
          >
            <T>Check now</T>
          </Button>
        }
      />
      <SettingsRow
        title={gt`Check automatically`}
        description={gt`Look for new releases of the tools Noli runs. A release installs only when you choose it.`}
        status={
          automaticMixed
            ? gt`Mixed across machines`
            : reporting.length > 0 && writableIds.length === 0
              ? gt`This connection cannot change this setting.`
              : undefined
        }
        control={
          <Switch
            checked={automaticChecked}
            disabled={writableIds.length === 0}
            onCheckedChange={(checked) =>
              void Promise.all(
                writableIds.map((environmentId) =>
                  props.onSetAutomatic(environmentId, Boolean(checked)),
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
            {group.rows.map((row) => {
              const target = { environmentId: row.environmentId, tool: group.tool };
              return (
                <ManagedToolMachineRow
                  key={row.environmentId}
                  row={row}
                  showMachine={multipleMachines}
                  busy={pending.has(pendingKey(target))}
                  onInstall={(offerId) => void installOffer({ ...target, offerId })}
                  onRollback={() => void track(target, () => props.onRollback(target))}
                  onCancel={() => void props.onCancel(target)}
                />
              );
            })}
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
  const hasAction =
    row.running !== null ||
    (offer !== null && row.action !== null) ||
    (row.canRollback && status.previous !== null);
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
        {hasAction && !row.canMaintain ? (
          <span className="text-muted-foreground">
            {gt`This connection cannot install or update tools on ${{ machine: row.machineLabel }}.`}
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
