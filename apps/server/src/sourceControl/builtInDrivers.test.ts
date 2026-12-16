import { routeDriver } from "./routeDriver.ts";
import { makeCheckoutResolver, resolveAccount } from "./accountRouting.ts";
import { checkoutScope, checkoutProject, profileSettings } from "./profileEnvironment.ts";
import {
  AccountId,
  SourceControlProviderError,
  IssueTrackerKind,
  ProjectId,
  DEFAULT_SERVER_SETTINGS,
  type SourceControlProfileKind,
  type ServerSettings,
} from "@noli/contracts";
import * as Stream from "effect/Stream";
import { checkoutProfile } from "@noli/source-control-core/server/SourceControlHost";
import { assert, it } from "@effect/vitest";
import { vi } from "vite-plus/test";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { SourceControlProviderKind } from "@noli/contracts";
import type { SourceControlDriverInstance } from "@noli/source-control-core/server/driver";
import * as SourceControlRateLimit from "@noli/source-control-core/server/SourceControlRateLimit";
import * as TestSourceControlHost from "@noli/source-control-testing/TestSourceControlHost";
import { fakeSourceControlDriverInstance } from "@noli/source-control-testing/fakeSourceControlDriver";
import * as FeatureFlags from "@noli/shared/FeatureFlags";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Scope from "effect/Scope";
import { FetchHttpClient } from "effect/http";

import * as BuiltInDrivers from "./builtInDrivers.ts";
import { sourceControlDefinitions } from "./sourceControlDefinitions.ts";

const mock = vi.hoisted(() => ({
  make: undefined as
    | ((
        kind: string,
      ) => Effect.Effect<
        SourceControlDriverInstance,
        never,
        Scope.Scope | FeatureFlags.FeatureFlags
      >)
    | undefined,
}));
vi.mock("@noli/source-control-github/server/driver", async () => {
  const Effect = await import("effect/Effect");
  return { driver: { make: Effect.suspend(() => mock.make!("github")) } };
});
vi.mock("@noli/source-control-gitlab/server/driver", async () => {
  const Effect = await import("effect/Effect");
  return { driver: { make: Effect.suspend(() => mock.make!("gitlab")) } };
});

const kind = SourceControlProviderKind.make;
const layerTest = Layer.mergeAll(
  NodeServices.layer,
  FetchHttpClient.layer,
  NodeCrypto.layer,
  TestSourceControlHost.layer(),
  SourceControlRateLimit.layer,
  FeatureFlags.layerTest(),
);

function setup() {
  const built: string[] = [];
  const closed: string[] = [];
  const failing = new Set<string>();
  mock.make = (name) =>
    Effect.gen(function* () {
      const flags = yield* FeatureFlags.FeatureFlags;
      assert.isFalse(flags.tanstackSource);
      if (failing.delete(name)) return yield* Effect.die(new Error(`${name} failed to load`));
      built.push(name);
      yield* Effect.addFinalizer(() =>
        Effect.sync(() => {
          closed.push(name);
        }),
      );
      return fakeSourceControlDriverInstance(name);
    });
  return { built, closed, failing };
}

it.effect(
  "loads selected drivers once, retries failed loads, and exposes loaded instances in order",
  () => {
    const { built, closed, failing } = setup();
    return Effect.gen(function* () {
      const scope = yield* Scope.make();
      const drivers = yield* BuiltInDrivers.make.pipe(Effect.provideService(Scope.Scope, scope));
      assert.deepStrictEqual(
        drivers.kinds,
        sourceControlDefinitions.definitions
          .map(({ kind }) => kind)
          .filter((kind) => kind !== "tanstack-source"),
      );
      assert.deepStrictEqual(drivers.loaded(), []);
      assert.strictEqual(yield* drivers.get(kind("tanstack-source")), null);
      assert.strictEqual(yield* drivers.get(kind("missing")), null);
      assert.deepStrictEqual(built, []);
      failing.add("gitlab");
      assert.isTrue(Exit.hasDies(yield* Effect.exit(drivers.get(kind("gitlab")))));
      const gitlab = yield* drivers.get(kind("gitlab"));
      const [first, second] = yield* Effect.all(
        [drivers.get(kind("github")), drivers.get(kind("github"))],
        { concurrency: "unbounded" },
      );
      assert.ok(first);
      assert.ok(gitlab);
      assert.strictEqual(first, second);
      assert.deepStrictEqual(built, ["gitlab", "github"]);
      assert.deepStrictEqual(drivers.loaded(), [first, gitlab]);
      assert.deepStrictEqual(closed, []);
      yield* Scope.close(scope, Exit.void);
      assert.deepStrictEqual(closed.sort(), ["github", "gitlab"]);
    }).pipe(Effect.provide(layerTest));
  },
);

const personal = AccountId.make("00000000-0000-4000-8000-000000000001");
const work = AccountId.make("00000000-0000-4000-8000-000000000002");
const project = ProjectId.make("work");
const other = ProjectId.make("personal");
const host = "forge.example.test:8443";
const target = { cwd: "/shared", host, repository: "team/repo", number: 1 };

function assignments(provider: SourceControlProfileKind | "github" | "gitlab"): ServerSettings {
  if (provider === "github" || provider === "gitlab")
    return {
      ...DEFAULT_SERVER_SETTINGS,
      useOwnForgeLogin: true,
      forgeHostAccounts: { [host]: personal },
      projectSettingsOverrides: { [project]: { forgeHostAccounts: { [host]: work } } },
    };
  const defaults = provider === "forgejo" ? "forgejo@" + host : provider;
  const fields =
    provider === "forgejo"
      ? { host: "https://" + host, forgeClient: "gt" as const }
      : provider === "bitbucket" || provider === "tanstack-source" || provider === "gitcafe"
        ? { token: "test-token" }
        : {};
  return {
    ...DEFAULT_SERVER_SETTINGS,
    sourceControlProfileIds: { [defaults]: personal, [provider + ":" + project]: work },
    sourceControlProfiles: {
      [personal]: { kind: provider, label: "Personal", ...fields },
      [work]: { kind: provider, label: "Work", ...fields },
    },
  };
}

it.effect.each([
  "github",
  "gitlab",
  "forgejo",
  "azure-devops",
  "cursor-origin",
  "bitbucket",
  "gitcafe",
  "tanstack-source",
] as const)("%s isolates concurrent checkout reads, writes and fallback", (provider) =>
  Effect.gen(function* () {
    let settings = assignments(provider);
    let ambiguous = false;
    const lookup = () => (ambiguous ? Effect.succeed(null) : checkoutProject);
    const select = makeCheckoutResolver(
      Effect.sync(() => settings),
      { projectOf: lookup, remoteProject: lookup },
    );
    const acting = Effect.gen(function* () {
      yield* Effect.yieldNow;
      const scope = yield* checkoutProfile;
      if (!scope) return "unscoped";
      if (provider === "github" || provider === "gitlab") {
        // Media requests derive the API host from the adapter, never from the asset URL.
        const chosen = resolveAccount(settings, { ...scope, host: scope.host ?? host });
        return chosen.source === "forge" ? chosen.id : chosen.source;
      }
      if (!profileSettings(settings, provider, scope.id)) return "blocked";
      return scope.id ?? "machine";
    });
    const authors: string[] = [];
    const driver = routeDriver(
      {
        ...fakeSourceControlDriverInstance(provider, {
          pullRequests: {
            getViewer: () => acting,
            comment: () =>
              Effect.map(acting, (id) => {
                authors.push(id);
              }),
            changeRequestEvents: () =>
              Stream.fromEffect(
                Effect.map(acting, (id) => {
                  authors.push(id);
                }),
              ),
          },
          sourceControl: { getDefaultBranch: () => acting },
          fetchMedia: () =>
            Effect.map(acting, (id) => {
              authors.push(id);
              return null;
            }),
        }),
        issues: {
          kind: IssueTrackerKind.make(provider),
          capabilities: {
            create: false,
            edit: false,
            comment: false,
            labels: false,
            assignees: false,
            reactions: false,
            templates: false,
            linkedPullRequests: false,
            events: false,
            search: false,
          },
          getViewer: () => acting,
          listIssues: () => Effect.succeed({ items: [], nextCursor: null }),
          getIssue: () => Effect.die("unused"),
          getComments: () => Effect.succeed({ comments: [], nextCursor: null }),
        },
      },
      select,
    );
    const api = driver.pullRequests!;
    const view = (id: ProjectId) =>
      Effect.provideService(api.getViewer(target), checkoutScope, { projectId: id });
    assert.deepEqual(
      yield* Effect.all([view(project), view(other), view(project)], { concurrency: 3 }),
      [work, personal, work],
    );
    assert.equal(
      yield* Effect.provideService(driver.issues!.getViewer(target), checkoutScope, {
        projectId: project,
      }),
      work,
    );
    yield* Effect.provideService(api.comment({ ...target, body: "test" }), checkoutScope, {
      projectId: project,
    });
    yield* Effect.provideService(Stream.runDrain(api.changeRequestEvents!(target)), checkoutScope, {
      projectId: other,
    });
    yield* Effect.provideService(
      driver.fetchMedia!({ cwd: target.cwd, url: "https://example.test/image", headers: {} }),
      checkoutScope,
      { projectId: project },
    );
    assert.deepEqual(authors, [work, personal, work]);
    assert.equal(
      yield* driver.sourceControl.getDefaultBranch({
        cwd: target.cwd,
        context: {
          provider: { kind: kind(provider), name: host, baseUrl: "https://" + host },
          remoteName: "origin",
          remoteUrl: "https://" + host + "/team/repo.git",
        },
      }),
      personal,
    );
    if (provider === "forgejo") {
      const alias = "forge.example.test";
      const ssh = { ...target, host: alias };
      const scope = { projectId: other, sshHost: alias };
      assert.equal(yield* api.getViewer(ssh), "machine");
      assert.equal(
        yield* Effect.provideService(api.getViewer(ssh), checkoutScope, scope),
        "blocked",
      );
      assert.equal(
        yield* Effect.provideService(driver.issues!.getViewer(ssh), checkoutScope, scope),
        "blocked",
      );
      yield* Effect.provideService(api.comment({ ...ssh, body: "test" }), checkoutScope, scope);
      yield* Effect.provideService(
        Stream.runDrain(api.changeRequestEvents!(ssh)),
        checkoutScope,
        scope,
      );
      assert.deepEqual(authors.slice(-2), ["blocked", "blocked"]);
      assert.equal(
        yield* Effect.provideService(api.getViewer(ssh), checkoutScope, {
          ...scope,
          projectId: project,
        }),
        work,
      );
    }
    ambiguous = true;
    assert.equal(yield* api.getViewer(target), "blocked");
    ambiguous = false;
    settings = { ...settings, pausedForgeHosts: { [host]: true }, sourceControlProfiles: {} };
    assert.equal(yield* view(project), "blocked");
    settings = { ...DEFAULT_SERVER_SETTINGS, useOwnForgeLogin: true };
    assert.equal(yield* view(project), "machine");
    assert.isNull(yield* checkoutProfile);
  }),
);

it.effect("uses the explicit repository, reference or publishing destination", () =>
  Effect.gen(function* () {
    const seen: string[] = [];
    const record = Effect.gen(function* () {
      const scope = yield* checkoutProfile;
      seen.push(scope?.id ?? "missing");
      return yield* new SourceControlProviderError({
        provider: kind("forgejo"),
        cwd: "/",
        operation: "lookup",
        detail: "fixture",
      });
    });
    const api = routeDriver(
      fakeSourceControlDriverInstance("forgejo", {
        sourceControl: {
          getRepositoryCloneUrls: () => record,
          getChangeRequest: () => record,
          createRepository: () => record,
        },
      }),
      (_, input) => Effect.succeed({ kind: "forgejo", id: [input.host, input.purpose].join("|") }),
    ).sourceControl;
    yield* Effect.flip(
      api.getRepositoryCloneUrls({
        cwd: "/",
        repository: "https://work.example.test:8443/team/project.git",
      }),
    );
    yield* Effect.flip(
      api.getChangeRequest({
        cwd: "/",
        reference: "https://personal.example.test/group/project/pulls/2",
      }),
    );
    yield* Effect.flip(
      api.createRepository({ cwd: "/", host, repository: "team/project", visibility: "private" }),
    );
    yield* Effect.flip(
      api.getRepositoryCloneUrls({ cwd: "/", repository: "git@alias:team/project.git" }),
    );
    assert.deepEqual(seen, [
      "work.example.test:8443|",
      "personal.example.test|",
      host + "|publish",
      "alias|ssh",
    ]);
  }),
);
