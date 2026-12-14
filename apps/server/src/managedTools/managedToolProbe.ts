/**
 * The isolated `--version` probe, ported from Noli's `version_smoke`: a cleared environment whose
 * home, config and cache folders all point at a private smoke home, stdin and stderr closed,
 * stdout capped at 4 KiB, 30 s, and output that must equal the expected text exactly.
 */
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

const PROBE_OUTPUT_BYTES = 4096;
const PROBE_TIMEOUT = "30 seconds";

/** Windows cannot start a process without these. */
const WINDOWS_PASSTHROUGH = ["SystemRoot", "WINDIR", "COMSPEC", "PATHEXT"] as const;

export class ManagedToolProbeError extends Schema.TaggedError<ManagedToolProbeError>()(
  "ManagedToolProbeError",
  {
    reason: Schema.Literals(["start", "exit", "timeout", "output_limit", "mismatch"]),
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    return `The downloaded tool's --version check failed: ${this.reason}`;
  }
}

/**
 * Runs `<executable> --version` with `home` (created owner-only) as every home folder and checks
 * that the trimmed stdout equals `expected`, for example `codex-cli 0.177.3`, or matches it as an
 * anchored pattern. Interruption or the timeout kills the child.
 */
export const probeVersion = Effect.fn("ManagedToolProbe.version")(function* (input: {
  readonly executable: string;
  readonly home: string;
  readonly expected: string | RegExp;
}) {
  const fs = yield* FileSystem.FileSystem;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const platform = yield* HostProcess.Platform;
  const hostEnv = yield* HostProcess.Environment;
  const home = input.home;
  yield* fs
    .makeDirectory(home, { recursive: true, mode: 0o700 })
    .pipe(Effect.mapError((cause) => new ManagedToolProbeError({ reason: "start", cause })));
  const env: Record<string, string> = {
    HOME: home,
    USERPROFILE: home,
    XDG_CONFIG_HOME: home,
    XDG_CACHE_HOME: home,
    XDG_DATA_HOME: home,
    CODEX_HOME: home,
    CLAUDE_CONFIG_DIR: home,
    DISABLE_AUTOUPDATER: "1",
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
    CI: "1",
  };
  if (platform === "win32") {
    for (const key of WINDOWS_PASSTHROUGH) {
      const value = hostEnv[key];
      if (value !== undefined) env[key] = value;
    }
    Object.assign(env, { APPDATA: home, LOCALAPPDATA: home, TEMP: home, TMP: home });
  }

  const run = Effect.gen(function* () {
    const child = yield* spawner
      .spawn(
        ChildProcess.make(input.executable, ["--version"], {
          cwd: home,
          env,
          extendEnv: false,
          stdin: "ignore",
          stderr: "ignore",
          forceKillAfter: "1 second",
        }),
      )
      .pipe(Effect.mapError((cause) => new ManagedToolProbeError({ reason: "start", cause })));
    const chunks: Array<Uint8Array> = [];
    let size = 0;
    yield* child.stdout.pipe(
      Stream.mapError((cause) => new ManagedToolProbeError({ reason: "exit", cause })),
      Stream.runForEach((chunk) => {
        size += chunk.byteLength;
        if (size > PROBE_OUTPUT_BYTES) {
          return Effect.fail(new ManagedToolProbeError({ reason: "output_limit" }));
        }
        chunks.push(chunk);
        return Effect.void;
      }),
    );
    const code = yield* child.exitCode.pipe(
      Effect.mapError((cause) => new ManagedToolProbeError({ reason: "exit", cause })),
    );
    return { code, stdout: Buffer.concat(chunks, size) };
  }).pipe(
    Effect.scoped,
    Effect.timeoutOrElse({
      duration: PROBE_TIMEOUT,
      orElse: () => Effect.fail(new ManagedToolProbeError({ reason: "timeout" })),
    }),
  );
  const output = yield* run;
  if (output.code !== 0) return yield* new ManagedToolProbeError({ reason: "exit" });
  // Invalid UTF-8 decodes to U+FFFD and so never equals the expected text.
  const stdout = output.stdout.toString("utf8").trim();
  const expected = input.expected;
  if (typeof expected === "string" ? stdout !== expected : !expected.test(stdout)) {
    return yield* new ManagedToolProbeError({ reason: "mismatch" });
  }
});
