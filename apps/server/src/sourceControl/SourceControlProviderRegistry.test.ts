import { repositoryOwner } from "./profileEnvironment.ts";
import { ProjectId, SourceControlProviderKind } from "@noli/contracts";
import { assert, it } from "@effect/vitest";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PlatformError from "effect/PlatformError";
import * as PubSub from "effect/PubSub";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";
import { DEFAULT_SERVER_SETTINGS, VcsProcessSpawnError } from "@noli/contracts";
import type {
  SourceControlCliDiscoverySpec,
  SourceControlManagedCliDiscoverySpec,
  SourceControlProviderDiscoverySpec,
} from "@noli/source-control-core/server/discovery";
import * as SourceControlHost from "@noli/source-control-core/server/SourceControlHost";
import { fakeSourceControlProvider } from "@noli/source-control-testing/fakeSourceControlDriver";
import * as TestSourceControlHost from "@noli/source-control-testing/TestSourceControlHost";
import { SpawnExecutableResolution } from "@noli/shared/shell";

import * as ServerSettings from "../serverSettings.ts";
import * as ServerConfig from "../config.ts";
import * as VcsDriverRegistry from "../vcs/VcsDriverRegistry.ts";
import * as VcsProcess from "../vcs/VcsProcess.ts";
import * as SourceControlProviderRegistry from "./SourceControlProviderRegistry.ts";

const kind = SourceControlProviderKind.make;

const linkSubject = (host: string) => () =>
  Effect.succeed({ title: `${host} subject`, body: null });

/** Only GitHub and GitLab read linked subjects, as in production. */
const PROVIDERS = [
  fakeSourceControlProvider("github", { resolveLink: linkSubject("github") }),
  fakeSourceControlProvider("gitlab", { resolveLink: linkSubject("gitlab") }),
  fakeSourceControlProvider("forgejo"),
  fakeSourceControlProvider("bitbucket"),
  fakeSourceControlProvider("azure-devops"),
];

/** A host CLI that claims every server it is signed in to, as `glab` does. */
const claimingCli = (claims: string): SourceControlCliDiscoverySpec => ({
  type: "cli",
  kind: kind(claims),
  label: claims,
  installHint: `Install ${claims}.`,
  executable: `${claims}-cli`,
  versionArgs: ["--version"],
  authArgs: ["auth", "status"],
  remoteRefinementArgs: ({ provider }) => ["auth", "status", "--hostname", provider.name],
  parseAuth: () => ({
    status: "unknown",
    account: Option.none(),
    host: Option.none(),
    detail: Option.none(),
  }),
  refineUnknownRemote: ({ context, auth }) =>
    auth.stdout.includes(`Logged in to ${context.provider.name}`)
      ? { kind: kind(claims), name: `${claims} Self-Hosted`, baseUrl: context.provider.baseUrl }
      : null,
});

const managedCli = (
  claims: string,
  refine: SourceControlManagedCliDiscoverySpec["refineUnknownRemote"],
): SourceControlManagedCliDiscoverySpec => ({
  type: "managed-cli",
  kind: kind(claims),
  label: claims,
  installHint: `Install ${claims}.`,
  probe: () => Effect.die("unused"),
  refineUnknownRemote: refine,
});

const onPath = (command: string) => `/usr/bin/${command}`;

function makeRegistry(input: {
  readonly onListRemotes?: () => void;
  readonly credentialEpoch?: () => number;
  readonly projectOf?: SourceControlHost.SourceControlHost["Service"]["projectOf"];
  readonly resolveCheckout?: SourceControlHost.SourceControlHost["Service"]["resolveCheckout"];
  readonly remotes: ReadonlyArray<{
    readonly name: string;
    readonly url: string;
  }>;
  readonly discovery?: ReadonlyArray<SourceControlProviderDiscoverySpec>;
  readonly run?: SourceControlHost.SourceControlHost["Service"]["process"]["run"];
  readonly settings?: Partial<ServerSettings.ServerSettingsService["Service"]>;
}) {
  const vcsProcessLayer = Layer.succeed(
    VcsProcess.VcsProcess,
    VcsProcess.VcsProcess.of({
      run: (processInput) => {
        const args = processInput.args[0] === "-C" ? processInput.args.slice(2) : processInput.args;
        if (args[0] === "rev-parse") {
          return Effect.succeed(
            TestSourceControlHost.processOutput(`true\n${processInput.cwd}\n\n`),
          );
        }
        if (args[0] === "remote" && args[1] === "-v") {
          input.onListRemotes?.();
          const stdout = input.remotes
            .map(
              (remote) =>
                `${remote.name}\t${remote.url} (fetch)\n${remote.name}\t${remote.url} (push)\n`,
            )
            .join("");
          return Effect.succeed(TestSourceControlHost.processOutput(stdout));
        }
        return Effect.succeed(TestSourceControlHost.processOutput(""));
      },
    }),
  );

  const discovery = input.discovery ?? [claimingCli("gitlab")];
  return SourceControlProviderRegistry.makeWithProviders(
    PROVIDERS.map((provider) => ({
      kind: provider.kind,
      provider,
      discovery: discovery.find((spec) => spec.kind === provider.kind) ?? {
        type: "api",
        kind: provider.kind,
        label: provider.kind,
        installHint: "unused",
        probeAuth: Effect.succeed({
          status: "unknown",
          account: Option.none(),
          host: Option.none(),
          detail: Option.none(),
        }),
      },
    })),
  ).pipe(
    Effect.provide(
      Layer.mergeAll(
        VcsDriverRegistry.layer.pipe(
          Layer.provide(vcsProcessLayer),
          Layer.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
        ),
        TestSourceControlHost.layer({
          projectOf: input.projectOf,
          resolveCheckout: input.resolveCheckout,
          credentialEpoch: input.credentialEpoch ?? (() => 0),
          process: {
            run: input.run ?? (() => Effect.succeed(TestSourceControlHost.processOutput(""))),
          },
        }),
        input.settings
          ? Layer.effect(
              ServerSettings.ServerSettingsService,
              Effect.map(ServerSettings.ServerSettingsService, (base) =>
                ServerSettings.ServerSettingsService.of({
                  ...base,
                  ...input.settings,
                }),
              ),
            ).pipe(Layer.provide(ServerSettings.ServerSettingsService.layerTest()))
          : ServerSettings.ServerSettingsService.layerTest(),
        ServerConfig.layerTest(process.cwd(), {
          prefix: "noli-source-control-registry-test-",
        }).pipe(Layer.provide(NodeServices.layer)),
      ),
    ),
  );
}

const signedIn = (host: string) =>
  Effect.succeed(TestSourceControlHost.processOutput(`  ✓ Logged in to ${host} as user\n`));

it.effect("routes an unknown remote to the integration that claims its server", () =>
  Effect.gen(function* () {
    const asked: Array<string> = [];
    const registry = yield* makeRegistry({
      remotes: [{ name: "origin", url: "git@self-hosted.example.test:group/project.git" }],
      run: (input) => {
        asked.push([input.command, ...input.args].join(" "));
        return signedIn("self-hosted.example.test");
      },
    });

    const handle = yield* registry.resolveHandle({ cwd: "/repo" });

    assert.strictEqual(handle.provider.kind, "gitlab");
    assert.deepStrictEqual(handle.context?.provider, {
      kind: kind("gitlab"),
      name: "gitlab Self-Hosted",
      baseUrl: "https://self-hosted.example.test",
    });
    assert.deepStrictEqual(asked, ["gitlab-cli auth status --hostname self-hosted.example.test"]);
  }).pipe(Effect.provideService(SpawnExecutableResolution, onPath)),
);

it.effect("asks only the host that claims a remote to place it", () =>
  Effect.gen(function* () {
    const asked: Array<string> = [];
    const remoteUrl = "https://codeberg.org/team/project.git";
    const registry = yield* makeRegistry({
      remotes: [],
      discovery: [
        claimingCli("gitlab"),
        managedCli("forgejo", ({ context }) =>
          Effect.sync(() => {
            asked.push("forgejo");
            return { kind: kind("forgejo"), name: "Codeberg", baseUrl: context.provider.baseUrl };
          }),
        ),
      ],
      run: (input) => {
        asked.push(input.command);
        return signedIn("codeberg.org");
      },
    });

    const handle = yield* registry.resolveHandle({
      cwd: "/repo",
      context: {
        provider: { kind: kind("unknown"), name: "codeberg.org", baseUrl: "https://codeberg.org" },
        remoteName: "origin",
        remoteUrl,
      },
    });

    assert.strictEqual(handle.provider.kind, "forgejo");
    assert.deepStrictEqual(asked, ["forgejo"]);
  }).pipe(Effect.provideService(SpawnExecutableResolution, onPath)),
);

it.effect("leaves an unknown remote at its server's address without running a missing CLI", () =>
  Effect.gen(function* () {
    const registry = yield* makeRegistry({
      remotes: [{ name: "origin", url: "git@code.example.test:team/project.git" }],
      run: () => Effect.die("A missing CLI must not be launched"),
    });
    const handle = yield* registry.resolveHandle({ cwd: "/repo" });
    assert.strictEqual(handle.provider.kind, kind("unknown"));
    assert.strictEqual(handle.context?.provider.baseUrl, "https://code.example.test");
  }).pipe(Effect.provideService(SpawnExecutableResolution, () => undefined)),
);

it.effect("reads the host of an SSH remote that leaves its user to ssh config", () =>
  Effect.gen(function* () {
    const url = "github.com:team/project.git";
    const registry = yield* makeRegistry({ remotes: [{ name: "origin", url }] });

    const handle = yield* registry.resolveHandle({ cwd: "/repo" });

    assert.strictEqual(handle.provider.kind, kind("github"));
    assert.strictEqual(handle.context?.remoteUrl, url);
  }),
);

it.effect("falls back to a non-origin remote when origin is not configured", () =>
  Effect.gen(function* () {
    const registry = yield* makeRegistry({
      remotes: [{ name: "upstream", url: "https://dev.azure.com/acme/project/_git/repo" }],
    });

    const provider = yield* registry.resolve({ cwd: "/repo" });

    assert.strictEqual(provider.kind, "azure-devops");
  }),
);

it.effect(
  "routes linked subjects to the host that serves them, independently of the checkout",
  () =>
    Effect.gen(function* () {
      const registry = yield* makeRegistry({
        remotes: [{ name: "origin", url: "https://github.com/unrelated/checkout.git" }],
      });
      for (const [url, host] of [
        ["https://github.com/team/project/issues/1", "github"],
        ["https://gitlab.com/team/sub/project/-/merge_requests/2", "gitlab"],
      ] as const) {
        const lookup = yield* registry.resolveLink({ cwd: "/unrelated", url: new URL(url) });
        assert.ok(lookup);
        assert.deepStrictEqual(yield* lookup, { title: `${host} subject`, body: null });
      }
      for (const url of [
        "https://example.test/team/project/issues/1",
        "https://codeberg.org/team/project/issues/1",
        "https://bitbucket.org/team/project/pull-requests/1",
        "https://dev.azure.com/org/project/_git/repo/pullrequest/1",
        "http://github.com/team/project/issues/1",
        "https://user:secret@github.com/team/project/issues/1",
      ]) {
        assert.strictEqual(
          yield* registry.resolveLink({ cwd: "/unrelated", url: new URL(url) }),
          undefined,
          url,
        );
      }
    }),
);

const notFound = (command: string, cwd: string) =>
  new VcsProcessSpawnError({
    operation: "test",
    command,
    cwd,
    cause: PlatformError.systemError({ _tag: "NotFound", module: "ChildProcess", method: "spawn" }),
  });

const resolveUnknown = (
  registry: SourceControlProviderRegistry.SourceControlProviderRegistry["Service"],
  repository: string,
  host = "git.example.internal",
  web = false,
) =>
  registry.resolveHandle({
    cwd: `/${repository}`,
    context: {
      provider: {
        kind: kind("unknown"),
        name: host,
        baseUrl: "https://" + host,
      },
      remoteName: "origin",
      remoteUrl: web
        ? "https://" + host + "/team/" + repository + ".git"
        : `git@${host}:team/${repository}.git`,
    },
  });

it.effect(
  "confirms the account bound to the discovered GitLab server, and rejects a changed login",
  () =>
    Effect.gen(function* () {
      const host = "gitlab.example.test";
      let login = "managed";
      const auth = (name: string, destination = host) => ({
        status: "authenticated" as const,
        account: Option.some(name),
        host: Option.some(destination),
        detail: Option.none<string>(),
      });
      const registry = yield* makeRegistry({
        remotes: [],
        discovery: [
          {
            ...managedCli("gitlab", () => Effect.succeed(null)),
            probe: () =>
              Effect.succeed({
                kind: kind("gitlab"),
                label: "GitLab",
                installHint: "Install glab",
                status: "available" as const,
                version: Option.none(),
                detail: Option.none(),
                auth: auth("machine"),
              }),
            publishHosts: () => Effect.succeed([host, "gitlab.com", "gitlab.com"]),
            probeHost: (_, destination) =>
              Effect.succeed({
                auth: auth(destination === host ? login : "personal", destination),
              }),
          },
        ],
      });
      const items = yield* registry.discover.pipe(
        Effect.provideService(SourceControlProviderRegistry.publishCheckout, "/work"),
      );
      const offered = items.find((item) => item.kind === "gitlab")!;
      assert.deepEqual(offered.auth.account, Option.some("managed"));
      const other = items.filter((item) => item.kind === "gitlab" && item !== offered);
      assert.equal(other.length, 1);
      assert.deepEqual(other[0]!.auth.account, Option.some("personal"));
      const personal = yield* registry.publishSelection!("gitlab", "/work", undefined, {
        host: "gitlab.com",
      });
      assert.equal(personal?.stamp, other[0]!.publishRevision);
      assert.notEqual(personal?.stamp, offered.publishRevision);
      const confirm = () => registry.publishSelection!("gitlab", "/work", undefined, { host });
      assert.isString(offered.publishRevision);
      assert.equal((yield* confirm())?.stamp, offered.publishRevision);
      login = "machine";
      assert.notEqual((yield* confirm())?.stamp, offered.publishRevision);
    }),
);

it.effect("suggests the GitLab server the checkout belongs to, and still offers the others", () =>
  Effect.gen(function* () {
    const hosts = ["home.example.test", "gitlab.com", "work.example.test", "lab.example.test"];
    const auth = (host: string) => ({
      status: "authenticated" as const,
      account: Option.some("me@" + host),
      host: Option.some(host),
      detail: Option.none<string>(),
    });
    const offered = Effect.fnUntraced(function* (
      remotes: ReadonlyArray<string>,
      defaultHost: string | null,
    ) {
      const registry = yield* makeRegistry({
        remotes: [],
        run: ({ command, args }) => {
          assert.deepEqual([command, ...args], ["git", "remote", "-v"]);
          const lines = remotes.map((url) => `origin\t${url} (push)\n`);
          return Effect.succeed(TestSourceControlHost.processOutput(lines.join("")));
        },
        discovery: [
          {
            ...managedCli("gitlab", () => Effect.succeed(null)),
            probe: () =>
              Effect.succeed({
                kind: kind("gitlab"),
                label: "GitLab",
                installHint: "Install glab",
                status: "available" as const,
                version: Option.none(),
                detail: Option.none(),
                auth: auth(hosts[0]!),
              }),
            publishHosts: () => Effect.succeed(hosts),
            defaultPublishHost: () => Effect.succeed(defaultHost),
            probeHost: (_, host) => Effect.succeed({ auth: auth(host) }),
          },
        ],
      });
      const items = (yield* registry.discover.pipe(
        Effect.provideService(SourceControlProviderRegistry.publishCheckout, "/work"),
      )).filter((item) => item.kind === "gitlab");
      assert.isTrue(items.every((item) => item.publishRevision !== undefined));
      return items.map((item) => Option.getOrThrow(item.auth.host));
    });
    const work = "git@work.example.test:team/app.git";
    assert.deepEqual(yield* offered([work], "lab.example.test"), [
      "work.example.test",
      "home.example.test",
      "gitlab.com",
      "lab.example.test",
    ]);
    // Without remotes, glab's own default; without either, the order is left alone.
    assert.equal((yield* offered([], "lab.example.test"))[0], "lab.example.test");
    assert.deepEqual(yield* offered([], null), hosts);
    // Remotes that disagree, or a server nobody is signed in to, suggest nothing, not the default.
    const other = "https://gitlab.com/team/app.git";
    const lab = "lab.example.test";
    assert.deepEqual(yield* offered([work, other], lab), hosts);
    assert.deepEqual(yield* offered(["git@elsewhere.example.test:a/b.git"], lab), hosts);
    // One remote may push to several servers.
    assert.deepEqual(yield* offered([work, other, work], lab), hosts);
    assert.equal((yield* offered(["git@altssh.gitlab.com:a/b.git"], lab))[0], "gitlab.com");
  }),
);

it.effect("confirms each Forgejo publish destination with its own account", () =>
  Effect.gen(function* () {
    const hosts = ["forge.example.test", "forge.example.test:8443"];
    const pins = Object.fromEntries(hosts.map((host, i) => ["forgejo@" + host, "profile-" + i]));
    const machine = "machine.example.test";
    const read = Effect.succeed({ ...DEFAULT_SERVER_SETTINGS, sourceControlProfileIds: pins });
    const registry = yield* makeRegistry({
      remotes: [],
      settings: {
        getSettings: read,
        credentialSettings: read,
        subscribeChanges: Effect.succeed(Stream.empty),
      },
      projectOf: () => Effect.succeed(ProjectId.make("new-project")),
      resolveCheckout: (kind, { host }) =>
        Effect.succeed({ kind, host, id: pins["forgejo@" + host] }),
      discovery: [
        {
          ...managedCli("forgejo", () => Effect.succeed(null)),
          probe: () =>
            Effect.map(SourceControlHost.checkoutProfile, (scope) => ({
              kind: kind("forgejo"),
              label: "Forgejo",
              installHint: "Install fj",
              status: "available" as const,
              version: Option.none(),
              detail: Option.none(),
              auth: {
                status: "authenticated" as const,
                account: Option.some(scope?.id ?? "machine"),
                host: Option.some(scope?.host ?? machine),
                detail: Option.none(),
              },
            })),
        },
      ],
    });
    const items = (yield* registry.discover.pipe(
      Effect.provideService(SourceControlProviderRegistry.publishCheckout, true),
    )).filter((item) => item.kind === "forgejo");
    assert.deepEqual(
      items.map((item) => Option.getOrUndefined(item.auth.host)),
      [...hosts, machine],
    );
    assert.notEqual(items[0]!.publishRevision, items[1]!.publishRevision);
    for (const [i, host] of [...hosts, machine].entries()) {
      const checked = yield* registry.publishSelection!("forgejo", "/work", "new-project", {
        host,
      });
      assert.deepEqual(
        items[i]!.auth.account,
        Option.some(host === machine ? "machine" : "profile-" + i),
      );
      assert.isString(items[i]!.publishRevision);
      assert.equal(checked?.stamp, items[i]!.publishRevision);
    }
  }),
);

it.effect("scopes publish discovery to the checkout while leaving Settings on the machine", () =>
  Effect.gen(function* () {
    let login = "work";
    let owner: ProjectId | null | undefined;
    const registry = yield* makeRegistry({
      remotes: [],
      projectOf: () => Effect.succeed(owner),
      resolveCheckout: (kind, { cwd, purpose }) =>
        Effect.succeed({ kind, id: cwd === "/work" && purpose === "publish" ? "work" : undefined }),
      discovery: [
        {
          ...managedCli("forgejo", () => Effect.succeed(null)),
          probe: (cwd) =>
            Effect.map(
              Effect.all([SourceControlHost.checkoutProfile, repositoryOwner]),
              ([profile, owner]) => {
                if (!profile?.id) assert.deepEqual(owner, { id: undefined });
                return {
                  kind: kind("forgejo"),
                  label: "Forgejo",
                  installHint: "Install fj",
                  status: "available" as const,
                  version: Option.none(),
                  detail: Option.none(),
                  auth: {
                    status: "authenticated" as const,
                    account: Option.some(profile?.id ? login : "machine"),
                    host: Option.some(cwd),
                    detail: Option.none(),
                  },
                };
              },
            ),
        },
      ],
    });
    const scoped = yield* registry.discover.pipe(
      Effect.provideService(SourceControlProviderRegistry.publishCheckout, "/work"),
    );
    const auth = scoped.find((item) => item.kind === "forgejo")!.auth;
    assert.deepEqual(auth.account, Option.some("work"));
    assert.deepEqual(auth.host, Option.some("/work"));
    const stamp = scoped.find((item) => item.kind === "forgejo")!.publishRevision;
    assert.isString(stamp);
    const confirm = () =>
      registry.publishSelection!("forgejo", "/work", undefined, { host: "/work" });
    assert.equal((yield* confirm())?.stamp, stamp);
    login = "switched";
    assert.notEqual((yield* confirm())?.stamp, stamp);
    login = "work";
    owner = ProjectId.make("project-b");
    const changed = yield* confirm();
    assert.notEqual(changed?.stamp, stamp);
    const fresh = yield* registry.publishSelection!("forgejo", true);
    assert.equal(
      (yield* registry.publishSelection!("forgejo", "/work", owner))?.stamp,
      fresh?.stamp,
    );
    assert.isNull(yield* registry.publishSelection!("forgejo", "/work", "other-project"));
    owner = null;
    const failed = yield* Effect.flip(confirm());
    assert.include(failed.detail, "project that owns this checkout");
    const unavailable = yield* registry.discover.pipe(
      Effect.provideService(SourceControlProviderRegistry.publishCheckout, "/work"),
    );
    const blocked = unavailable.find((item) => item.kind === "forgejo")!;
    assert.isUndefined(blocked.publishRevision);
    assert.deepEqual(blocked.auth.detail, Option.some(failed.detail));
    const machine = yield* registry.discover;
    assert.deepEqual(
      machine.find((item) => item.kind === "forgejo")!.auth.account,
      Option.some("machine"),
    );
  }),
);

it.effect("reuses the remote list across logins and probes once per credential revision", () =>
  Effect.gen(function* () {
    let epoch = 0;
    let remoteLists = 0;
    let probes = 0;
    const registry = yield* makeRegistry({
      remotes: [{ name: "origin", url: "git@git.example.internal:team/repo.git" }],
      onListRemotes: () => {
        remoteLists++;
      },
      credentialEpoch: () => epoch,
      discovery: [
        managedCli("forgejo", ({ context }) =>
          Effect.sync(() => {
            probes++;
            return epoch
              ? { kind: kind("forgejo"), name: "Gitea", baseUrl: context.provider.baseUrl }
              : null;
          }),
        ),
      ],
    });
    for (const expected of ["unknown", "forgejo"]) {
      for (let i = 0; i < 20; i++) {
        assert.strictEqual((yield* registry.resolve({ cwd: "/repo" })).kind, expected);
      }
      assert.strictEqual(remoteLists, 1);
      assert.strictEqual(probes, epoch + 1);
      epoch++;
    }
  }),
);
it.effect("isolates positive and negative remote classifications by checkout login", () =>
  Effect.gen(function* () {
    for (const names of [
      ["work", "personal"],
      ["personal", "work"],
    ]) {
      const registry = yield* makeRegistry({
        remotes: [],
        resolveCheckout: (kind, { cwd, host }) =>
          Effect.succeed({ kind, id: host === "git.example.internal" ? cwd : undefined }),
        discovery: [
          managedCli("forgejo", ({ context }) =>
            Effect.map(SourceControlHost.checkoutProfile, (profile) =>
              profile?.id === "/work"
                ? { kind: kind("forgejo"), name: "Forgejo", baseUrl: context.provider.baseUrl }
                : null,
            ),
          ),
        ],
      });
      assert.strictEqual(
        (yield* resolveUnknown(registry, "work", "elsewhere.example", true)).provider.kind,
        "unknown",
      );
      for (const name of names)
        assert.strictEqual(
          (yield* resolveUnknown(registry, name)).provider.kind,
          name === "work" ? "forgejo" : "unknown",
        );
    }
  }),
);
it.effect("keeps GitLab classification separate across projects in both lookup orders", () =>
  Effect.gen(function* () {
    for (const names of [
      ["work", "personal"],
      ["personal", "work"],
    ]) {
      const registry = yield* makeRegistry({
        remotes: [],
        projectOf: (cwd) => Effect.succeed(ProjectId.make(cwd.slice(1))),
        discovery: [
          managedCli("gitlab", ({ cwd, context }) =>
            Effect.succeed(
              cwd === "/work"
                ? { kind: kind("gitlab"), name: "GitLab", baseUrl: context.provider.baseUrl }
                : null,
            ),
          ),
        ],
      });
      for (const name of names)
        assert.strictEqual(
          (yield* resolveUnknown(registry, name)).provider.kind,
          name === "work" ? "gitlab" : "unknown",
        );
    }
  }),
);
it.effect("asks once for every checkout of a server no integration claims", () =>
  Effect.gen(function* () {
    const asked: Array<string> = [];
    const release = yield* Deferred.make<void>();
    const registry = yield* makeRegistry({
      remotes: [],
      discovery: [
        claimingCli("gitlab"),
        managedCli("github", ({ context }) => {
          asked.push(`managed ${context.provider.name}`);
          return Effect.succeed(null);
        }),
      ],
      run: ({ command, args, cwd }) => {
        asked.push([command, ...args].join(" "));
        return Deferred.await(release).pipe(Effect.andThen(Effect.fail(notFound(command, cwd))));
      },
    });

    const started = yield* Effect.forEach(["a", "b", "c"], () => Deferred.make<void>());
    const callers = yield* Effect.forEach(
      ["a", "b", "c"],
      (repository, index) =>
        Deferred.succeed(started[index]!, undefined).pipe(
          Effect.andThen(resolveUnknown(registry, repository)),
        ),
      { concurrency: "unbounded" },
    ).pipe(Effect.forkChild);
    yield* Effect.forEach(started, Deferred.await);
    yield* Deferred.succeed(release, undefined);
    const handles = yield* Fiber.join(callers);
    yield* resolveUnknown(registry, "d");
    assert.deepStrictEqual(
      handles.map((handle) => handle.provider.kind),
      ["unknown", "unknown", "unknown"],
    );
    const once = asked.slice();
    assert.sameMembers(once, [
      "managed git.example.internal",
      "gitlab-cli auth status --hostname git.example.internal",
    ]);

    yield* TestClock.adjust("59 minutes");
    yield* resolveUnknown(registry, "a");
    assert.deepStrictEqual(asked, once);

    yield* TestClock.adjust("1 minute");
    yield* resolveUnknown(registry, "a");
    assert.deepStrictEqual(asked, [...once, ...once]);
  }).pipe(Effect.provideService(SpawnExecutableResolution, onPath)),
);

it.effect("asks again once Settings change", () =>
  Effect.gen(function* () {
    const changes = yield* PubSub.unbounded<typeof DEFAULT_SERVER_SETTINGS>();
    const handled = yield* Deferred.make<void>();
    let claims = false;
    const registry = yield* makeRegistry({
      remotes: [],
      settings: {
        subscribeChanges: PubSub.subscribe(changes).pipe(
          Effect.map((subscription) =>
            Stream.fromSubscription(subscription).pipe(
              Stream.flatMap((settings) =>
                Stream.concat(
                  Stream.make(settings),
                  Stream.fromEffectDrain(Deferred.succeed(handled, undefined)),
                ),
              ),
            ),
          ),
        ),
      },
      discovery: [
        managedCli("github", ({ context }) =>
          Effect.succeed(
            claims
              ? { kind: kind("github"), name: "GitHub", baseUrl: context.provider.baseUrl }
              : null,
          ),
        ),
      ],
    });
    assert.strictEqual((yield* resolveUnknown(registry, "a")).provider.kind, "unknown");
    claims = true;
    assert.strictEqual((yield* resolveUnknown(registry, "b")).provider.kind, "unknown");

    yield* PubSub.publish(changes, DEFAULT_SERVER_SETTINGS);
    yield* Deferred.await(handled);
    assert.strictEqual((yield* resolveUnknown(registry, "c")).provider.kind, "github");
  }),
);

it.effect("asks again once discovery finds a new sign-in, not on every discovery", () =>
  Effect.gen(function* () {
    let signedIn = false;
    let refinements = 0;
    const registry = yield* makeRegistry({
      remotes: [],
      discovery: [
        {
          ...claimingCli("gitlab"),
          parseAuth: () => ({
            status: signedIn ? "authenticated" : "unauthenticated",
            account: Option.none(),
            host: Option.none(),
            detail: Option.none(),
          }),
        },
      ],
      run: ({ args }) => {
        if (args.includes("--hostname")) refinements += 1;
        return Effect.succeed(
          TestSourceControlHost.processOutput(
            signedIn ? "  ✓ Logged in to git.example.internal as user\n" : "",
          ),
        );
      },
    });
    yield* registry.discover;
    assert.strictEqual((yield* resolveUnknown(registry, "a")).provider.kind, "unknown");
    yield* registry.discover;
    assert.strictEqual((yield* resolveUnknown(registry, "b")).provider.kind, "unknown");
    assert.strictEqual(refinements, 1);

    signedIn = true;
    yield* registry.discover;
    assert.strictEqual((yield* resolveUnknown(registry, "c")).provider.kind, "gitlab");
    assert.strictEqual(refinements, 2);
  }).pipe(Effect.provideService(SpawnExecutableResolution, onPath)),
);

it.effect("answers discovery without waiting on a hosting API that stalls", () =>
  Effect.gen(function* () {
    const registry = yield* makeRegistry({
      remotes: [],
      discovery: [
        claimingCli("gitlab"),
        {
          type: "api",
          kind: kind("bitbucket"),
          label: "Bitbucket",
          installHint: "unused",
          probeAuth: Effect.never,
        },
      ],
    });
    const discovering = yield* registry.discover.pipe(Effect.forkChild);
    yield* TestClock.adjust("3 seconds");
    const items = yield* Fiber.join(discovering);
    const bitbucket = items.find((item) => item.kind === "bitbucket");
    assert.strictEqual(bitbucket?.status, "available");
    assert.strictEqual(bitbucket?.auth.status, "unknown");
    assert.strictEqual(items.find((item) => item.kind === "gitlab")?.status, "available");
  }).pipe(Effect.provideService(SpawnExecutableResolution, onPath)),
);
