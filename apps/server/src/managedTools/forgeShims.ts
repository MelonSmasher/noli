/**
 * A stable `PATH` entry for the managed `gh` and `glab` (port plan §7.7). `gh` sits under a folder
 * named for its version (`current/gh_<version>_<suffix>/bin/gh`), so `<stateDir>/forge-bin` holds
 * one small script per client that runs whatever release `current` names when it starts. An update
 * or rollback only moves `current`; the scripts never change.
 */
import type { ManagedCliTool } from "@noli/source-control-core/server/ManagedCli";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Random from "effect/Random";

import { CLIENT_SWITCHES } from "../forge/ForgeProfiles.ts";

/** Each client's executable inside its release's `files/`, as a `sh` glob. */
export const FORGE_SHIM_EXECUTABLES: Record<ManagedCliTool, string> = {
  gh: "gh_*/bin/gh",
  glab: "bin/glab",
};

const LABELS: Record<ManagedCliTool, string> = { gh: "GitHub CLI", glab: "GitLab CLI" };

export const forgeShimDirectory = (path: Path.Path, stateDir: string) =>
  path.join(stateDir, "forge-bin");

const shellQuote = (value: string) => `'${value.replaceAll("'", `'"'"'`)}'`;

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
    `export DBUS_SESSION_BUS_ADDRESS=${shellQuote(`unix:path=${directory}/dead-bus`)}`,
    ...Object.entries({
      ...CLIENT_SWITCHES[tool],
      ...(tool === "glab" ? { GLAB_USE_KEYRING: "false" } : {}),
    }).map(([name, value]) => `export ${name}=${shellQuote(value)}`),
    `for exe in ${shellQuote(`${currentDirectory}/`)}${FORGE_SHIM_EXECUTABLES[tool]}; do`,
    '  if [ -x "$exe" ]; then exec "$exe" "$@"; fi',
    "done",
    `echo ${shellQuote(`${tool}: the managed ${LABELS[tool]} is not installed. Install it in Settings → About → Tools.`)} >&2`,
    "exit 127",
    "",
  ].join("\n");

/**
 * Writes both scripts into `directory`, each only when its content differs, and returns the
 * directory. The clients run only on Linux and macOS, where `/bin/sh` runs the script.
 */
export const ensureForgeShims = Effect.fn("ForgeShims.ensure")(function* (
  directory: string,
  currentDirectory: (tool: ManagedCliTool) => string,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  yield* fs.makeDirectory(directory, { recursive: true, mode: 0o755 });
  for (const tool of ["gh", "glab"] as const) {
    const file = path.join(directory, tool);
    const script = forgeShimScript(tool, currentDirectory(tool), directory);
    const existing = yield* fs.readFileString(file).pipe(Effect.orElseSucceed(() => null));
    if (existing === script) continue;
    const temporary = `${file}.${(yield* Random.nextInt).toString(36)}.tmp`;
    yield* Effect.gen(function* () {
      yield* fs.writeFileString(temporary, script, { flag: "wx", mode: 0o755 });
      yield* fs.chmod(temporary, 0o755);
      yield* fs.rename(temporary, file);
    }).pipe(Effect.ensuring(fs.remove(temporary, { force: true }).pipe(Effect.ignore)));
  }
  return directory;
});
