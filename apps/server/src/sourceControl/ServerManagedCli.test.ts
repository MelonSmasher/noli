import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import { AccountId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as ManagedCli from "@noli/source-control-core/server/ManagedCli";
import type * as SourceControlHost from "@noli/source-control-core/server/SourceControlHost";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Redacted from "effect/Redacted";
import { ChildProcessSpawner } from "effect/process";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerConfig from "../config.ts";
import { type ForgeCredentialRecord, saveForgeCredential } from "../forge/ForgeCredential.ts";
import * as ForgeProfiles from "../forge/ForgeProfiles.ts";
import { layerManagedToolsTest } from "../managedTools/managedExecutable.testkit.ts";
import * as ServerManagedCli from "./ServerManagedCli.ts";

const ACCOUNT = AccountId.make("2b7e1c4d-5a6f-4e8b-9c0d-1e2f3a4b5c6d");

const VAULT_RECORD: ForgeCredentialRecord = {
  kind: "github",
  format: "github-device",
  account: { host: "github.com", login: "octo", method: "device" },
  data: { accessToken: "gho_bound" },
  obtainedAt: "2026-12-12T00:00:00.000Z",
};

/** The server's managed CLI over one fixed binding, with `vault` in the account's vault entry. */
const withCli = <A, E>(
  binding: (path: Path.Path, input: ForgeProfiles.ForgeBindInput) => ForgeProfiles.ForgeBinding,
  use: (cli: ManagedCli.ManagedCli["Service"]) => Effect.Effect<A, E>,
  vault: ForgeCredentialRecord | null = null,
) =>
  Effect.gen(function* () {
    const path = yield* Path.Path;
    if (vault !== null) yield* saveForgeCredential(ACCOUNT, vault);
    const cli = yield* ServerManagedCli.make.pipe(
      Effect.provideService(ForgeProfiles.ForgeProfiles, {
        bind: (_, input) => Effect.succeed(binding(path, input)),
        boundHosts: () => Effect.succeed([]),
      }),
    );
    return yield* use(cli);
  }).pipe(
    Effect.provide(
      Layer.mergeAll(
        layerManagedToolsTest(),
        ServerSecretStore.layer.pipe(
          Layer.provide(ServerConfig.layerTest(process.cwd(), { prefix: "server-managed-cli" })),
        ),
      ).pipe(Layer.provideMerge(Layer.merge(NodeServices.layer, NodeCrypto.layer))),
    ),
    Effect.provideService(HostProcess.Platform, "linux"),
    Effect.provideService(HostProcess.Environment, {
      PATH: "/usr/bin:/bin",
      HOME: "/home/owner",
      GH_TOKEN: "server-token",
      DBUS_SESSION_BUS_ADDRESS: "unix:path=/run/user/1000/bus",
    }),
  );

const spawned = (binding: (path: Path.Path) => ForgeProfiles.ForgeBinding) =>
  withCli(binding, (cli) =>
    Effect.gen(function* () {
      const runs: Array<SourceControlHost.SourceControlProcessInput> = [];
      const process = ManagedCli.managedProcess(cli, "gh", {
        run: (input) =>
          Effect.sync(() => {
            runs.push(input);
            return {
              exitCode: ChildProcessSpawner.ExitCode(0),
              stdout: "",
              stderr: "",
              stdoutTruncated: false,
              stderrTruncated: false,
            };
          }),
      });
      yield* process.run({
        operation: "test",
        command: "gh",
        args: ["api", "user"],
        cwd: "/repo",
        env: { GH_DEBUG: "" },
      });
      return runs[0]!;
    }),
  );

const accountBinding =
  (ownLogin: boolean) =>
  (path: Path.Path): ForgeProfiles.ForgeBinding => ({
    kind: "account",
    host: "github.com",
    accountId: ACCOUNT,
    profile: ForgeProfiles.forgeProfile(path, "/state", ACCOUNT),
    ownLogin,
  });

it.effect(
  "runs on this machine's own login, as before, when that is allowed and none is bound",
  () =>
    Effect.gen(function* () {
      const run = yield* spawned(() => ({ kind: "own", host: "github.com" }));
      assert.strictEqual(run.command, "/managed/gh/current/gh");
      // Only the client switches are added: the server's home, bus and token reach gh as before.
      assert.deepStrictEqual(run.env, {
        GH_NO_UPDATE_NOTIFIER: "1",
        GH_NO_EXTENSION_UPDATE_NOTIFIER: "1",
        GH_TELEMETRY: "0",
        GH_PROMPT_DISABLED: "1",
        GH_DEBUG: "",
      });
    }),
);

it.effect("runs in the bound account's profile", () =>
  Effect.gen(function* () {
    const path = yield* Path.Path;
    const profile = ForgeProfiles.forgeProfile(path, "/state", ACCOUNT);
    const run = yield* spawned(accountBinding(false));
    const env = run.env ?? {};
    assert.strictEqual(run.command, "/managed/gh/current/gh");
    assert.strictEqual(env.GH_CONFIG_DIR, profile.gh);
    assert.strictEqual(env.HOME, profile.home);
    assert.strictEqual(
      env.DBUS_SESSION_BUS_ADDRESS,
      `unix:path=${path.join(profile.runtime, "dead-bus")}`,
    );
    assert.isTrue("GH_TOKEN" in env && env.GH_TOKEN === undefined);
    assert.strictEqual(env.PATH, "/usr/bin:/bin");
    assert.strictEqual(env.GH_DEBUG, "");
  }).pipe(Effect.provide(NodeServices.layer)),
);

it.effect("runs with no login when none is bound and this machine's own login is off", () =>
  Effect.gen(function* () {
    const path = yield* Path.Path;
    const noLogin = ForgeProfiles.forgeNoLoginProfile(path, "/state");
    const run = yield* spawned(() => ({ kind: "none", host: "github.com", profile: noLogin }));
    const env = run.env ?? {};
    assert.strictEqual(env.GH_CONFIG_DIR, noLogin.gh);
    assert.strictEqual(env.HOME, noLogin.home);
    // Neither the server's token nor its keyring reaches the run.
    assert.isTrue("GH_TOKEN" in env && env.GH_TOKEN === undefined);
    assert.notStrictEqual(env.DBUS_SESSION_BUS_ADDRESS, "unix:path=/run/user/1000/bus");
  }).pipe(Effect.provide(NodeServices.layer)),
);

it.effect("hands over the bound account's token from the vault", () =>
  Effect.gen(function* () {
    const login = yield* withCli(
      accountBinding(false),
      (cli) => cli.login("gh", "github.com"),
      VAULT_RECORD,
    );
    assert.strictEqual(login.kind, "account");
    assert.strictEqual(login.kind === "account" ? login.login : null, "octo");
    assert.strictEqual(login.kind === "account" ? Redacted.value(login.token) : null, "gho_bound");
  }).pipe(Effect.provide(NodeServices.layer)),
);

it.effect.each([true, false])(
  "keeps the named GitLab authority in the final CLI environment (managed: %s)",
  (managed) =>
    withCli(
      (path, input) => {
        assert.equal(input.host, "gitlab.example.test:8443");
        return managed
          ? { ...accountBinding(false)(path), host: input.host! }
          : { kind: "own", host: input.host! };
      },
      (cli) =>
        Effect.gen(function* () {
          const host = "gitlab.example.test:8443";
          const env = yield* cli.environment("glab", {
            command: "glab",
            cwd: "/repo",
            operation: "GitLabCli.execute",
            gitlabTarget: "host",
            args: ["api", "projects/group%2Fproject"],
            env: { GITLAB_HOST: host, GITLAB_TOKEN: "fixture" },
          });
          assert.equal(env.GITLAB_HOST, host);
          assert.equal(env.GITLAB_TOKEN, managed ? undefined : "fixture");
          assert.equal(Boolean(env.GLAB_CONFIG_DIR), managed);
        }),
    ),
);

it.effect("reports a paused GitLab host before spawning glab", () =>
  withCli(
    (path) => ({
      kind: "none",
      host: "gitlab.com",
      blocked: true,
      profile: ForgeProfiles.forgeNoLoginProfile(path, "/state"),
    }),
    (cli) =>
      Effect.gen(function* () {
        const error = yield* Effect.flip(
          cli.environment("glab", {
            cwd: "/repo",
            command: "glab",
            args: ["mr", "list"],
            operation: "list",
          }),
        );
        const probe = yield* cli.environment("glab", {
          cwd: "/repo",
          command: "glab",
          args: ["--version"],
          operation: "source-control.discovery.probe",
        });
        assert.isDefined(probe.GLAB_CONFIG_DIR);
        assert.strictEqual(error.detail, ManagedCli.blockedHostDetail);
        assert.strictEqual(error.failureKind, "authentication");
      }),
  ).pipe(Effect.provide(NodeServices.layer)),
);
it.effect("never returns a managed profile for a machine token lookup", () =>
  withCli(accountBinding(true), (cli) =>
    Effect.gen(function* () {
      const error = yield* Effect.flip(
        cli.environment("gh", {
          cwd: "/startup-project",
          command: "gh",
          machineLoginHost: "github.com",
          operation: "GitHubCredentials.get",
          args: ["auth", "token", "--hostname", "github.com"],
        }),
      );
      assert.strictEqual(error.failureKind, "authentication");
    }),
  ).pipe(Effect.provide(NodeServices.layer)),
);

it.effect("blocks fallback when the vault holds nothing for an explicit account", () =>
  Effect.gen(function* () {
    const login = (ownLogin: boolean) =>
      withCli(accountBinding(ownLogin), (cli) => cli.login("gh", "github.com"));
    assert.deepStrictEqual(yield* login(true), { kind: "blocked" });
    assert.deepStrictEqual(yield* login(false), { kind: "blocked" });
  }).pipe(Effect.provide(NodeServices.layer)),
);
