import * as NodeUtil from "node:util";

import { type ProjectSettingsOverrides } from "@noli/contracts";
import * as Effect from "effect/Effect";

import * as ProjectStore from "../orchestration-v2/ProjectStore.ts";
import * as Settings from "../serverSettings.ts";

export function deletedProjectOverridePatch(entry: ProjectSettingsOverrides | undefined) {
  // Keep cleanup policy for deleted threads; omitting providerInstances would preserve obsolete references in the merge.
  if (
    entry === undefined ||
    (entry.worktreeCleanup === undefined && entry.dockerCleanup === undefined)
  ) {
    return null;
  }
  return {
    ...(entry.worktreeCleanup === undefined ? {} : { worktreeCleanup: entry.worktreeCleanup }),
    ...(entry.dockerCleanup === undefined ? {} : { dockerCleanup: entry.dockerCleanup }),
    providerInstances: {},
  };
}

export const sweep = Effect.gen(function* () {
  const serverSettings = yield* Settings.ServerSettingsService;
  const projectStore = yield* ProjectStore.ProjectStoreV2;

  const settings = yield* serverSettings.getSettings;
  const projects = yield* projectStore.list({ includeDeleted: true });
  const projectsById = new Map<string, ProjectStore.ProjectRow>(
    projects.map((project) => [project.projectId, project]),
  );

  const overrides = Object.entries(settings.projectSettingsOverrides).flatMap(
    ([projectId, entry]) => {
      const project = projectsById.get(projectId);
      if (project?.deletedAt === null) return [];
      const patch = project ? deletedProjectOverridePatch(entry) : null;
      if (NodeUtil.isDeepStrictEqual(entry, patch)) return [];
      return [[projectId, patch] as const];
    },
  );
  // A deleted project's Docker allowances go with it; nothing reads them for deleted threads.
  const dockerProjects = Object.entries(settings.dockerPolicy.projects).filter(
    ([projectId]) => projectsById.get(projectId)?.deletedAt === null,
  );
  const dockerSwept = dockerProjects.length !== Object.keys(settings.dockerPolicy.projects).length;
  if (overrides.length === 0 && !dockerSwept) return;

  yield* serverSettings.updateSettings({
    ...(overrides.length === 0 ? {} : { projectSettingsOverrides: Object.fromEntries(overrides) }),
    ...(dockerSwept
      ? { dockerPolicy: { ...settings.dockerPolicy, projects: Object.fromEntries(dockerProjects) } }
      : {}),
  });
}).pipe(
  Effect.asVoid,
  Effect.catchCause((cause) =>
    Effect.logWarning("Failed to sweep orphaned project settings overrides.", cause),
  ),
);
