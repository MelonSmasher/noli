import { scopeThreadRef } from "@noli/client-runtime/environment";
import type { EnvironmentId, ProjectId, ThreadId } from "@noli/contracts";
import { useNavigate } from "@tanstack/react-router";

import { type DockerSurfaceScope, useRightPanelStore } from "../../rightPanelStore";
import { readThreadShells } from "../../state/entities";
import type { DockerSettingsTab } from "../settings/dockerSettingsTabs";
import { useSettingsProjectGroups } from "../settings/useSettingsProjectGroups";

/**
 * Opens the Docker tab in the thread's right panel, on the thread's own resources unless a wider
 * scope is asked for. Without `environmentId`, the thread is looked up among the loaded threads.
 */
export function openDockerSurface(target: {
  readonly threadId: ThreadId;
  readonly environmentId?: EnvironmentId;
  readonly scope?: DockerSurfaceScope;
}): void {
  const environmentId =
    target.environmentId ??
    readThreadShells().find((shell) => shell.id === target.threadId)?.environmentId;
  if (environmentId === undefined) return;
  useRightPanelStore
    .getState()
    .openDocker(scopeThreadRef(environmentId, target.threadId), target.scope);
}

/**
 * Settings › Docker on one of its tabs, on a machine and one of its projects when given. A hook:
 * the settings scope names a project by its sidebar group.
 */
export function useOpenDockerSettings() {
  const navigate = useNavigate();
  const groups = useSettingsProjectGroups();
  return (target: {
    readonly tab: DockerSettingsTab;
    readonly environmentId?: EnvironmentId;
    readonly projectId?: ProjectId;
  }) => {
    const group =
      target.projectId === undefined
        ? undefined
        : groups.find((candidate) =>
            candidate.memberProjects.some(
              (member) =>
                member.id === target.projectId &&
                (target.environmentId === undefined ||
                  member.environmentId === target.environmentId),
            ),
          );
    void navigate({
      to: "/settings/docker",
      search: {
        tab: target.tab,
        project: group?.projectKey,
        machine: target.environmentId,
        checkout: undefined,
      },
    });
  };
}
