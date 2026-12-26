import { useAtomValue } from "@effect/atom-react";
import { lazy, Suspense, useEffect } from "react";

import { finishCustomSnooze, useCustomSnoozeRequest } from "./customSnoozeDialogStore";
import { DialogWindow } from "./DialogWindow";
import { closeDockerCleanup, dockerCleanupRequestAtom } from "./docker/dockerCleanupDialogStore";
import { mcpAppDialogRequestAtom } from "./mcp/useInAnotherAppDialogStore";

const LazyCustomSnoozeDialog = lazy(() =>
  import("./CustomSnoozeDialog").then((module) => ({ default: module.CustomSnoozeDialog })),
);
const LazyDockerCleanupDialog = lazy(() =>
  import("./settings/DockerCleanupDialog").then((module) => ({
    default: module.DockerCleanupDialog,
  })),
);
const LazyUseInAnotherAppDialog = lazy(() =>
  import("./mcp/UseInAnotherAppDialog").then((module) => ({
    default: module.UseInAnotherAppDialog,
  })),
);

export function CustomSnoozeDialogHost() {
  const request = useCustomSnoozeRequest((state) => state.request);
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- resolves any pending snooze request promise with null when the dialog host unmounts
  useEffect(() => () => finishCustomSnooze(null), []);
  if (!request) return null;
  return (
    <DialogWindow onWindowClosed={() => finishCustomSnooze(null)}>
      <Suspense fallback={null}>
        <LazyCustomSnoozeDialog />
      </Suspense>
    </DialogWindow>
  );
}

/** Hosted once at the root, so Cmd-K and Settings can open it from anywhere. */
export function UseInAnotherAppDialogHost() {
  const request = useAtomValue(mcpAppDialogRequestAtom);
  if (request === null) return null;
  return (
    <Suspense fallback={null}>
      <LazyUseInAnotherAppDialog requested={request.environmentId} />
    </Suspense>
  );
}

/** Prune and Clean up, opened from the Docker map, a lane, a thread's block or Cmd-K. */
export function DockerCleanupDialogHost() {
  const request = useAtomValue(dockerCleanupRequestAtom);
  if (request === null) return null;
  return (
    <DialogWindow onWindowClosed={closeDockerCleanup}>
      <Suspense fallback={null}>
        <LazyDockerCleanupDialog key={JSON.stringify(request)} request={request} />
      </Suspense>
    </DialogWindow>
  );
}
