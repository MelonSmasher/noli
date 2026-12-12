import { useAtomRefresh, useAtomValue } from "@effect/atom-react";
import {
  AuthAccessWriteScope,
  type EnvironmentId,
  type MeshCommand,
  type MeshPairedServer,
} from "@noli/contracts";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import { AsyncResult } from "effect/reactivity";
import { T, useGT } from "gt-react";
import { type ReactNode, useState } from "react";

import { ensureLocalApi } from "~/localApi";
import * as MeshApi from "~/mesh/api";
import { meshSshStatusAtom, meshStatusAtomFor } from "~/mesh/state";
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
import { MeshServerUpdateText, meshUpdateOffered, useMeshServerUpdate } from "./MeshServerUpdate";
import { FleetConflictRows, FleetPeerSync } from "./FleetSync";
import { SettingsRow, SettingsSection } from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";

function PairedServerRow({
  server,
  update,
  control,
}: {
  readonly server: MeshPairedServer;
  readonly update?: ReactNode;
  readonly control: ReactNode;
}) {
  const gt = useGT();
  return (
    <SettingsRow
      title={server.name}
      description={gt`This machine can use it.`}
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

/** Paired servers, with Update for each that can update itself when this session may ask. */
function PairedServers({
  servers,
  forget,
}: {
  readonly servers: ReadonlyArray<MeshPairedServer>;
  readonly forget: (server: MeshPairedServer) => ReactNode;
}) {
  const environmentId = usePrimaryEnvironmentId();
  const allowed = useAtomValue(meshRequestUpdate.permissionAtom(environmentId));
  if (environmentId === null || !allowed) {
    return servers.map((server) => (
      <PairedServerRow key={server.instanceId} server={server} control={forget(server)} />
    ));
  }
  return <UpdatablePairedServers environmentId={environmentId} servers={servers} forget={forget} />;
}

function UpdatablePairedServers({
  environmentId,
  servers,
  forget,
}: {
  readonly environmentId: EnvironmentId;
  readonly servers: ReadonlyArray<MeshPairedServer>;
  readonly forget: (server: MeshPairedServer) => ReactNode;
}) {
  const gt = useGT();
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
        return (
          <PairedServerRow
            key={server.instanceId}
            server={server}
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
              <div className="flex flex-wrap justify-end gap-2">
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

/** The OpenSSH aliases `ssh` and remote editors use to reach paired servers over the Mesh. */
function MeshSshAliases({
  servers,
  canManage,
}: {
  readonly servers: ReadonlyArray<MeshPairedServer>;
  readonly canManage: boolean;
}) {
  const gt = useGT();
  const atom = meshSshStatusAtom(servers.map((server) => server.instanceId).join(","));
  const status = AsyncResult.getOrElse(useAtomValue(atom), () => null);
  const refresh = useAtomRefresh(atom);
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  if (status === null || !status.supported) return null;

  const write = async () => {
    setPending(true);
    setFailure(null);
    const exit = await Effect.runPromiseExit(MeshApi.refreshSsh);
    if (Exit.isFailure(exit)) {
      const error = Cause.squash(exit.cause);
      setFailure(error instanceof Error ? error.message : gt`Noli Mesh did not answer.`);
    }
    refresh();
    setPending(false);
  };
  const hosts = status.aliases.map((alias) => alias.host).join(", ");
  return (
    <SettingsRow
      title={gt`SSH aliases`}
      description={
        status.aliases.length === 0
          ? gt`Write an OpenSSH alias for each paired server, so SSH and remote editors reach it over Noli Mesh.`
          : status.included
            ? gt`${{ hosts }}: SSH and remote editors reach them over Noli Mesh.`
            : gt`Written as ${{ hosts }}, but ${{ file: "~/.ssh/config" }} does not include them yet.`
      }
      status={
        failure ? (
          <span role="alert" className="block text-destructive">
            {failure}
          </span>
        ) : null
      }
      control={
        <Button
          size="sm"
          variant="outline"
          disabled={pending || !canManage}
          onClick={() => void write()}
        >
          {status.aliases.length === 0 ? gt`Write aliases` : gt`Refresh aliases`}
        </Button>
      }
    />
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
              : gt`The Noli Mesh helper is not running on this machine.`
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
      <MeshPairingRequests status={status} action={action} row={SettingsRow} />
      <PairedServers
        servers={status.servers}
        forget={(server) =>
          action(gt`Forget`, { _tag: "forgetServer", instanceId: server.instanceId }, true)
        }
      />
      {status.servers.length > 0 ? (
        <MeshSshAliases servers={status.servers} canManage={canManage} />
      ) : null}
      {status.controllers.map((controller) => (
        <SettingsRow
          key={controller.controllerId}
          title={controller.name}
          description={
            controller.role === "control_fleet_sync"
              ? gt`Full control. It can use this machine and sync with it.`
              : controller.role === "control"
                ? gt`Full control. It can use this machine.`
                : gt`Chat only. No terminals, files, previews or SSH on this machine.`
          }
          status={
            controller.role === "control_fleet_sync" ? (
              <FleetPeerSync transport={`controller.${controller.controllerId}`} />
            ) : null
          }
          control={action(
            gt`Revoke`,
            { _tag: "revokeController", controllerId: controller.controllerId },
            true,
          )}
        />
      ))}
      <FleetConflictRows />
      <MeshPeerRows status={status} action={action} row={SettingsRow} />
    </SettingsSection>
  );
}
