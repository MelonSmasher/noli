import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import * as HostProcess from "@noli/shared/HostProcess";
import { windowsPowerShellPath, windowsSystem32Path } from "@noli/shared/windowsSystem";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";

import { deriveServerPaths } from "../config.ts";
import { resolveBaseDir } from "../os-jank.ts";
import { windowsUserSid } from "../ownerOnlyDirectory.ts";
import * as ProcessRunner from "../processRunner.ts";
import { isServerOwnershipHeld } from "../serverOwnership.ts";
import {
  encodeWindowsTask,
  renderWindowsTask,
  WINDOWS_TASK_DISABLED,
  WINDOWS_TASK_RUNNING,
  windowsTaskName,
  windowsTaskStateScript,
} from "./windowsTask.ts";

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
    return `Noli can install a user service on Linux (systemd), macOS (launchd) and Windows (Task Scheduler), not on ${this.platform}.`;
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

class UserServiceNotPackagedError extends Schema.TaggedError<UserServiceNotPackagedError>()(
  "UserServiceNotPackagedError",
  {},
) {
  override get message(): string {
    return "Run this with noli.exe from the unpacked Noli zip. The desktop app needs no service: it starts its own server.";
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
  | UserServiceNotPackagedError
  | UserServiceUnmanagedError
  | UserServiceNotInstalledError
  | UserServiceFileError
  | UserServiceCommandError;

type UnitState = "absent" | "managed" | "unmanaged";
export type UserServiceManager = "systemd" | "launchd" | "schtasks";

export interface UserServiceStatus {
  readonly manager: UserServiceManager;
  /** The unit file, or on Windows the scheduled task's name. */
  readonly unitPath: string;
  readonly unit: UnitState;
  /** Absent on launchd, which has no separate enabled state for a loaded agent. */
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
        readonly manager: UserServiceManager;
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

/** `schtasks /Query /HRESULT` exits with this when the task is not registered. */
const WINDOWS_TASK_NOT_FOUND = 0x80070002;
/** Windows ends a process a few seconds after its console closes. */
const WINDOWS_STOP_TIMEOUT = Duration.seconds(15);

interface Commands {
  readonly run: (
    step: Step,
  ) => Effect.Effect<ProcessRunner.ProcessRunOutput, UserServiceCommandError>;
  readonly probe: (
    command: string,
    args: ReadonlyArray<string>,
  ) => Effect.Effect<{ readonly ok: boolean; readonly stdout: string }>;
}

/** The same service as a scheduled task that starts when this user signs in. */
const makeWindowsService = Effect.fnUntraced(function* ({ run, probe }: Commands) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const environment = yield* HostProcess.Environment;
  const homeDir = yield* HostProcess.HomeDirectory;
  const executablePath = yield* HostProcess.ExecutablePath;
  const isPackaged = yield* HostProcess.IsExecutable;
  const { serverRuntimeStatePath } = yield* deriveServerPaths(
    yield* resolveBaseDir(environment.NOLI_HOME),
    undefined,
  );

  const schtasks = (
    step: string,
    verb: string,
    taskName: string,
    args: ReadonlyArray<string> = [],
    optional = false,
  ): Step => ({
    step,
    command: windowsSystem32Path(environment, "schtasks.exe"),
    args: [verb, "/TN", taskName, ...args],
    optional,
  });

  const inspectTask = Effect.gen(function* () {
    const userSid = yield* windowsUserSid.pipe(
      Effect.mapError(
        (cause) =>
          new UserServiceCommandError({
            step: "reading this user's Windows account",
            command: "whoami.exe",
            cause,
          }),
      ),
    );
    const taskName = windowsTaskName(userSid);
    const query = schtasks(
      "reading the scheduled task",
      "/Query",
      taskName,
      ["/XML", "/HRESULT"],
      true,
    );
    const { code, stdout } = yield* run(query);
    if (code !== 0 && Number(code) >>> 0 !== WINDOWS_TASK_NOT_FOUND) {
      return yield* new UserServiceCommandError({
        step: query.step,
        command: query.command,
        exitCode: Number(code ?? -1),
      });
    }
    const unit: UnitState =
      code !== 0 ? "absent" : stdout.includes(MANAGED_MARKER) ? "managed" : "unmanaged";
    return { userSid, taskName, unit };
  });

  // Ending the task closes the server's console and returns at once. A server started before the
  // old one lets go of the Noli home would exit again.
  const end = (taskName: string) =>
    run(schtasks("stopping the service", "/End", taskName, [], true)).pipe(
      Effect.andThen(
        Effect.sync(() => isServerOwnershipHeld(serverRuntimeStatePath)).pipe(
          Effect.repeat({ while: (held) => held, schedule: Schedule.spaced("250 millis") }),
          Effect.timeoutOption(WINDOWS_STOP_TIMEOUT),
        ),
      ),
    );
  const start = (taskName: string) => run(schtasks("starting the service", "/Run", taskName));

  const requireManaged = Effect.gen(function* () {
    const { taskName, unit } = yield* inspectTask;
    if (unit === "absent") return yield* new UserServiceNotInstalledError({ unitPath: taskName });
    if (unit === "unmanaged") return yield* new UserServiceUnmanagedError({ unitPath: taskName });
    return taskName;
  });

  return UserService.of({
    install: Effect.gen(function* () {
      if (!isPackaged) return yield* new UserServiceNotPackagedError();
      const { userSid, taskName, unit } = yield* inspectTask;
      if (unit === "unmanaged") return yield* new UserServiceUnmanagedError({ unitPath: taskName });
      const definition = renderWindowsTask({
        description: `Noli server. ${MANAGED_MARKER}`,
        userSid,
        conhostPath: windowsSystem32Path(environment, "conhost.exe"),
        executablePath,
        homeDir,
      });
      const replaced = unit === "managed";
      if (replaced) yield* end(taskName);
      yield* Effect.gen(function* () {
        const directory = yield* fs.makeTempDirectoryScoped({ prefix: "noli-service-" });
        const file = path.join(directory, "task.xml");
        yield* fs.writeFile(file, encodeWindowsTask(definition));
        yield* run(
          schtasks("registering the scheduled task", "/Create", taskName, ["/XML", file, "/F"]),
        );
      }).pipe(
        Effect.scoped,
        Effect.catchTags({
          PlatformError: (cause) =>
            Effect.fail(new UserServiceFileError({ unitPath: taskName, cause })),
        }),
      );
      yield* start(taskName);
      return { manager: "schtasks" as const, unitPath: taskName, replaced, lingerOff: false };
    }).pipe(Effect.withSpan("UserService.install")),
    uninstall: Effect.gen(function* () {
      const { taskName, unit } = yield* inspectTask;
      if (unit === "absent") return false;
      if (unit === "unmanaged") return yield* new UserServiceUnmanagedError({ unitPath: taskName });
      // Its repeating trigger would start an enabled task again.
      yield* run(schtasks("disabling the scheduled task", "/Change", taskName, ["/DISABLE"]));
      yield* end(taskName);
      yield* run(schtasks("removing the scheduled task", "/Delete", taskName, ["/F"]));
      return true;
    }).pipe(Effect.withSpan("UserService.uninstall")),
    status: Effect.gen(function* () {
      const { taskName, unit } = yield* inspectTask;
      const state =
        unit === "absent"
          ? ""
          : (yield* probe(windowsPowerShellPath(environment), [
              "-NoProfile",
              "-NonInteractive",
              "-Command",
              windowsTaskStateScript(taskName),
            ])).stdout;
      return {
        manager: "schtasks" as const,
        unitPath: taskName,
        unit,
        enabled: unit === "managed" && state !== WINDOWS_TASK_DISABLED,
        running: state === WINDOWS_TASK_RUNNING,
      };
    }).pipe(Effect.withSpan("UserService.status")),
    restart: requireManaged.pipe(
      Effect.tap(end),
      Effect.tap((taskName) =>
        run(schtasks("enabling the scheduled task", "/Change", taskName, ["/ENABLE"])),
      ),
      Effect.flatMap(start),
      Effect.asVoid,
      Effect.withSpan("UserService.restart"),
    ),
  });
});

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
    runner.run({ command, args, timeout: Duration.seconds(platform === "win32" ? 30 : 5) }).pipe(
      Effect.map((result) => ({ ok: result.code === 0, stdout: result.stdout.trim() })),
      Effect.orElseSucceed(() => ({ ok: false, stdout: "" })),
    );

  if (platform === "win32") return yield* makeWindowsService({ run, probe });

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
