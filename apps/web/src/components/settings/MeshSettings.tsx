import { useAtomValue } from "@effect/atom-react";
import {
  AuthAccessWriteScope,
  type EnvironmentId,
  type MeshCommand,
  type MeshController,
  MeshControllerRole,
  type MeshPairedServer,
  type MeshStatus,
  isMeshPairingHintInstanceId,
  meshControllerOffersFleetSync,
} from "@noli/contracts";
import { AsyncResult } from "effect/reactivity";
import * as Schema from "effect/Schema";
import { T, useGT } from "gt-react";
import { type ReactNode, useState } from "react";

import { ensureLocalApi } from "~/localApi";
import {
  MeshControllerDeviceIcon,
  MeshControllerPresenceText,
  MeshServerMachineIcon,
  MeshServerPresenceText,
} from "~/mesh/MeshPresenceText";
import { useMeshPresence, useMeshServerEnvironments } from "~/mesh/presence";
import { meshControllerPresence } from "~/mesh/presence.logic";
import { MeshPairingHintRow } from "~/mesh/MeshPairingHint";
import { meshStatusAtomFor } from "~/mesh/state";
import {
  MeshPairingRequests,
  MeshPeerRows,
  useDescribeMeshState,
  useMeshCommand,
} from "~/mesh/MeshPairingRows";
import { meshRequestUpdate, meshServerUpdatesAtom } from "~/mesh/updates";
import { usePrimaryEnvironmentId } from "~/state/environments";
import { useEnvironmentScope } from "~/state/session";
import { Button } from "../ui/button";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { MeshServerUpdateText, meshUpdateOffered, useMeshServerUpdate } from "./MeshServerUpdate";
import { FleetConflictRows, FleetPeerSync } from "./FleetSync";
import { useFleetView } from "./FleetScopeMarker";
import { MeshMap } from "./MeshMap";
import { SettingsRow, SettingsSection } from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";

function PairedServerRow({
  status,
  server,
  update,
  control,
  controller,
}: {
  readonly status: MeshStatus;
  readonly server: MeshPairedServer;
  readonly update?: ReactNode;
  readonly control: ReactNode;
  /** The same machine paired the other way: it also uses this one. Shown in this one row. */
  readonly controller?: ReactNode;
}) {
  const presence = useMeshPresence();
  const environment = useMeshServerEnvironments().get(server.instanceId);
  return (
    <SettingsRow
      title={
        <span className="inline-flex min-w-0 items-center gap-1.5">
          <MeshServerMachineIcon environment={environment} />
          {server.name}
        </span>
      }
      description={
        <>
          <MeshServerPresenceText
            status={status}
            presence={presence}
            instanceId={server.instanceId}
            environment={environment}
          />
          {controller}
        </>
      }
      status={
        <>
          {update}
          <FleetPeerSync transport={`server.${server.instanceId}`} />
        </>
      }
      control={control}
    />
  );
}

interface ReverseControl {
  /** What the machine may do here, as a line under its name. */
  readonly description: ReactNode;
  /** Its access choice and Revoke, beside Forget. */
  readonly controls: ReactNode;
}

/** Paired servers, with Update for each that can update itself when this session may ask. */
function PairedServers({
  status,
  forget,
  reverseOf,
}: {
  readonly status: MeshStatus;
  readonly forget: (server: MeshPairedServer) => ReactNode;
  readonly reverseOf: (server: MeshPairedServer) => ReverseControl | null;
}) {
  const environmentId = usePrimaryEnvironmentId();
  const allowed = useAtomValue(meshRequestUpdate.permissionAtom(environmentId));
  if (environmentId === null || !allowed) {
    return status.servers.map((server) => {
      const reverse = reverseOf(server);
      return (
        <PairedServerRow
          key={server.instanceId}
          status={status}
          server={server}
          controller={reverse?.description}
          control={
            <div className="flex flex-wrap items-start justify-end gap-2">
              {reverse?.controls}
              {forget(server)}
            </div>
          }
        />
      );
    });
  }
  return (
    <UpdatablePairedServers
      environmentId={environmentId}
      status={status}
      forget={forget}
      reverseOf={reverseOf}
    />
  );
}

function UpdatablePairedServers({
  environmentId,
  status,
  forget,
  reverseOf,
}: {
  readonly environmentId: EnvironmentId;
  readonly status: MeshStatus;
  readonly forget: (server: MeshPairedServer) => ReactNode;
  readonly reverseOf: (server: MeshPairedServer) => ReverseControl | null;
}) {
  const gt = useGT();
  const servers = status.servers;
  const updates = useAtomValue(
    meshServerUpdatesAtom(
      environmentId,
      servers.map((server) => server.instanceId),
    ),
  );
  const { start, pending, failures } = useMeshServerUpdate(environmentId);
  const offered = updates.filter((entry) => meshUpdateOffered(entry.result));
  return (
    <>
      {offered.length > 1 ? (
        <SettingsRow
          title={gt`Paired servers`}
          description={gt`Update every paired server that has a newer Noli.`}
          control={
            <Button
              size="sm"
              disabled={pending}
              onClick={() => void start(offered.map((entry) => entry.instanceId))}
            >
              {gt`Update all`}
            </Button>
          }
        />
      ) : null}
      {servers.map((server) => {
        const result = updates.find((entry) => entry.instanceId === server.instanceId)?.result;
        const failure = failures[server.instanceId];
        const reverse = reverseOf(server);
        return (
          <PairedServerRow
            key={server.instanceId}
            status={status}
            server={server}
            controller={reverse?.description}
            update={
              result === undefined && failure === undefined ? undefined : (
                <>
                  {result === undefined ? null : <MeshServerUpdateText result={result} />}
                  {failure === undefined ? null : (
                    <span role="alert" className="block text-destructive">
                      {failure}
                    </span>
                  )}
                </>
              )
            }
            control={
              <div className="flex flex-wrap items-start justify-end gap-2">
                {reverse?.controls}
                {result !== undefined && meshUpdateOffered(result) ? (
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={pending}
                    onClick={() => void start([server.instanceId])}
                  >
                    {gt({ context: "verb, installs a newer version" })`Update`}
                  </Button>
                ) : null}
                {forget(server)}
              </div>
            }
          />
        );
      })}
    </>
  );
}

const isControllerRole = Schema.is(MeshControllerRole);

/**
 * What a paired device may do here, with the pairing prompt's three choices. Sharing is offered
 * only to a server this machine found on the tailnet. The choice shows at once and falls back to
 * the helper's role if the change fails.
 */
function MeshControllerAccess({
  status,
  controller,
  disabled,
}: {
  readonly status: MeshStatus;
  readonly controller: MeshController;
  readonly disabled: boolean;
}) {
  const gt = useGT();
  const { pending, failure, run } = useMeshCommand();
  const [choice, setChoice] = useState<{
    readonly from: string;
    readonly to: MeshControllerRole;
  } | null>(null);
  // Once the helper reports any other role, the choice is settled and must never come back.
  if (choice !== null && choice.from !== controller.role) setChoice(null);
  const shown =
    choice !== null && failure === null && choice.from === controller.role
      ? choice.to
      : controller.role;
  const labels: Record<MeshControllerRole, string> = {
    control_fleet_sync: gt`Full control and sharing`,
    control: gt`Full control`,
    control_no_ssh: gt`Chat only`,
  };
  const roles: ReadonlyArray<MeshControllerRole> = [
    ...(controller.role === "control_fleet_sync" ||
    meshControllerOffersFleetSync(status, controller.controllerId)
      ? (["control_fleet_sync"] as const)
      : []),
    "control",
    "control_no_ssh",
  ];
  return (
    <div className="flex flex-col items-end gap-1">
      <Select
        value={shown}
        disabled={disabled || pending}
        onValueChange={(value) => {
          if (!isControllerRole(value) || value === shown) return;
          setChoice({ from: controller.role, to: value });
          void run({
            _tag: "setControllerRole",
            controllerId: controller.controllerId,
            role: value,
          });
        }}
      >
        <SelectTrigger
          size="sm"
          className="w-full sm:w-56"
          aria-label={gt`What ${{ name: controller.name }} may do`}
        >
          <SelectValue>
            {(value: string) => (isControllerRole(value) ? labels[value] : value)}
          </SelectValue>
        </SelectTrigger>
        <SelectPopup align="end" alignItemWithTrigger={false}>
          {roles.map((role) => (
            <SelectItem hideIndicator key={role} value={role}>
              {labels[role]}
            </SelectItem>
          ))}
        </SelectPopup>
      </Select>
      {failure === null ? null : (
        <span role="alert" className="block text-destructive text-xs">
          {failure}
        </span>
      )}
    </div>
  );
}

/**
 * Pairing is the whole of access: the two people compare the emoji, the server approves, and
 * the paired device needs no code or sign-in after that.
 */
export function MeshSettings() {
  const gt = useGT();
  const setting = useSearchableSetting();
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const status = AsyncResult.getOrElse(
    useAtomValue(meshStatusAtomFor(primaryEnvironmentId)),
    () => null,
  );
  const canManage = useEnvironmentScope(primaryEnvironmentId, AuthAccessWriteScope);
  const fleetView = useFleetView(primaryEnvironmentId);
  const presence = useMeshPresence();
  const { pending, failure, run } = useMeshCommand();
  const describeState = useDescribeMeshState();
  const disabled = pending || !canManage;
  const action = (label: string, command: MeshCommand, destructive = false) => (
    <Button
      size="sm"
      variant={destructive ? "destructive-outline" : "outline"}
      disabled={disabled}
      onClick={() => void run(command)}
    >
      {label}
    </Button>
  );

  if (status === null || !status.available) {
    return (
      <SettingsSection {...setting("connections-mesh")}>
        <SettingsRow
          title={gt`Noli Mesh`}
          description={
            status === null
              ? gt`Checking Noli Mesh…`
              : (status.error ?? gt`The Noli Mesh helper is not running on this machine.`)
          }
        />
      </SettingsSection>
    );
  }

  const authUrl = status.authUrl;

  return (
    <SettingsSection
      {...setting("connections-mesh")}
      description={gt`The only way this app reaches another machine. Nothing is reachable until you pair.`}
    >
      <SettingsRow
        title={gt`This machine`}
        description={describeState(status)}
        status={
          failure ? (
            <span role="alert" className="block text-destructive">
              {failure}
            </span>
          ) : null
        }
        control={
          <div className="flex flex-wrap justify-end gap-2">
            {status.state === "needs_login" && authUrl !== null ? (
              <Button size="sm" onClick={() => void ensureLocalApi().shell.openExternal(authUrl)}>
                <T>Sign in</T>
              </Button>
            ) : null}
            {status.state === "online" ? action(gt`Find machines`, { _tag: "discover" }) : null}
            {status.enabled
              ? action(gt`Turn off`, { _tag: "disconnect" })
              : action(gt`Turn on`, { _tag: "connect" })}
          </div>
        }
      />
      {status.state === "online" && isMeshPairingHintInstanceId(status.instanceId) && canManage ? (
        <MeshPairingHintRow
          key={status.instanceId}
          instanceId={status.instanceId}
          row={SettingsRow}
        />
      ) : null}
      {status.servers.length + status.controllers.length === 0 ? null : (
        <SettingsRow
          title={gt`Mesh map`}
          description={gt`What this machine sees: who can use whom, and how each kind of sharing flows.`}
        >
          <div className="pb-2">
            <MeshMap status={status} view={fleetView} presence={presence} />
          </div>
        </SettingsRow>
      )}
      <MeshPairingRequests
        status={status}
        action={action}
        canReview={canManage}
        buttonSize="sm"
        row={SettingsRow}
      />
      <PairedServers
        status={status}
        forget={(server) =>
          action(gt`Forget`, { _tag: "forgetServer", instanceId: server.instanceId }, true)
        }
        reverseOf={(server) => {
          const controller = status.controllers.find(
            (candidate) => candidate.controllerId === server.instanceId,
          );
          if (controller === undefined) return null;
          return {
            description: (
              <span className="block">
                {controller.role === "control_fleet_sync"
                  ? gt`It also uses this machine, with full control and sharing.`
                  : controller.role === "control"
                    ? gt`It also uses this machine, with full control.`
                    : gt`It also uses this machine, for chat only.`}
              </span>
            ),
            controls: (
              <>
                <MeshControllerAccess status={status} controller={controller} disabled={disabled} />
                {action(
                  gt`Revoke`,
                  { _tag: "revokeController", controllerId: controller.controllerId },
                  true,
                )}
              </>
            ),
          };
        }}
      />
      {/* A machine paired both ways is shown once, under the machine this one uses. */}
      {status.controllers
        .filter(
          (controller) =>
            !status.servers.some((server) => server.instanceId === controller.controllerId),
        )
        .map((controller) => {
          const device = meshControllerPresence(status, presence, controller.controllerId);
          return (
            <SettingsRow
              key={controller.controllerId}
              title={
                <span className="inline-flex min-w-0 items-center gap-1.5">
                  <MeshControllerDeviceIcon device={device} />
                  {controller.name}
                </span>
              }
              description={
                controller.role === "control_fleet_sync"
                  ? gt`Full control. It can use this machine and sync with it.`
                  : controller.role === "control"
                    ? gt`Full control. It can use this machine.`
                    : gt`Chat only. No terminals, files, previews or SSH on this machine.`
              }
              status={
                <>
                  <MeshControllerPresenceText device={device} />
                  {controller.role === "control_fleet_sync" ? (
                    <FleetPeerSync transport={`controller.${controller.controllerId}`} />
                  ) : null}
                </>
              }
              control={
                <div className="flex flex-wrap items-start justify-end gap-2">
                  <MeshControllerAccess
                    status={status}
                    controller={controller}
                    disabled={disabled}
                  />
                  {action(
                    gt`Revoke`,
                    { _tag: "revokeController", controllerId: controller.controllerId },
                    true,
                  )}
                </div>
              }
            />
          );
        })}
      <FleetConflictRows />
      <MeshPeerRows status={status} action={action} row={SettingsRow} />
    </SettingsSection>
  );
}
