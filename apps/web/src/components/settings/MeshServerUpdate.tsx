import { RegistryContext, useAtomValue } from "@effect/atom-react";
import { type ConnectionTarget, meshInstanceId } from "@noli/client-runtime/connection";
import { thrownErrorMessage } from "@noli/client-runtime/errors";
import {
  type EnvironmentId,
  MeshError,
  type MeshUpdateStatus,
  meshUpdateRunning,
} from "@noli/contracts";
import * as Cause from "effect/Cause";
import * as Schema from "effect/Schema";
import { AsyncResult } from "effect/reactivity";
import { useGT, useMessages } from "gt-react";
import { useContext, useState } from "react";

import { followServerUpdate, meshRequestUpdate, meshServerUpdateAtom } from "~/mesh/updates";
import { usePrimaryEnvironmentId } from "~/state/environments";
import { useAtomCommand } from "~/state/use-atom-command";
import { Button } from "../ui/button";

export type MeshServerUpdateResult = AsyncResult.AsyncResult<MeshUpdateStatus, unknown>;

const isMeshError = Schema.is(MeshError);

/** The server can start an update now. */
export const meshUpdateOffered = (result: MeshServerUpdateResult) =>
  AsyncResult.isSuccess(result) &&
  result.value.canUpdate &&
  result.value.offer !== undefined &&
  !meshUpdateRunning(result.value);

/**
 * Asks paired servers, through this machine's server, to update themselves, then follows each.
 * Answers the failures to show, by server.
 */
export function useMeshServerUpdate(environmentId: EnvironmentId) {
  const gt = useGT();
  const m = useMessages();
  const registry = useContext(RegistryContext);
  const request = useAtomCommand(meshRequestUpdate, { reportFailure: false });
  const [pending, setPending] = useState(false);
  const [failures, setFailures] = useState<Readonly<Record<string, string>>>({});
  const start = async (instanceIds: ReadonlyArray<string>) => {
    setPending(true);
    const answers = await Promise.all(
      instanceIds.map(async (instanceId) => {
        const update = meshServerUpdateAtom(environmentId, instanceId);
        const shown = registry.get(update);
        const release = AsyncResult.isSuccess(shown) ? shown.value.offer?.version : undefined;
        const result = await request({
          environmentId,
          input: { instanceId, ...(release === undefined ? {} : { release }) },
        });
        if (result._tag === "Success") {
          followServerUpdate(registry, environmentId, instanceId, result.value);
          return [instanceId, null] as const;
        }
        registry.refresh(update);
        const error = Cause.squash(result.cause);
        return [
          instanceId,
          isMeshError(error) ? thrownErrorMessage(error, m) : gt`Noli Mesh did not answer.`,
        ] as const;
      }),
    );
    setFailures((current) => {
      const next = { ...current };
      for (const [instanceId, failure] of answers) {
        if (failure === null) delete next[instanceId];
        else next[instanceId] = failure;
      }
      return next;
    });
    setPending(false);
  };
  return { start, pending, failures };
}

/** What a paired server's update looks like from here, or null when there is nothing to say. */
export function MeshServerUpdateText({ result }: { readonly result: MeshServerUpdateResult }) {
  const gt = useGT();
  const m = useMessages();
  if (AsyncResult.isFailure(result)) {
    const error = Cause.squash(result.cause);
    if (!isMeshError(error)) return null;
    if (error.reason === "denied") {
      return gt`That server no longer lets this device in. Pair with it again.`;
    }
    // An offline machine is common and shows as offline elsewhere.
    return error.reason !== "unavailable" ? thrownErrorMessage(error, m) : null;
  }
  if (!AsyncResult.isSuccess(result)) return null;
  const status = result.value;
  const { attempt, offer } = status;
  if (attempt !== undefined) {
    return meshUpdateRunning(status)
      ? gt`Updating to Noli ${{ version: attempt.to }}…`
      : status.desktop === true
        ? gt`The update to Noli ${{ version: attempt.to }} did not finish. Open Noli on that machine to see why.`
        : gt`The update to Noli ${{ version: attempt.to }} did not finish. Run ${{ command: "noli update" }} on that machine to see why.`;
  }
  // Without a newer version there is nothing to update, so why it can't is beside the point.
  if (offer === undefined) return null;
  if (!status.canUpdate) {
    switch (status.reason) {
      case "desktop":
        return gt`Update the desktop app on that machine.`;
      case "not_installed":
        return gt`It was not installed with install.sh. Update it on that machine.`;
      case "package_manager":
        return gt`It was installed from the .deb package. Install the newer .deb on that machine, then restart its service.`;
      case "no_service":
        return gt`It does not run as a service, so it cannot restart itself. Update it on that machine.`;
      default:
        return gt`It cannot update itself from here.`;
    }
  }
  return gt`Noli ${{ version: offer.version }} is available.`;
}

/** Version-skew notices: updates the Mesh server that is behind, when this session may. */
export function MeshServerUpdateAction({ target }: { readonly target: ConnectionTarget }) {
  const environmentId = usePrimaryEnvironmentId();
  const instanceId = meshInstanceId(target);
  const allowed = useAtomValue(meshRequestUpdate.permissionAtom(environmentId));
  if (environmentId === null || instanceId === null || !allowed) return null;
  return <FollowedServerUpdate environmentId={environmentId} instanceId={instanceId} />;
}

function FollowedServerUpdate({
  environmentId,
  instanceId,
}: {
  readonly environmentId: EnvironmentId;
  readonly instanceId: string;
}) {
  const gt = useGT();
  const result = useAtomValue(meshServerUpdateAtom(environmentId, instanceId));
  const { start, pending, failures } = useMeshServerUpdate(environmentId);
  const failure = failures[instanceId];
  return (
    <div className="flex flex-wrap items-center gap-2 text-xs">
      <span className="text-muted-foreground">
        <MeshServerUpdateText result={result} />
      </span>
      {meshUpdateOffered(result) ? (
        <Button
          size="xs"
          variant="outline"
          disabled={pending}
          onClick={() => void start([instanceId])}
        >
          {gt({ context: "verb, installs a newer version" })`Update`}
        </Button>
      ) : null}
      {failure === undefined ? null : (
        <span role="alert" className="text-destructive">
          {failure}
        </span>
      )}
    </div>
  );
}
