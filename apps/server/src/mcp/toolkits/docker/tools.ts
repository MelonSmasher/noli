import {
  DockerActionRefused,
  DockerEngineUnavailable,
  DockerNotOwned,
  DockerRequestError,
  DockerToolActionResult,
  DockerToolCleanupInput,
  DockerToolCleanupResult,
  DockerToolContainerInput,
  DockerToolInspectResult,
  DockerToolKeepInput,
  DockerToolListInput,
  DockerToolListResult,
  DockerToolLogsInput,
  DockerToolLogsResult,
  DockerToolStatsInput,
  DockerToolStatsResult,
  DockerToolTarget,
  OrchestratorMcpFailure,
} from "@noli/contracts";
import * as Schema from "effect/Schema";
import { McpSchema, Tool, Toolkit } from "effect/ai";

import * as DockerService from "../../../docker/DockerService.ts";
import * as ThreadManagementService from "../../../orchestration-v2/ThreadManagementService.ts";
import * as McpInvocationContext from "../../McpInvocationContext.ts";

const dependencies = [
  McpInvocationContext.McpInvocationContext,
  ThreadManagementService.ThreadManagementService,
  DockerService.DockerService,
];

const DockerToolFailure = Schema.Union([
  DockerNotOwned,
  DockerActionRefused,
  DockerEngineUnavailable,
  DockerRequestError,
  OrchestratorMcpFailure,
]);

const ASKS =
  "On one of the user's this thread has no access to yet, Noli may ask the user in this thread first, and the call waits for the answer. If they decline, tell them; do not reach Docker another way (the engine's own socket, `-H`, another context).";

const DockerListTool = Tool.make("docker_list", {
  description:
    "List this thread's Docker containers, images, volumes and networks, and the user's it was given access to; the rest are counted. The `docker` CLI in this thread reaches the same engine through Noli, checked the same way.",
  parameters: DockerToolListInput,
  success: DockerToolListResult,
  failure: DockerToolFailure,
  dependencies,
})
  .annotate(Tool.Title, "List Docker resources")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const DockerInspectTool = Tool.make("docker_inspect", {
  description:
    "Docker's inspect JSON for a container, image, volume or network, the user's included, with no question asked. Another thread's or project's is refused.",
  parameters: DockerToolTarget,
  success: DockerToolInspectResult,
  failure: DockerToolFailure,
  dependencies,
})
  .annotate(Tool.Title, "Inspect Docker resource")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const DockerLogsTool = Tool.make("docker_logs", {
  description:
    "The last lines of a container's stdout and stderr: at most 200 lines and 64 KB. The user's included, with no question asked; another thread's or project's is refused.",
  parameters: DockerToolLogsInput,
  success: DockerToolLogsResult,
  failure: DockerToolFailure,
  dependencies,
})
  .annotate(Tool.Title, "Read container logs")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const DockerStatsTool = Tool.make("docker_stats", {
  description:
    "CPU (100% per core), memory and network rates of this thread's running containers, sampled over the last second or two. Answers within 3 seconds; `notSampled` counts running containers it had no sample for.",
  parameters: DockerToolStatsInput,
  success: DockerToolStatsResult,
  failure: DockerToolFailure,
  dependencies,
})
  .annotate(Tool.Title, "Docker container stats")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const containerTool = <const Name extends string>(
  name: Name,
  title: string,
  verb: string,
  destructive: boolean,
) =>
  Tool.make(name, {
    description: `${verb} a container this thread owns, or one of the user's. ${ASKS} Another thread's or project's is refused.`,
    parameters: DockerToolContainerInput,
    success: DockerToolActionResult,
    failure: DockerToolFailure,
    dependencies,
  })
    .annotate(Tool.Title, title)
    .annotate(Tool.Readonly, false)
    .annotate(Tool.Destructive, destructive)
    .annotate(Tool.Idempotent, true)
    .annotate(Tool.OpenWorld, false)
    .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const DockerStopTool = containerTool("docker_stop", "Stop container", "Stop", true);
const DockerStartTool = containerTool("docker_start", "Start container", "Start", false);
const DockerRestartTool = containerTool("docker_restart", "Restart container", "Restart", true);

const DockerRemoveTool = Tool.make("docker_remove", {
  description:
    "Remove a container, image, volume or network this thread owns, unless it is kept, or one of the user's. May ask first for one of the user's, as `docker_stop` does, and for a volume of the user's even when the thread has access. Another thread's or project's is refused. A container's anonymous volumes stay.",
  parameters: DockerToolTarget,
  success: DockerToolActionResult,
  failure: DockerToolFailure,
  dependencies,
})
  .annotate(Tool.Title, "Remove Docker resource")
  .annotate(Tool.Readonly, false)
  .annotate(Tool.Destructive, true)
  .annotate(Tool.Idempotent, false)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const DockerKeepTool = Tool.make("docker_keep", {
  description:
    "Keep a container, image, volume or network this thread made when the thread is deleted: it moves to the project instead of being removed. Use it when asked to keep one, such as a database volume. `keep: false` undoes a keep you set, never one the user set.",
  parameters: DockerToolKeepInput,
  success: DockerToolActionResult,
  failure: DockerToolFailure,
  dependencies,
})
  .annotate(Tool.Title, "Keep Docker resource")
  .annotate(Tool.Readonly, false)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const DockerCleanupTool = Tool.make("docker_cleanup", {
  description:
    "Remove what this thread made that nothing uses: stopped containers, unused networks, dangling and unused images, and unused volumes only when asked. The first call only previews and returns a planToken; nothing is removed until a second call passes that planToken back. Kept, waiting and shared items are left alone. Use it instead of `docker * prune`, which Noli refuses.",
  parameters: DockerToolCleanupInput,
  success: DockerToolCleanupResult,
  failure: DockerToolFailure,
  dependencies,
})
  .annotate(Tool.Title, "Clean up Docker resources")
  .annotate(Tool.Readonly, false)
  .annotate(Tool.Destructive, true)
  .annotate(Tool.Idempotent, false)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

export const DockerToolkit = Toolkit.make(
  DockerListTool,
  DockerInspectTool,
  DockerLogsTool,
  DockerStatsTool,
  DockerStopTool,
  DockerStartTool,
  DockerRestartTool,
  DockerRemoveTool,
  DockerKeepTool,
  DockerCleanupTool,
);
