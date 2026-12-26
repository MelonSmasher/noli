import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";

import * as ProcessRunner from "../processRunner.ts";

const SYSTEMD_UNIT_FILE = "noli.service";
const LAUNCHD_LABEL = "codes.noli.server";
/** Uninstall and reinstall touch only a file carrying this line, never one the user wrote. */
const MANAGED_MARKER = "Managed by Noli (noli service install). Do not edit.";
const SYSTEMD_MARKER_LINE = `# ${MANAGED_MARKER}`;
const LAUNCHD_MARKER_LINE = `<!-- ${MANAGED_MARKER} -->`;
/** Where the headless `.deb` unpacks the server; it links `/usr/bin/noli` to `noli` here. */
const PACKAGE_LIB_DIR = "/usr/lib/noli";
const PACKAGE_BIN = "/usr/bin/noli";

/** True for an executable the `.deb` installed, which only the package manager replaces. */
export const isPackageExecutable = (realExecutablePath: string) =>
  realExecutablePath.startsWith(`${PACKAGE_LIB_DIR}/`);

/**
 * `%h` keeps the home path out of systemd syntax. The user manager has no reliable
 * network-online target; the server retries its own networking, and reads the login
 * shell's PATH at startup.
 */
const renderSystemdUnit = (execStart: string) =>
  [
    SYSTEMD_MARKER_LINE,
    "[Unit]",
    "Description=Noli server",
    "StartLimitIntervalSec=300",
    "StartLimitBurst=5",
    "",
    "[Service]",
    "Type=simple",
    "WorkingDirectory=%h",
    `ExecStart=${execStart} serve`,
    // The server stops its agents itself; systemd still kills the cgroup if that times out.
    "KillMode=mixed",
    // Agents share this cgroup; the default OOMPolicy=stop would stop the server when one is OOM-killed.
    "OOMPolicy=continue",
    "Restart=always",
    "RestartSec=5",
    // Favour the server over its agents; IOWeight needs a delegated io controller.
    "CPUWeight=1000",
    "IOWeight=1000",
    // The kernel caps this at the protection of user.slice, which only root can raise.
    "MemoryLow=1536M",
    // The lowest score a user manager may set: below its other services (200) and agents (300).
    "OOMScoreAdjust=100",
    "",
    "[Install]",
    "WantedBy=default.target",
    "",
  ].join("\n");

const escapeXmlText = (value: string) =>
  value.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");

/** launchd neither expands `~` nor reads the user's shell, so paths and PATH are spelled out. */
const renderLaunchdPlist = (input: {
  readonly homeDir: string;
  readonly environmentPath: string;
}) => {
  const path = (...segments: ReadonlyArray<string>) => [input.homeDir, ...segments].join("/");
  const logPath = escapeXmlText(path("Library", "Logs", `${LAUNCHD_LABEL}.log`));
  // ExitTimeOut gives the server time to stop its agents. Interactive avoids background throttling.
  return [
    `<?xml version="1.0" encoding="UTF-8"?>`,
    `<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">`,
    LAUNCHD_MARKER_LINE,
    `<plist version="1.0">`,
    `<dict>`,
    `  <key>Label</key>`,
    `  <string>${LAUNCHD_LABEL}</string>`,
    `  <key>ProgramArguments</key>`,
    `  <array>`,
    `    <string>${escapeXmlText(path(".local", "lib", "noli", "current", "noli"))}</string>`,
    `    <string>serve</string>`,
    `  </array>`,
    `  <key>EnvironmentVariables</key>`,
    `  <dict>`,
    `    <key>PATH</key>`,
    `    <string>${escapeXmlText(input.environmentPath)}</string>`,
    `  </dict>`,
    `  <key>WorkingDirectory</key>`,
    `  <string>${escapeXmlText(input.homeDir)}</string>`,
    `  <key>RunAtLoad</key>`,
    `  <true/>`,
    `  <key>KeepAlive</key>`,
    `  <true/>`,
    `  <key>ThrottleInterval</key>`,
    `  <integer>5</integer>`,
    `  <key>ExitTimeOut</key>`,
    `  <integer>90</integer>`,
    `  <key>ProcessType</key>`,
    `  <string>Interactive</string>`,
    `  <key>StandardOutPath</key>`,
    `  <string>${logPath}</string>`,
    `  <key>StandardErrorPath</key>`,
    `  <string>${logPath}</string>`,
    `</dict>`,
    `</plist>`,
    ``,
  ].join("\n");
};

/** A job that runs once when it is bootstrapped and is not started again when it exits. */
export const renderLaunchdJob = (input: {
  readonly label: string;
  readonly programArguments: ReadonlyArray<string>;
  readonly environmentPath: string;
  readonly logPath: string;
}) =>
  [
    `<?xml version="1.0" encoding="UTF-8"?>`,
    `<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">`,
    `<plist version="1.0">`,
    `<dict>`,
    `  <key>Label</key>`,
    `  <string>${escapeXmlText(input.label)}</string>`,
    `  <key>ProgramArguments</key>`,
    `  <array>`,
    ...input.programArguments.map((argument) => `    <string>${escapeXmlText(argument)}</string>`),
    `  </array>`,
    `  <key>EnvironmentVariables</key>`,
    `  <dict>`,
    `    <key>PATH</key>`,
    `    <string>${escapeXmlText(input.environmentPath)}</string>`,
    `  </dict>`,
    `  <key>RunAtLoad</key>`,
    `  <true/>`,
    `  <key>KeepAlive</key>`,
    `  <false/>`,
    `  <key>StandardOutPath</key>`,
    `  <string>${escapeXmlText(input.logPath)}</string>`,
    `  <key>StandardErrorPath</key>`,
    `  <string>${escapeXmlText(input.logPath)}</string>`,
    `</dict>`,
    `</plist>`,
    ``,
  ].join("\n");

class UserServiceUnsupportedError extends Schema.TaggedError<UserServiceUnsupportedError>()(
  "UserServiceUnsupportedError",
  { platform: Schema.String },
) {
  override get message(): string {
    return this.platform === "win32"
      ? "A background service is not supported on Windows yet. Run `noli serve` and leave its window open."
      : `Noli can install a user service on Linux (systemd) and macOS (launchd), not on ${this.platform}.`;
  }
}

class UserServiceRootError extends Schema.TaggedError<UserServiceRootError>()(
  "UserServiceRootError",
  {},
) {
  override get message(): string {
    return "Run this as your normal user, without sudo. The service belongs to one user.";
  }
}

class UserServiceExecutableMissingError extends Schema.TaggedError<UserServiceExecutableMissingError>()(
  "UserServiceExecutableMissingError",
  { executablePath: Schema.String },
) {
  override get message(): string {
    return `Noli is not installed at ${this.executablePath}. Run install.sh from the Noli archive.`;
  }
}

class UserServiceUnmanagedError extends Schema.TaggedError<UserServiceUnmanagedError>()(
  "UserServiceUnmanagedError",
  { unitPath: Schema.String },
) {
  override get message(): string {
    return `${this.unitPath} was not written by Noli. Move it away, then run this again.`;
  }
}

class UserServiceNotInstalledError extends Schema.TaggedError<UserServiceNotInstalledError>()(
  "UserServiceNotInstalledError",
  { unitPath: Schema.String },
) {
  override get message(): string {
    return `The Noli service is not installed (${this.unitPath} is missing). Run: noli service install`;
  }
}

class UserServiceFileError extends Schema.TaggedError<UserServiceFileError>()(
  "UserServiceFileError",
  { unitPath: Schema.String, cause: Schema.Defect() },
) {
  override get message(): string {
    return `Could not update ${this.unitPath}.`;
  }
}

class UserServiceCommandError extends Schema.TaggedError<UserServiceCommandError>()(
  "UserServiceCommandError",
  {
    step: Schema.String,
    command: Schema.String,
    exitCode: Schema.optional(Schema.Number),
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    return this.exitCode === undefined
      ? `Failed while ${this.step}: could not run ${this.command}.`
      : `Failed while ${this.step}: ${this.command} exited with code ${this.exitCode}.`;
  }
}

export type UserServiceError =
  | UserServiceUnsupportedError
  | UserServiceRootError
  | UserServiceExecutableMissingError
  | UserServiceUnmanagedError
  | UserServiceNotInstalledError
  | UserServiceFileError
  | UserServiceCommandError;

type UnitState = "absent" | "managed" | "unmanaged";

export interface UserServiceStatus {
  readonly manager: "systemd" | "launchd";
  readonly unitPath: string;
  readonly unit: UnitState;
  /** systemd only; launchd has no separate enabled state for a loaded agent. */
  readonly enabled?: boolean;
  readonly running: boolean;
  /** systemd only: without linger the user manager, and the service, stop at logout. */
  readonly linger?: boolean;
}

export class UserService extends Context.Service<
  UserService,
  {
    readonly install: Effect.Effect<
      {
        readonly manager: "systemd" | "launchd";
        readonly unitPath: string;
        readonly replaced: boolean;
        readonly lingerOff: boolean;
      },
      UserServiceError
    >;
    /** False when no unit was installed. */
    readonly uninstall: Effect.Effect<boolean, UserServiceError>;
    readonly status: Effect.Effect<UserServiceStatus, UserServiceError>;
    readonly restart: Effect.Effect<void, UserServiceError>;
  }
>()("noli/service/UserService") {}

interface Step {
  readonly step: string;
  readonly command: string;
  readonly args: ReadonlyArray<string>;
  /** A non-zero exit is ignored. */
  readonly optional?: boolean;
  readonly timeout?: Duration.Input;
}

/** Longer than systemd's TimeoutStopSec and launchd's ExitTimeOut (both 90s). */
const STOP_TIMEOUT = Duration.seconds(120);

const make = Effect.gen(function* () {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const runner = yield* ProcessRunner.ProcessRunner;
  const platform = yield* HostProcess.Platform;
  const homeDir = yield* HostProcess.HomeDirectory;
  const environment = yield* HostProcess.Environment;
  const uid = yield* HostProcess.UserId;
  const runningExecutable = yield* HostProcess.ExecutablePath;

  const manager =
    platform === "linux"
      ? ("systemd" as const)
      : platform === "darwin" && uid !== undefined
        ? ("launchd" as const)
        : undefined;
  const xdgConfigHome = environment.XDG_CONFIG_HOME ?? "";
  const unitPath =
    manager === "launchd"
      ? path.join(homeDir, "Library", "LaunchAgents", `${LAUNCHD_LABEL}.plist`)
      : path.join(
          path.isAbsolute(xdgConfigHome) ? xdgConfigHome : path.join(homeDir, ".config"),
          "systemd",
          "user",
          SYSTEMD_UNIT_FILE,
        );
  const markerLine = manager === "launchd" ? LAUNCHD_MARKER_LINE : SYSTEMD_MARKER_LINE;
  const domainTarget = `gui/${uid}`;
  const launchdTarget = `${domainTarget}/${LAUNCHD_LABEL}`;
  const systemctl = (
    step: string,
    args: ReadonlyArray<string>,
    timeout?: Duration.Input,
  ): Step => ({
    step,
    command: "systemctl",
    args: ["--user", ...args],
    ...(timeout === undefined ? {} : { timeout }),
  });

  const requireManager = Effect.gen(function* () {
    if (manager === undefined) return yield* new UserServiceUnsupportedError({ platform });
    if (uid === 0) return yield* new UserServiceRootError();
    return manager;
  });

  const fileError = (cause: unknown) => new UserServiceFileError({ unitPath, cause });

  const inspectUnit = Effect.gen(function* () {
    // A link may point anywhere, so it is never ours to replace or remove.
    const isLink = yield* fs.readLink(unitPath).pipe(
      Effect.as(true),
      Effect.orElseSucceed(() => false),
    );
    if (isLink) return "unmanaged" as const;
    const contents = yield* fs.readFileString(unitPath).pipe(
      Effect.asSome,
      Effect.catchIf(
        (error) => error.reason._tag === "NotFound",
        () => Effect.succeed(Option.none<string>()),
      ),
      Effect.mapError(fileError),
    );
    if (Option.isNone(contents)) return "absent" as const;
    return contents.value.split("\n").includes(markerLine)
      ? ("managed" as const)
      : ("unmanaged" as const);
  });

  const run = Effect.fn("UserService.run")(function* (step: Step) {
    yield* Effect.annotateCurrentSpan({ step: step.step, command: step.command });
    const result = yield* runner
      .run({ command: step.command, args: step.args, timeout: step.timeout })
      .pipe(
        Effect.mapError(
          (cause) => new UserServiceCommandError({ step: step.step, command: step.command, cause }),
        ),
      );
    if (result.code !== 0 && step.optional !== true) {
      return yield* new UserServiceCommandError({
        step: step.step,
        command: step.command,
        exitCode: Number(result.code ?? -1),
      });
    }
    return result;
  });

  const runAll = (steps: ReadonlyArray<Step>) => Effect.forEach(steps, run, { discard: true });

  /** Probes never fail: a missing tool or a non-zero exit reads as "no". */
  const probe = (command: string, args: ReadonlyArray<string>) =>
    runner.run({ command, args, timeout: Duration.seconds(5) }).pipe(
      Effect.map((result) => ({ ok: result.code === 0, stdout: result.stdout.trim() })),
      Effect.orElseSucceed(() => ({ ok: false, stdout: "" })),
    );

  const lingerEnabled = probe("loginctl", [
    "show-user",
    ...(uid === undefined ? [] : [String(uid)]),
    "--property=Linger",
    "--value",
  ]).pipe(Effect.map((result) => result.stdout === "yes"));

  const install: UserService["Service"]["install"] = Effect.gen(function* () {
    const kind = yield* requireManager;
    const realExecutable = yield* fs
      .realPath(runningExecutable)
      .pipe(Effect.orElseSucceed(() => runningExecutable));
    // The `.deb` keeps `/usr/bin/noli` across upgrades; nothing under `~/.local` is involved.
    const packaged = kind === "systemd" && isPackageExecutable(realExecutable);
    if (!packaged) {
      // `install.sh` points `current` at the active version folder, so the unit survives updates.
      const executablePath = path.join(homeDir, ".local", "lib", "noli", "current", "noli");
      if (!(yield* fs.exists(executablePath).pipe(Effect.mapError(fileError)))) {
        return yield* new UserServiceExecutableMissingError({ executablePath });
      }
    }
    const state = yield* inspectUnit;
    if (state === "unmanaged") return yield* new UserServiceUnmanagedError({ unitPath });
    const replaced = state === "managed";
    const contents =
      kind === "systemd"
        ? renderSystemdUnit(packaged ? PACKAGE_BIN : "%h/.local/lib/noli/current/noli")
        : renderLaunchdPlist({ homeDir, environmentPath: environment.PATH ?? "/usr/bin:/bin" });
    yield* writeFileStringAtomically({ filePath: unitPath, contents }).pipe(
      Effect.mapError(fileError),
      Effect.provideService(FileSystem.FileSystem, fs),
      Effect.provideService(Path.Path, path),
    );
    if (kind === "systemd") {
      yield* runAll([
        systemctl("reloading systemd user units", ["daemon-reload"]),
        systemctl("enabling and starting the service", ["enable", "--now", SYSTEMD_UNIT_FILE]),
        // A running service keeps the old executable until it restarts.
        ...(replaced
          ? [systemctl("restarting the service", ["restart", SYSTEMD_UNIT_FILE], STOP_TIMEOUT)]
          : []),
      ]);
      return { manager: kind, unitPath, replaced, lingerOff: !(yield* lingerEnabled) };
    }
    yield* runAll([
      ...(replaced
        ? [
            {
              step: "stopping the previous launch agent",
              command: "launchctl",
              args: ["bootout", launchdTarget],
              optional: true,
              timeout: STOP_TIMEOUT,
            },
          ]
        : []),
      // A persisted `launchctl disable` override makes bootstrap fail.
      {
        step: "enabling the launch agent",
        command: "launchctl",
        args: ["enable", launchdTarget],
        optional: true,
      },
      {
        step: "starting the launch agent",
        command: "launchctl",
        args: ["bootstrap", domainTarget, unitPath],
      },
    ]);
    return { manager: kind, unitPath, replaced, lingerOff: false };
  }).pipe(Effect.withSpan("UserService.install"));

  const uninstall: UserService["Service"]["uninstall"] = Effect.gen(function* () {
    const kind = yield* requireManager;
    const state = yield* inspectUnit;
    if (state === "absent") return false;
    if (state === "unmanaged") return yield* new UserServiceUnmanagedError({ unitPath });
    yield* runAll(
      kind === "systemd"
        ? [
            systemctl(
              "stopping and disabling the service",
              ["disable", "--now", SYSTEMD_UNIT_FILE],
              STOP_TIMEOUT,
            ),
          ]
        : [
            // An agent that is not loaded refuses bootout; the plist still goes.
            {
              step: "stopping the launch agent",
              command: "launchctl",
              args: ["bootout", launchdTarget],
              optional: true,
              timeout: STOP_TIMEOUT,
            },
          ],
    );
    yield* fs.remove(unitPath).pipe(Effect.mapError(fileError));
    if (kind === "systemd") {
      yield* run(systemctl("reloading systemd user units", ["daemon-reload"]));
    }
    return true;
  }).pipe(Effect.withSpan("UserService.uninstall"));

  const status: UserService["Service"]["status"] = Effect.gen(function* () {
    const kind = yield* requireManager;
    const unit = yield* inspectUnit;
    if (kind === "launchd") {
      const loaded = yield* probe("launchctl", ["print", launchdTarget]);
      return { manager: kind, unitPath, unit, running: loaded.ok };
    }
    const [enabled, active, linger] = yield* Effect.all(
      [
        probe("systemctl", ["--user", "is-enabled", SYSTEMD_UNIT_FILE]),
        probe("systemctl", ["--user", "is-active", SYSTEMD_UNIT_FILE]),
        lingerEnabled,
      ],
      { concurrency: "unbounded" },
    );
    return {
      manager: kind,
      unitPath,
      unit,
      enabled: enabled.stdout === "enabled",
      running: active.ok,
      linger,
    };
  }).pipe(Effect.withSpan("UserService.status"));

  const restart: UserService["Service"]["restart"] = Effect.gen(function* () {
    const kind = yield* requireManager;
    const state = yield* inspectUnit;
    if (state === "absent") return yield* new UserServiceNotInstalledError({ unitPath });
    if (state === "unmanaged") return yield* new UserServiceUnmanagedError({ unitPath });
    yield* run(
      kind === "systemd"
        ? systemctl("restarting the service", ["restart", SYSTEMD_UNIT_FILE], STOP_TIMEOUT)
        : {
            step: "restarting the launch agent",
            command: "launchctl",
            args: ["kickstart", "-k", launchdTarget],
            timeout: STOP_TIMEOUT,
          },
    );
  }).pipe(Effect.withSpan("UserService.restart"));

  return UserService.of({ install, uninstall, status, restart });
});

export const layer = Layer.effect(UserService, make);
