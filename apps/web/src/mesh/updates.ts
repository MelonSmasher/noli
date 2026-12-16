import { createEnvironmentRpcCommand } from "@noli/client-runtime/state/runtime";
import {
  type EnvironmentId,
  type MeshUpdateStatus,
  meshUpdateRunning,
  WS_METHODS,
} from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";
import { Atom } from "effect/reactivity";

import { connectionAtomRuntime } from "../connection/runtime";

// Often enough to follow each step of an update, rarely enough to cost nothing while it downloads.
const POLL_INTERVAL = "3 seconds";
// Atom.family needs a primitive key; environment and instance ids hold no NUL.
const KEY_DELIMITER = "\u0000";

/** Asks a paired server through this machine's server, over Mesh. */
const meshUpdateStatus = createEnvironmentRpcCommand(connectionAtomRuntime, {
  label: "environment-data:mesh:update-status",
  tag: WS_METHODS.meshUpdateStatus,
});

export const meshRequestUpdate = createEnvironmentRpcCommand(connectionAtomRuntime, {
  label: "environment-data:mesh:request-update",
  tag: WS_METHODS.meshRequestUpdate,
  concurrency: {
    mode: "singleFlight",
    key: ({ environmentId, input }) => `${environmentId}${KEY_DELIMITER}${input.instanceId}`,
  },
});

/** What one ask shows, and the last answer to poll on from, or none once the update ended. */
type Page = readonly [ReadonlyArray<MeshUpdateStatus>, Option.Option<MeshUpdateStatus | null>];

const nextPage = (status: MeshUpdateStatus): Page => [
  [status],
  meshUpdateRunning(status) ? Option.some(status) : Option.none(),
];

/**
 * A paired server's update status: asked once while something shows it, then every few seconds
 * while an update runs, until it ends. A poll that fails mid-update keeps the last answer: the
 * server restarts as part of its update.
 */
const serverUpdateFamily = Atom.family((key: string) => {
  const [environmentId = "", instanceId = ""] = key.split(KEY_DELIMITER);
  return Atom.make((get) => {
    const ask = meshUpdateStatus.run(get.registry, {
      environmentId: environmentId as EnvironmentId,
      input: { instanceId },
    });
    // `null` until the first answer, which is asked at once.
    return Stream.paginate<MeshUpdateStatus | null, MeshUpdateStatus, Effect.Error<typeof ask>>(
      null,
      (last) =>
        last === null
          ? ask.pipe(Effect.map(nextPage))
          : Effect.sleep(POLL_INTERVAL).pipe(
              Effect.andThen(ask),
              Effect.map(nextPage),
              Effect.orElseSucceed((): Page => [[], Option.some(last)]),
            ),
    );
  }).pipe(Atom.withLabel(`mesh:update:${instanceId}`));
});

export const meshServerUpdateAtom = (environmentId: EnvironmentId, instanceId: string) =>
  serverUpdateFamily(`${environmentId}${KEY_DELIMITER}${instanceId}`);

/** Every listed server's update status in one subscription, for "Update all". */
const serverUpdatesFamily = Atom.family((key: string) => {
  const [environmentId = "", ...instanceIds] = key.split(KEY_DELIMITER);
  return Atom.make((get) =>
    instanceIds.map((instanceId) => ({
      instanceId,
      result: get(meshServerUpdateAtom(environmentId as EnvironmentId, instanceId)),
    })),
  ).pipe(Atom.withLabel("mesh:updates"));
});

export const meshServerUpdatesAtom = (
  environmentId: EnvironmentId,
  instanceIds: ReadonlyArray<string>,
) => serverUpdatesFamily([environmentId, ...instanceIds].join(KEY_DELIMITER));
