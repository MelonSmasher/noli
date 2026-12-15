import * as NodeServices from "@effect/platform-node/NodeServices";
import { expect, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as PlatformError from "effect/PlatformError";
import * as Sink from "effect/Sink";
import * as Stream from "effect/Stream";
import * as TestConsole from "effect/testing/TestConsole";
import { Command } from "effect/cli";
import { ChildProcessSpawner } from "effect/process";

import packageJson from "../../package.json" with { type: "json" };
import * as CodexSandbox from "../provider/CodexSandbox.ts";
import { sandboxCommand } from "./sandbox.ts";

const USERNS_RESTRICTION = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";
const UBUNTU_BWRAP_PROFILE = `${CodexSandbox.APPARMOR_DIRECTORY}/bwrap-userns-restrict`;

const notFound = (method: string, path: string) =>
  PlatformError.systemError({
    _tag: "NotFound",
    module: "FileSystem",
    method,
    pathOrDescriptor: path,
  });

/**
 * An Ubuntu host as root: user namespaces restricted unless `unrestricted`, `/usr/bin/bwrap`
 * installed unless `noBwrap`, and the given profiles in /etc/apparmor.d. Running as root is the
 * case that matters: a probe there would pass, so setup must act on the host's state.
 */
const runSetup = (input: {
  readonly args?: ReadonlyArray<string>;
  readonly unrestricted?: boolean;
  readonly noBwrap?: boolean;
  readonly profiles?: Readonly<Record<string, string>>;
  /** A command line that exits with `exitCode`, 254 by default as AppArmor's -R does when unloaded. */
  readonly failing?: string;
  readonly failingExitCode?: number;
}) => {
  const files = new Map<string, string>([
    [USERNS_RESTRICTION, input.unrestricted ? "0\n" : "1\n"],
    ["/usr/bin/apt-get", ""],
    ...Object.entries(input.profiles ?? {}),
  ]);
  if (!input.noBwrap) files.set(CodexSandbox.SYSTEM_BWRAP, "");
  const commands: Array<string> = [];
  const fileSystem = FileSystem.makeNoop({
    exists: (path) => Effect.succeed(files.has(path)),
    readFileString: (path) => {
      const content = files.get(path);
      return content === undefined
        ? Effect.fail(notFound("readFileString", path))
        : Effect.succeed(content);
    },
    readDirectory: (path) =>
      path === CodexSandbox.APPARMOR_DIRECTORY
        ? Effect.succeed(
            [...files.keys()]
              .filter((file) => file.startsWith(`${path}/`))
              .map((file) => file.slice(path.length + 1)),
          )
        : Effect.fail(notFound("readDirectory", path)),
    writeFileString: (path, content) => Effect.sync(() => void files.set(path, content)),
    remove: (path) => Effect.sync(() => void files.delete(path)),
  });
  const spawner = ChildProcessSpawner.make((command) =>
    Effect.sync(() => {
      if (command._tag !== "StandardCommand") throw new Error("Expected a standard command");
      const line = [command.command, ...command.args].join(" ");
      commands.push(line);
      const exitCode = ChildProcessSpawner.ExitCode(
        line === input.failing ? (input.failingExitCode ?? 254) : 0,
      );
      if (command.command === "apt-get" && command.args[0] === "install") {
        files.set(CodexSandbox.SYSTEM_BWRAP, "");
      }
      return ChildProcessSpawner.makeHandle({
        pid: ChildProcessSpawner.ProcessId(1),
        exitCode: Effect.succeed(exitCode),
        exitStatus: Effect.succeed({ _tag: "Exited", code: ChildProcessSpawner.ExitCode(0) }),
        isRunning: Effect.succeed(false),
        kill: () => Effect.void,
        unref: Effect.succeed(Effect.void),
        stdin: Sink.drain,
        stdout: Stream.empty,
        stderr: Stream.empty,
        all: Stream.empty,
        getInputFd: () => Sink.drain,
        getOutputFd: () => Stream.empty,
      });
    }),
  );
  return Effect.gen(function* () {
    const exit = yield* Effect.exit(
      Command.runWith(sandboxCommand, { version: packageJson.version })([
        "setup",
        ...(input.args ?? []),
      ]),
    );
    return {
      failed: Exit.isFailure(exit),
      output: (yield* TestConsole.logLines).join("\n"),
      profile: files.get(CodexSandbox.APPARMOR_PROFILE_PATH),
      commands,
    };
  }).pipe(
    Effect.provideService(HostProcess.Platform, "linux"),
    Effect.provideService(HostProcess.UserId, 0),
    Effect.provideService(HostProcess.Environment, { SUDO_USER: "me" }),
    Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
    Effect.provideService(FileSystem.FileSystem, fileSystem),
    Effect.provide(Layer.mergeAll(NodeServices.layer, Layer.fresh(TestConsole.layer))),
  );
};

const LOAD = `apparmor_parser -r ${CodexSandbox.APPARMOR_PROFILE_PATH}`;
const UNLOAD = `apparmor_parser -R ${CodexSandbox.APPARMOR_PROFILE_PATH}`;

it.effect("noli sandbox setup as root on a restricted host writes and loads the profile", () =>
  Effect.gen(function* () {
    const result = yield* runSetup({});
    expect(result.profile).toBe(CodexSandbox.APPARMOR_PROFILE);
    expect(result.commands).toEqual([LOAD]);
    expect(result.output).toContain("This host is ready for Codex's sandbox.");
  }),
);

it.effect("noli sandbox setup installs bubblewrap when /usr/bin/bwrap is missing", () =>
  Effect.gen(function* () {
    const result = yield* runSetup({ noBwrap: true });
    expect(result.commands).toEqual([
      "apt-get update",
      "apt-get install -y --no-install-recommends bubblewrap",
      LOAD,
    ]);
    expect(result.profile).toBe(CodexSandbox.APPARMOR_PROFILE);
  }),
);

it.effect.each([
  { label: "an unrestricted host", input: { unrestricted: true } },
  {
    label: "a host whose own profile already sets up bwrap",
    input: {
      profiles: {
        [UBUNTU_BWRAP_PROFILE]: "profile bwrap /usr/bin/bwrap flags=(unconfined) {\n  userns,\n}\n",
      },
    },
  },
])("noli sandbox setup leaves $label alone", ({ input }) =>
  Effect.gen(function* () {
    const result = yield* runSetup(input);
    expect(result.profile).toBeUndefined();
    expect(result.commands).toEqual([]);
  }),
);

it.effect("noli sandbox setup ignores a bwrap profile that is disabled", () =>
  Effect.gen(function* () {
    const result = yield* runSetup({
      profiles: {
        [UBUNTU_BWRAP_PROFILE]: "profile bwrap /usr/bin/bwrap {\n}\n",
        [`${CodexSandbox.APPARMOR_DIRECTORY}/disable/bwrap-userns-restrict`]: "",
      },
    });
    expect(result.profile).toBe(CodexSandbox.APPARMOR_PROFILE);
    expect(result.commands).toEqual([LOAD]);
  }),
);

it.effect("noli sandbox setup removes its profile when another one attaches to bwrap", () =>
  Effect.gen(function* () {
    const result = yield* runSetup({
      profiles: {
        [CodexSandbox.APPARMOR_PROFILE_PATH]: CodexSandbox.APPARMOR_PROFILE,
        [UBUNTU_BWRAP_PROFILE]: "profile bwrap /usr/bin/bwrap {\n}\n",
      },
    });
    expect(result.profile).toBeUndefined();
    expect(result.commands).toEqual([UNLOAD]);
    expect(result.output).toContain(UBUNTU_BWRAP_PROFILE);
  }),
);

it.effect("noli sandbox setup installs bubblewrap before deferring to another profile", () =>
  Effect.gen(function* () {
    const result = yield* runSetup({
      noBwrap: true,
      profiles: { [UBUNTU_BWRAP_PROFILE]: "profile bwrap /usr/bin/bwrap {\n}\n" },
    });
    expect(result.commands).toEqual([
      "apt-get update",
      "apt-get install -y --no-install-recommends bubblewrap",
    ]);
    expect(result.profile).toBeUndefined();
  }),
);

it.effect("noli sandbox setup skips files AppArmor ignores", () =>
  Effect.gen(function* () {
    const result = yield* runSetup({
      profiles: {
        [`${UBUNTU_BWRAP_PROFILE}.dpkg-old`]: "profile bwrap /usr/bin/bwrap {\n}\n",
      },
    });
    expect(result.profile).toBe(CodexSandbox.APPARMOR_PROFILE);
  }),
);

it.effect("noli sandbox setup removes a profile it wrote when AppArmor refuses to load it", () =>
  Effect.gen(function* () {
    const result = yield* runSetup({ failing: LOAD });
    expect(result.failed).toBe(true);
    expect(result.profile).toBeUndefined();
  }),
);

it.effect("noli sandbox setup --remove deletes a profile that is not loaded", () =>
  Effect.gen(function* () {
    const result = yield* runSetup({
      args: ["--remove"],
      profiles: { [CodexSandbox.APPARMOR_PROFILE_PATH]: CodexSandbox.APPARMOR_PROFILE },
      failing: UNLOAD,
    });
    expect(result.failed).toBe(false);
    expect(result.profile).toBeUndefined();
  }),
);

it.effect("noli sandbox setup --remove keeps the profile when unloading really fails", () =>
  Effect.gen(function* () {
    const result = yield* runSetup({
      args: ["--remove"],
      profiles: { [CodexSandbox.APPARMOR_PROFILE_PATH]: CodexSandbox.APPARMOR_PROFILE },
      failing: UNLOAD,
      failingExitCode: 1,
    });
    expect(result.failed).toBe(true);
    expect(result.profile).toBe(CodexSandbox.APPARMOR_PROFILE);
  }),
);

it.effect("noli sandbox setup --remove unloads and deletes the profile", () =>
  Effect.gen(function* () {
    const result = yield* runSetup({
      args: ["--remove"],
      profiles: { [CodexSandbox.APPARMOR_PROFILE_PATH]: CodexSandbox.APPARMOR_PROFILE },
    });
    expect(result.profile).toBeUndefined();
    expect(result.commands).toEqual([UNLOAD]);
  }),
);

it("finds profiles attached to /usr/bin/bwrap, ignoring comments and other paths", () => {
  expect(CodexSandbox.profileAttachesToSystemBwrap(CodexSandbox.APPARMOR_PROFILE)).toBe(true);
  expect(CodexSandbox.profileAttachesToSystemBwrap("/usr/bin/bwrap {\n}\n")).toBe(true);
  expect(CodexSandbox.profileAttachesToSystemBwrap("profile bwrap @{bin}/bwrap {\n")).toBe(true);
  expect(CodexSandbox.profileAttachesToSystemBwrap("profile b /{,usr/}bin/bwrap {\n")).toBe(true);
  // A profile named by its path.
  expect(
    CodexSandbox.profileAttachesToSystemBwrap("profile /usr/bin/bwrap flags=(unconfined) {\n"),
  ).toBe(true);
  expect(CodexSandbox.profileAttachesToSystemBwrap("# profile x /usr/bin/bwrap {\n")).toBe(false);
  // An exec rule in another program's profile attaches nothing to bwrap.
  expect(
    CodexSandbox.profileAttachesToSystemBwrap(
      "profile flatpak /usr/bin/flatpak {\n  /usr/bin/bwrap rPx,\n}\n",
    ),
  ).toBe(false);
  expect(CodexSandbox.profileAttachesToSystemBwrap("profile x /usr/bin/bwrapper {\n")).toBe(false);
});
