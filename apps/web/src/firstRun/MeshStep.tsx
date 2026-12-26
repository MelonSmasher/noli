import { AuthAccessWriteScope, type MeshCommand, type MeshStatus } from "@noli/contracts";
import { T, useGT } from "gt-react";
import { MonitorIcon, NetworkIcon } from "lucide-react";

import { FleetPeerSync } from "../components/settings/FleetSync";
import { TailscaleMark } from "./SetupArtwork";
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
  MeshControllerDeviceIcon,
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

  const turnOff =
    status.enabled && phase !== "online" && canManage ? (
      <Button
        size="xs"
        variant="ghost"
        disabled={pending}
        onClick={() => void run({ _tag: "disconnect" }, () => onSkippedChange(true))}
      >
        {gt`Only this machine for now`}
      </Button>
    ) : null;
  const authUrl = status.authUrl;
  const fleetControllers = status.controllers.filter(
    (controller) => controller.role === "control_fleet_sync",
  );
  if (phase === "off" || phase === "needsLogin") {
    return (
      <div className="flex flex-col items-center gap-3">
        <Button
          disabled={!canManage || pending || (phase === "needsLogin" && !authUrl)}
          onClick={() => {
            if (phase === "off") void run({ _tag: "connect" });
            else if (authUrl) void ensureLocalApi().shell.openExternal(authUrl);
          }}
        >
          <TailscaleMark />
          {phase === "off" ? gt`Turn on Noli Mesh` : gt`Sign in with Tailscale`}
        </Button>
        <p className="text-center text-xs text-muted-foreground">
          {!canManage
            ? gt`This connection cannot change Noli Mesh.`
            : phase === "needsLogin" && !authUrl
              ? gt`Waiting for the Tailscale sign-in link…`
              : gt`You can set this up later in Settings.`}
        </p>
        {turnOff}
        {failure ? <p role="alert">{failure}</p> : null}
      </div>
    );
  }
  return (
    <FirstRunBand title={gt`Machines`}>
      <FirstRunRow
        icon={<NetworkIcon className="size-4" />}
        title={gt`This machine on Noli Mesh`}
        detail={describeState(status)}
        trailing={
          <>
            {phase === "online" ? action(gt`Find machines`, { _tag: "discover" }) : null}
            {status.enabled ? turnOff : action(gt`Turn on`, { _tag: "connect" })}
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
        .map((controller) => {
          const device = meshControllerPresence(status, presence, controller.controllerId);
          return (
            <FirstRunRow
              key={controller.controllerId}
              icon={<MeshControllerDeviceIcon device={device} />}
              title={controller.name}
              detail={gt`Full control. It can use this machine and sync with it.`}
            >
              <MeshControllerPresenceText device={device} />
              <FleetPeerSync transport={`controller.${controller.controllerId}`} />
            </FirstRunRow>
          );
        })}
      <MeshPeerRows status={status} action={action} row={MeshRow} />
      {canManage ? null : (
        <FirstRunNote>{gt`This connection cannot change Noli Mesh.`}</FirstRunNote>
      )}
    </FirstRunBand>
  );
}
