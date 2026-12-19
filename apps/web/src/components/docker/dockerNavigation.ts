import type { EnvironmentId, ProjectId } from "@noli/contracts";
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
