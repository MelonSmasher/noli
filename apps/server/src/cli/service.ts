import * as HostProcess from "@noli/shared/HostProcess";
import * as Console from "effect/Console";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as CliError from "effect/cli/CliError";
import * as Command from "effect/cli/Command";

import * as ProcessRunner from "../processRunner.ts";
import * as UserService from "../service/UserService.ts";

const withService = <A>(
  operation: (
    service: UserService.UserService["Service"],
  ) => Effect.Effect<A, UserService.UserServiceError>,
) =>
  UserService.UserService.pipe(
    Effect.flatMap(operation),
    Effect.mapError(
      (error) => new CliError.UserError({ cause: error, userMessage: error.message }),
    ),
    Effect.provide(UserService.layer.pipe(Layer.provide(ProcessRunner.layer))),
  );

const LOG_HINTS: Record<UserService.UserServiceManager, string> = {
  systemd: "Logs: journalctl --user -u noli",
  launchd: "Logs: ~/Library/Logs/codes.noli.server.log",
  schtasks: "If it does not start, run `noli.exe serve` in a window to see why.",
};

const installCommand = Command.make("install").pipe(
  Command.withDescription(
    "Run `noli serve` as a background service for this user, started at login and restarted if it stops.",
  ),
  Command.withHandler(() =>
    Effect.gen(function* () {
      const result = yield* withService((service) => service.install);
      const username = (yield* HostProcess.Username) ?? "$USER";
      yield* Console.log(
        [
          `${result.replaced ? "Updated" : "Installed"} the Noli service (${result.unitPath}) and ${result.replaced ? "restarted" : "started"} it.`,
          LOG_HINTS[result.manager],
          ...(result.manager === "schtasks"
            ? [
                "It runs while you are signed in to Windows, from the folder this noli.exe is in. If you move the folder, run this again.",
              ]
            : []),
          ...(result.lingerOff
            ? [
                "Lingering is off for this user, so the service stops when you log out.",
                `To keep it running, run: loginctl enable-linger ${username}  (this may need an administrator)`,
              ]
            : []),
          "",
        ].join("\n"),
      );
    }),
  ),
);

const uninstallCommand = Command.make("uninstall").pipe(
  Command.withDescription(
    "Stop the Noli service and remove it. Leaves Noli and its data in place.",
  ),
  Command.withHandler(() =>
    withService((service) => service.uninstall).pipe(
      Effect.flatMap((removed) =>
        Console.log(
          removed ? "Stopped and removed the Noli service." : "The Noli service is not installed.",
        ),
      ),
    ),
  ),
);

const statusCommand = Command.make("status").pipe(
  Command.withDescription("Show whether the Noli service is installed and running."),
  Command.withHandler(() =>
    withService((service) => service.status).pipe(
      Effect.flatMap((status) =>
        Console.log(
          [
            `${status.manager === "schtasks" ? "Scheduled task" : "Service file"}: ${status.unitPath} (${
              status.unit === "managed"
                ? "installed"
                : status.unit === "absent"
                  ? "not installed"
                  : "not written by Noli"
            })`,
            ...(status.enabled === undefined
              ? []
              : [`Starts at login: ${status.enabled ? "yes" : "no"}`]),
            `Running: ${status.running ? "yes" : "no"}`,
            ...(status.linger === undefined
              ? []
              : [`Keeps running after logout (linger): ${status.linger ? "yes" : "no"}`]),
            ...(status.unit === "managed" ? [LOG_HINTS[status.manager]] : []),
            "",
          ].join("\n"),
        ),
      ),
    ),
  ),
);

const restartCommand = Command.make("restart").pipe(
  Command.withDescription("Restart the Noli service."),
  Command.withHandler(() =>
    withService((service) => service.restart).pipe(
      Effect.andThen(Console.log("Restarted the Noli service.")),
    ),
  ),
);

export const serviceCommand = Command.make("service").pipe(
  Command.withDescription(
    "Run Noli as a per-user background service (systemd on Linux, launchd on macOS, Task Scheduler on Windows).",
  ),
  Command.withSubcommands([installCommand, uninstallCommand, statusCommand, restartCommand]),
);
