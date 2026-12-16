import { makeCheckoutResolver } from "../sourceControl/accountRouting.ts";
import { checkoutProfile } from "@noli/source-control-core/server/SourceControlHost";
import { checkoutScope } from "../sourceControl/profileEnvironment.ts";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { AccountId, ProjectId, ServerSettingsError } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import { parse as parseYaml } from "yaml";

import * as ServerConfig from "../config.ts";
import * as ProcessRunner from "../processRunner.ts";
import { ServerSettingsService } from "../serverSettings.ts";
import * as ForgeProfiles from "./ForgeProfiles.ts";

const ACCOUNT = AccountId.make("2b7e1c4d-5a6f-4e8b-9c0d-1e2f3a4b5c6d");

it("prefers the nested checkout to its Git root, without skipping an ambiguous owner", () => {
  const child = ProjectId.make("child");
  const parent = ProjectId.make("parent");
  const owners = new Map<string, ProjectId | null>([
    ["/repo", parent],
    ["/repo/child", child],
    ["/repo/shared", null],
  ]);
  assert.strictEqual(ForgeProfiles.checkoutOwner(owners, ["/repo/child", "/repo"]), child);
  assert.strictEqual(ForgeProfiles.checkoutOwner(owners, ["/repo/shared", "/repo"]), null);
  assert.strictEqual(ForgeProfiles.checkoutOwner(owners, ["/scratch", "/repo"]), parent);
});

it.effect(
  "resolves nested folders from both main and linked worktrees without leaving the repository",
  () =>
    Effect.gen(function* () {
      const path = yield* Path.Path;
      const parent = ProjectId.make("parent");
      const child = ProjectId.make("child");
      const owners = new Map<string, ProjectId | null>([
        ["/repo", parent],
        ["/repo/packages/api", child],
        ["/repo/packages/shared", null],
      ]);
      const owner = (cwd: string, top: string) =>
        ForgeProfiles.checkoutOwner(
          owners,
          ForgeProfiles.checkoutRoots(path, cwd, top, "/repo/.git"),
        );
      assert.equal(owner("/repo/packages/api/src", "/repo"), child);
      assert.equal(owner("/linked/packages/api/src", "/linked"), child);
      assert.isNull(owner("/linked/packages/shared/src", "/linked"));
      assert.equal(owner("/linked/pkg", "/linked"), parent);
      assert.isUndefined(
        ForgeProfiles.checkoutOwner(
          owners,
          ForgeProfiles.checkoutRoots(path, "/repo/other/sub", "/repo/other", "/repo/other/.git"),
        ),
      );
    }).pipe(Effect.provide(NodeServices.layer)),
);

const SERVER_ENVIRONMENT: NodeJS.ProcessEnv = {
  PATH: "/opt/git/bin:/usr/bin:/bin",
  HOME: "/home/owner",
  XDG_CONFIG_HOME: "/home/owner/.config",
  XDG_RUNTIME_DIR: "/run/user/1000",
  DBUS_SESSION_BUS_ADDRESS: "unix:path=/run/user/1000/bus",
  GH_CONFIG_DIR: "/home/owner/.config/gh",
  GLAB_CONFIG_DIR: "/home/owner/.config/glab-cli",
  GH_TOKEN: "server-gh-token",
  GITHUB_TOKEN: "server-github-token",
  GH_ENTERPRISE_TOKEN: "server-enterprise-token",
  GITHUB_ENTERPRISE_TOKEN: "server-enterprise-token",
  GH_HOST: "github.example.com",
  GITLAB_TOKEN: "server-gitlab-token",
  GITLAB_ACCESS_TOKEN: "server-gitlab-token",
  OAUTH_TOKEN: "server-oauth-token",
  GL_TOKEN: "server-gl-token",
  CI_JOB_TOKEN: "server-job-token",
  HTTPS_PROXY: "http://proxy.example.com:3128",
  LANG: "de_DE.UTF-8",
};

describe("profileEnvironment", () => {
  it.effect("builds the run from scratch around the profile", () =>
    Effect.gen(function* () {
      const path = yield* Path.Path;
      const profile = ForgeProfiles.forgeProfile(path, "/state", ACCOUNT);
      const env = ForgeProfiles.profileEnvironment({
        path,
        profile,
        tool: "gh",
        inherited: SERVER_ENVIRONMENT,
        platform: "linux",
        // A caller cannot hand a profile run a token, a host or the owner's bus either.
        env: {
          GH_PROMPT_DISABLED: "1",
          GH_TOKEN: "caller-token",
          DBUS_SESSION_BUS_ADDRESS: "disabled:",
        },
      });
      const set = Object.fromEntries(
        Object.entries(env).filter(([, value]) => value !== undefined),
      );
      const root = `/state/forge-clients/${ACCOUNT}`;

      assert.deepStrictEqual(set, {
        PATH: "/opt/git/bin:/usr/bin:/bin",
        HTTPS_PROXY: "http://proxy.example.com:3128",
        HOME: `${root}/home`,
        USERPROFILE: `${root}/home`,
        XDG_CONFIG_HOME: `${root}/home/.config`,
        XDG_CACHE_HOME: `${root}/home/.cache`,
        XDG_DATA_HOME: `${root}/home/.local/share`,
        XDG_STATE_HOME: `${root}/home/.local/state`,
        TMPDIR: `${root}/home/tmp`,
        XDG_RUNTIME_DIR: `${root}/run`,
        DBUS_SESSION_BUS_ADDRESS: `unix:path=${root}/run/dead-bus`,
        GH_CONFIG_DIR: `${root}/gh`,
        GLAB_CONFIG_DIR: `${root}/glab`,
        GLAB_USE_KEYRING: "false",
        LANG: "C.UTF-8",
        TERM: "dumb",
        NO_COLOR: "1",
        GH_NO_UPDATE_NOTIFIER: "1",
        GH_NO_EXTENSION_UPDATE_NOTIFIER: "1",
        GH_TELEMETRY: "0",
        GH_PROMPT_DISABLED: "1",
      });
      // Unset rather than left out, so the spawn drops what it would otherwise inherit.
      for (const name of ForgeProfiles.FORGE_CREDENTIAL_VARIABLES) {
        assert.isTrue(name in env && env[name] === undefined, name);
      }
    }).pipe(Effect.provide(NodeServices.layer)),
  );

  it.effect("turns glab's update checks, telemetry and helper downloads off", () =>
    Effect.gen(function* () {
      const path = yield* Path.Path;
      const env = ForgeProfiles.profileEnvironment({
        path,
        profile: ForgeProfiles.forgeProfile(path, "/state", ACCOUNT),
        tool: "glab",
        inherited: SERVER_ENVIRONMENT,
        platform: "linux",
        env: { GITLAB_HOST: "gitlab.example.com" },
      });
      assert.strictEqual(env.GITLAB_HOST, "gitlab.example.com");
      assert.strictEqual(env.GLAB_CHECK_UPDATE, "false");
      assert.strictEqual(env.GLAB_SEND_TELEMETRY, "false");
      assert.strictEqual(env.GLAB_DUO_CLI_AUTO_DOWNLOAD, "false");
      assert.strictEqual(env.GITLAB_TOKEN, undefined);
    }).pipe(Effect.provide(NodeServices.layer)),
  );
});

describe("profile writers", () => {
  const written = (file: string) =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const info = yield* fs.stat(file);
      return { mode: info.mode & 0o777, content: parseYaml(yield* fs.readFileString(file)) };
    });

  it.effect("writes gh's files owner-only, with the access token alone or the pair", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const profile = ForgeProfiles.forgeProfile(
        path,
        yield* fs.makeTempDirectoryScoped(),
        ACCOUNT,
      );
      const account = { host: "github.com", login: "octocat" };

      yield* ForgeProfiles.writeGhProfile(profile, account, {
        kind: "pair",
        accessToken: "ghu_access",
        expiresAt: "2026-12-12T10:00:00Z",
        refreshToken: "ghr_refresh",
      });
      assert.deepStrictEqual((yield* written(path.join(profile.gh, "hosts.yml"))).content, {
        "github.com": {
          git_protocol: "https",
          user: "octocat",
          users: {
            octocat: {
              refreshable_oauth_token: {
                access_token: "ghu_access",
                refresh_token: "ghr_refresh",
                expires_at: "2026-12-12T10:00:00Z",
              },
            },
          },
        },
      });

      // A machine without the refresh lease rewrites the same profile without the refresh token.
      yield* ForgeProfiles.writeGhProfile(profile, account, {
        kind: "access",
        accessToken: "ghu_access",
      });
      const hosts = yield* written(path.join(profile.gh, "hosts.yml"));
      const config = yield* written(path.join(profile.gh, "config.yml"));
      assert.strictEqual(hosts.mode, 0o600);
      assert.strictEqual(config.mode, 0o600);
      assert.deepStrictEqual(hosts.content, {
        "github.com": {
          git_protocol: "https",
          user: "octocat",
          oauth_token: "ghu_access",
          users: { octocat: { oauth_token: "ghu_access" } },
        },
      });
      assert.deepStrictEqual(config.content, {
        version: "1",
        git_protocol: "https",
        prompt: "disabled",
        telemetry: "disabled",
      });
      assert.strictEqual((yield* fs.stat(profile.root)).mode & 0o777, 0o700);
      assert.deepStrictEqual(yield* fs.readDirectory(profile.gh), ["config.yml", "hosts.yml"]);
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it.effect("writes glab's file owner-only for a PAT, an OAuth access token or the pair", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const profile = ForgeProfiles.forgeProfile(
        path,
        yield* fs.makeTempDirectoryScoped(),
        ACCOUNT,
      );
      const file = path.join(profile.glab, "config.yml");
      const globals = {
        check_update: "false",
        telemetry: "false",
        no_prompt: "true",
        display_hyperlinks: "false",
      };
      const base = {
        api_host: "gitlab.example.com",
        api_protocol: "https",
        git_protocol: "https",
        user: "tanuki",
      };
      const oauthAccount = {
        host: "gitlab.example.com",
        login: "tanuki",
        oauth: { clientId: "client", issuingClientId: "issuer" },
      };

      yield* ForgeProfiles.writeGlabProfile(
        profile,
        { host: "gitlab.example.com", login: "tanuki" },
        { kind: "access", accessToken: "glpat-token" },
      );
      assert.deepStrictEqual(yield* written(file), {
        mode: 0o600,
        content: { ...globals, hosts: { "gitlab.example.com": { ...base, token: "glpat-token" } } },
      });

      yield* ForgeProfiles.writeGlabProfile(profile, oauthAccount, {
        kind: "pair",
        accessToken: "oauth-access",
        expiresAt: "2026-12-12T10:00:00Z",
        refreshToken: "oauth-refresh",
      });
      assert.deepStrictEqual((yield* written(file)).content.hosts["gitlab.example.com"], {
        ...base,
        token: "oauth-access",
        is_oauth2: "true",
        oauth2_expiry_date: "2026-12-12T10:00:00Z",
        oauth2_refresh_token: "oauth-refresh",
        oauth2_issuing_client_id: "issuer",
        client_id: "client",
      });

      yield* ForgeProfiles.writeGlabProfile(profile, oauthAccount, {
        kind: "access",
        accessToken: "oauth-access",
        expiresAt: "2026-12-12T10:00:00Z",
      });
      assert.deepStrictEqual(yield* written(file), {
        mode: 0o600,
        content: {
          ...globals,
          hosts: {
            "gitlab.example.com": {
              ...base,
              token: "oauth-access",
              is_oauth2: "true",
              oauth2_expiry_date: "2026-12-12T10:00:00Z",
            },
          },
        },
      });
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );
});

describe("forgeRunHost", () => {
  it("keeps GitLab subgroup mutations on the supplied host or checkout", () => {
    for (const action of ["merge", "close"]) {
      const args = ["mr", action, "42", "--repo", "group/subgroup/project"];
      assert.equal(
        ForgeProfiles.forgeRunHost("glab", { args, env: { GITLAB_HOST: "git.example.test" } }),
        "git.example.test",
      );
      assert.isNull(ForgeProfiles.forgeRunHost("glab", { args }));
    }
  });
  it("routes merge request URLs to the named server before consulting the checkout", () => {
    for (const args of [
      ["mr", "view", "--output", "json"],
      ["mr", "checkout"],
    ]) {
      assert.strictEqual(
        ForgeProfiles.forgeRunHost("glab", {
          args: [...args, "--", "https://git.example.test:8443/group/repo/-/merge_requests/1"],
          env: { GITLAB_HOST: "gitlab.com" },
        }),
        "git.example.test:8443",
      );
    }
  });
  it("reads the host a run names, and none when the checkout decides", () => {
    const run = (args: ReadonlyArray<string>, env: NodeJS.ProcessEnv = {}) =>
      ForgeProfiles.forgeRunHost(env.GITLAB_HOST === undefined ? "gh" : "glab", { args, env });
    assert.strictEqual(run(["auth", "token", "--hostname", "GitHub.com"]), "github.com");
    assert.strictEqual(run(["api", "--hostname=ghe.example.com", "user"]), "ghe.example.com");
    assert.strictEqual(run(["pr", "view", "-R", "ghe.example.com/owner/repo"]), "ghe.example.com");
    assert.strictEqual(run(["pr", "view", "--repo", "owner/repo"]), null);
    assert.strictEqual(
      run(["mr", "list"], { GITLAB_HOST: "https://gitlab.example.com/" }),
      "gitlab.example.com",
    );
    assert.strictEqual(run(["config", "get", "http_unix_socket"]), null);
  });
});

describe("remote hosts", () => {
  it("reads the host of each remote URL form, and none for a local path", () => {
    assert.strictEqual(ForgeProfiles.remoteUrlHost("https://GitHub.com/o/r.git"), "github.com");
    assert.strictEqual(
      ForgeProfiles.remoteUrlHost("https://user@gitlab.example.com:8443/o/r"),
      "gitlab.example.com:8443",
    );
    // An SSH port is not the forge's.
    assert.strictEqual(
      ForgeProfiles.remoteUrlHost("ssh://git@ghe.example.com:2222/o/r.git"),
      "ghe.example.com",
    );
    assert.strictEqual(ForgeProfiles.remoteUrlHost("git@github.com:o/r.git"), "github.com");
    assert.isNull(ForgeProfiles.remoteUrlHost("/srv/git/r.git"));
    assert.isNull(ForgeProfiles.remoteUrlHost("file:///srv/git/r.git"));
    assert.isNull(ForgeProfiles.remoteUrlHost("C:\\repos\\r"));
  });

  it("prefers the remotes the client looks at first", () => {
    const remotes = [
      "remote.fork.url git@gitlab.example.com:me/r.git",
      "remote.origin.url https://github.com/me/r.git",
      "remote.upstream.url https://ghe.example.com/team/r.git",
    ].join("\n");
    assert.strictEqual(ForgeProfiles.checkoutRemoteHost("gh", remotes), "ghe.example.com");
    assert.strictEqual(
      ForgeProfiles.checkoutRemoteHost("gh", "remote.fork.url git@gitlab.example.com:me/r.git"),
      "gitlab.example.com",
    );
    assert.isNull(ForgeProfiles.checkoutRemoteHost("glab", ""));
    assert.isNull(
      ForgeProfiles.checkoutRemoteHost("glab", "remote.origin.url https://github.com/team/repo"),
    );
    assert.isNull(
      ForgeProfiles.checkoutRemoteHost("gh", "remote.origin.url https://gitlab.com/team/repo"),
    );
    assert.strictEqual(
      ForgeProfiles.checkoutRemoteHost("glab", remotes, new Set(["ghe.example.com"])),
      "gitlab.example.com",
    );
  });
});

describe("ForgeProfiles.bind", () => {
  const HOST_DEFAULT = AccountId.make("6c1d0e2f-3a4b-4c5d-8e6f-7a8b9c0d1e2f");
  const PROJECT_ACCOUNT = AccountId.make("0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d");
  const PROJECT = ProjectId.make("project-forge");

  /** A fresh binder over `settings`, in a checkout no project owns. */
  const binder = (
    settings: Parameters<typeof ServerSettingsService.layerTest>[0],
    allowed = true,
  ) =>
    Layer.fresh(ForgeProfiles.layerWithAccess(() => Effect.succeed(allowed))).pipe(
      Layer.provideMerge(ServerConfig.layerTest(process.cwd(), { prefix: "forge-bind-test" })),
      Layer.provideMerge(ServerSettingsService.layerTest(settings)),
      Layer.provideMerge(ForgeProfiles.layerProjectLookupNone),
      Layer.provideMerge(NodeServices.layer),
    );

  const signIn = (accountId: AccountId, login: string) =>
    Effect.gen(function* () {
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const profile = ForgeProfiles.forgeProfile(path, stateDir, accountId);
      yield* ForgeProfiles.writeGhProfile(
        profile,
        { host: "github.com", login },
        { kind: "access", accessToken: `gho_${login}` },
      );
      return profile;
    });

  it.effect.each(["gh", "glab"] as const)(
    "%s carries the selected project and host through to its profile",
    (tool) => {
      const host = "private.example.test";
      const kind = tool === "gh" ? "github" : "gitlab";
      return Effect.gen(function* () {
        const profiles = yield* ForgeProfiles.ForgeProfiles;
        const settings = yield* ServerSettingsService;
        const path = yield* Path.Path;
        const { stateDir } = yield* ServerConfig.ServerConfig;
        const write = tool === "gh" ? ForgeProfiles.writeGhProfile : ForgeProfiles.writeGlabProfile;
        yield* write(
          ForgeProfiles.forgeProfile(path, stateDir, PROJECT_ACCOUNT),
          { host, login: "work" },
          { kind: "access", accessToken: "fixture" },
        );
        const select = makeCheckoutResolver(settings.getSettings, profiles);
        const scope = yield* select(kind, { cwd: "/shared", host }).pipe(
          Effect.provideService(checkoutScope, { projectId: PROJECT }),
        );
        const selected = yield* Effect.provideService(
          profiles.bind(tool, {}),
          checkoutProfile,
          scope,
        );
        assert.isTrue(selected.kind === "account" && selected.accountId === PROJECT_ACCOUNT);
        const explicitPort = yield* profiles.bind(tool, {
          host: host + ":443",
          projectId: PROJECT,
        });
        assert.isTrue(
          explicitPort.kind === "account" && explicitPort.accountId === PROJECT_ACCOUNT,
        );
        const missing = yield* profiles.bind(tool, { host });
        assert.isTrue(missing.kind === "none" && missing.blocked === true);
        yield* settings.updateSettings({ pausedForgeHosts: { [host + ":443"]: true } });
        const paused = yield* profiles.bind(tool, { host, projectId: PROJECT });
        assert.isTrue(paused.kind === "none" && paused.blocked);
      }).pipe(
        Effect.scoped,
        Effect.provide(
          binder({
            useOwnForgeLogin: true,
            forgeHostAccounts: { [host]: HOST_DEFAULT },
            projectSettingsOverrides: {
              [PROJECT]: { forgeHostAccounts: { [host]: PROJECT_ACCOUNT } },
            },
          }),
        ),
      );
    },
  );

  it.effect("blocks CLI logins and inherited helpers when binding settings cannot be read", () =>
    Effect.gen(function* () {
      const profiles = yield* ForgeProfiles.ForgeProfiles;
      const binding = yield* profiles.bind("glab", { host: "gitlab.com" });
      assert.isTrue(binding.kind === "none" && binding.blocked === true);
      assert.deepStrictEqual(
        (yield* profiles.boundHosts({})).map((b) => [b.host, b.tool]),
        [["", null]],
      );
    }).pipe(
      Effect.scoped,
      Effect.provide(
        ForgeProfiles.layerWithAccess(() => Effect.succeed(true)).pipe(
          Layer.provide(ServerConfig.layerTest(process.cwd(), { prefix: "forge-read-error" })),
          Layer.provide(
            Layer.effect(
              ServerSettingsService,
              Effect.map(ServerSettingsService, (service) => ({
                ...service,
                credentialSettings: Effect.fail(
                  new ServerSettingsError({
                    operation: "read-file",
                    settingsPath: "settings.json",
                    cause: "unavailable",
                  }),
                ),
              })),
            ).pipe(Layer.provide(ServerSettingsService.layerTest())),
          ),
          Layer.provide(ForgeProfiles.layerProjectLookupNone),
          Layer.provide(NodeServices.layer),
        ),
      ),
    ),
  );

  it.effect("uses the default outside git but blocks fallback when checkout lookup fails", () =>
    Effect.gen(function* () {
      const profiles = yield* ForgeProfiles.ForgeProfiles;
      yield* signIn(HOST_DEFAULT, "personal");
      const cwd = yield* (yield* FileSystem.FileSystem).makeTempDirectoryScoped();
      const scratch = yield* profiles.bind("gh", { host: "github.com", cwd });
      assert.strictEqual(scratch.kind === "account" ? scratch.accountId : null, HOST_DEFAULT);
      const missing = (yield* Path.Path).join(cwd, "missing");
      assert.strictEqual(
        (yield* profiles.bind("glab", { host: "gitlab.com", cwd: missing })).kind,
        "own",
      );
      const binding = yield* profiles.bind("gh", { host: "github.com", cwd: missing });
      assert.isTrue(binding.kind === "none" && binding.blocked === true);
      assert.deepStrictEqual(
        (yield* profiles.boundHosts({ cwd: missing })).map((b) => b.tool),
        [null],
      );
    }).pipe(
      Effect.scoped,
      Effect.provide(
        binder({
          useOwnForgeLogin: true,
          forgeHostAccounts: { "github.com": HOST_DEFAULT },
          projectSettingsOverrides: {
            [PROJECT]: { forgeHostAccounts: { "github.com": PROJECT_ACCOUNT } },
          },
        }),
      ),
    ),
  );
  it.effect("pausing a host suppresses both its bound profile and the machine fallback", () =>
    Effect.gen(function* () {
      const profiles = yield* ForgeProfiles.ForgeProfiles;
      yield* signIn(HOST_DEFAULT, "octo");
      const blocked = yield* profiles.bind("gh", { host: "github.com" });
      assert.strictEqual(blocked.kind, "none");
      if (blocked.kind === "none") assert.include(blocked.detail ?? "", "paused");
      assert.deepStrictEqual(
        (yield* profiles.boundHosts({})).map(({ host, tool }) => ({ host, tool })),
        [{ host: "github.com", tool: null }],
      );
      assert.strictEqual((yield* profiles.bind("gh", { host: "another.example.com" })).kind, "own");
    }).pipe(
      Effect.scoped,
      Effect.provide(
        binder({
          pausedForgeHosts: { "github.com": true },
          useOwnForgeLogin: true,
          forgeHostAccounts: { "github.com": HOST_DEFAULT },
        }),
      ),
    ),
  );

  it.effect("retains the owning CLI for an unavailable self-hosted assignment", () =>
    Effect.gen(function* () {
      const profiles = yield* ForgeProfiles.ForgeProfiles;
      const host = (yield* profiles.boundHosts({}))[0];
      assert.isTrue(host?.tool === null && host.blockedTool === "glab");
      assert.equal((yield* profiles.bind("gh", { host: "github.com" })).kind, "own");
    }).pipe(
      Effect.scoped,
      Effect.provide(
        binder({
          forgeHostTools: { "git.example.test": "glab" },
          forgeHostAccounts: { "git.example.test": HOST_DEFAULT },
          useOwnForgeLogin: true,
        }),
      ),
    ),
  );
  it.effect("blocks a disabled assignment even with a saved CLI login and machine fallback", () =>
    Effect.gen(function* () {
      const profiles = yield* ForgeProfiles.ForgeProfiles;
      yield* signIn(HOST_DEFAULT, "octo");
      const binding = yield* profiles.bind("gh", { host: "github.com" });
      assert.isTrue(binding.kind === "none" && binding.blocked);
      if (binding.kind === "none") {
        const fs = yield* FileSystem.FileSystem;
        assert.strictEqual((yield* fs.stat(binding.profile.gh)).type, "File");
      }
      assert.strictEqual((yield* profiles.boundHosts({}))[0]?.tool, null);
    }).pipe(
      Effect.scoped,
      Effect.provide(
        binder(
          { forgeHostAccounts: { "github.com": HOST_DEFAULT }, useOwnForgeLogin: true },
          false,
        ),
      ),
    ),
  );

  it.effect("with this machine's own login off, an unbound call gets the empty profile", () =>
    Effect.gen(function* () {
      const profiles = yield* ForgeProfiles.ForgeProfiles;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const noLogin = ForgeProfiles.forgeNoLoginProfile(path, stateDir);

      // Bound, but the account has not signed in on this machine.
      assert.deepStrictEqual(yield* profiles.bind("gh", { host: "github.com" }), {
        kind: "none",
        blocked: true,
        host: "github.com",
        profile: {
          ...noLogin,
          gh: path.join(noLogin.root, "disabled"),
          glab: path.join(noLogin.root, "disabled"),
        },
      });
      const profile = yield* signIn(HOST_DEFAULT, "octo");
      assert.deepStrictEqual(yield* profiles.bind("gh", { host: "github.com" }), {
        kind: "account",
        host: "github.com",
        accountId: HOST_DEFAULT,
        profile,
        ownLogin: false,
      });
      assert.strictEqual((yield* profiles.bind("gh", { host: "ghe.example.com" })).kind, "none");
      // The bound profile holds no glab login.
      assert.strictEqual((yield* profiles.bind("glab", { host: "github.com" })).kind, "none");
      // The empty profile exists, so the client can start in it.
      assert.isTrue(yield* (yield* FileSystem.FileSystem).exists(noLogin.gh));
    }).pipe(
      Effect.scoped,
      Effect.provide(binder({ forgeHostAccounts: { "github.com": HOST_DEFAULT } })),
    ),
  );

  it.effect("with this machine's own login on, an unbound call keeps that login", () =>
    Effect.gen(function* () {
      const profiles = yield* ForgeProfiles.ForgeProfiles;
      assert.deepStrictEqual(yield* profiles.bind("gh", { host: "ghe.example.com" }), {
        kind: "own",
        host: "ghe.example.com",
      });
      // An explicit binding must never fall through to another identity while signed out.
      assert.strictEqual((yield* profiles.bind("gh", { host: "github.com" })).kind, "none");
      // A bound account still goes first.
      yield* signIn(HOST_DEFAULT, "octo");
      const bound = yield* profiles.bind("gh", { host: "github.com" });
      assert.strictEqual(bound.kind === "account" ? bound.accountId : null, HOST_DEFAULT);
      assert.isTrue(bound.kind === "account" && bound.ownLogin);
    }).pipe(
      Effect.scoped,
      Effect.provide(
        binder({ useOwnForgeLogin: true, forgeHostAccounts: { "github.com": HOST_DEFAULT } }),
      ),
    ),
  );

  it.effect(
    "a missing project account keeps the signed-in host default and machine login out",
    () =>
      Effect.gen(function* () {
        const profiles = yield* ForgeProfiles.ForgeProfiles;
        yield* signIn(HOST_DEFAULT, "personal");
        const bound = yield* profiles.bind("gh", { host: "github.com", projectId: PROJECT });
        assert.isTrue(bound.kind === "none" && bound.blocked === true);
        assert.deepStrictEqual(
          (yield* profiles.boundHosts({ projectId: PROJECT })).map((b) => b.tool),
          [null],
        );
      }).pipe(
        Effect.scoped,
        Effect.provide(
          binder({
            useOwnForgeLogin: true,
            forgeHostAccounts: { "github.com": HOST_DEFAULT },
            projectSettingsOverrides: {
              [PROJECT]: { forgeHostAccounts: { "github.com": PROJECT_ACCOUNT } },
            },
          }),
        ),
      ),
  );
  it.effect("a project's own binding goes ahead of the host's default", () =>
    Effect.gen(function* () {
      const profiles = yield* ForgeProfiles.ForgeProfiles;
      yield* signIn(HOST_DEFAULT, "octo");
      yield* signIn(PROJECT_ACCOUNT, "work");
      const accountFor = (input: ForgeProfiles.ForgeBindInput) =>
        profiles
          .bind("gh", input)
          .pipe(Effect.map((binding) => (binding.kind === "account" ? binding.accountId : null)));

      assert.strictEqual(yield* accountFor({ host: "github.com" }), HOST_DEFAULT);
      assert.strictEqual(
        yield* accountFor({ host: "github.com", cwd: "/work" }).pipe(
          Effect.provideService(checkoutScope, { projectId: PROJECT }),
          Effect.provideService(checkoutProfile, {
            kind: "github",
            id: undefined,
            projectId: undefined,
          }),
        ),
        HOST_DEFAULT,
      );
      assert.strictEqual(
        yield* Effect.provideService(
          accountFor({ host: "github.com", cwd: "/work/child" }),
          checkoutScope,
          { projectId: PROJECT },
        ),
        PROJECT_ACCOUNT,
      );
      assert.strictEqual(
        yield* accountFor({ host: "github.com", projectId: PROJECT }),
        PROJECT_ACCOUNT,
      );
      assert.deepStrictEqual(
        (yield* profiles.boundHosts({ projectId: PROJECT })).map(({ host, tool, accountId }) => ({
          host,
          tool,
          accountId,
        })),
        [{ host: "github.com", tool: "gh", accountId: PROJECT_ACCOUNT }],
      );
    }).pipe(
      Effect.scoped,
      Effect.provide(
        binder({
          forgeHostAccounts: { "github.com": HOST_DEFAULT },
          projectSettingsOverrides: {
            [PROJECT]: { forgeHostAccounts: { "github.com": PROJECT_ACCOUNT } },
          },
        }),
      ),
    ),
  );
});

describe("ForgeProfiles.bind in a checkout", () => {
  const HOST_DEFAULT = AccountId.make("6c1d0e2f-3a4b-4c5d-8e6f-7a8b9c0d1e2f");
  const PROJECT_ACCOUNT = AccountId.make("0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d");
  const PROJECT = ProjectId.make("project-checkout");

  it.effect("takes the host from the remote and the project from the checkout", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const checkout = yield* fs.realPath(
        yield* fs.makeTempDirectoryScoped({ prefix: "forge-bind-checkout-" }),
      );
      const processes = yield* ProcessRunner.ProcessRunner;
      const git = (args: ReadonlyArray<string>) =>
        processes.run({
          command: "git",
          args: ["-C", checkout, ...args],
          env: { GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null" },
        });
      yield* git(["init", "--quiet"]);
      yield* git(["remote", "add", "origin", "git@ghe.example.com:team/repo.git"]);
      const nested = path.join(checkout, "src");
      yield* fs.makeDirectory(nested);

      const layer = Layer.fresh(ForgeProfiles.layerWithAccess(() => Effect.succeed(true))).pipe(
        Layer.provideMerge(ServerConfig.layerTest(process.cwd(), { prefix: "forge-bind-test" })),
        Layer.provideMerge(
          ServerSettingsService.layerTest({
            forgeHostAccounts: { "ghe.example.com": HOST_DEFAULT },
            pausedForgeHosts: { "gitlab.team.example": true },
            useOwnForgeLogin: true,
            projectSettingsOverrides: {
              [PROJECT]: {
                forgeHostAccounts: {
                  "ghe.example.com": PROJECT_ACCOUNT,
                  "gitlab.com": PROJECT_ACCOUNT,
                },
              },
            },
          }),
        ),
        // The checkout itself is the project's root; the run works in a directory below it.
        Layer.provideMerge(
          Layer.succeed(ForgeProfiles.ForgeProjectLookup, {
            find: (roots) => Effect.succeed(roots.includes(checkout) ? PROJECT : undefined),
          }),
        ),
      );
      yield* Effect.gen(function* () {
        const { stateDir } = yield* ServerConfig.ServerConfig;
        yield* ForgeProfiles.writeGhProfile(
          ForgeProfiles.forgeProfile(path, stateDir, PROJECT_ACCOUNT),
          { host: "ghe.example.com", login: "work" },
          { kind: "access", accessToken: "gho_work" },
        );
        const binding = yield* (yield* ForgeProfiles.ForgeProfiles).bind("gh", { cwd: nested });
        assert.strictEqual(binding.host, "ghe.example.com");
        assert.strictEqual(binding.kind === "account" ? binding.accountId : null, PROJECT_ACCOUNT);
        yield* git(["remote", "set-url", "origin", "git@gitlab.com:me/repo.git"]);
        yield* git(["remote", "add", "upstream", "git@gitlab.team.example:team/repo.git"]);
        const glab = yield* (yield* ForgeProfiles.ForgeProfiles)
          .bind("glab", { cwd: nested, checkoutRemote: true })
          .pipe(
            Effect.provideService(checkoutProfile, {
              kind: "gitlab",
              host: "gitlab.com",
              projectId: PROJECT,
              id: undefined,
            }),
          );
        assert.strictEqual(glab.host, "gitlab.team.example");
        assert.isTrue(glab.kind === "none" && glab.blocked);

        yield* ForgeProfiles.writeGlabProfile(
          ForgeProfiles.forgeProfile(path, stateDir, PROJECT_ACCOUNT),
          { host: "gitlab.com", login: "work" },
          { kind: "access", accessToken: "fixture" },
        );
        const profiles = yield* ForgeProfiles.ForgeProfiles;
        const alternate = profiles.bind("glab", { cwd: nested, checkoutRemote: true });
        const service = yield* ServerSettingsService;
        for (const url of [
          "ssh://git@altssh.gitlab.com:443/group/repo.git",
          "https://gitlab.com:443/group/repo.git",
        ]) {
          yield* git(["remote", "set-url", "upstream", url]);
          yield* service.updateSettings({ pausedForgeHosts: { "gitlab.com": false } });
          const assigned = yield* alternate;
          assert.equal(assigned.host, "gitlab.com");
          assert.equal(assigned.kind === "account" ? assigned.accountId : null, PROJECT_ACCOUNT);
          yield* (yield* ServerSettingsService).updateSettings({
            pausedForgeHosts: { "gitlab.com": true },
          });
          const paused = yield* alternate;
          assert.isTrue(paused.kind === "none" && paused.blocked);
        }
        yield* service.updateSettings({
          pausedForgeHosts: { "gitlab.com": false },
          setProjectForgeAccount: {
            projectId: PROJECT,
            host: "gitlab.com",
            accountId: HOST_DEFAULT,
          },
        });
        const unavailable = yield* alternate;
        assert.isTrue(unavailable.kind === "none" && unavailable.blocked);
      }).pipe(Effect.provide(layer));
    }).pipe(
      Effect.scoped,
      Effect.provide(ProcessRunner.layer.pipe(Layer.provideMerge(NodeServices.layer))),
    ),
  );
});
