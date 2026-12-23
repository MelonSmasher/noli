import * as Console from "effect/Console";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import { Command, Flag, GlobalFlag, Prompt } from "effect/cli";
import * as CliError from "effect/cli/CliError";
import * as FetchHttpClient from "effect/http/FetchHttpClient";

import * as ServerConfig from "../config.ts";
import * as ProcessRunner from "../processRunner.ts";
import * as UserService from "../service/UserService.ts";
import * as HeadlessUpdate from "../update/HeadlessUpdate.ts";
import { baseDirFlag, resolveCliAuthConfig } from "./config.ts";

const flags = {
  baseDir: baseDirFlag,
  check: Flag.Boolean("check").pipe(
    Flag.withDescription("Only report whether a newer Noli is published; change nothing."),
    Flag.withDefault(false),
  ),
  yes: Flag.Boolean("yes").pipe(
    Flag.withAlias("y"),
    Flag.withDescription("Update or roll back without asking first."),
    Flag.withDefault(false),
  ),
  release: Flag.String("release").pipe(
    Flag.withDescription("Install only this version; do nothing when the latest is another one."),
    Flag.optional,
  ),
  rollback: Flag.Boolean("rollback").pipe(
    Flag.withDescription(
      "Switch back to the previous version and restart the service. Restore the database copy a failed update names first.",
    ),
    Flag.withDefault(false),
  ),
  resolve: Flag.Boolean("resolve").pipe(
    Flag.withDescription(
      "Keep the current version and clear a failed update, so updates run again.",
    ),
    Flag.withDefault(false),
  ),
} as const;

const stepText = (version: string): Record<HeadlessUpdate.UpdateStep, string> => ({
  download: `Downloading and verifying Noli ${version}...`,
  unpack: "Unpacking and checking it...",
  switch: `Switching ~/.local/lib/noli/current to ${version}...`,
  restart: "Restarting the Noli service...",
  health: `Waiting for the server to report ${version} (up to ${Duration.toMinutes(HeadlessUpdate.HEALTH_TIMEOUT)} minutes; a first start may migrate the database)...`,
});

/** Asks in a terminal; elsewhere only `--yes` answers. */
const confirmed = Effect.fn("update.confirmed")(function* (yes: boolean, message: string) {
  if (yes) return true;
  if (!(process.stdin.isTTY && process.stdout.isTTY)) {
    return yield* new CliError.UserError({
      cause: null,
      userMessage: "Run this in a terminal to confirm, or pass --yes.",
    });
  }
  return yield* Prompt.run(Prompt.Confirm({ message, initial: false })).pipe(
    Effect.catchTags({ QuitError: () => Effect.succeed(false) }),
  );
});

const resolveAttempt = Effect.gen(function* () {
  const updates = yield* HeadlessUpdate.HeadlessUpdate;
  const attempt = yield* updates.resolve;
  yield* Console.log(
    attempt === null
      ? "There is no update attempt to clear."
      : `Cleared the update from ${attempt.from} to ${attempt.to}. Updates can run again.`,
  );
});

const rollBack = Effect.fn("update.rollBack")(function* (yes: boolean) {
  const updates = yield* HeadlessUpdate.HeadlessUpdate;
  const status = yield* updates.status;
  if (status.unresolved !== null) yield* Console.log(`${status.unresolved.message}\n`);
  if (status.previous !== null) {
    if (status.unresolved === null) {
      const { dbPath } = yield* ServerConfig.ServerConfig;
      yield* Console.log(
        `If a newer Noli than ${status.previous} migrated your database, ${status.previous} may not start on it. Stop the service and copy ${dbPath}.pre-migration-v<number> over ${dbPath} first; once that worked, delete ${dbPath}-wal and ${dbPath}-shm. That loses anything done since the copy.\n`,
      );
    }
    const ok = yield* confirmed(yes, `Switch Noli back to ${status.previous} and restart it?`);
    if (!ok) return yield* Console.log("Nothing changed.");
  }
  const result = yield* updates.rollback((step) =>
    Console.log(stepText(status.previous ?? "")[step]),
  );
  yield* Console.log(
    result.restarted
      ? `Noli ${result.to} is running.`
      : `Switched to Noli ${result.to}. No Noli service is installed; restart noli to run it.`,
  );
});

const update = Effect.fn("update.update")(function* (input: {
  readonly check: boolean;
  readonly yes: boolean;
  readonly release: Option.Option<string>;
}) {
  const updates = yield* HeadlessUpdate.HeadlessUpdate;
  const status = yield* updates.status;
  if (status.unresolved !== null) {
    if (!input.check) return yield* status.unresolved;
    yield* Console.log(`${status.unresolved.message}\n`);
  }
  const offer = yield* updates.check;
  if (offer === null) return yield* Console.log(`Noli ${status.version} is up to date.`);
  yield* Console.log(`Noli ${status.version} -> ${offer.version}  ${offer.releaseUrl}`);
  if (input.check) {
    if (offer.payload === null) {
      yield* Console.log("This release has no update package for this machine.");
    }
    return;
  }
  if (Option.isSome(input.release) && input.release.value !== offer.version) {
    return yield* new CliError.UserError({
      cause: null,
      userMessage: `Noli ${offer.version} is the latest, not ${input.release.value}. Nothing changed.`,
    });
  }
  if (offer.payload !== null) {
    const ok = yield* confirmed(input.yes, `Update to Noli ${offer.version} and restart it?`);
    if (!ok) return yield* Console.log("Nothing changed.");
  }
  const result = yield* updates.install(offer, (step) =>
    Console.log(stepText(offer.version)[step]),
  );
  yield* Console.log(
    result.restarted
      ? `Noli ${result.to} is running. ${result.from} stays installed for noli update --rollback.`
      : `Installed Noli ${result.to}. No Noli service is installed; restart noli to run it.`,
  );
  if (result.removed.length > 0) {
    yield* Console.log(`Removed older versions: ${result.removed.join(", ")}`);
  }
});

export const updateCommand = Command.make("update", flags).pipe(
  Command.withDescription(
    "Update Noli installed by install.sh to the latest release, verified with Noli's signing key, and restart its service.",
  ),
  Command.withHandler((input) =>
    Effect.gen(function* () {
      if ([input.check, input.rollback, input.resolve].filter(Boolean).length > 1) {
        return yield* new CliError.UserError({
          cause: null,
          userMessage: "Use only one of --check, --rollback and --resolve.",
        });
      }
      const config = yield* resolveCliAuthConfig(input, yield* GlobalFlag.LogLevel, {
        quietLogs: true,
        prepareDirectories: false,
      });
      const program = input.resolve
        ? resolveAttempt
        : input.rollback
          ? rollBack(input.yes)
          : update(input);
      return yield* program.pipe(
        Effect.mapError((error) =>
          CliError.isCliError(error)
            ? error
            : new CliError.UserError({ cause: error, userMessage: error.message }),
        ),
        Effect.provide(
          HeadlessUpdate.layer().pipe(
            Layer.provide(UserService.layer),
            Layer.provide(ProcessRunner.layer),
            Layer.provide(FetchHttpClient.layer),
            Layer.provideMerge(ServerConfig.layer(config)),
          ),
        ),
      );
    }),
  ),
);
