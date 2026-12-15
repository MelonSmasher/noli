import { AuthAccessWriteScope, type MeshCommand, type MeshStatus } from "@noli/contracts";
import { T, useGT } from "gt-react";
import { MonitorIcon, NetworkIcon } from "lucide-react";

import { FleetPeerSync } from "../components/settings/FleetSync";
import { Button, InlineButton } from "../components/ui/button";
import { ensureLocalApi } from "../localApi";
import {
  MeshPairingRequests,
  MeshPeerRows,
  type MeshRowProps,
  useDescribeMeshState,
  useMeshCommand,
} from "../mesh/MeshPairingRows";
import {
  MeshControllerPresenceText,
  MeshServerMachineIcon,
  MeshServerPresenceText,
} from "../mesh/MeshPresenceText";
import { useMeshPresence, useMeshServerEnvironments } from "../mesh/presence";
import { meshControllerPresence } from "../mesh/presence.logic";
import { usePrimaryEnvironmentId } from "../state/environments";
import { useEnvironmentScope } from "../state/session";
import { FirstRunBand, FirstRunNote, FirstRunRow } from "./FirstRunLayout";
import type { MeshStepPhase } from "./firstRunSteps.logic";

function MeshRow({ title, description, control, children }: MeshRowProps) {
  return (
    <FirstRunRow
      icon={<MonitorIcon className="size-4" />}
      title={title}
      detail={description}
      trailing={control}
    >
      {children}
    </FirstRunRow>
  );
}

/**
 * This machine on Noli Mesh: turn it on, sign in to the tailnet, then find and pair the other
 * machines, sharing accounts and sign-ins with the ones that sync. Skippable; Settings →
 * Environments does the same later.
 */
export function MeshStep({
  status,
  phase,
  skipped,
  onSkippedChange,
}: {
  readonly status: MeshStatus;
  readonly phase: MeshStepPhase;
  readonly skipped: boolean;
  readonly onSkippedChange: (skipped: boolean) => void;
}) {
  const gt = useGT();
  const canManage = useEnvironmentScope(usePrimaryEnvironmentId(), AuthAccessWriteScope);
  const { pending, failure, run } = useMeshCommand();
  const describeState = useDescribeMeshState();
  const presence = useMeshPresence();
  const serverEnvironments = useMeshServerEnvironments();
  const action = (label: string, command: MeshCommand, destructive = false) => (
    <Button
      size="xs"
      variant={destructive ? "destructive-outline" : "outline"}
      disabled={pending || !canManage}
      onClick={() => void run(command)}
    >
      {label}
    </Button>
  );

  if (skipped) {
    return (
      <FirstRunBand title={gt`Machines`}>
        <FirstRunRow
          icon={<NetworkIcon className="size-4" />}
          title={gt`Only this machine for now`}
          detail={gt`Pair your other machines any time in Settings → Environments.`}
          trailing={
            <InlineButton tone="muted" onClick={() => onSkippedChange(false)}>
              <T>Set up Noli Mesh</T>
            </InlineButton>
          }
        />
      </FirstRunBand>
    );
  }

  const authUrl = status.authUrl;
  const fleetControllers = status.controllers.filter(
    (controller) => controller.role === "control_fleet_sync",
  );
  return (
    <FirstRunBand title={gt`Machines`}>
      <FirstRunRow
        icon={<NetworkIcon className="size-4" />}
        title={gt`This machine on Noli Mesh`}
        detail={describeState(status)}
        trailing={
          <>
            {phase === "needsLogin" && authUrl !== null ? (
              <Button size="xs" onClick={() => void ensureLocalApi().shell.openExternal(authUrl)}>
                <T>Sign in</T>
              </Button>
            ) : null}
            {phase === "online" ? action(gt`Find machines`, { _tag: "discover" }) : null}
            {status.enabled ? null : action(gt`Turn on`, { _tag: "connect" })}
          </>
        }
      />
      {failure ? (
        <p role="alert" className="pl-8 text-xs text-destructive">
          {failure}
        </p>
      ) : null}
      <MeshPairingRequests
        status={status}
        action={action}
        canReview={canManage}
        buttonSize="xs"
        row={MeshRow}
      />
      {status.servers.map((server) => {
        const environment = serverEnvironments.get(server.instanceId);
        return (
          <FirstRunRow
            key={server.instanceId}
            icon={<MeshServerMachineIcon environment={environment} />}
            title={server.name}
            detail={
              <MeshServerPresenceText
                status={status}
                presence={presence}
                instanceId={server.instanceId}
                environment={environment}
              />
            }
          >
            <FleetPeerSync transport={`server.${server.instanceId}`} />
          </FirstRunRow>
        );
      })}
      {/* A machine paired both ways is shown once, under the machine this one uses. */}
      {fleetControllers
        .filter(
          (controller) =>
            !status.servers.some((server) => server.instanceId === controller.controllerId),
        )
        .map((controller) => (
          <MeshRow
            key={controller.controllerId}
            title={controller.name}
            description={gt`Full control. It can use this machine and sync with it.`}
            control={null}
          >
            <MeshControllerPresenceText
              device={meshControllerPresence(status, presence, controller.controllerId)}
            />
            <FleetPeerSync transport={`controller.${controller.controllerId}`} />
          </MeshRow>
        ))}
      <MeshPeerRows status={status} action={action} row={MeshRow} />
      {canManage ? null : (
        <FirstRunNote>{gt`This connection cannot change Noli Mesh.`}</FirstRunNote>
      )}
      {phase === "online" ? null : (
        <div className="pl-8">
          <InlineButton tone="muted" onClick={() => onSkippedChange(true)}>
            <T>Only this machine for now</T>
          </InlineButton>
        </div>
      )}
    </FirstRunBand>
  );
}
