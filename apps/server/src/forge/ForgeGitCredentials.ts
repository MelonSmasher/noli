/**
 * Git over HTTPS with the forge accounts (port plan §7.8): per bound host, git asks the managed
 * `gh` or `glab` in that account's profile, and only that helper.
 */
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
  return `!f() { unset ${FORGE_CREDENTIAL_VARIABLES.join(" ")}; export ${exports}; exec ${shellQuote(input.executable)} auth git-credential "$@"; }; f`;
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
    const key = `credential.https://${host}.helper`;
    return [
      [key, ""],
      [key, helper],
    ] as const;
  });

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
        if (executable === undefined || executable === null) continue;
        entries.push({
          host,
          helper: forgeGitCredentialHelper({ executable, profile, path, platform }),
        });
      }
      return forgeGitCredentialConfig(entries);
    });
  }),
);
