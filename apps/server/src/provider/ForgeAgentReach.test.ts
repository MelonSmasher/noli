import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { AccountId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerConfig from "../config.ts";
import { type ForgeCredentialRecord, saveForgeCredential } from "../forge/ForgeCredential.ts";
import * as ForgeProfiles from "../forge/ForgeProfiles.ts";
import { layerManagedToolsTest } from "../managedTools/managedExecutable.testkit.ts";
import * as ForgeAgentReach from "./ForgeAgentReach.ts";
import { forgeAgentEnvironment } from "./ForgeAgentReach.ts";

const BIN = "/state/forge-bin";
const PROFILE = "/state/forge-clients/acct/agent";

const HOST_ENVIRONMENT: NodeJS.ProcessEnv = {
  PATH: "/usr/local/bin:/usr/bin:/bin",
  HOME: "/home/owner",
  DBUS_SESSION_BUS_ADDRESS: "unix:path=/run/user/1000/bus",
  GH_CONFIG_DIR: "/home/owner/.config/gh",
  GLAB_CONFIG_DIR: "/home/owner/.config/glab-cli",
  GH_TOKEN: "owner-gh-token",
  GITHUB_TOKEN: "owner-github-token",
  GH_ENTERPRISE_TOKEN: "owner-enterprise-token",
  GITLAB_TOKEN: "owner-gitlab-token",
  GL_TOKEN: "owner-gl-token",
  GIT_CONFIG_COUNT: "1",
  GIT_CONFIG_KEY_0: "core.editor",
  GIT_CONFIG_VALUE_0: "vi",
};

const HELPER = `!'${BIN}/gh' auth git-credential`;

describe("forgeAgentEnvironment", () => {
  it("puts the shims first, the bound profile, the helper, and no forge tokens", () => {
    const env = forgeAgentEnvironment(HOST_ENVIRONMENT, {
      binDirectory: BIN,
      configDirectories: { gh: `${PROFILE}/gh` },
      gitConfig: [
        ["credential.https://github.com.helper", ""],
        ["credential.https://github.com.helper", HELPER],
      ],
    });
    assert.strictEqual(env.PATH, `${BIN}:/usr/local/bin:/usr/bin:/bin`);
    assert.strictEqual(env.GH_CONFIG_DIR, `${PROFILE}/gh`);
    for (const name of ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN"]) {
      assert.isFalse(Object.hasOwn(env, name), name);
    }
    // The host's own git config entries stay ahead of the helper's.
    assert.strictEqual(env.GIT_CONFIG_COUNT, "3");
    assert.strictEqual(env.GIT_CONFIG_KEY_0, "core.editor");
    assert.strictEqual(env.GIT_CONFIG_KEY_1, "credential.https://github.com.helper");
    assert.strictEqual(env.GIT_CONFIG_VALUE_1, "");
    assert.strictEqual(env.GIT_CONFIG_KEY_2, "credential.https://github.com.helper");
    assert.strictEqual(env.GIT_CONFIG_VALUE_2, HELPER);
    // Only the bound client changes: glab keeps the owner's login, and D-Bus is untouched.
    assert.strictEqual(env.GLAB_CONFIG_DIR, "/home/owner/.config/glab-cli");
    assert.strictEqual(env.GITLAB_TOKEN, "owner-gitlab-token");
    assert.strictEqual(env.GL_TOKEN, "owner-gl-token");
    assert.strictEqual(env.DBUS_SESSION_BUS_ADDRESS, "unix:path=/run/user/1000/bus");
  });

  it("drops glab's tokens when glab is bound, and lists the shims once", () => {
    const env = forgeAgentEnvironment(
      { ...HOST_ENVIRONMENT, PATH: `/usr/bin:${BIN}`, GIT_CONFIG_COUNT: undefined },
      {
        binDirectory: BIN,
        configDirectories: { gh: `${PROFILE}/gh`, glab: `${PROFILE}/glab` },
        gitConfig: [],
      },
    );
    assert.strictEqual(env.PATH, `${BIN}:/usr/bin`);
    assert.strictEqual(env.GLAB_CONFIG_DIR, `${PROFILE}/glab`);
    for (const name of ["GH_TOKEN", "GITHUB_TOKEN", "GITLAB_TOKEN", "GL_TOKEN"]) {
      assert.isFalse(Object.hasOwn(env, name), name);
    }
    assert.isUndefined(env.GIT_CONFIG_COUNT);
  });

  it("leaves the environment as it is when nothing is bound", () => {
    const env = forgeAgentEnvironment(HOST_ENVIRONMENT, {
      binDirectory: BIN,
      configDirectories: {},
      gitConfig: [],
    });
    assert.strictEqual(env, HOST_ENVIRONMENT);
  });
});

const ACCOUNT = AccountId.make("2b7e1c4d-5a6f-4e8b-9c0d-1e2f3a4b5c6d");
const UNSTORED_ACCOUNT = AccountId.make("7a1e2b3c-4d5e-4f60-8a9b-0c1d2e3f4a5b");

const RECORD: ForgeCredentialRecord = {
  kind: "github",
  format: "github-device",
  account: { host: "github.com", login: "octo", method: "device" },
  data: {
    accessToken: "agent-visible-access",
    expiresAt: "2099-01-01T00:00:00Z",
    refreshToken: "never-in-a-session",
  },
  obtainedAt: "2026-12-12T00:00:00Z",
};

const vault = new Map<string, Uint8Array>();
const layerVault = Layer.succeed(
  ServerSecretStore.ServerSecretStore,
  ServerSecretStore.ServerSecretStore.of({
    get: (name) => Effect.sync(() => Option.fromUndefinedOr(vault.get(name))),
    set: (name, value) => Effect.sync(() => void vault.set(name, value)),
    remove: (name) => Effect.sync(() => void vault.delete(name)),
    create: () => Effect.die("unused"),
    getOrCreateRandom: () => Effect.die("unused"),
  }),
);

/** `bound` is the account github.com is bound to for every checkout, if any. */
const layerReach = (bound: AccountId | null) =>
  ForgeAgentReach.layer.pipe(
    Layer.provide(
      Layer.effect(
        ForgeProfiles.ForgeProfiles,
        Effect.gen(function* () {
          const path = yield* Path.Path;
          const { stateDir } = yield* ServerConfig.ServerConfig;
          return ForgeProfiles.ForgeProfiles.of({
            bind: (tool) =>
              Effect.succeed(
                bound !== null && tool === "gh"
                  ? {
                      kind: "account",
                      host: "github.com",
                      accountId: bound,
                      profile: ForgeProfiles.forgeProfile(path, stateDir, bound),
                      ownLogin: true,
                    }
                  : { kind: "own", host: tool === "gh" ? "github.com" : "gitlab.com" },
              ),
            boundHosts: () =>
              Effect.succeed(
                bound === null
                  ? []
                  : [
                      {
                        host: "github.com",
                        tool: "gh",
                        accountId: bound,
                        profile: ForgeProfiles.forgeProfile(path, stateDir, bound),
                      },
                    ],
              ),
          });
        }),
      ),
    ),
    Layer.provide(layerManagedToolsTest()),
    Layer.provideMerge(
      Layer.mergeAll(
        ServerConfig.layerTest(process.cwd(), { prefix: "forge-agent-reach-test" }),
        layerVault,
        Layer.succeed(HostProcess.Platform, "linux"),
      ),
    ),
    Layer.provideMerge(NodeServices.layer),
  );

describe("ForgeAgentReach.layer", () => {
  it.effect("gives a bound session the shims, the access-only profile and the helper", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      yield* saveForgeCredential(ACCOUNT, RECORD);
      const reach = yield* ForgeAgentReach.ForgeAgentReach;
      const env = yield* reach.environment("/work/repo", HOST_ENVIRONMENT);

      const bin = path.join(stateDir, "forge-bin");
      const agent = ForgeProfiles.forgeAgentProfile(path, stateDir, ACCOUNT);
      assert.strictEqual(env.PATH, `${bin}:/usr/local/bin:/usr/bin:/bin`);
      assert.isTrue(yield* fs.exists(path.join(bin, "gh")));
      assert.strictEqual(env.GH_CONFIG_DIR, agent.gh);
      for (const name of ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN"]) {
        assert.isFalse(Object.hasOwn(env, name), name);
      }
      assert.strictEqual(env.GIT_CONFIG_COUNT, "3");
      assert.strictEqual(env.GIT_CONFIG_KEY_2, "credential.https://github.com.helper");
      assert.include(env.GIT_CONFIG_VALUE_2, `'${path.join(bin, "gh")}' auth git-credential`);
      assert.include(env.GIT_CONFIG_VALUE_2, agent.gh);

      // The session's profile holds the access token, never the refresh token.
      const hosts = yield* fs.readFileString(path.join(agent.gh, "hosts.yml"));
      assert.include(hosts, "agent-visible-access");
      assert.notInclude(hosts, "never-in-a-session");
    }).pipe(Effect.provide(layerReach(ACCOUNT))),
  );

  it.effect("leaves a bound client signed out when its account has no credential here", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const agent = ForgeProfiles.forgeAgentProfile(path, stateDir, UNSTORED_ACCOUNT);
      // A login left from before the credential went away.
      yield* fs.makeDirectory(agent.gh, { recursive: true });
      yield* fs.writeFileString(path.join(agent.gh, "hosts.yml"), "github.com: {}\n");
      const reach = yield* ForgeAgentReach.ForgeAgentReach;
      const env = yield* reach.environment("/work/repo", HOST_ENVIRONMENT);

      assert.isFalse(Object.hasOwn(env, "GH_TOKEN"));
      assert.strictEqual(env.GH_CONFIG_DIR, agent.gh);
      assert.isFalse(yield* fs.exists(path.join(agent.gh, "hosts.yml")));
    }).pipe(Effect.provide(layerReach(UNSTORED_ACCOUNT))),
  );

  it.effect("leaves a session with no bound account as it was, and writes nothing", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const reach = yield* ForgeAgentReach.ForgeAgentReach;
      assert.strictEqual(
        yield* reach.environment("/work/repo", HOST_ENVIRONMENT),
        HOST_ENVIRONMENT,
      );
      assert.isFalse(yield* fs.exists(path.join(stateDir, "forge-bin")));
    }).pipe(Effect.provide(layerReach(null))),
  );
});
