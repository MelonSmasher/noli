/**
 * Git over HTTPS with the forge accounts (port plan §7.8): per bound host, git asks the managed
 * `gh` or `glab` in that account's profile, and only that helper.
 */
import { profileEnvironment } from "../sourceControl/profileEnvironment.ts";
import * as HostProcess from "@noli/shared/HostProcess";
import type { ManagedCliTool } from "@noli/source-control-core/server/ManagedCli";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";

import * as ManagedToolStore from "../managedTools/ManagedToolStore.ts";
import { GitCredentialHelpers } from "../vcs/VcsProcess.ts";
import {
  FORGE_CREDENTIAL_VARIABLES,
  type ForgeProfile,
  ForgeProfiles,
  profileVariables,
} from "./ForgeProfiles.ts";

const shellQuote = (value: string) => `'${value.replaceAll("'", `'\\''`)}'`;

/**
 * A git credential helper that runs `<executable> auth git-credential` in `profile`: the account's
 * login, no token variable from the server's or the agent's environment, and no keyring. Git runs
 * a `!` helper through `sh` and appends the action (`get`, `store`, `erase`) as its argument.
 */
export const forgeGitCredentialHelper = (input: {
  readonly executable: string;
  readonly profile: ForgeProfile;
  readonly path: Path.Path;
  readonly platform: NodeJS.Platform;
}): string => {
  const exports = Object.entries(profileVariables(input.path, input.profile, input.platform))
    .map(([name, value]) => `${name}=${shellQuote(value)}`)
    .join(" ");
  // The Git helper already selected the access-only profile. Do not let the
  // session's machine-login shim replace it with a PATH or keyring lookup.
  return `!f() { unset ${FORGE_CREDENTIAL_VARIABLES.join(" ")} NOLI_GH_MACHINE_PATH NOLI_GLAB_MACHINE_PATH NOLI_GH_DENIED_HOSTS NOLI_GLAB_DENIED_HOSTS GITLAB_HOST GITLAB_API_HOST GL_HOST; export ${exports}; exec ${shellQuote(input.executable)} auth git-credential "$@"; }; f`;
};

/**
 * The git config entries for `entries`, scoped to `https://<host>`. Each host's list starts with
 * an empty helper, which drops the helpers git read before it (the user's own), so git asks the
 * account's client alone. Other hosts keep the user's helpers.
 */
export const forgeGitCredentialConfig = (
  entries: ReadonlyArray<{ readonly host: string; readonly helper: string }>,
): ReadonlyArray<readonly [key: string, value: string]> =>
  entries.flatMap(({ host, helper }) => {
    if (!host) return [["credential.helper", ""]] as const;
    const key = `credential.https://${host}.helper`;
    if (!helper) return [[key, ""]] as const;
    return [
      [key, ""],
      [key, helper],
    ] as const;
  });

// Git for Windows runs helpers in its own `sh`, whose PATH holds `/c/…` entries.
const shellPathEntry = (directory: string) => {
  const drive = /^([a-z]):[\\/]/iu.exec(directory)?.[1];
  return drive === undefined
    ? directory
    : `/${drive.toLowerCase()}${directory.slice(2).replaceAll("\\", "/")}`;
};

// Origin registers its own helper at login. Run it with only that profile's Git configuration.
export function originGitCredentials(
  path: Path.Path,
  home: string | null | undefined,
  managedDirectory?: string,
) {
  if (home === undefined) return [];
  const host = "origin.cursor.com";
  if (!home) return [{ host, helper: "" }];
  const env = Object.entries(profileEnvironment(path, home, "cursor-origin"))
    .map(([k, v]) => k + "=" + shellQuote(v))
    .join(" ");
  const helper =
    '!f() { [ "$1" = get ] || return 0; unset GIT_CONFIG GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS GIT_CONFIG_GLOBAL GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR; export ' +
    env +
    (managedDirectory ? " PATH=" + shellQuote(shellPathEntry(managedDirectory)) + ':"$PATH"' : "") +
    " GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0 GIT_ASKPASS=false GIT_CEILING_DIRECTORIES=" +
    shellQuote(path.dirname(home)) +
    '; cd "$HOME" || exit 1; git credential fill; }; f';
  return [{ host, helper }];
}

/** The server's own git calls get a helper for every host bound to a signed-in account. */
export const layerServerGitCredentials = Layer.effect(
  GitCredentialHelpers,
  Effect.gen(function* () {
    const profiles = yield* ForgeProfiles;
    const store = yield* ManagedToolStore.ManagedToolStore;
    const path = yield* Path.Path;
    const platform = yield* HostProcess.Platform;
    return Effect.fn("ForgeGitCredentials.helpers")(function* (cwd: string) {
      const bound = yield* profiles.boundHosts({ cwd });
      const executables = new Map<ManagedCliTool, string | null>();
      const entries: Array<{ readonly host: string; readonly helper: string }> = [];
      for (const { host, tool, profile } of bound) {
        if (tool === null) {
          entries.push({ host, helper: "" });
          continue;
        }
        if (!executables.has(tool)) {
          executables.set(
            tool,
            yield* store.lease(tool).pipe(
              Effect.map((lease) => lease.executablePath),
              Effect.orElseSucceed(() => null),
            ),
          );
        }
        const executable = executables.get(tool);
        if (!executable) {
          entries.push({ host, helper: "" });
          continue;
        }
        entries.push({
          host,
          helper: forgeGitCredentialHelper({ executable, profile, path, platform }),
        });
      }
      return forgeGitCredentialConfig([
        ...entries,
        ...originGitCredentials(
          path,
          yield* profiles.originHome?.(cwd) ?? Effect.undefined,
          store.currentDirectory("origin"),
        ),
      ]);
    });
  }),
);
