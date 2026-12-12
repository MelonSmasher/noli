import { ServerSettings, SourceControlProviderKind } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Redacted from "effect/Redacted";
import * as Schema from "effect/Schema";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import * as TestSourceControlHost from "@noli/source-control-testing/TestSourceControlHost";
import * as ManagedCli from "@noli/source-control-core/server/ManagedCli";
import * as SourceControlHost from "@noli/source-control-core/server/SourceControlHost";
import { SpawnExecutableResolution } from "@noli/shared/shell";

import * as GitHubCredentials from "./GitHubCredentials.ts";
import * as GitHubAppSignIn from "./GitHubAppSignIn.ts";
import * as GitHubRest from "./GitHubRest.ts";
import * as GitHubSourceControlProvider from "./GitHubSourceControlProvider.ts";

const unknownContext = (baseUrl: string) => ({
  provider: { kind: SourceControlProviderKind.make("unknown"), name: "Unknown", baseUrl },
  remoteName: "origin",
  remoteUrl: "git@code.example.test:team/project.git",
});

// The default host dies on any command, so refinement never reaches `gh`.
const makeDiscovery = (credential: GitHubRest.GitHubRest["Service"]["credential"]) =>
  GitHubSourceControlProvider.makeDiscovery.pipe(
    Effect.provide(
      Layer.mergeAll(
        Layer.mock(GitHubRest.GitHubRest)({ credential }),
        Layer.mock(GitHubAppSignIn.GitHubAppSignIn)({ enabled: false }),
        TestSourceControlHost.layer(),
        FileSystem.layerNoop({}),
      ),
    ),
    Effect.provideService(HostProcess.Environment, {}),
  );

it.effect.each([
  { name: "a credential", credential: "found", claimed: true },
  { name: "a host turned off in Settings", credential: "disabled", claimed: true },
  { name: "no credential", credential: "missing", claimed: false },
] as const)("claims a custom-host remote with $name", (scenario) =>
  Effect.gen(function* () {
    const hosts: Array<string> = [];
    const discovery = yield* makeDiscovery((host) => {
      hosts.push(host);
      return scenario.credential === "found"
        ? Effect.succeed({ token: Redacted.make("token"), fingerprint: `${host}:fingerprint` })
        : scenario.credential === "disabled"
          ? Effect.fail(new GitHubCredentials.GitHubHostDisabledError({ host }))
          : Effect.fail(new GitHubCredentials.GitHubNotSignedInError({ host }));
    });
    if (discovery.type !== "managed-cli") return assert.fail("expected a managed CLI");
    const provider = yield* discovery.refineUnknownRemote({
      cwd: "/repo",
      context: unknownContext("https://code.example.test"),
    });
    assert.deepStrictEqual(
      provider,
      scenario.claimed
        ? {
            kind: SourceControlProviderKind.make("github"),
            name: "GitHub Self-Hosted",
            baseUrl: "https://code.example.test",
          }
        : null,
    );
    assert.deepStrictEqual(hosts, ["code.example.test"]);
  }),
);

it.effect.each([
  ["github-work", "git@github-work:team/project.git"],
  ["github.com-work", "git@github.com-work:team/project.git"],
] as const)("recognizes a GitHub SSH alias on %s (%s)", ([host, remoteUrl]) =>
  Effect.gen(function* () {
    const discovery = yield* makeDiscovery((host) =>
      host === "github.com"
        ? Effect.succeed({ token: Redacted.make("token"), fingerprint: `${host}:fingerprint` })
        : Effect.fail(new GitHubCredentials.GitHubNotSignedInError({ host })),
    );
    if (discovery.type !== "managed-cli") return assert.fail("expected a managed CLI");
    const provider = yield* discovery.refineUnknownRemote({
      cwd: "/repo",
      context: { ...unknownContext(`https://${host}`), remoteUrl },
    });
    assert.deepStrictEqual(provider, {
      kind: SourceControlProviderKind.make("github"),
      name: "GitHub",
      baseUrl: "https://github.com",
    });
  }),
);

const decodeSettings = Schema.decodeSync(ServerSettings);
const referencedTokenSettings = decodeSettings({
  sourceControlHosts: {
    github: { tokens: { "github.com": { provider: "vault", reference: "op://v/gh" } } },
  },
});

it.effect.each([
  {
    name: "a readable",
    token: "resolved-token",
    status: "authenticated",
    detail: "the token saved in Settings",
  },
  // getWithSecrets leaves a reference its secret provider could not read in place.
  {
    name: "an unreadable",
    token: { provider: "vault", reference: "op://v/gh" },
    status: "unauthenticated",
    detail: 'secret provider "vault"',
  },
])("reports $name saved GitHub token instead of another credential", (scenario) =>
  Effect.gen(function* () {
    const paths: Array<string> = [];
    const discovery = yield* GitHubSourceControlProvider.makeDiscovery.pipe(
      Effect.provide(
        Layer.mergeAll(
          Layer.mock(GitHubRest.GitHubRest)({
            rest: (input) => {
              paths.push(input.path);
              return Effect.succeed({
                status: 200,
                headers: {},
                body: JSON.stringify({ login: "octocat" }),
                truncated: false,
                invalidUtf8: false,
              });
            },
          }),
          Layer.mock(GitHubAppSignIn.GitHubAppSignIn)({ enabled: false }),
          FileSystem.layerNoop({}),
          Layer.succeed(ManagedCli.ManagedCli, {
            resolve: (tool) => Effect.succeed(tool),
            environment: (_tool, input) => Effect.succeed(input.env ?? {}),
            login: () => Effect.succeed({ kind: "own" }),
          }),
          Layer.effect(
            SourceControlHost.SourceControlHost,
            Effect.gen(function* () {
              const host = yield* SourceControlHost.SourceControlHost;
              return {
                ...host,
                settings: {
                  ...host.settings,
                  getWithSecrets: () =>
                    Effect.succeed(
                      decodeSettings({
                        sourceControlHosts: {
                          github: { tokens: { "github.com": scenario.token } },
                        },
                      }),
                    ),
                },
              };
            }),
          ).pipe(
            Layer.provide(
              TestSourceControlHost.layer({
                settings: referencedTokenSettings,
                process: {
                  run: () =>
                    Effect.succeed(
                      TestSourceControlHost.processOutput("", {
                        exitCode: ChildProcessSpawner.ExitCode(1),
                      }),
                    ),
                },
              }),
            ),
          ),
        ),
      ),
      Effect.provideService(HostProcess.Environment, { GH_TOKEN: "environment-token" }),
    );
    if (discovery.type !== "managed-cli") return assert.fail("expected a managed CLI");
    const item = yield* discovery.probe("/repo");
    const authenticated = scenario.status === "authenticated";
    assert.deepStrictEqual(paths, authenticated ? ["user"] : []);
    assert.strictEqual(item.auth.status, scenario.status);
    assert.deepStrictEqual(
      item.auth.account,
      authenticated ? Option.some("octocat") : Option.none(),
    );
    assert.include(Option.getOrThrow(item.auth.detail), scenario.detail);
  }),
);

it.effect("probes gh from its managed release and reports none as not installed", () =>
  Effect.gen(function* () {
    const commands: Array<string> = [];
    const probe = (release: string | null) =>
      GitHubSourceControlProvider.makeDiscovery.pipe(
        Effect.flatMap((discovery) =>
          discovery.type === "managed-cli"
            ? discovery.probe("/repo")
            : Effect.die("expected a managed CLI"),
        ),
        Effect.provide(
          Layer.mergeAll(
            Layer.mock(GitHubRest.GitHubRest)({}),
            Layer.mock(GitHubAppSignIn.GitHubAppSignIn)({ enabled: false }),
            TestSourceControlHost.layer({
              managedCli: () => release,
              process: {
                run: (input) =>
                  Effect.sync(() => {
                    commands.push(input.command);
                    return TestSourceControlHost.processOutput("gh version 2.107.0\n");
                  }),
              },
            }),
            FileSystem.layerNoop({}),
          ),
        ),
        Effect.provideService(HostProcess.Environment, {}),
        // Only an absolute path resolves: a gh on PATH must not count.
        Effect.provideService(SpawnExecutableResolution, async (command) =>
          command.startsWith("/") ? command : undefined,
        ),
      );

    const missing = yield* probe(null);
    assert.strictEqual(missing.status, "missing");
    assert.include(missing.installHint, "`gh` is not installed");
    assert.deepStrictEqual(commands, []);

    const release = "/base/managed/gh/releases/2.107.0-id/files/bin/gh";
    const installed = yield* probe(release);
    assert.strictEqual(installed.status, "available");
    assert.strictEqual(installed.executable, "gh");
    assert.deepStrictEqual(installed.version, Option.some("gh version 2.107.0"));
    assert.isAbove(commands.length, 0);
    assert.isTrue(commands.every((command) => command === release));
  }),
);
