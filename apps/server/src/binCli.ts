import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as NetService from "@noli/shared/Net";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as References from "effect/References";
import * as Runtime from "effect/Runtime";
import { Command } from "effect/cli";
import * as CliError from "effect/cli/CliError";
import * as FetchHttpClient from "effect/http/FetchHttpClient";

import packageJson from "../package.json" with { type: "json" };
import type { acpMcpBridgeCommand, acpMcpCallCommand } from "./cli/acpMcpBridge.ts";
import type { appCommand } from "./cli/app.ts";
import type { authCommand } from "./cli/auth.ts";
import type { browserCommand } from "./cli/browser.ts";
import type { claudeHistoryCommand } from "./cli/claudeHistory.ts";
import type { doctorCommand } from "./cli/doctor.ts";
import type { environmentCommand } from "./cli/environment.ts";
import type { mcpCommand } from "./cli/mcp.ts";
import type { meshCommand } from "./cli/mesh.ts";
import type { policyCommand } from "./cli/policy.ts";
import type { projectCommand } from "./cli/project.ts";
import type { sandboxCommand } from "./cli/sandbox.ts";
import type { serveCommand, startCommand } from "./cli/serverCommand.ts";
import { sharedServerCommandFlags } from "./cli/serverFlags.ts";
import type { serviceCommand } from "./cli/service.ts";
import type { speechWorkerCommand } from "./cli/speechWorker.ts";
import type { themeCommand } from "./cli/theme.ts";
import type { threadCommand } from "./cli/thread.ts";
import type { traceCommand } from "./cli/trace.ts";
import type { triageCommand } from "./cli/triage.ts";
import type { updateCommand } from "./cli/update.ts";
import type { workflowCommand } from "./cli/workflow.ts";
import { extendConnectionAttemptTimeout, keepOutboundFetchOnHttp1 } from "./outboundHttp.ts";

const layerCliRuntime = Layer.mergeAll(
  NodeServices.layer,
  NodeCrypto.layer,
  NetService.layer,
  FetchHttpClient.layer,
);

const helpCommand = Command.make("help").pipe(
  Command.withDescription("Show command help."),
  Command.withHandler(() =>
    Effect.fail(new CliError.ShowHelp({ commandPath: ["noli"], errors: [] })),
  ),
);

function makeSubcommandStub(
  name: string,
  description?: string,
  shortDescription?: string,
  unlisted?: boolean,
) {
  const base = Command.make(name);
  const described =
    description === undefined ? base : base.pipe(Command.withDescription(description));
  const withShort =
    shortDescription === undefined
      ? described
      : described.pipe(Command.withShortDescription(shortDescription));
  return unlisted ? withShort.pipe(Command.unlisted) : withShort;
}

type LoadedCliSubcommand =
  | typeof helpCommand
  | typeof acpMcpBridgeCommand
  | typeof acpMcpCallCommand
  | typeof startCommand
  | typeof serveCommand
  | typeof appCommand
  | typeof authCommand
  | typeof environmentCommand
  | typeof mcpCommand
  | typeof meshCommand
  | typeof browserCommand
  | typeof sandboxCommand
  | typeof projectCommand
  | typeof threadCommand
  | typeof workflowCommand
  | typeof serviceCommand
  | typeof updateCommand
  | typeof claudeHistoryCommand
  | typeof speechWorkerCommand
  | typeof themeCommand
  | typeof traceCommand
  | typeof doctorCommand
  | typeof policyCommand
  | typeof triageCommand;

type CliSubcommand = LoadedCliSubcommand | ReturnType<typeof makeSubcommandStub>;

interface LazySubcommandDescriptor {
  readonly name: string;
  readonly description?: string;
  readonly shortDescription?: string;
  readonly unlisted?: boolean;
  readonly load: () => Promise<LoadedCliSubcommand>;
}

const subcommandEntries: ReadonlyArray<CliSubcommand | LazySubcommandDescriptor> = [
  helpCommand,
  {
    name: "acp-mcp-bridge",
    description: "Bridge Noli's MCP endpoint to stdio for ACP agents.",
    unlisted: true,
    load: () => import("./cli/acpMcpBridge.ts").then((m) => m.acpMcpBridgeCommand),
  },
  {
    name: "acp-mcp-call",
    description: "Call one Noli MCP tool from an ACP agent terminal.",
    unlisted: true,
    load: () => import("./cli/acpMcpBridge.ts").then((m) => m.acpMcpCallCommand),
  },
  {
    name: "start",
    description: "Same as `noli`.",
    unlisted: true,
    load: () => import("./cli/serverCommand.ts").then((m) => m.startCommand),
  },
  {
    name: "serve",
    shortDescription: "Run Noli in this terminal, with no browser.",
    description: "Run Noli in this terminal without opening a browser.",
    load: () => import("./cli/serverCommand.ts").then((m) => m.serveCommand),
  },
  {
    name: "app",
    description: "Open a project in the running Noli desktop app.",
    load: () => import("./cli/app.ts").then((m) => m.appCommand),
  },
  {
    name: "auth",
    description: "Manage the local auth control plane for headless deployments.",
    load: () => import("./cli/auth.ts").then((m) => m.authCommand),
  },
  {
    name: "environment",
    description:
      "Name this environment, or link other Noli environments so agents here can work there.",
    load: () => import("./cli/environment.ts").then((m) => m.environmentCommand),
  },
  {
    name: "mcp",
    description: "Connect agents outside Noli to this environment over MCP.",
    load: () => import("./cli/mcp.ts").then((m) => m.mcpCommand),
  },
  {
    name: "mesh",
    description:
      "Reach your other machines over Noli Mesh: sign in, pair by comparing emoji, change access, and revoke.",
    load: () => import("./cli/mesh.ts").then((m) => m.meshCommand),
  },
  {
    name: "service",
    description:
      "Run Noli as a per-user background service (systemd on Linux, launchd on macOS, Task Scheduler on Windows).",
    load: () => import("./cli/service.ts").then((m) => m.serviceCommand),
  },
  {
    name: "update",
    description:
      "Update Noli installed by install.sh to the latest release, verified with Noli's signing key, and restart its service.",
    load: () => import("./cli/update.ts").then((m) => m.updateCommand),
  },
  {
    name: "browser",
    description: "Open pages in Noli's browser and set it up on this host.",
    load: () => import("./cli/browser.ts").then((m) => m.browserCommand),
  },
  {
    name: "sandbox",
    description: "Manage the sandbox Codex runs commands in on this host.",
    load: () => import("./cli/sandbox.ts").then((m) => m.sandboxCommand),
  },
  {
    name: "project",
    description: "Manage projects.",
    load: () => import("./cli/project.ts").then((m) => m.projectCommand),
  },
  {
    name: "thread",
    description: "Start, message, and read threads on the running server.",
    load: () => import("./cli/thread.ts").then((m) => m.threadCommand),
  },
  {
    name: "workflow",
    description: "Start, inspect and steer durable workflow runs on the running server.",
    load: () => import("./cli/workflow.ts").then((m) => m.workflowCommand),
  },
  {
    name: "__claude-history",
    unlisted: true,
    load: () => import("./cli/claudeHistory.ts").then((m) => m.claudeHistoryCommand),
  },
  {
    name: "__speech-worker",
    unlisted: true,
    load: () => import("./cli/speechWorker.ts").then((m) => m.speechWorkerCommand),
  },
  {
    name: "theme",
    description: "Inspect and set environment-wide theme defaults.",
    load: () => import("./cli/theme.ts").then((m) => m.themeCommand),
  },
  {
    name: "trace",
    description: "Inspect the local server trace file.",
    load: () => import("./cli/trace.ts").then((m) => m.traceCommand),
  },
  {
    name: "doctor",
    description: "Inspect this Noli data directory and repair it.",
    load: () => import("./cli/doctor.ts").then((m) => m.doctorCommand),
  },
  {
    name: "policy",
    description: "Inspect the administrator's managed policy.",
    load: () => import("./cli/policy.ts").then((m) => m.policyCommand),
  },
  {
    name: "triage",
    description:
      "Investigate a Noli problem on this machine with Claude Code, Codex, or Antigravity, and help file a good issue.",
    load: () => import("./cli/triage.ts").then((m) => m.triageCommand),
  },
];

function isLazyDescriptor(
  entry: CliSubcommand | LazySubcommandDescriptor,
): entry is LazySubcommandDescriptor {
  return "load" in entry;
}

// Loading a subcommand whose name only appears as a flag value costs one module; missing one breaks it.
function subcommandsToLoad(args: ReadonlyArray<string>): "all" | ReadonlySet<string> {
  // The wizard and shell completions walk the whole command tree.
  return args.some((arg) => /^--(?:completions|wizard|no-wizard)(?:=|$)/.test(arg))
    ? "all"
    : new Set(args);
}

async function buildCli({ args }: { readonly args?: ReadonlyArray<string> } = {}) {
  const selection = args === undefined ? "all" : subcommandsToLoad(args);

  const subcommands: ReadonlyArray<CliSubcommand> = await Promise.all(
    subcommandEntries.map((entry) => {
      if (!isLazyDescriptor(entry)) return entry;
      if (selection === "all" || selection.has(entry.name)) {
        return entry.load();
      }
      return makeSubcommandStub(
        entry.name,
        entry.description,
        entry.shortDescription,
        entry.unlisted,
      );
    }),
  );

  return Command.make("noli", { ...sharedServerCommandFlags }).pipe(
    Command.withDescription("Run Noli in this terminal and open it in your browser."),
    Command.withHandler((flags) =>
      Effect.promise(() => import("./cli/serverCommand.ts")).pipe(
        Effect.flatMap(({ runDefaultServerCommand }) => runDefaultServerCommand(flags)),
      ),
    ),
    Command.withSubcommands(subcommands),
  );
}

export const makeCli = (options?: { readonly args?: ReadonlyArray<string> }) =>
  Effect.promise(() => buildCli(options));

export const runCliWith = (args: ReadonlyArray<string>, options?: { readonly version?: string }) =>
  makeCli({ args }).pipe(
    Effect.flatMap((command) =>
      Command.runWith(command, { version: options?.version ?? packageJson.version })(args),
    ),
  );

export function runCli() {
  extendConnectionAttemptTimeout();
  keepOutboundFetchOnHttp1();
  const args = process.argv.slice(2);
  makeCli({ args }).pipe(
    Effect.flatMap((command) => Command.run(command, { version: packageJson.version })),
    Effect.scoped,
    Effect.provide(layerCliRuntime),
    // runMain reports a fatal error with console.log, which corrupts `--json` output on stdout.
    Effect.tapCause((cause) =>
      Cause.hasInterruptsOnly(cause) || !Runtime.getErrorReported(Cause.squash(cause))
        ? Effect.void
        : Effect.logError(cause).pipe(Effect.provideService(References.LogToStderr, true)),
    ),
    NodeRuntime.runMain({ disableErrorReporting: true }),
  );
}
