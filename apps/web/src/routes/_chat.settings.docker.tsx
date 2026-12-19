import { createFileRoute } from "@tanstack/react-router";
import { DockerSettingsPanel } from "../components/settings/DockerSettings";

export const Route = createFileRoute("/_chat/settings/docker")({
  component: DockerSettingsPanel,
});
