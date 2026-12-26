/**
 * A stable `PATH` entry for the managed `gh` and `glab` (port plan §7.7). `gh` sits under a folder
 * named for its version (`current/gh_<version>_<suffix>/bin/gh`), so `<stateDir>/forge-bin` holds
 * one small script per client that runs whatever release `current` names when it starts. An update
 * or rollback only moves `current`; the scripts never change.
 */
import * as HostProcess from "@noli/shared/HostProcess";
import { resolveSelfInvocation, selfInvocationArgs } from "@noli/shared/nodeRuntime";
import type { ManagedCliTool } from "@noli/source-control-core/server/ManagedCli";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Random from "effect/Random";

import { managedClientSwitches } from "../forge/clientSwitches.ts";
import { FORGE_CLIENT_COMMAND, forgeClientNotInstalled } from "./forgeClient.ts";

/**
 * Each client's executable inside its release's `files/`, as a `sh` glob. Neither is versioned on
 * Windows, where both are `bin/<tool>.exe`.
 */
export const FORGE_SHIM_EXECUTABLES: Record<ManagedCliTool, string> = {
  gh: "gh_*/bin/gh",
  glab: "bin/glab",
};

export const forgeShimDirectory = (path: Path.Path, stateDir: string) =>
  path.join(stateDir, "forge-bin");

const shellQuote = (value: string) => `'${value.replaceAll("'", `'"'"'`)}'`;

// When this checkout uses a machine login, keep its executable and keyring.
// Only host selectors are interpreted here. User arguments are never evaluated.
function machineHostGuard(tool: ManagedCliTool) {
  const prefix = "NOLI_" + tool.toUpperCase();
  const host = tool === "gh" ? "GH_HOST" : "GITLAB_HOST";
  const repo = tool === "gh" ? "GH_REPO" : "GLAB_REPO";
  return [
    `if [ -n "$${prefix}_DENIED_HOSTS" ]; then`,
    "  set -f",
    "  check_host() {",
    '    [ -n "$1" ] || return 0',
    "    destination=${1#*://}; destination=${destination%%/*}; destination=${destination##*@}",
    '    destination=$(printf "%s" "$destination" | LC_ALL=C tr "[:upper:]" "[:lower:]") || exit 1',
    `    for denied in $${prefix}_DENIED_HOSTS; do`,
    '      case "${destination%.}" in "$denied"|"$denied":443) echo "Host access is blocked for $denied. Check Settings → Source control." >&2; exit 1;; esac',
    "    done",
    "  }",
    `  [ -n "$${host}" ] || export ${host}="$${prefix}_DEFAULT_HOST"`,
    `  check_host "$${host}"`,
    ...(tool === "glab" ? ['  check_host "$GITLAB_API_HOST"', '  check_host "$GL_HOST"'] : []),
    "  check_repo() {",
    '    case "$1" in *://*) check_host "$1";; *@*:*/*) check_host "${1%%:*}";; */*/*) check_host "$1";; esac',
    "  }",
    `  check_repo "$${repo}"`,
    '  selector=""',
    "  for arg do",
    '    case "$selector" in',
    '      host) check_host "$arg"; selector=""; continue;;',
    '      repo) check_repo "$arg"; selector=""; continue;;',
    '      text) selector=""; continue;;',
    "    esac",
    '    case "$arg" in',
    "      --hostname|--host|-h) selector=host;;",
    "      --repo|-R) selector=repo;;",
    "      --body|--message|--title|--description) selector=text;;",
    tool === "gh" ? "      -b|-t) selector=text;;" : "      -m|-t) selector=text;;",
    "      --body=*|--message=*|--title=*|--description=*) continue;;",
    '      --hostname=*|--host=*|-h=*) check_host "${arg#*=}";;',
    '      --repo=*|-R=*) check_repo "${arg#*=}";;',
    '      -R?*) check_repo "${arg#??}";;',
    '      -h?*) check_host "${arg#??}";;',
    '      *://*) check_host "$arg";;',
    "    esac",
    "  done",
    "  set +f",
    "fi",
    `if [ -n "$${prefix}_MACHINE_PATH" ]; then`,
    `  exe=$(PATH="$${prefix}_MACHINE_PATH" command -v ${tool}) && [ "$exe" != "$0" ] && [ -x "$exe" ] && exec "$exe" "$@"`,
    "fi",
  ];
}

/**
 * The script for `tool`; `currentDirectory` is the store's `current` link for it. The client's
 * D-Bus address names a socket in `directory` that never exists: glab 1.138 dials the session bus
 * on every call to an OAuth profile even with its keyring off (spike S4), and the agent keeps the
 * real bus for its own tools.
 */
export const forgeShimScript = (
  tool: ManagedCliTool,
  currentDirectory: string,
  directory: string,
) =>
  [
    "#!/bin/sh",
    'case "$' +
      (tool === "gh" ? "GH_CONFIG_DIR" : "GLAB_CONFIG_DIR") +
      '" in */no-login/disabled) printf "%s\\n" "$' +
      "{NOLI_" +
      tool.toUpperCase() +
      '_BLOCKED:-Host access is blocked. Check Settings.}" >&2; exit 1;; esac',
    ...machineHostGuard(tool),
    `export DBUS_SESSION_BUS_ADDRESS=${shellQuote(`unix:path=${directory}/dead-bus`)}`,
    ...Object.entries(managedClientSwitches(tool)).map(
      ([name, value]) => `export ${name}=${shellQuote(value)}`,
    ),
    `for exe in ${shellQuote(`${currentDirectory}/`)}${FORGE_SHIM_EXECUTABLES[tool]}; do`,
    '  if [ -x "$exe" ]; then exec "$exe" "$@"; fi',
    "done",
    `echo ${shellQuote(forgeClientNotInstalled(tool))} >&2`,
    "exit 127",
    "",
  ].join("\n");

/** On Windows each client's shims have a folder of their own, so a session can take one alone. */
export const windowsForgeShimDirectory = (
  path: Path.Path,
  directory: string,
  tool: ManagedCliTool,
) => path.join(directory, tool);

/**
 * The two files that start `command` on Windows. Git's `sh`, which Claude Code's shell is, finds no
 * `.cmd` by its bare name, so it gets a script. cmd.exe re-parses its arguments and ends them at a
 * line break, which is why a session with a bound account runs the client itself (`ForgeAgentReach`).
 */
export const windowsForgeShims = (command: ReadonlyArray<string>) => {
  // cmd.exe expands `%` even inside quotes; a Windows path holds no `"`.
  const words = command.map((word) => `"${word.replaceAll("%", "%%")}"`).join(" ");
  const ascii = /^[\x20-\x7e]*$/u.test(words);
  return {
    cmd: [
      "@echo off",
      "setlocal EnableExtensions DisableDelayedExpansion",
      ...(ascii ? [] : ["chcp 65001 >nul"]),
      'set "ELECTRON_RUN_AS_NODE=1"',
      `${words} %*`,
      "exit /b %ERRORLEVEL%",
      "",
    ].join("\r\n"),
    sh: `#!/bin/sh\nELECTRON_RUN_AS_NODE=1 exec ${command.map(shellQuote).join(" ")} "$@"\n`,
  };
};

const writeShim = Effect.fnUntraced(function* (file: string, script: string) {
  const fs = yield* FileSystem.FileSystem;
  const existing = yield* fs.readFileString(file).pipe(Effect.orElseSucceed(() => null));
  if (existing === script) return;
  const temporary = `${file}.${(yield* Random.nextInt).toString(36)}.tmp`;
  yield* Effect.gen(function* () {
    yield* fs.writeFileString(temporary, script, { flag: "wx", mode: 0o755 });
    yield* fs.chmod(temporary, 0o755);
    yield* fs.rename(temporary, file);
  }).pipe(Effect.ensuring(fs.remove(temporary, { force: true }).pipe(Effect.ignore)));
});

/** Writes each client's shims below `directory`, each only when its content differs. */
export const ensureForgeShims = Effect.fn("ForgeShims.ensure")(function* (
  directory: string,
  currentDirectory: (tool: ManagedCliTool) => string,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const windows = yield* HostProcess.isWindows;
  yield* fs.makeDirectory(directory, { recursive: true, mode: 0o755 });
  for (const tool of ["gh", "glab"] as const) {
    if (!windows) {
      const script = forgeShimScript(tool, currentDirectory(tool), directory);
      yield* writeShim(path.join(directory, tool), script);
      continue;
    }
    const invocation = yield* resolveSelfInvocation();
    const shims = windowsForgeShims([
      invocation.command,
      ...selfInvocationArgs(invocation, [FORGE_CLIENT_COMMAND, tool, currentDirectory(tool)]),
    ]);
    const folder = windowsForgeShimDirectory(path, directory, tool);
    yield* fs.makeDirectory(folder, { recursive: true, mode: 0o755 });
    yield* writeShim(path.join(folder, `${tool}.cmd`), shims.cmd);
    yield* writeShim(path.join(folder, tool), shims.sh);
  }
  return directory;
});
