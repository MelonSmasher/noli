import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { AccountId } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import { parse as parseYaml } from "yaml";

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
