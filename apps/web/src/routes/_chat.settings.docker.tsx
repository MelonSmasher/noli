import { createFileRoute } from "@tanstack/react-router";
import { DockerSettingsPanel } from "../components/settings/DockerSettings";
import {
  dockerSettingsTab,
  redirectDockerSettingsTab,
  retainDockerSettingsTab,
  validateDockerSettingsSearch,
} from "../components/settings/dockerSettingsTabs";

function SettingsDockerRoute() {
  const search = Route.useSearch();
  return <DockerSettingsPanel tab={dockerSettingsTab(search)} />;
}

export const Route = createFileRoute("/_chat/settings/docker")({
  validateSearch: validateDockerSettingsSearch,
  search: { middlewares: [retainDockerSettingsTab] },
  beforeLoad: redirectDockerSettingsTab,
  component: SettingsDockerRoute,
});
