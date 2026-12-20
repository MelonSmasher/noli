import type { EnvironmentId, ProjectId, ThreadId } from "@noli/contracts";
import { useNavigate } from "@tanstack/react-router";

import { useSettingsProjectGroups } from "../settings/useSettingsProjectGroups";

/** Opens Settings › Agents › Docker on a machine, filtered to one of its projects. */
export function useOpenDockerMap() {
  const navigate = useNavigate();
  const groups = useSettingsProjectGroups();
  return (environmentId: EnvironmentId, projectId: ProjectId | null) => {
    const group =
      projectId === null
        ? undefined
        : groups.find((candidate) =>
            candidate.memberProjects.some(
              (member) => member.environmentId === environmentId && member.id === projectId,
            ),
          );
    void navigate({
      to: "/settings/docker",
      search: { project: group?.projectKey, machine: environmentId, checkout: undefined },
    });
  };
}

export interface OpenDockerSurfaceInput {
  readonly threadId: ThreadId;
  readonly scope?: "thread" | "project" | "all";
}

export interface OpenDockerSettingsInput {
  readonly tab: "cleanup" | "access";
  readonly environmentId?: EnvironmentId;
  readonly projectId?: ProjectId;
}

/** The live Docker view for a thread, and the Docker rules in Settings. */
export function useDockerNavigation() {
  const navigate = useNavigate();
  const groups = useSettingsProjectGroups();
  const openDockerSettings = ({ tab, environmentId, projectId }: OpenDockerSettingsInput) => {
    const group =
      projectId === undefined
        ? undefined
        : groups.find((candidate) =>
            candidate.memberProjects.some(
              (member) =>
                (environmentId === undefined || member.environmentId === environmentId) &&
                member.id === projectId,
            ),
          );
    void navigate({
      to: "/settings/docker",
      search: { project: group?.projectKey, machine: environmentId, checkout: undefined },
      hash: tab === "access" ? "docker-access" : "docker-cleanup",
      hashScrollIntoView: false,
    });
  };
  // Until the thread's right panel shows Docker, its live view is the one in Settings.
  const openDockerSurface = (_input: OpenDockerSurfaceInput) => {
    void navigate({ to: "/settings/docker" });
  };
  return { openDockerSurface, openDockerSettings };
}
