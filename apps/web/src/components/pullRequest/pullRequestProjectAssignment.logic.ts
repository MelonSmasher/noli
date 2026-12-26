import {
  pullRequestRepositoryKey,
  type AssignableProject,
} from "@noli/client-runtime/pull-request-list-merge";
import { sourceControlClients } from "@noli/client-runtime/source-control-clients";
import type {
  EnvironmentId,
  EnvironmentMachineKind,
  ProjectId,
  ServerSettings,
} from "@noli/contracts";

/** Only a known assignment can establish that two machines will read as the same viewer. */
export function sharedPullRequestAccount(
  project: AssignableProject,
  settings: ServerSettings | undefined,
) {
  const kind = project.repositoryIdentity?.provider;
  if (!settings || (kind !== "github" && kind !== "gitlab")) return undefined;
  const host = sourceControlClients.changeRequestHost(project.repositoryIdentity, kind);
  if (!host || host === "unknown" || settings.pausedForgeHosts?.[host]) return undefined;
  return (
    settings.projectSettingsOverrides[project.id]?.forgeHostAccounts?.[host] ??
    settings.localForgeHostAccounts?.[host] ??
    settings.forgeHostAccounts[host]
  );
}

export interface PickableEnvironment {
  readonly environmentId: EnvironmentId;
  readonly projectId: ProjectId;
  readonly workspaceRoot: string;
  readonly label: string;
  readonly machine?: EnvironmentMachineKind;
}

export function resolvePickableEnvironments(
  current: { readonly environmentId: EnvironmentId; readonly projectId: ProjectId },
  projects: ReadonlyArray<AssignableProject & { readonly workspaceRoot: string }>,
  environments: ReadonlyArray<{
    readonly environmentId: EnvironmentId;
    readonly label: string;
    readonly machine?: EnvironmentMachineKind;
  }>,
): ReadonlyArray<PickableEnvironment> {
  const own = projects.find(
    (project) =>
      project.environmentId === current.environmentId && project.id === current.projectId,
  );
  const key = own === undefined ? undefined : pullRequestRepositoryKey(own);
  const ownEnvironment = environments.find(
    (environment) => environment.environmentId === current.environmentId,
  );
  if (own === undefined || !key || ownEnvironment === undefined) return [];
  const others = environments.flatMap((environment) => {
    if (environment.environmentId === current.environmentId) return [];
    const copy = projects.find(
      (project) =>
        project.environmentId === environment.environmentId &&
        pullRequestRepositoryKey(project) === key,
    );
    return copy === undefined
      ? []
      : [
          {
            environmentId: environment.environmentId,
            projectId: copy.id,
            workspaceRoot: copy.workspaceRoot,
            label: environment.label,
            ...(environment.machine === undefined ? {} : { machine: environment.machine }),
          },
        ];
  });
  if (others.length === 0) return [];
  return [
    {
      environmentId: current.environmentId,
      projectId: own.id,
      workspaceRoot: own.workspaceRoot,
      label: ownEnvironment.label,
      ...(ownEnvironment.machine === undefined ? {} : { machine: ownEnvironment.machine }),
    },
    ...others,
  ];
}
