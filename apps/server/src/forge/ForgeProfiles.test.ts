import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { AccountId, ProjectId } from "@noli/contracts";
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
  });
});

describe("ForgeProfiles.bind", () => {
  const HOST_DEFAULT = AccountId.make("6c1d0e2f-3a4b-4c5d-8e6f-7a8b9c0d1e2f");
  const PROJECT_ACCOUNT = AccountId.make("0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d");
  const PROJECT = ProjectId.make("project-forge");

  /** A fresh binder over `settings`, in a checkout no project owns. */
  const binder = (settings: Parameters<typeof ServerSettingsService.layerTest>[0]) =>
    Layer.fresh(ForgeProfiles.layer).pipe(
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

  it.effect("with this machine's own login off, an unbound call gets the empty profile", () =>
    Effect.gen(function* () {
      const profiles = yield* ForgeProfiles.ForgeProfiles;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const noLogin = ForgeProfiles.forgeNoLoginProfile(path, stateDir);

      // Bound, but the account has not signed in on this machine.
      assert.deepStrictEqual(yield* profiles.bind("gh", { host: "github.com" }), {
        kind: "none",
        host: "github.com",
        profile: noLogin,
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

      const layer = Layer.fresh(ForgeProfiles.layer).pipe(
        Layer.provideMerge(ServerConfig.layerTest(process.cwd(), { prefix: "forge-bind-test" })),
        Layer.provideMerge(
          ServerSettingsService.layerTest({
            forgeHostAccounts: { "ghe.example.com": HOST_DEFAULT },
            projectSettingsOverrides: {
              [PROJECT]: { forgeHostAccounts: { "ghe.example.com": PROJECT_ACCOUNT } },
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
      }).pipe(Effect.provide(layer));
    }).pipe(
      Effect.scoped,
      Effect.provide(ProcessRunner.layer.pipe(Layer.provideMerge(NodeServices.layer))),
    ),
  );
});
