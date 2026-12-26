// oxlint-disable effecttsgo/node-builtin-import -- tests stage a temporary home on disk.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { WindowsTool } from "../ownerOnlyDirectory.ts";
import * as ProcessRunner from "../processRunner.ts";
import * as UserService from "./UserService.ts";

const UID = 1000;

const output = (stdout = ""): ProcessRunner.ProcessRunOutput => ({
  stdout,
  stderr: "",
  code: ChildProcessSpawner.ExitCode(0),
  timedOut: false,
  stdoutTruncated: false,
  stderrTruncated: false,
  stdoutInvalidUtf8: false,
  stderrInvalidUtf8: false,
});

/** A home with `~/.local/lib/noli/current/noli` in place, as `install.sh` leaves it. */
const makeHome = () => {
  const home = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-user-service-"));
  const versionDir = NodePath.join(home, ".local", "lib", "noli", "1.2.3");
  NodeFS.mkdirSync(versionDir, { recursive: true });
  NodeFS.writeFileSync(NodePath.join(versionDir, "noli"), "#!/bin/sh\n", { mode: 0o755 });
  NodeFS.symlinkSync("1.2.3", NodePath.join(home, ".local", "lib", "noli", "current"));
  return home;
};

const withService = <A, E>(
  input: {
    readonly platform: NodeJS.Platform;
    readonly home: string;
    readonly linger?: "yes" | "no";
    readonly xdgConfigHome?: string;
    readonly executablePath?: string;
  },
  use: (service: UserService.UserService["Service"]) => Effect.Effect<A, E>,
) => {
  const calls: Array<ReadonlyArray<string>> = [];
  const run: ProcessRunner.ProcessRunner["Service"]["run"] = (request) =>
    Effect.sync(() => {
      const argv = [request.command, ...request.args];
      if (request.command === "loginctl") return output(`${input.linger ?? "yes"}\n`);
      calls.push(argv);
      return output();
    });
  return UserService.UserService.pipe(
    Effect.flatMap(use),
    Effect.provide(
      UserService.layer.pipe(
        Layer.provide(Layer.succeed(ProcessRunner.ProcessRunner, { run })),
        Layer.provide(NodeServices.layer),
      ),
    ),
    Effect.provideService(HostProcess.Platform, input.platform),
    Effect.provideService(HostProcess.HomeDirectory, input.home),
    Effect.provideService(HostProcess.UserId, UID),
    Effect.provideService(HostProcess.ExecutablePath, input.executablePath ?? process.execPath),
    Effect.provideService(HostProcess.Environment, {
      PATH: "/opt/tools/bin:/usr/bin:/bin",
      ...(input.xdgConfigHome === undefined ? {} : { XDG_CONFIG_HOME: input.xdgConfigHome }),
    }),
    Effect.map((value) => ({ value, calls })),
  );
};

const unitPath = (home: string) =>
  NodePath.join(home, ".config", "systemd", "user", "noli.service");
const plistPath = (home: string) =>
  NodePath.join(home, "Library", "LaunchAgents", "codes.noli.server.plist");

describe("UserService on Linux", () => {
  it.effect("writes a marked unit that runs the current version and starts it", () =>
    Effect.gen(function* () {
      const home = makeHome();
      const { value, calls } = yield* withService(
        { platform: "linux", home, linger: "no" },
        (s) => s.install,
      );

      const unit = NodeFS.readFileSync(unitPath(home), "utf8");
      expect(unit.split("\n")[0]).toBe("# Managed by Noli (noli service install). Do not edit.");
      expect(unit).toContain("\nExecStart=%h/.local/lib/noli/current/noli serve\n");
      expect(unit).toContain("\nRestart=always\n");
      expect(unit).toContain("\nWantedBy=default.target\n");
      expect(value).toEqual({
        manager: "systemd",
        unitPath: unitPath(home),
        replaced: false,
        lingerOff: true,
      });
      expect(calls).toEqual([
        ["systemctl", "--user", "daemon-reload"],
        ["systemctl", "--user", "enable", "--now", "noli.service"],
      ]);
    }),
  );

  it.effect("restarts the service when it replaces its own unit", () =>
    Effect.gen(function* () {
      const home = makeHome();
      yield* withService({ platform: "linux", home }, (s) => s.install);
      const { value, calls } = yield* withService({ platform: "linux", home }, (s) => s.install);

      expect(value.replaced).toBe(true);
      expect(value.lingerOff).toBe(false);
      expect(calls).toEqual([
        ["systemctl", "--user", "daemon-reload"],
        ["systemctl", "--user", "enable", "--now", "noli.service"],
        ["systemctl", "--user", "restart", "noli.service"],
      ]);
    }),
  );

  it.effect("follows an absolute XDG_CONFIG_HOME", () =>
    Effect.gen(function* () {
      const home = makeHome();
      const config = NodePath.join(home, "xdg");
      const { value } = yield* withService(
        { platform: "linux", home, xdgConfigHome: config },
        (s) => s.install,
      );
      expect(value.unitPath).toBe(NodePath.join(config, "systemd", "user", "noli.service"));
    }),
  );

  it.effect("refuses to overwrite or remove a unit it did not write", () =>
    Effect.gen(function* () {
      const home = makeHome();
      const foreign = "[Service]\nExecStart=/usr/bin/something-else\n";
      NodeFS.mkdirSync(NodePath.dirname(unitPath(home)), { recursive: true });
      NodeFS.writeFileSync(unitPath(home), foreign);

      const install = yield* withService({ platform: "linux", home }, (s) =>
        Effect.flip(s.install),
      );
      const uninstall = yield* withService({ platform: "linux", home }, (s) =>
        Effect.flip(s.uninstall),
      );

      expect(install.value._tag).toBe("UserServiceUnmanagedError");
      expect(uninstall.value._tag).toBe("UserServiceUnmanagedError");
      expect(install.calls).toEqual([]);
      expect(uninstall.calls).toEqual([]);
      expect(NodeFS.readFileSync(unitPath(home), "utf8")).toBe(foreign);
    }),
  );

  it.effect("refuses to replace a symlinked unit, even one pointing at a managed file", () =>
    Effect.gen(function* () {
      const home = makeHome();
      yield* withService({ platform: "linux", home }, (s) => s.install);
      const elsewhere = NodePath.join(home, "elsewhere.service");
      NodeFS.renameSync(unitPath(home), elsewhere);
      NodeFS.symlinkSync(elsewhere, unitPath(home));

      const { value } = yield* withService({ platform: "linux", home }, (s) =>
        Effect.flip(s.install),
      );
      expect(value._tag).toBe("UserServiceUnmanagedError");
    }),
  );

  it.effect("refuses when Noli is not installed under ~/.local/lib/noli/current", () =>
    Effect.gen(function* () {
      const home = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-user-service-"));
      const { value, calls } = yield* withService({ platform: "linux", home }, (s) =>
        Effect.flip(s.install),
      );
      expect(value._tag).toBe("UserServiceExecutableMissingError");
      expect(calls).toEqual([]);
      expect(NodeFS.existsSync(unitPath(home))).toBe(false);
    }),
  );

  it.effect("runs /usr/bin/noli for the .deb install, which needs nothing under ~/.local", () =>
    Effect.gen(function* () {
      const home = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-user-service-"));
      const { calls } = yield* withService(
        { platform: "linux", home, executablePath: "/usr/lib/noli/noli" },
        (s) => s.install,
      );
      const unit = NodeFS.readFileSync(unitPath(home), "utf8");
      expect(unit).toContain("\nExecStart=/usr/bin/noli serve\n");
      expect(unit).not.toContain(".local");
      expect(calls).toEqual([
        ["systemctl", "--user", "daemon-reload"],
        ["systemctl", "--user", "enable", "--now", "noli.service"],
      ]);
    }),
  );

  it.effect("uninstall stops, removes the unit and reloads", () =>
    Effect.gen(function* () {
      const home = makeHome();
      yield* withService({ platform: "linux", home }, (s) => s.install);
      const { value, calls } = yield* withService({ platform: "linux", home }, (s) => s.uninstall);

      expect(value).toBe(true);
      expect(NodeFS.existsSync(unitPath(home))).toBe(false);
      expect(calls).toEqual([
        ["systemctl", "--user", "disable", "--now", "noli.service"],
        ["systemctl", "--user", "daemon-reload"],
      ]);
      const again = yield* withService({ platform: "linux", home }, (s) => s.uninstall);
      expect(again.value).toBe(false);
      expect(again.calls).toEqual([]);
    }),
  );
});

describe("UserService on macOS", () => {
  it.effect("writes a marked launch agent and bootstraps it", () =>
    Effect.gen(function* () {
      const home = makeHome();
      const { value, calls } = yield* withService({ platform: "darwin", home }, (s) => s.install);

      const plist = NodeFS.readFileSync(plistPath(home), "utf8");
      expect(plist).toContain("\n<!-- Managed by Noli (noli service install). Do not edit. -->\n");
      expect(plist).toContain("<string>codes.noli.server</string>");
      expect(plist).toContain(
        `<string>${home}/.local/lib/noli/current/noli</string>\n    <string>serve</string>`,
      );
      expect(plist).toContain("<string>/opt/tools/bin:/usr/bin:/bin</string>");
      expect(plist).toContain("<key>KeepAlive</key>\n  <true/>");
      expect(value).toEqual({
        manager: "launchd",
        unitPath: plistPath(home),
        replaced: false,
        lingerOff: false,
      });
      expect(calls).toEqual([
        ["launchctl", "enable", `gui/${UID}/codes.noli.server`],
        ["launchctl", "bootstrap", `gui/${UID}`, plistPath(home)],
      ]);
    }),
  );

  it.effect("boots out the previous agent before replacing it, and on uninstall", () =>
    Effect.gen(function* () {
      const home = makeHome();
      yield* withService({ platform: "darwin", home }, (s) => s.install);
      const reinstall = yield* withService({ platform: "darwin", home }, (s) => s.install);
      expect(reinstall.calls).toEqual([
        ["launchctl", "bootout", `gui/${UID}/codes.noli.server`],
        ["launchctl", "enable", `gui/${UID}/codes.noli.server`],
        ["launchctl", "bootstrap", `gui/${UID}`, plistPath(home)],
      ]);

      const uninstall = yield* withService({ platform: "darwin", home }, (s) => s.uninstall);
      expect(uninstall.value).toBe(true);
      expect(uninstall.calls).toEqual([["launchctl", "bootout", `gui/${UID}/codes.noli.server`]]);
      expect(NodeFS.existsSync(plistPath(home))).toBe(false);
    }),
  );

  it.effect("refuses to overwrite a plist it did not write", () =>
    Effect.gen(function* () {
      const home = makeHome();
      NodeFS.mkdirSync(NodePath.dirname(plistPath(home)), { recursive: true });
      NodeFS.writeFileSync(plistPath(home), "<plist/>\n");
      const { value, calls } = yield* withService({ platform: "darwin", home }, (s) =>
        Effect.flip(s.install),
      );
      expect(value._tag).toBe("UserServiceUnmanagedError");
      expect(calls).toEqual([]);
    }),
  );
});

describe("UserService on Windows", () => {
  const SID = "S-1-5-21-1-2-3-1001";
  const TASK = `Noli server ${SID}`;
  const NOLI = String.raw`C:\Users\R&D\noli-1.2.3-win32-x64\noli.exe`;
  const MARKER = "Managed by Noli (noli service install). Do not edit.";
  const SCHTASKS = String.raw`C:\Windows\System32\schtasks.exe`;

  /** `registered` is the description of the task Task Scheduler holds, or null for none. */
  const withTask = <A, E>(
    input: { registered: string | null; state?: string; packaged?: boolean },
    use: (service: UserService.UserService["Service"]) => Effect.Effect<A, E>,
  ) => {
    const home = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-windows-service-"));
    const calls: Array<string> = [];
    let definition = "";
    const run: ProcessRunner.ProcessRunner["Service"]["run"] = (request) =>
      Effect.sync(() => {
        const [verb, ...rest] = request.args;
        if (request.command !== SCHTASKS) return output(`${input.state ?? "3"}\r\n`);
        if (verb === "/Query") {
          return input.registered === null
            ? { ...output(), code: ChildProcessSpawner.ExitCode(0x80070002) }
            : output(`<Task><Description>${input.registered}</Description></Task>`);
        }
        const file = rest[rest.indexOf("/XML") + 1];
        if (verb === "/Create") definition = NodeFS.readFileSync(file!, "utf16le");
        calls.push(request.args.filter((arg) => arg !== file || verb !== "/Create").join(" "));
        return output();
      });
    return UserService.UserService.pipe(
      Effect.flatMap(use),
      Effect.provide(
        UserService.layer.pipe(
          Layer.provide(Layer.succeed(ProcessRunner.ProcessRunner, { run })),
          Layer.provide(NodeServices.layer),
        ),
      ),
      Effect.provideService(WindowsTool, () => Effect.succeed(`"machine\\someone","${SID}"\r\n`)),
      Effect.provideService(HostProcess.Platform, "win32"),
      Effect.provideService(HostProcess.HomeDirectory, home),
      Effect.provideService(HostProcess.ExecutablePath, NOLI),
      Effect.provideService(HostProcess.IsExecutable, input.packaged ?? true),
      Effect.provideService(HostProcess.Environment, { SystemRoot: String.raw`C:\Windows` }),
      Effect.map((value) => ({ value, calls, definition })),
    );
  };

  it.effect("registers a hidden, unelevated task for this user and starts it", () =>
    Effect.gen(function* () {
      const { value, calls, definition } = yield* withTask({ registered: null }, (s) => s.install);
      expect(value).toEqual({
        manager: "schtasks",
        unitPath: TASK,
        replaced: false,
        lingerOff: false,
      });
      expect(calls).toEqual([`/Create /TN ${TASK} /XML /F`, `/Run /TN ${TASK}`]);
      // schtasks reads UTF-16 only with its byte order mark.
      expect(definition.startsWith("\uFEFF<Task ")).toBe(true);
      expect(definition).toContain(MARKER);
      expect(definition.split(`<UserId>${SID}</UserId>`)).toHaveLength(3);
      expect(definition).toContain("<RunLevel>LeastPrivilege</RunLevel>");
      expect(definition).toContain(String.raw`<Command>C:\Windows\System32\conhost.exe</Command>`);
      expect(definition).toContain(
        `<Arguments>--headless "${NOLI.replace("&", "&amp;")}" serve</Arguments>`,
      );
    }),
  );

  it.effect("stops the running server before it replaces or removes the task", () =>
    Effect.gen(function* () {
      const replaced = yield* withTask({ registered: MARKER }, (s) => s.install);
      expect(replaced.value.replaced).toBe(true);
      expect(replaced.calls[0]).toBe(`/End /TN ${TASK}`);

      const removed = yield* withTask({ registered: MARKER }, (s) => s.uninstall);
      // Disabled first, or the repeating trigger starts it again.
      expect(removed.calls).toEqual([
        `/Change /TN ${TASK} /DISABLE`,
        `/End /TN ${TASK}`,
        `/Delete /TN ${TASK} /F`,
      ]);
    }),
  );

  it.effect("leaves someone else's task alone, and refuses the desktop app's own server", () =>
    Effect.gen(function* () {
      const other = yield* withTask({ registered: "A backup" }, (s) => Effect.flip(s.uninstall));
      expect(other.value._tag).toBe("UserServiceUnmanagedError");
      expect(other.calls).toEqual([]);
      const app = yield* withTask({ registered: null, packaged: false }, (s) =>
        Effect.flip(s.install),
      );
      expect(app.value._tag).toBe("UserServiceNotPackagedError");
    }),
  );

  it.effect("reads the task's state without its translated text", () =>
    Effect.gen(function* () {
      const status = (state: string) =>
        withTask({ registered: MARKER, state }, (s) => s.status).pipe(Effect.map((r) => r.value));
      expect(yield* status("4")).toMatchObject({ unit: "managed", enabled: true, running: true });
      expect(yield* status("1")).toMatchObject({ enabled: false, running: false });
      const absent = yield* withTask({ registered: null }, (s) => s.status);
      expect(absent.value).toMatchObject({ unit: "absent", enabled: false, running: false });
    }),
  );
});
