import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Schema from "effect/Schema";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

export class HostSetupStepError extends Schema.TaggedError<HostSetupStepError>()(
  "HostSetupStepError",
  { step: Schema.String, detail: Schema.String },
) {
  override get message(): string {
    return `Could not ${this.step}: ${this.detail}`;
  }
}

export const runStep = Effect.fn("hostSetup.runStep")(function* (
  step: string,
  command: string,
  args: ReadonlyArray<string>,
) {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const exitCode = yield* spawner
    .exitCode(
      ChildProcess.make(command, args, { stdin: "inherit", stdout: "inherit", stderr: "inherit" }),
    )
    .pipe(Effect.mapError((cause) => new HostSetupStepError({ step, detail: String(cause) })));
  if (exitCode !== 0) {
    return yield* new HostSetupStepError({ step, detail: `${command} exited with ${exitCode}` });
  }
});

/**
 * Writes the profile unless it is on disk, then loads it. An existing file may carry an
 * administrator's edits, so it is reloaded as is. Returns whether the file was written.
 */
export const loadAppArmorProfile = Effect.fn("hostSetup.loadAppArmorProfile")(function* (
  path: string,
  content: string,
) {
  const fs = yield* FileSystem.FileSystem;
  const onDisk = yield* fs.exists(path).pipe(Effect.orElseSucceed(() => false));
  if (!onDisk) {
    yield* fs
      .writeFileString(path, content)
      .pipe(
        Effect.mapError(
          (cause) => new HostSetupStepError({ step: `write ${path}`, detail: cause.message }),
        ),
      );
  }
  yield* runStep("load the AppArmor profile", "apparmor_parser", ["-r", path]).pipe(
    // A file Noli just wrote and AppArmor refused would pass for an administrator's next time.
    Effect.tapError(() => (onDisk ? Effect.void : fs.remove(path).pipe(Effect.ignore))),
  );
  return !onDisk;
});

/**
 * Unloads and deletes the profile; returns whether it was loaded. `apparmor_parser -R` fails on a
 * profile that is not loaded ("Profile doesn't exist"), which must not keep the file.
 */
export const removeAppArmorProfile = Effect.fn("hostSetup.removeAppArmorProfile")(function* (
  path: string,
) {
  const fs = yield* FileSystem.FileSystem;
  if (!(yield* fs.exists(path).pipe(Effect.orElseSucceed(() => false)))) return false;
  const unloaded = yield* runStep("unload the AppArmor profile", "apparmor_parser", [
    "-R",
    path,
  ]).pipe(
    Effect.as(true),
    Effect.orElseSucceed(() => false),
  );
  yield* fs
    .remove(path)
    .pipe(
      Effect.mapError(
        (cause) => new HostSetupStepError({ step: `delete ${path}`, detail: cause.message }),
      ),
    );
  return unloaded;
});
