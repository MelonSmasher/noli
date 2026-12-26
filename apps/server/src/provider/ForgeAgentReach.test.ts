import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { AccountId, type AccountRecord } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import type { ManagedCliTool } from "@noli/source-control-core/server/ManagedCli";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";
import { parse as parseYaml } from "yaml";

import * as AccountStore from "../accounts/AccountStore.ts";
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

  it("keeps machine CLI resolution when only Origin supplies a Git helper", () => {
    const env = forgeAgentEnvironment(HOST_ENVIRONMENT, {
      binDirectory: BIN,
      configDirectories: {},
      gitConfig: [["credential.https://origin.cursor.com.helper", "!profile-helper"]],
    });
    assert.strictEqual(env.PATH, HOST_ENVIRONMENT.PATH);
    assert.strictEqual(env.GH_TOKEN, HOST_ENVIRONMENT.GH_TOKEN);
    assert.strictEqual(env.GIT_CONFIG_VALUE_1, "!profile-helper");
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

describe("forgeAgentEnvironment on Windows", () => {
  const STATE = "C:\\Users\\me\\.noli\\userdata";
  const bin = `${STATE}\\forge-bin`;
  const client = (tool: ManagedCliTool) => `C:\\Users\\me\\.noli\\managed\\${tool}\\current\\bin`;
  const machinePath = "C:\\Windows\\System32;C:\\Program Files\\GitHub CLI";
  const environment = (input: {
    readonly account?: ManagedCliTool;
    readonly blocked?: ManagedCliTool;
    readonly guarded?: ManagedCliTool;
  }) => {
    const bound = input.account ?? input.blocked;
    return forgeAgentEnvironment(
      {
        // Windows names it `Path`; an outer session's own entries are not listed twice.
        Path: `${client("gh").toLowerCase()};${bin}\\gh;${machinePath}`,
        ...(input.guarded
          ? { [`NOLI_${input.guarded.toUpperCase()}_DENIED_HOSTS`]: "x.test" }
          : {}),
      },
      {
        binDirectory: bin,
        configDirectories: bound === undefined ? {} : { [bound]: "C:\\profile" },
        guardMachineClients: input.guarded !== undefined,
        gitConfig: [["credential.https://x.test.helper", ""]],
        windows: {
          accountTools: input.account === undefined ? [] : [input.account],
          clientDirectories: { gh: client("gh"), glab: client("glab") },
          shimDirectories: { gh: `${bin}\\gh`, glab: `${bin}\\glab` },
        },
      },
    );
  };

  it("runs an account's client itself, so no `.cmd` cuts its arguments", () => {
    const env = environment({ account: "gh" });
    assert.strictEqual(
      env.Path,
      [client("gh"), `${bin}\\gh`, machinePath, client("glab")].join(";"),
    );
    assert.isUndefined(env.PATH);
    assert.strictEqual(env.GH_PROMPT_DISABLED, "1");
    assert.strictEqual(env.NOLI_GLAB_MACHINE_PATH, machinePath);
  });

  it("puts only a blocked or guarded client's shim ahead of the machine's clients", () => {
    assert.strictEqual(
      environment({ blocked: "glab" }).Path,
      [`${bin}\\glab`, machinePath, client("gh")].join(";"),
    );
    const guarded = environment({ guarded: "gh" });
    assert.strictEqual(guarded.Path, [`${bin}\\gh`, machinePath, client("glab")].join(";"));
    assert.strictEqual(guarded.NOLI_GH_MACHINE_PATH, machinePath);
    assert.isUndefined(guarded.GH_PROMPT_DISABLED);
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

const GITLAB_ACCOUNT = AccountId.make("4c5d6e7f-8091-4a2b-8c3d-4e5f60718293");

const GITLAB_RECORD: ForgeCredentialRecord = {
  kind: "gitlab",
  format: "gitlab-device",
  account: { host: "gitlab.com", login: "tanuki", method: "device" },
  data: {
    accessToken: "glo-access-1",
    expiresAt: "2026-12-12T12:00:00Z",
    refreshToken: "glrt-refresh-1",
  },
  obtainedAt: "2026-12-12T10:00:00Z",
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

/** The account changes the reach follows; none by default. */
const layerAccounts = (changes: Stream.Stream<ReadonlyArray<AccountRecord>>) =>
  Layer.succeed(
    AccountStore.AccountStore,
    AccountStore.AccountStore.of({
      list: Effect.succeed([]),
      changes,
      add: () => Effect.die("unused"),
      update: () => Effect.die("unused"),
      remove: () => Effect.die("unused"),
      reportSignIn: () => Effect.die("unused"),
      noteCredentialReplaced: () => Effect.die("unused"),
      apiKey: () => Effect.die("unused"),
    }),
  );

/** `bound` is the account `tool`'s default host is bound to for every checkout, if any. */
const layerReach = (
  bound: AccountId | null,
  options: {
    readonly blocked?: boolean;
    readonly secondaryBlocked?: boolean;
    readonly secondaryAssigned?: boolean;
    readonly noPrimaryLogin?: boolean;
    readonly customHost?: string;
    readonly tool?: ManagedCliTool;
    readonly changes?: Stream.Stream<ReadonlyArray<AccountRecord>>;
  } = {},
) => {
  const boundTool = options.tool ?? "gh";
  const boundHost = options.customHost ?? ForgeProfiles.DEFAULT_FORGE_HOSTS[boundTool];
  return ForgeAgentReach.layer.pipe(
    Layer.provide(
      Layer.effect(
        ForgeProfiles.ForgeProfiles,
        Effect.gen(function* () {
          const path = yield* Path.Path;
          const { stateDir } = yield* ServerConfig.ServerConfig;
          return ForgeProfiles.ForgeProfiles.of({
            bind: (tool) =>
              Effect.succeed(
                options.blocked && tool === boundTool
                  ? {
                      kind: "none",
                      host: boundHost,
                      blocked: true,
                      profile: ForgeProfiles.forgeNoLoginProfile(path, stateDir),
                    }
                  : bound !== null && !options.secondaryAssigned && tool === boundTool
                    ? {
                        kind: "account",
                        host: boundHost,
                        accountId: bound,
                        profile: ForgeProfiles.forgeProfile(path, stateDir, bound),
                        ownLogin: true,
                      }
                    : options.noPrimaryLogin && tool === boundTool
                      ? {
                          kind: "none",
                          host: ForgeProfiles.DEFAULT_FORGE_HOSTS[tool],
                          profile: ForgeProfiles.forgeNoLoginProfile(path, stateDir),
                        }
                      : { kind: "own", host: tool === "gh" ? "github.com" : "gitlab.com" },
              ),
            boundHosts: () =>
              Effect.succeed(
                options.blocked || options.secondaryBlocked
                  ? [
                      {
                        host: boundHost,
                        tool: null,
                        blockedTool: boundTool,
                        accountId: null,
                        profile: ForgeProfiles.forgeNoLoginProfile(path, stateDir),
                      },
                    ]
                  : bound === null
                    ? []
                    : [
                        {
                          host: boundHost,
                          tool: boundTool,
                          accountId: bound,
                          profile: ForgeProfiles.forgeProfile(path, stateDir, bound),
                        },
                      ],
              ),
          });
        }),
      ),
    ),
    Layer.provide(
      Layer.merge(layerManagedToolsTest(), layerAccounts(options.changes ?? Stream.empty)),
    ),
    Layer.provideMerge(
      Layer.mergeAll(
        ServerConfig.layerTest(process.cwd(), { prefix: "forge-agent-reach-test" }),
        layerVault,
        Layer.succeed(HostProcess.Platform, "linux"),
      ),
    ),
    Layer.provideMerge(NodeServices.layer),
  );
};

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
      assert.strictEqual(env.NOLI_GLAB_MACHINE_PATH, HOST_ENVIRONMENT.PATH);
      assert.isUndefined(env.NOLI_GH_MACHINE_PATH);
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

  it.effect.each(["none", "own"])(
    "guards a managed secondary GitLab host with primary binding %s",
    (primary) =>
      Effect.gen(function* () {
        yield* saveForgeCredential(GITLAB_ACCOUNT, {
          ...GITLAB_RECORD,
          account: { ...GITLAB_RECORD.account, host: "gitlab.example.test" },
        });
        const reach = yield* ForgeAgentReach.ForgeAgentReach;
        const env = yield* reach.environment("/work/repo", HOST_ENVIRONMENT);
        assert.strictEqual(env.NOLI_GLAB_DEFAULT_HOST, "gitlab.com");
        assert.strictEqual(env.NOLI_GLAB_DENIED_HOSTS, "gitlab.example.test");
        assert.strictEqual(env.GITLAB_TOKEN, HOST_ENVIRONMENT.GITLAB_TOKEN);
        assert.include(env.PATH, "/forge-bin:");
        assert.include(env.GIT_CONFIG_VALUE_2, "NOLI_GLAB_DENIED_HOSTS");
        assert.include(env.GIT_CONFIG_VALUE_2, GITLAB_ACCOUNT + "/agent/glab");
      }).pipe(
        Effect.provide(
          layerReach(GITLAB_ACCOUNT, {
            secondaryAssigned: true,
            noPrimaryLogin: primary === "none",
            tool: "glab",
            customHost: "gitlab.example.test",
          }),
        ),
      ),
  );

  it.effect("pausing a self-hosted GitLab host leaves GitHub machine credentials alone", () =>
    Effect.gen(function* () {
      const reach = yield* ForgeAgentReach.ForgeAgentReach;
      const env = yield* reach.environment("/work/repo", HOST_ENVIRONMENT);
      assert.include(env.PATH, "/forge-bin:");
      assert.strictEqual(env.GH_TOKEN, HOST_ENVIRONMENT.GH_TOKEN);
      assert.strictEqual(env.GITLAB_TOKEN, HOST_ENVIRONMENT.GITLAB_TOKEN);
      assert.strictEqual(env.NOLI_GLAB_DENIED_HOSTS, "gitlab.example.test");
      assert.strictEqual(env.GH_CONFIG_DIR, HOST_ENVIRONMENT.GH_CONFIG_DIR);
    }).pipe(
      Effect.provide(
        layerReach(null, {
          secondaryBlocked: true,
          tool: "glab",
          customHost: "gitlab.example.test",
        }),
      ),
    ),
  );
  it.effect("allows github.com while an enterprise host is paused", () =>
    Effect.gen(function* () {
      const reach = yield* ForgeAgentReach.ForgeAgentReach;
      const env = yield* reach.environment("/work/repo", HOST_ENVIRONMENT);
      assert.equal(env.NOLI_GH_DEFAULT_HOST, "github.com");
      assert.equal(env.NOLI_GH_DENIED_HOSTS, "company.example.test");
      assert.equal(env.GH_TOKEN, HOST_ENVIRONMENT.GH_TOKEN);
      assert.equal(env.GH_CONFIG_DIR, HOST_ENVIRONMENT.GH_CONFIG_DIR);
      assert.equal(env.GIT_CONFIG_KEY_1, "credential.https://company.example.test.helper");
      assert.equal(env.GIT_CONFIG_VALUE_1, "");
    }).pipe(
      Effect.provide(
        layerReach(null, { secondaryBlocked: true, customHost: "company.example.test" }),
      ),
    ),
  );
  it.effect("isolates a blocked secondary GitHub host in a different checkout", () =>
    Effect.gen(function* () {
      const reach = yield* ForgeAgentReach.ForgeAgentReach;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const env = yield* reach.environment("/another/repo", HOST_ENVIRONMENT);
      assert.isUndefined(env.GH_TOKEN);
      assert.isUndefined(env.GITHUB_TOKEN);
      assert.strictEqual(env.GH_CONFIG_DIR, ForgeProfiles.forgeNoLoginProfile(path, stateDir).gh);
    }).pipe(Effect.provide(layerReach(null, { secondaryBlocked: true }))),
  );
  it.effect("a blocked host clears the inherited helper and isolates its CLI", () =>
    Effect.gen(function* () {
      const reach = yield* ForgeAgentReach.ForgeAgentReach;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const env = yield* reach.environment("/work/repo", HOST_ENVIRONMENT);
      assert.isUndefined(env.GH_TOKEN);
      assert.isUndefined(env.GITHUB_TOKEN);
      assert.isUndefined(env.GH_ENTERPRISE_TOKEN);
      assert.strictEqual(env.GH_CONFIG_DIR, ForgeProfiles.forgeNoLoginProfile(path, stateDir).gh);
      assert.strictEqual(env.GIT_CONFIG_KEY_1, "credential.https://github.com.helper");
      assert.strictEqual(env.GIT_CONFIG_VALUE_1, "");
      assert.strictEqual(env.GIT_CONFIG_COUNT, "2");
    }).pipe(Effect.provide(layerReach(null, { blocked: true }))),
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

  it.effect("rewrites a running session's profile when the account's credential is renewed", () => {
    const listed = (credentialGeneration: number): ReadonlyArray<AccountRecord> => [
      {
        id: GITLAB_ACCOUNT,
        kind: "gitlab",
        label: "GitLab",
        identity: { host: "gitlab.com", login: "tanuki" },
        state: "ready",
        scope: "this_machine",
        enabled: true,
        order: 0,
        weight: 1,
        credentialGeneration,
      },
    ];
    const renewed = Deferred.makeUnsafe<void>();
    const followed = Deferred.makeUnsafe<void>();
    // The refresher's rotation raises the generation; the reach handles one list at a time, so
    // the stream reaching its end means the renewed list was followed.
    const changes = Stream.make(listed(1)).pipe(
      Stream.concat(Stream.fromEffect(Deferred.await(renewed).pipe(Effect.as(listed(2))))),
      Stream.concat(Stream.fromEffectDrain(Deferred.succeed(followed, undefined))),
    );
    return Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      yield* saveForgeCredential(GITLAB_ACCOUNT, GITLAB_RECORD);
      const reach = yield* ForgeAgentReach.ForgeAgentReach;
      const agent = ForgeProfiles.forgeAgentProfile(path, stateDir, GITLAB_ACCOUNT);
      const env = yield* reach.environment("/work/repo", HOST_ENVIRONMENT);
      assert.strictEqual(env.GLAB_CONFIG_DIR, agent.glab);
      const sessionHost = Effect.map(
        fs.readFileString(path.join(agent.glab, "config.yml")),
        (contents) => parseYaml(contents).hosts["gitlab.com"],
      );
      assert.strictEqual((yield* sessionHost).token, "glo-access-1");

      yield* saveForgeCredential(GITLAB_ACCOUNT, {
        ...GITLAB_RECORD,
        data: {
          accessToken: "glo-access-2",
          expiresAt: "2026-12-12T14:00:00Z",
          refreshToken: "glrt-refresh-2",
        },
      });
      yield* Deferred.succeed(renewed, undefined);
      yield* Deferred.await(followed);

      // The session keeps its profile directory; the file in it now holds the new access token.
      const host = yield* sessionHost;
      assert.strictEqual(host.token, "glo-access-2");
      assert.isUndefined(host.oauth2_refresh_token);
      const contents = yield* fs.readFileString(path.join(agent.glab, "config.yml"));
      assert.notInclude(contents, "glrt-refresh");
    }).pipe(Effect.provide(layerReach(GITLAB_ACCOUNT, { tool: "glab", changes })));
  });
});
