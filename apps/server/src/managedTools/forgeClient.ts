// oxlint-disable effecttsgo/node-builtin-import -- a shim's command starts one client and ends; it runs before any Effect runtime loads.
/**
 * What the Windows `gh` and `glab` shims run in place of the `sh` script Linux and macOS get
 * (`forgeShims.ts`): the same blocked-host rules, then the machine's client or the managed one.
 */
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import type { ManagedCliTool } from "@noli/source-control-core/server/ManagedCli";

import { managedClientSwitches } from "../forge/clientSwitches.ts";

/** `<command> <gh|glab> <the store's current directory> <the client's arguments>` */
export const FORGE_CLIENT_COMMAND = "__forge-client";

const LABELS: Record<ManagedCliTool, string> = {
  gh: "GitHub CLI",
  glab: "GitLab CLI",
};

export const forgeClientNotInstalled = (tool: ManagedCliTool) =>
  `${tool}: the managed ${LABELS[tool]} is not installed. Install it in Settings → About → Tools.`;

const VARIABLES: Record<
  ManagedCliTool,
  { readonly config: string; readonly host: string; readonly repo: string }
> = {
  gh: { config: "GH_CONFIG_DIR", host: "GH_HOST", repo: "GH_REPO" },
  glab: { config: "GLAB_CONFIG_DIR", host: "GITLAB_HOST", repo: "GLAB_REPO" },
};

type Selector = "host" | "repo" | "text";
const SELECTORS = new Map<string, Selector>([
  ["--hostname", "host"],
  ["--host", "host"],
  ["-h", "host"],
  ["--repo", "repo"],
  ["-R", "repo"],
  ["--body", "text"],
  ["--message", "text"],
  ["--title", "text"],
  ["--description", "text"],
  ["-t", "text"],
]);
const TEXT_SHORTHAND: Record<ManagedCliTool, string> = { gh: "-b", glab: "-m" };

/** The denied host a run names, by its arguments or variables. Only host selectors are read. */
const deniedHostOf = (
  tool: ManagedCliTool,
  args: ReadonlyArray<string>,
  env: NodeJS.ProcessEnv,
  denied: ReadonlyArray<string>,
): string | undefined => {
  const byHost = (value: string | undefined) => {
    if (!value) return undefined;
    const authority = value
      .replace(/^.*?:\/\//su, "")
      .replace(/\/.*$/su, "")
      .replace(/^.*@/su, "")
      .toLowerCase()
      .replace(/\.$/u, "");
    return denied.find((host) => authority === host || authority === `${host}:443`);
  };
  const byRepo = (value: string | undefined) => {
    if (!value) return undefined;
    if (!value.includes("://") && /@.*:.*\//su.test(value)) {
      return byHost(value.replace(/:.*$/su, ""));
    }
    return value.includes("://") || /\/.*\//su.test(value) ? byHost(value) : undefined;
  };
  const hosts = tool === "gh" ? [env.GH_HOST] : [env.GITLAB_HOST, env.GITLAB_API_HOST, env.GL_HOST];
  let found = hosts.map(byHost).find(Boolean) ?? byRepo(env[VARIABLES[tool].repo]);
  let selector: Selector | undefined;
  for (const arg of args) {
    if (found !== undefined) break;
    if (selector !== undefined) {
      if (selector !== "text") found = selector === "host" ? byHost(arg) : byRepo(arg);
      selector = undefined;
      continue;
    }
    selector = SELECTORS.get(arg) ?? (arg === TEXT_SHORTHAND[tool] ? "text" : undefined);
    if (selector !== undefined || /^--(?:body|message|title|description)=/u.test(arg)) continue;
    const value = arg.slice(arg.indexOf("=") + 1);
    if (/^(?:--hostname|--host|-h)=/u.test(arg)) found = byHost(value);
    else if (/^(?:--repo|-R)=/u.test(arg)) found = byRepo(value);
    else if (/^-R./su.test(arg)) found = byRepo(arg.slice(2));
    else if (/^-h./su.test(arg)) found = byHost(arg.slice(2));
    else if (arg.includes("://")) found = byHost(arg);
  }
  return found;
};

/** What a shim does with one call: the client to start and its environment, or why it will not. */
export const planForgeClient = (input: {
  readonly tool: ManagedCliTool;
  readonly currentDirectory: string;
  readonly args: ReadonlyArray<string>;
  readonly env: NodeJS.ProcessEnv;
  readonly exists: (path: string) => boolean;
}):
  | { readonly executable: string; readonly env: NodeJS.ProcessEnv }
  | { readonly refusal: string; readonly exitCode: number } => {
  const { tool } = input;
  const prefix = `NOLI_${tool.toUpperCase()}`;
  // Set for the shim itself; an Electron editor the client opens must not run as Node.
  const { ELECTRON_RUN_AS_NODE: _runAsNode, ...env } = input.env;
  if (/[\\/]no-login[\\/]disabled$/u.test(env[VARIABLES[tool].config] ?? "")) {
    return {
      refusal: env[`${prefix}_BLOCKED`] || "Host access is blocked. Check Settings.",
      exitCode: 1,
    };
  }
  const denied = (env[`${prefix}_DENIED_HOSTS`] ?? "").split(/\s+/u).filter(Boolean);
  if (denied.length > 0) {
    env[VARIABLES[tool].host] ||= env[`${prefix}_DEFAULT_HOST`];
    const host = deniedHostOf(tool, input.args, env, denied);
    if (host !== undefined) {
      return {
        refusal: `Host access is blocked for ${host}. Check Settings → Source control.`,
        exitCode: 1,
      };
    }
  }
  const { join } = NodePath.win32;
  const machine = (env[`${prefix}_MACHINE_PATH`] ?? "")
    .split(";")
    .filter(Boolean)
    .map((directory) => join(directory, `${tool}.exe`))
    .find(input.exists);
  // The machine's own client keeps its keyring and settings.
  if (machine !== undefined) return { executable: machine, env };
  const executable = join(input.currentDirectory, "bin", `${tool}.exe`);
  return input.exists(executable)
    ? { executable, env: { ...env, ...managedClientSwitches(tool) } }
    : { refusal: forgeClientNotInstalled(tool), exitCode: 127 };
};

export function runForgeClient(args: ReadonlyArray<string>): void {
  const [tool, currentDirectory, ...rest] = args;
  if ((tool !== "gh" && tool !== "glab") || currentDirectory === undefined) {
    process.exitCode = 2;
    return;
  }
  const plan = planForgeClient({
    tool,
    currentDirectory,
    args: rest,
    env: process.env,
    exists: NodeFS.existsSync,
  });
  if ("refusal" in plan) {
    process.stderr.write(`${plan.refusal}\n`);
    process.exitCode = plan.exitCode;
    return;
  }
  const child = NodeChildProcess.spawn(plan.executable, rest, { stdio: "inherit", env: plan.env });
  child.on("error", (error) => {
    process.stderr.write(`${tool}: ${error.message}\n`);
    process.exitCode = 1;
  });
  child.on("exit", (code) => {
    process.exitCode = code ?? 1;
  });
}
