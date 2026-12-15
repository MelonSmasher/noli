import * as HostProcess from "@noli/shared/HostProcess";
import * as Console from "effect/Console";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import { Command, Flag } from "effect/cli";

import * as CodexSandbox from "../provider/CodexSandbox.ts";
import { usernsRestricted } from "../preview/PreviewBrowserHost.ts";
import { loadAppArmorProfile, removeAppArmorProfile, runStep } from "./hostSetup.ts";
import { resolveRootCliCommand } from "./invocation.ts";

const removeFlag = Flag.Boolean("remove").pipe(
  Flag.withDescription("Unload and delete the AppArmor profile this command installed."),
  Flag.withDefault(false),
);

const PROFILE = CodexSandbox.APPARMOR_PROFILE_PATH;

/**
 * Decided from the host's state, never by trying bwrap: run under sudo, root keeps the
 * capabilities the restriction takes from the user who runs Codex, so a try would pass.
 */
const sandboxSetupCommand = Command.make("setup", { remove: removeFlag }).pipe(
  Command.withDescription(
    "Set up this Linux host for the sandbox Codex runs commands in: allow bubblewrap where AppArmor restricts user namespaces.",
  ),
  Command.withHandler(({ remove }) =>
    Effect.gen(function* () {
      if ((yield* HostProcess.Platform) !== "linux") {
        return yield* Console.log("Nothing to set up: Codex's sandbox runs as is on this system.");
      }
      const fs = yield* FileSystem.FileSystem;
      const isRoot = (yield* HostProcess.UserId) === 0;
      const ours = yield* fs.exists(PROFILE).pipe(Effect.orElseSucceed(() => false));
      const setupCommand = yield* resolveRootCliCommand(
        CodexSandbox.SETUP_SUBCOMMAND,
        remove ? ["--remove"] : [],
      );

      if (remove) {
        if (!ours) return yield* Console.log(`There is no profile at ${PROFILE} to remove.`);
        if (!isRoot) return yield* Console.log(`This needs root. Run:\n\n  ${setupCommand}\n`);
        const unloaded = yield* removeAppArmorProfile(PROFILE);
        return yield* Console.log(
          `${unloaded ? "Unloaded and deleted" : "Deleted"} the AppArmor profile at ${PROFILE}.`,
        );
      }

      if (!(yield* usernsRestricted)) {
        return yield* Console.log(
          "This host does not restrict user namespaces, so Codex's sandbox needs no setup.",
        );
      }

      const hasBwrap = yield* fs
        .exists(CodexSandbox.SYSTEM_BWRAP)
        .pipe(Effect.orElseSucceed(() => false));
      if (!isRoot) {
        const others = yield* CodexSandbox.otherSystemBwrapProfiles;
        if (hasBwrap && others.length > 0) {
          return yield* Console.log(
            `${others.join(", ")} already sets up ${CodexSandbox.SYSTEM_BWRAP}; Noli leaves it as is.` +
              (ours
                ? ` Noli's own profile at ${PROFILE} conflicts with it. To remove that, run:\n\n  ${yield* resolveRootCliCommand(CodexSandbox.SETUP_SUBCOMMAND, ["--remove"])}\n`
                : ""),
          );
        }
        if (ours && hasBwrap) {
          return yield* Console.log(
            `The AppArmor profile at ${PROFILE} is installed. If Codex still reports a blocked sandbox, the profile is not loaded. To load it, run:\n\n  ${setupCommand}\n`,
          );
        }
        const steps = [
          ...(hasBwrap ? [] : ["installs bubblewrap"]),
          ...(others.length === 0
            ? [
                `installs an AppArmor profile at ${PROFILE} that allows ${CodexSandbox.SYSTEM_BWRAP}`,
              ]
            : ours
              ? [`removes Noli's profile at ${PROFILE}, which conflicts with ${others.join(", ")}`]
              : []),
        ];
        yield* Console.log(
          `This host blocks the sandbox Codex runs commands in. Setup ${steps.join(" and ")}.`,
        );
        return yield* Console.log(`\nThis needs root. Run:\n\n  ${setupCommand}\n`);
      }

      // Installed first: without /usr/bin/bwrap Codex uses its bundled copy, which no profile
      // for the system path covers, and the package can bring its own profile for that path.
      if (!hasBwrap) {
        const hasApt = yield* fs.exists("/usr/bin/apt-get").pipe(Effect.orElseSucceed(() => false));
        if (!hasApt) {
          return yield* Console.log(
            `Codex needs ${CodexSandbox.SYSTEM_BWRAP}. Install bubblewrap with your package manager, then run this again.`,
          );
        }
        yield* runStep("refresh the package lists", "apt-get", ["update"]);
        yield* runStep("install bubblewrap", "apt-get", [
          "install",
          "-y",
          "--no-install-recommends",
          "bubblewrap",
        ]);
        yield* Console.log("Installed bubblewrap.");
      }

      const others = yield* CodexSandbox.otherSystemBwrapProfiles;
      if (others.length > 0) {
        if (ours) {
          yield* removeAppArmorProfile(PROFILE);
          yield* Console.log(
            `Removed Noli's profile at ${PROFILE}: two profiles for ${CodexSandbox.SYSTEM_BWRAP} would stop it from running.`,
          );
        }
        return yield* Console.log(
          `${others.join(", ")} already sets up ${CodexSandbox.SYSTEM_BWRAP}; Noli leaves it as is.`,
        );
      }

      const written = yield* loadAppArmorProfile(PROFILE, CodexSandbox.APPARMOR_PROFILE);
      yield* Console.log(
        `${written ? "Wrote and loaded" : "Reloaded"} the AppArmor profile at ${PROFILE} that allows ${CodexSandbox.SYSTEM_BWRAP} to build Codex's sandbox.`,
      );
      yield* Console.log("This host is ready for Codex's sandbox.");
    }),
  ),
);

export const sandboxCommand = Command.make("sandbox").pipe(
  Command.withDescription("Manage the sandbox Codex runs commands in on this host."),
  Command.withSubcommands([sandboxSetupCommand]),
);
