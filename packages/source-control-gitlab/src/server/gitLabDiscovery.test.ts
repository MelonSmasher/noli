import {
  parseGitRemoteHost,
  unknownRemoteProvider,
} from "@noli/source-control-core/shared/definition";
import {
  probeSourceControlProvider,
  refineUnknownRemoteProvider,
} from "@noli/source-control-core/server/discovery";
import { VcsProcessExitError } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import { SpawnExecutableResolution } from "@noli/shared/shell";
import {
  layer as testSourceControlHost,
  processOutput,
} from "@noli/source-control-testing/TestSourceControlHost";
import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import { ChildProcessSpawner } from "effect/process";

import * as GitLabSourceControlProvider from "./GitLabSourceControlProvider.ts";

const onPath = (command: string) => `/usr/bin/${command}`;

// Without `--all`, glab 1.79+ checks only the current host unless that is gitlab.com.
it.effect("reports a signed-in host when glab's default host is signed out", () =>
  Effect.gen(function* () {
    const defaultHostOnly = `gitlab.gnome.org
  x gitlab.gnome.org: API call failed: GET https://gitlab.gnome.org/api/v4/user: 401 {message: 401 Unauthorized}
`;
    const allHosts = `gitlab.com
  ✓ Logged in to gitlab.com as gitlab-user (/home/user/.config/glab-cli/config.yml)
${defaultHostOnly}`;
    const item = yield* probeSourceControlProvider({
      spec: GitLabSourceControlProvider.discovery,
      cwd: "/repo",
      process: {
        run: ({ args }) =>
          Effect.succeed(
            args[0] === "--version"
              ? processOutput("glab 1.124.0\n")
              : processOutput(args.includes("--all") ? allHosts : defaultHostOnly, {
                  exitCode: ChildProcessSpawner.ExitCode(1),
                }),
          ),
      },
    });
    assert.strictEqual(item.auth.status, "authenticated");
    assert.deepStrictEqual(item.auth.account, Option.some("gitlab-user"));
    assert.deepStrictEqual(item.auth.host, Option.some("gitlab.com"));
  }).pipe(Effect.provideService(SpawnExecutableResolution, onPath)),
);

it.effect("sends the environment token only to glab's default host while probing", () =>
  Effect.gen(function* () {
    const withheld = { GITLAB_TOKEN: "", GITLAB_ACCESS_TOKEN: "", OAUTH_TOKEN: "" };
    const probes: Array<readonly [string, unknown]> = [];
    const process: Parameters<typeof probeSourceControlProvider>[0]["process"] = {
      run: ({ args, env }) => {
        if (args[0] !== "--version") probes.push([args.join(" "), env]);
        return Effect.succeed(
          processOutput("", {
            stderr: "No GitLab instances have been authenticated with glab.\n",
            exitCode: ChildProcessSpawner.ExitCode(1),
          }),
        );
      },
    };
    const remoteUrl = "https://self-hosted.example.test/group/project.git";
    const remote = parseGitRemoteHost(remoteUrl);
    assert.ok(remote);
    yield* probeSourceControlProvider({
      spec: GitLabSourceControlProvider.discovery,
      cwd: "/repo",
      process,
    });
    yield* refineUnknownRemoteProvider({
      specs: [GitLabSourceControlProvider.discovery],
      cwd: "/repo",
      context: { provider: unknownRemoteProvider(remote), remoteName: "origin", remoteUrl },
      process,
    });
    assert.deepStrictEqual(probes, [
      ["auth status", withheld],
      ["auth status --all", withheld],
      ["auth status --hostname gitlab.com", {}],
      ["auth status --hostname self-hosted.example.test", withheld],
    ]);
  }).pipe(
    Effect.provideService(HostProcess.Environment, { GITLAB_TOKEN: "default-host-token" }),
    Effect.provideService(SpawnExecutableResolution, onPath),
  ),
);

it.effect.each([
  {
    name: "without relying on host naming",
    remoteUrl: "https://self-hosted.example.test/group/project.git",
    host: "self-hosted.example.test",
    stdout: `gitlab.com
  x gitlab.com: API call failed: 401 Unauthorized
  ! No token found
self-hosted.example.test
  ✓ Logged in to self-hosted.example.test as gitlab-user
  ✓ Token found: ******
`,
    exitCode: 1,
  },
] as const)("claims a self-hosted remote glab is signed in to $name", (scenario) =>
  Effect.gen(function* () {
    const remote = parseGitRemoteHost(scenario.remoteUrl);
    assert.ok(remote);
    const asked: Array<ReadonlyArray<string>> = [];
    const verdict = yield* refineUnknownRemoteProvider({
      specs: [GitLabSourceControlProvider.discovery],
      cwd: "/repo",
      context: {
        provider: unknownRemoteProvider(remote),
        remoteName: "origin",
        remoteUrl: scenario.remoteUrl,
      },
      process: {
        run: ({ command, args }) => {
          asked.push([command, ...args]);
          return Effect.succeed(
            processOutput(scenario.stdout, {
              exitCode: ChildProcessSpawner.ExitCode(scenario.exitCode),
            }),
          );
        },
      },
    });
    assert.deepStrictEqual(asked, [["glab", "auth", "status", "--hostname", scenario.host]]);
    assert.strictEqual(verdict.provider?.kind, "gitlab");
    assert.strictEqual(verdict.settled, true);
  }).pipe(Effect.provideService(SpawnExecutableResolution, onPath)),
);

it.effect("asks glab's managed release, never PATH, and reports none as not installed", () =>
  Effect.gen(function* () {
    const commands: Array<string> = [];
    const discover = (release: string | null) =>
      GitLabSourceControlProvider.makeDiscovery.pipe(
        Effect.provide(
          testSourceControlHost({
            managedCli: () => release,
            process: {
              run: ({ command, args }) =>
                Effect.sync(() => {
                  commands.push(command);
                  return args[0] === "--version"
                    ? processOutput("glab 1.138.0\n")
                    : processOutput("", { exitCode: ChildProcessSpawner.ExitCode(1) });
                }),
            },
          }),
        ),
      );
    const remoteUrl = "https://code.example.test/group/project.git";
    const remote = parseGitRemoteHost(remoteUrl);
    assert.ok(remote);

    const missing = yield* discover(null);
    assert.strictEqual(missing.type, "managed-cli");
    if (missing.type !== "managed-cli") return;
    const item = yield* missing.probe("/repo");
    assert.strictEqual(item.status, "missing");
    assert.include(item.installHint, "`glab` is not installed");
    const claimed = yield* missing.refineUnknownRemote({
      cwd: "/repo",
      context: { provider: unknownRemoteProvider(remote), remoteName: "origin", remoteUrl },
    });
    assert.isNull(claimed);
    assert.deepStrictEqual(commands, []);

    const release = "/base/managed/glab/releases/1.138.0-id/files/bin/glab";
    const installed = yield* discover(release);
    if (installed.type !== "managed-cli") return;
    const available = yield* installed.probe("/repo");
    assert.strictEqual(available.status, "available");
    assert.strictEqual(available.executable, "glab");
    assert.isAbove(commands.length, 0);
    assert.isTrue(commands.every((command) => command === release));
  }).pipe(
    Effect.provideService(HostProcess.Environment, {}),
    Effect.provideService(SpawnExecutableResolution, async (command) =>
      command.startsWith("/") ? command : undefined,
    ),
  ),
);

it.effect.each([
  {
    name: "reports the host bound to a forge account",
    bound: ["git.example.test"],
    status: "authenticated",
    host: Option.some("git.example.test"),
    asked: ["auth status", "auth status --hostname git.example.test"],
  },
  {
    name: "stays signed out with no host bound",
    bound: [],
    status: "unauthenticated",
    host: Option.none(),
    asked: ["auth status", "auth status --all"],
  },
] as const)("with glab's default host signed out, $name", (scenario) =>
  Effect.gen(function* () {
    const asked: Array<string> = [];
    const discovery = yield* GitLabSourceControlProvider.makeDiscovery.pipe(
      Effect.provide(
        testSourceControlHost({
          managedBoundHosts: (tool) => (tool === "glab" ? scenario.bound : []),
          process: {
            run: ({ args }) => {
              if (args[0] === "--version") return Effect.succeed(processOutput("glab 1.138.0\n"));
              asked.push(args.join(" "));
              return Effect.succeed(
                args.includes("git.example.test")
                  ? processOutput("git.example.test\n  ✓ Logged in to git.example.test as owner\n")
                  : processOutput("", {
                      stderr: "No GitLab instances have been authenticated with glab.\n",
                      exitCode: ChildProcessSpawner.ExitCode(1),
                    }),
              );
            },
          },
        }),
      ),
    );
    if (discovery.type !== "managed-cli") return assert.fail("expected a managed CLI");
    const item = yield* discovery.probe("/repo");
    assert.strictEqual(item.auth.status, scenario.status);
    assert.deepStrictEqual(item.auth.host, scenario.host);
    assert.deepStrictEqual<ReadonlyArray<string>>(asked, scenario.asked);
  }).pipe(
    Effect.provideService(HostProcess.Environment, {}),
    Effect.provideService(SpawnExecutableResolution, onPath),
  ),
);

it.effect.each([
  {
    name: "glab's answer, without its update notice",
    answer: "lab.example.test\r\n\r\nA new version",
    host: "lab.example.test",
  },
  { name: "gitlab.com when glab names none", answer: "", host: "gitlab.com" },
  { name: "nothing when the answer is no host", answer: "not a host\n", host: null },
  {
    name: "GITLAB_HOST without asking glab",
    gitlabHost: "https://Lab.example.test:8443/",
    host: "lab.example.test:8443",
  },
  { name: "nothing when an account replaces the machine's login", host: null },
])("suggests $name", ({ answer, gitlabHost, host }) =>
  Effect.gen(function* () {
    const discovery = yield* GitLabSourceControlProvider.makeDiscovery.pipe(
      Effect.provide(
        testSourceControlHost({
          process: {
            run: (input) => {
              if (gitlabHost) return Effect.die("GITLAB_HOST already answers");
              assert.strictEqual(input.args.join(" "), "config get host");
              // Under an account's own config glab would always say gitlab.com.
              assert.strictEqual(input.machineLoginHost, "gitlab.com");
              return answer === undefined
                ? Effect.fail(
                    new VcsProcessExitError({
                      command: "glab",
                      operation: input.operation,
                      cwd: input.cwd,
                      exitCode: 1,
                      failureKind: "authentication",
                      detail: "The machine login is no longer selected.",
                    }),
                  )
                : Effect.succeed(processOutput(answer));
            },
          },
        }),
      ),
    );
    if (discovery.type !== "managed-cli") return assert.fail("expected a managed CLI");
    assert.strictEqual(yield* discovery.defaultPublishHost!("/repo"), host);
  }).pipe(
    Effect.provideService(HostProcess.Environment, gitlabHost ? { GITLAB_HOST: gitlabHost } : {}),
    Effect.provideService(SpawnExecutableResolution, onPath),
  ),
);
