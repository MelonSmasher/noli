import { useAtomValue } from "@effect/atom-react";
import type { EnvironmentId, ProjectId, ThreadId } from "@noli/contracts";
import { useNavigate } from "@tanstack/react-router";
import { part, plural, useGT } from "gt-react";
import { BrushCleaningIcon, ContainerIcon, SquareIcon, Trash2Icon } from "lucide-react";

import { dockerEnvironment } from "../state/docker";
import { useEnvironments } from "../state/environments";
import { useAtomCommand } from "../state/use-atom-command";
import { ITEM_ICON_CLASS, type CommandPaletteActionItem } from "./CommandPalette.logic";
import { openDockerCleanup } from "./docker/dockerCleanupDialogStore";
import { failureText } from "./docker/DockerOwnership";
import { useOpenDockerMap } from "./docker/dockerNavigation";
import { toastManager } from "./ui/toast";

/**
 * Docker's palette commands, each shown only where the machine serves Docker and you may do it.
 * Prune and Clean up act on the thread's machine, or on this machine without a thread.
 */
export function useCommandPaletteDockerItems(input: {
  readonly activeThread: {
    readonly environmentId: EnvironmentId;
    readonly id: ThreadId;
    readonly projectId: ProjectId;
    readonly title: string;
  } | null;
  readonly primaryEnvironmentId: EnvironmentId | null;
}): ReadonlyArray<CommandPaletteActionItem> {
  const gt = useGT();
  const navigate = useNavigate();
  const openMap = useOpenDockerMap();
  const stopLane = useAtomCommand(dockerEnvironment.stopLane, { reportFailure: false });
  const { environments } = useEnvironments();
  const serves = (environmentId: EnvironmentId | null) =>
    environmentId !== null &&
    environments.some(
      (environment) =>
        environment.environmentId === environmentId &&
        environment.connection.phase === "connected" &&
        environment.serverConfig?.environment.capabilities.docker === true,
    );
  const thread =
    input.activeThread !== null && serves(input.activeThread.environmentId)
      ? input.activeThread
      : null;
  const target =
    thread?.environmentId ??
    (serves(input.primaryEnvironmentId) ? input.primaryEnvironmentId : null);
  const canRead = useAtomValue(
    dockerEnvironment.list.permissionAtom(thread?.environmentId ?? null),
  );
  const canStop = useAtomValue(
    dockerEnvironment.stopLane.permissionAtom(thread?.environmentId ?? null),
  );
  const canClean = useAtomValue(dockerEnvironment.previewCleanup.permissionAtom(target));
  const anyDocker = environments.some(
    (environment) =>
      environment.connection.phase === "connected" &&
      environment.serverConfig?.environment.capabilities.docker === true,
  );

  const items: Array<CommandPaletteActionItem> = [];
  if (thread !== null && canRead) {
    items.push({
      kind: "action",
      value: "action:docker-show-thread",
      title: gt`Docker: show this thread's resources`,
      searchTerms: ["docker", "containers", "volumes", "stack", "map", "resources"],
      icon: <ContainerIcon className={ITEM_ICON_CLASS} />,
      run: async () => openMap(thread.environmentId, thread.projectId),
    });
  }
  if (thread !== null && canStop) {
    items.push({
      kind: "action",
      value: "action:docker-stop-thread",
      title: gt`Docker: stop this thread's containers`,
      searchTerms: ["docker", "stop", "containers", "compose", "down"],
      icon: <SquareIcon className={ITEM_ICON_CLASS} />,
      run: async () => {
        const result = await stopLane({
          environmentId: thread.environmentId,
          input: { owner: { kind: "thread", threadId: thread.id } },
        });
        if (result._tag === "Success") {
          const count = result.value.count;
          toastManager.add({
            type: "info",
            title:
              count === 0
                ? gt`Nothing of this thread's is running in Docker`
                : gt`${plural({ count }, { one: part`Stopping ${{ count }} container`, other: part`Stopping ${{ count }} containers` })}`,
          });
          return;
        }
        const description = failureText(result, gt`Docker could not stop them.`);
        if (description !== null) {
          toastManager.add({ type: "error", title: gt`Could not stop containers`, description });
        }
      },
    });
  }
  if (target !== null && canClean) {
    items.push(
      {
        kind: "action",
        value: "action:docker-prune",
        title: gt`Docker: prune…`,
        searchTerms: ["docker", "prune", "unused", "disk", "space", "images", "volumes"],
        icon: <Trash2Icon className={ITEM_ICON_CLASS} />,
        run: async () =>
          openDockerCleanup({ environmentId: target, scope: { kind: "all" }, preset: "prune" }),
      },
      {
        kind: "action",
        value: "action:docker-clean-up",
        title: gt`Docker: clean up…`,
        searchTerms: ["docker", "clean up", "cleanup", "remove", "disk", "space"],
        icon: <BrushCleaningIcon className={ITEM_ICON_CLASS} />,
        run: async () =>
          openDockerCleanup({
            environmentId: target,
            scope: thread === null ? { kind: "all" } : { kind: "thread", threadId: thread.id },
            preset: "cleanup",
          }),
      },
    );
  }
  if (anyDocker) {
    items.push({
      kind: "action",
      value: "action:docker-settings",
      title: gt`Open Docker settings`,
      searchTerms: ["docker", "settings", "engine", "containers", "rules", "access"],
      icon: <ContainerIcon className={ITEM_ICON_CLASS} />,
      run: async () => {
        await navigate({ to: "/settings/docker" });
      },
    });
  }
  return items;
}
