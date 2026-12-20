import { redirect, type ParsedLocation, type SearchMiddleware } from "@tanstack/react-router";

export const DOCKER_SETTINGS_TABS = ["cleanup", "access"] as const;
export type DockerSettingsTab = (typeof DOCKER_SETTINGS_TABS)[number];

export interface DockerSettingsSearch {
  readonly tab?: DockerSettingsTab | undefined;
}

export function validateDockerSettingsSearch(raw: Record<string, unknown>): DockerSettingsSearch {
  const tab = DOCKER_SETTINGS_TABS.find((candidate) => candidate === raw.tab);
  return tab === undefined ? {} : { tab };
}

export const dockerSettingsTab = (search: DockerSettingsSearch): DockerSettingsTab =>
  search.tab ?? "cleanup";

/** The tab a settings anchor lives on; the engine line shows above both tabs. */
export function dockerSettingsTabForAnchor(hash: string): DockerSettingsTab | null {
  const anchor = hash.replace(/^#/, "");
  if (anchor === "docker-cleanup") return "cleanup";
  if (anchor === "docker-access") return "access";
  return null;
}

/** Clearing a search target's hash, or changing the scope, keeps the tab on screen. */
export const retainDockerSettingsTab: SearchMiddleware<DockerSettingsSearch> = ({
  search,
  next,
}) => {
  const result = next(search);
  if (Object.hasOwn(result, "tab") || search.tab === undefined) return result;
  return { ...result, tab: search.tab };
};

/** A search result or link names a row by its anchor; this opens the tab that holds it. */
export function redirectDockerSettingsTab({
  location,
  search,
}: {
  readonly location: Pick<ParsedLocation, "hash">;
  readonly search: DockerSettingsSearch;
}) {
  const tab = dockerSettingsTabForAnchor(location.hash);
  if (tab === null || tab === dockerSettingsTab(search)) return;
  throw redirect({
    to: "/settings/docker",
    search: { ...search, tab },
    hash: location.hash,
    replace: true,
  });
}
