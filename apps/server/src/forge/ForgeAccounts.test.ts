import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { DEFAULT_SERVER_SETTINGS, AccountId, AccountSignInError, ProjectId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as ManagedCli from "@noli/source-control-core/server/ManagedCli";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as FetchHttpClient from "effect/http/FetchHttpClient";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Redacted from "effect/Redacted";
import * as Schema from "effect/Schema";
import { parse as parseYaml } from "yaml";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerConfig from "../config.ts";
import { ServerSettingsService } from "../serverSettings.ts";
import * as FleetAccounts from "../fleet/FleetAccounts.ts";
import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as FleetIdentity from "../fleet/FleetIdentity.ts";
import * as FleetJournal from "../fleet/FleetJournal.ts";
import * as FleetPolicy from "../fleet/FleetPolicy.ts";
import * as FleetSecrets from "../fleet/FleetSecrets.ts";
import * as FleetSecretSync from "../fleet/FleetSecretSync.ts";
import { forgeScopePatch } from "../sourceControl/profileEnvironment.ts";
import * as ForgeAccounts from "./ForgeAccounts.ts";
import { ForgeCredentialRecord } from "./ForgeCredential.ts";
import {
  type ForgeBinding,
  type ForgeBindInput,
  ForgeProfiles,
  forgeProfile,
  forgeSignInProfile,
} from "./ForgeProfiles.ts";

const vault = new Map<string, Uint8Array>();
const layerVault = Layer.succeed(
  ServerSecretStore.ServerSecretStore,
  ServerSecretStore.ServerSecretStore.of({
    get: (name) => Effect.sync(() => Option.fromUndefinedOr(vault.get(name))),
    set: (name, value) => Effect.sync(() => void vault.set(name, value)),
    remove: (name) => Effect.sync(() => void vault.delete(name)),
    create: () => Effect.die("unused"),
    getOrCreateRandom: (name, bytes) =>
      Effect.sync(() => {
        const value = vault.get(name) ?? new Uint8Array(bytes).fill(9);
        vault.set(name, value);
        return value;
      }),
  }),
);

// Each call is logged as `<subcommand>|<config dir>|<GH_TOKEN or GITLAB_TOKEN>|<HOME>`. A file
// named `deny` refuses the device sign-in; one named `refused` makes `auth status` report the
// stored token invalid. gh's device sign-in fails unless told to leave the clipboard alone.
const FAKE_GH = `#!/bin/sh
dir="$(dirname "$0")"
printf '%s|%s|%s|%s\\n' "$1 $2" "$GH_CONFIG_DIR" "\${GH_TOKEN-unset}" "$HOME" >> "$dir/calls.log"
host=github.com
prev=
for arg in "$@"; do [ "$prev" = "--hostname" ] && host="$arg"; prev="$arg"; done
case "$1 $2" in
"auth login")
  case " $* " in
  *" --with-token "*) read -r token ;;
  *)
    if [ -e "$dir/deny" ]; then echo "error: access_denied: the user denied the request" >&2; exit 1; fi
    case " $* " in *" --clipboard=false "*) ;; *) echo "error: wrote to the clipboard" >&2; exit 1 ;; esac
    echo "! First copy your one-time code: ABCD-1234" >&2
    echo "Open this URL to continue in your web browser: https://github.com/login/device" >&2
    token=gho_device_token ;;
  esac
  mkdir -p "$GH_CONFIG_DIR"
  printf '%s:\\n    git_protocol: https\\n    user: octo\\n    users:\\n        octo:\\n            oauth_token: %s\\n' "$host" "$token" > "$GH_CONFIG_DIR/hosts.yml" ;;
"api user") echo '{"login":"octo","id":1}' ;;
"auth status")
  if [ -e "$dir/refused" ]; then
    echo "$host" >&2
    echo "  X Failed to log in to $host account octo (default)" >&2
    echo "  - The token in $GH_CONFIG_DIR/hosts.yml is invalid." >&2
    exit 1
  fi ;;
*) exit 2 ;;
esac
`;

const FAKE_GLAB = `#!/bin/sh
dir="$(dirname "$0")"
printf '%s|%s|%s|%s\\n' "$1 $2" "$GLAB_CONFIG_DIR" "\${GITLAB_TOKEN-unset}" "$HOME" >> "$dir/calls.log"
host=gitlab.com
prev=
for arg in "$@"; do [ "$prev" = "--hostname" ] && host="$arg"; prev="$arg"; done
case "$1 $2" in
"auth login")
  oauth=
  case " $* " in
  *" --stdin "*) read -r token ;;
  *)
    echo "First copy your one-time code: WXYZ-5678" >&2
    echo "Then open https://$host/oauth/device in a browser." >&2
    token=glo_device_token
    oauth=1 ;;
  esac
  mkdir -p "$GLAB_CONFIG_DIR"
  {
    printf 'hosts:\\n    %s:\\n        token: %s\\n        user: tanuki\\n        api_host: %s\\n        api_protocol: https\\n' "$host" "$token" "$host"
    if [ -n "$oauth" ]; then
      printf '        is_oauth2: "true"\\n        oauth2_refresh_token: glrt_refresh\\n        oauth2_expiry_date: 2026-12-12T12:00:00Z\\n'
    fi
  } > "$GLAB_CONFIG_DIR/config.yml" ;;
"api user") echo '{"username":"tanuki","id":7}' ;;
"auth status") exit 0 ;;
*) exit 2 ;;
esac
`;

class FakeClients extends Context.Service<FakeClients, { readonly dir: string }>()(
  "noli/forge/ForgeAccounts.test/FakeClients",
) {}

const layerFakeClients = Layer.effect(
  FakeClients,
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const dir = yield* fs.makeTempDirectoryScoped({ prefix: "forge-fake-clients" });
    yield* fs.writeFileString(path.join(dir, "gh"), FAKE_GH, { mode: 0o755 });
    yield* fs.writeFileString(path.join(dir, "glab"), FAKE_GLAB, { mode: 0o755 });
    return FakeClients.of({ dir });
  }),
);

const layerManagedCli = Layer.effect(
  ManagedCli.ManagedCli,
  Effect.gen(function* () {
    const { dir } = yield* FakeClients;
    const path = yield* Path.Path;
    return ManagedCli.ManagedCli.of({
      resolve: (tool) => Effect.succeed(path.join(dir, tool)),
      environment: () => Effect.die("unused"),
      login: () => Effect.die("unused"),
      boundHosts: () => Effect.succeed([]),
    });
  }),
);

const layerFleetAccounts = FleetSecretSync.layer.pipe(
  Layer.provideMerge(FleetAccounts.layer),
  Layer.provideMerge(FleetPolicy.layer),
  Layer.provide(FleetSecrets.layer),
);

// What the binder answers, and what it was asked.
let binding: ForgeBinding = { kind: "own", host: "github.com" };
const bound: Array<{ readonly tool: string; readonly input: ForgeBindInput }> = [];
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- the real binder reads settings, projects and git remotes; this case is about naming the account it bound.
const layerProfiles = Layer.mock(ForgeProfiles)({
  bind: (tool, input) =>
    Effect.sync(() => {
      bound.push({ tool, input });
      return binding;
    }),
});

const layerUnderTest = ForgeAccounts.layer.pipe(
  Layer.provideMerge(AccountStore.layer.pipe(Layer.provide(FetchHttpClient.layer))),
  Layer.provideMerge(layerProfiles),
  Layer.provideMerge(layerFleetAccounts),
  Layer.provideMerge(layerManagedCli),
  Layer.provideMerge(layerFakeClients),
  Layer.provideMerge(
    Layer.mergeAll(
      ServerConfig.layerTest(process.cwd(), { prefix: "forge-accounts-test" }),
      layerVault,
      ServerSettingsService.layerTest(),
      FleetJournal.layer.pipe(
        Layer.provideMerge(FleetDatabase.layerMemory),
        Layer.provideMerge(FleetIdentity.layerFromSeed(new Uint8Array(32).fill(3))),
      ),
      Layer.succeed(HostProcess.Platform, "linux"),
      // The server's own credentials and config, which no sign-in may see.
      Layer.succeed(HostProcess.Environment, {
        PATH: process.env.PATH ?? "/usr/bin:/bin",
        HOME: "/home/owner",
        GH_TOKEN: "server-gh-token",
        GITLAB_TOKEN: "server-gitlab-token",
        GH_CONFIG_DIR: "/home/owner/.config/gh",
      }),
    ),
  ),
  Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
);

const decodeRecordJson = Schema.decodeSync(Schema.fromJsonString(ForgeCredentialRecord));

const decodeRecord = (bytes: Uint8Array | undefined) => {
  assert.isDefined(bytes);
  return decodeRecordJson(new TextDecoder().decode(bytes));
};

const calls = Effect.gen(function* () {
  const { dir } = yield* FakeClients;
  const text = yield* (yield* FileSystem.FileSystem)
    .readFileString((yield* Path.Path).join(dir, "calls.log"))
    .pipe(Effect.orElseSucceed(() => ""));
  return text
    .split("\n")
    .filter((line) => line.length > 0)
    .map((line) => {
      const [command, configDir, token, home] = line.split("|");
      return { command, configDir, token, home };
    });
});

const withFlag = <A, E, R>(name: string, effect: Effect.Effect<A, E, R>) =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const flag = (yield* Path.Path).join((yield* FakeClients).dir, name);
    yield* fs.writeFileString(flag, "");
    return yield* effect.pipe(
      Effect.ensuring(fs.remove(flag, { force: true }).pipe(Effect.ignore)),
    );
  });

const accountOf = (id: AccountId) =>
  Effect.flatMap(AccountStore.AccountStore, (store) =>
    Effect.map(store.list, (accounts) => accounts.find((account) => account.id === id)),
  );

it("copies local assignments without removing unavailable bindings on other machines", () => {
  const id = AccountId.make("2b7e1c4d-5a6f-4e8b-9c0d-1e2f3a4b5c6d");
  const project = ProjectId.make("project-1");
  const current = {
    ...DEFAULT_SERVER_SETTINGS,
    forgeHostAccounts: { "github.com": id },
    projectSettingsOverrides: { [project]: { forgeHostAccounts: { "github.com": id } } },
  };
  const local = { "github.com": id };
  assert.deepStrictEqual(forgeScopePatch(current, new Set([id])), {
    localForgeHostAccounts: local,
  });
  assert.isUndefined(
    forgeScopePatch({ ...DEFAULT_SERVER_SETTINGS, localForgeHostAccounts: local }, new Set()),
  );
  assert.isUndefined(forgeScopePatch(current, new Set()));
});

describe("parseDeviceSignInPrompt", () => {
  it("reads gh's and glab's one-time code and verification address", () => {
    assert.deepStrictEqual(
      ForgeAccounts.parseDeviceSignInPrompt(
        "! First copy your one-time code: ABCD-1234\nOpen this URL to continue in your web browser: https://github.com/login/device\n",
      ),
      { userCode: "ABCD-1234", verificationUri: "https://github.com/login/device" },
    );
    // gh on macOS copies the code to the clipboard by default and says so instead.
    assert.deepStrictEqual(
      ForgeAccounts.parseDeviceSignInPrompt(
        "\n! One-time code (XXXX-XXXX) copied to clipboard\nOpen this URL to continue in your web browser: https://github.com/login/device\n",
      ),
      { userCode: "XXXX-XXXX", verificationUri: "https://github.com/login/device" },
    );
    assert.deepStrictEqual(
      ForgeAccounts.parseDeviceSignInPrompt(
        "Opening https://gitlab.com/api/v4 ...\nFirst copy your one-time code: WXYZ-5678\nOpen https://gitlab.com/oauth/device.\n",
      ),
      { userCode: "WXYZ-5678", verificationUri: "https://gitlab.com/oauth/device" },
    );
    assert.isUndefined(ForgeAccounts.parseDeviceSignInPrompt("! First copy your one-time code: "));
  });
});

describe("forgeStatusReport", () => {
  const account = { login: "octo", host: "github.com" };
  it("follows what the forge says of the stored token, and nothing else", () => {
    assert.deepStrictEqual(
      ForgeAccounts.forgeStatusReport({ exitCode: 0, stdout: "", stderr: "" }, account),
      { status: "authenticated", login: "octo", host: "github.com" },
    );
    assert.deepStrictEqual(
      ForgeAccounts.forgeStatusReport(
        {
          exitCode: 1,
          stdout: "",
          stderr:
            "github.com\n  X Failed to log in to github.com account octo (default)\n  - The token in /state/hosts.yml is invalid.\n",
        },
        account,
      ),
      { status: "unauthenticated", detail: "The token in /state/hosts.yml is invalid." },
    );
    assert.deepStrictEqual(
      ForgeAccounts.forgeStatusReport(
        {
          exitCode: 1,
          stdout: "",
          stderr:
            "x gitlab.com: API call failed: GET https://gitlab.com/api/v4/user: 401 {message: 401 Unauthorized}\n",
        },
        { login: "tanuki", host: "gitlab.com" },
      ).status,
      "unauthenticated",
    );
    // An unreachable host says nothing about the token: the account keeps its state.
    assert.deepStrictEqual(
      ForgeAccounts.forgeStatusReport(
        {
          exitCode: 1,
          stdout: "",
          stderr: "  X Timeout trying to log in to github.com account octo (default)\n",
        },
        account,
      ),
      { status: "unknown" },
    );
  });
});

it.layer(layerUnderTest)("ForgeAccounts", (it) => {
  it.effect(
    "signs a GitHub account in with gh's device code, into the vault, in a scratch profile",
    () =>
      Effect.gen(function* () {
        const store = yield* AccountStore.AccountStore;
        const forge = yield* ForgeAccounts.ForgeAccounts;
        const path = yield* Path.Path;
        const fs = yield* FileSystem.FileSystem;
        const { stateDir } = yield* ServerConfig.ServerConfig;
        const added = yield* store.add({ kind: "github" });

        const prompt = yield* forge.startSignIn(added.id);
        assert.strictEqual(prompt.userCode, "ABCD-1234");
        assert.strictEqual(prompt.verificationUri, "https://github.com/login/device");
        const account = yield* forge.waitForSignIn(added.id);
        assert.strictEqual(account.state, "ready");
        assert.deepStrictEqual(account.identity, { host: "github.com", login: "octo" });
        assert.strictEqual(account.label, "octo");
        assert.strictEqual(account.credentialGeneration, 1);

        const record = decodeRecord(vault.get(`account:${added.id}:github`));
        assert.deepStrictEqual(
          { kind: record.kind, format: record.format, account: record.account, data: record.data },
          {
            kind: "github",
            format: "github-device",
            account: { host: "github.com", login: "octo", method: "device" },
            data: { accessToken: "gho_device_token" },
          },
        );

        const scratch = forgeSignInProfile(path, stateDir, added.id);
        const profile = forgeProfile(path, stateDir, added.id);
        assert.isFalse(yield* fs.exists(scratch.root));
        const hosts = parseYaml(yield* fs.readFileString(path.join(profile.gh, "hosts.yml")));
        assert.strictEqual(hosts["github.com"].users.octo.oauth_token, "gho_device_token");

        const runs = (yield* calls).filter(
          (call) => call.configDir === scratch.gh || call.configDir === profile.gh,
        );
        assert.deepStrictEqual(
          runs.map((call) => [call.command, call.configDir, call.token, call.home]),
          [
            ["auth login", scratch.gh, "unset", scratch.home],
            ["api user", scratch.gh, "unset", scratch.home],
            ["auth status", profile.gh, "unset", profile.home],
          ],
        );
      }),
  );

  it.effect(
    "signs gitlab.com in with glab --device, keeping the refresh token in the vault alone",
    () =>
      Effect.gen(function* () {
        const store = yield* AccountStore.AccountStore;
        const forge = yield* ForgeAccounts.ForgeAccounts;
        const path = yield* Path.Path;
        const fs = yield* FileSystem.FileSystem;
        const { stateDir } = yield* ServerConfig.ServerConfig;
        const added = yield* store.add({ kind: "gitlab" });

        const prompt = yield* forge.startSignIn(added.id);
        assert.deepStrictEqual(
          { userCode: prompt.userCode, verificationUri: prompt.verificationUri },
          { userCode: "WXYZ-5678", verificationUri: "https://gitlab.com/oauth/device" },
        );
        const account = yield* forge.waitForSignIn(added.id);
        assert.deepStrictEqual(account.identity, { host: "gitlab.com", login: "tanuki" });

        const record = decodeRecord(vault.get(`account:${added.id}:gitlab`));
        assert.strictEqual(record.format, "gitlab-device");
        assert.deepStrictEqual(record.data, {
          accessToken: "glo_device_token",
          expiresAt: "2026-12-12T12:00:00Z",
          refreshToken: "glrt_refresh",
        });
        const profile = forgeProfile(path, stateDir, added.id);
        const host = parseYaml(yield* fs.readFileString(path.join(profile.glab, "config.yml")))
          .hosts["gitlab.com"];
        assert.strictEqual(host.token, "glo_device_token");
        assert.strictEqual(host.is_oauth2, "true");
        // Only the refresher's private profile ever holds the refresh token.
        assert.isUndefined(host.oauth2_refresh_token);
        assert.isFalse(yield* fs.exists(forgeSignInProfile(path, stateDir, added.id).root));
      }),
  );

  it.effect("takes a pasted token for a self-managed GitLab, which has no device sign-in", () =>
    Effect.gen(function* () {
      const store = yield* AccountStore.AccountStore;
      const forge = yield* ForgeAccounts.ForgeAccounts;
      const path = yield* Path.Path;
      const fs = yield* FileSystem.FileSystem;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const added = yield* store.add({ kind: "gitlab", host: "gitlab.example.com" });

      const unsupported = yield* forge.startSignIn(added.id).pipe(Effect.flip);
      assert.strictEqual(unsupported.reason, "unsupported");

      const account = yield* forge.signInWithToken(added.id, Redacted.make("glpat-secret"));
      assert.strictEqual(account.state, "ready");
      assert.deepStrictEqual(account.identity, { host: "gitlab.example.com", login: "tanuki" });
      const record = decodeRecord(vault.get(`account:${added.id}:gitlab`));
      assert.strictEqual(record.format, "gitlab-token");
      assert.strictEqual(record.account.method, "token");
      assert.deepStrictEqual(record.data, { accessToken: "glpat-secret" });

      const profile = forgeProfile(path, stateDir, added.id);
      const host = parseYaml(yield* fs.readFileString(path.join(profile.glab, "config.yml"))).hosts[
        "gitlab.example.com"
      ];
      assert.strictEqual(host.token, "glpat-secret");
      assert.isUndefined(host.is_oauth2);
      assert.isFalse(yield* fs.exists(forgeSignInProfile(path, stateDir, added.id).root));
      // The token went to glab on stdin, never into accounts.json.
      const accountsFile = path.join(stateDir, "accounts.json");
      assert.notInclude(yield* fs.readFileString(accountsFile), "glpat-secret");
    }),
  );

  it.effect("leaves a refused sign-in waiting for one, with the reason", () =>
    Effect.gen(function* () {
      const store = yield* AccountStore.AccountStore;
      const forge = yield* ForgeAccounts.ForgeAccounts;
      const added = yield* store.add({ kind: "github" });

      const refused = yield* withFlag("deny", forge.startSignIn(added.id).pipe(Effect.flip));
      assert.instanceOf(refused, AccountSignInError);
      assert.strictEqual(refused.reason, "denied");
      assert.strictEqual((yield* forge.waitForSignIn(added.id).pipe(Effect.flip)).reason, "denied");
      const account = yield* accountOf(added.id);
      assert.strictEqual(account?.state, "needs_sign_in");
      assert.include(account?.stateDetail ?? "", "access_denied");
      assert.isFalse(vault.has(`account:${added.id}:github`));
    }),
  );

  it.effect(
    "asks for a sign-in when the forge refuses the stored token, and clears it once accepted",
    () =>
      Effect.gen(function* () {
        const store = yield* AccountStore.AccountStore;
        const forge = yield* ForgeAccounts.ForgeAccounts;
        const added = yield* store.add({ kind: "github" });
        yield* forge.signInWithToken(added.id, Redacted.make("ghp_pasted"));
        assert.strictEqual((yield* accountOf(added.id))?.state, "ready");

        yield* withFlag("refused", forge.check(added.id));
        const refused = yield* accountOf(added.id);
        assert.strictEqual(refused?.state, "needs_sign_in");
        assert.match(refused?.stateDetail ?? "", /^The token in .*hosts\.yml is invalid\.$/);

        yield* forge.check(added.id);
        const accepted = yield* accountOf(added.id);
        assert.strictEqual(accepted?.state, "ready");
        assert.isUndefined(accepted?.stateDetail);
        // A check reads the forge; it never replaces the credential.
        assert.strictEqual(accepted?.credentialGeneration, 1);
      }),
  );

  it.effect("names the account a write in a checkout acts as, from its binding", () =>
    Effect.gen(function* () {
      const store = yield* AccountStore.AccountStore;
      const forge = yield* ForgeAccounts.ForgeAccounts;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const added = yield* store.add({ kind: "github" });
      yield* forge.signInWithToken(added.id, Redacted.make("ghp_pasted"));

      yield* (yield* ServerSettingsService).updateSettings({
        sourceControlHosts: { github: { tokens: { "github.com": "fixture" } } },
      });
      binding = {
        kind: "account",
        host: "github.com",
        accountId: added.id,
        profile: forgeProfile(path, stateDir, added.id),
        ownLogin: false,
      };
      assert.deepStrictEqual(yield* forge.acting({ kind: "github", cwd: "/work/repo" }), {
        host: "github.com",
        source: "account",
        accountId: added.id,
        login: "octo",
      });
      assert.deepStrictEqual(bound.at(-1), { tool: "gh", input: { cwd: "/work/repo" } });

      const saved = { host: "github.com", source: "account", apiCredential: "saved" } as const;
      const acting = forge.acting({ kind: "github", cwd: "/work/repo" });
      binding = { kind: "own", host: "github.com" };
      assert.deepStrictEqual(yield* acting, saved);
      binding = {
        kind: "none",
        host: "github.com",
        profile: forgeProfile(path, stateDir, added.id),
      };
      assert.deepStrictEqual(yield* acting, saved);
      binding = { ...binding, blocked: true };
      assert.deepStrictEqual(yield* acting, {
        host: "github.com",
        source: "none",
        apiCredential: "blocked",
      });

      binding = { kind: "own", host: "gitlab.example.com" };
      assert.deepStrictEqual(yield* forge.acting({ kind: "gitlab", cwd: "/work/other" }), {
        host: "gitlab.example.com",
        source: "own",
      });
      assert.deepStrictEqual(bound.at(-1), { tool: "glab", input: { cwd: "/work/other" } });

      // A pull request panel knows the project and the host, not a checkout.
      const projectId = ProjectId.make("project-1");
      binding = {
        kind: "none",
        host: "ghe.example.com",
        profile: forgeProfile(path, stateDir, added.id),
      };
      assert.deepStrictEqual(
        yield* forge.acting({ kind: "github", projectId, host: "ghe.example.com" }),
        { host: "ghe.example.com", source: "none" },
      );
      assert.deepStrictEqual(bound.at(-1), {
        tool: "gh",
        input: { projectId, host: "ghe.example.com" },
      });
    }),
  );

  it.effect("reports the selected API profile and a blocked pin after removal", () =>
    Effect.gen(function* () {
      const settings = yield* ServerSettingsService;
      const forge = yield* ForgeAccounts.ForgeAccounts;
      const id = "00000000-0000-4000-8000-000000000001";
      const input = {
        kind: "bitbucket",
        projectId: ProjectId.make("site"),
        host: "bitbucket.org",
      } as const;
      yield* settings.updateSettings({
        sourceControlProfiles: { [id]: { kind: "bitbucket", label: "Work", token: "fixture" } },
        sourceControlProfileIds: { "bitbucket:site": id },
      });
      assert.equal((yield* forge.acting(input)).profileLabel, "Work");
      yield* settings.updateSettings({ sourceControlProfiles: { [id]: null } });
      assert.equal((yield* forge.acting(input)).apiCredential, "blocked");
    }),
  );

  it.effect("keeps a machine-only sign-in out of portable host assignments", () =>
    Effect.gen(function* () {
      const store = yield* AccountStore.AccountStore;
      const forge = yield* ForgeAccounts.ForgeAccounts;
      const settings = yield* ServerSettingsService;
      const host = "gitlab.local.example";
      const first = yield* store.add({ kind: "gitlab", host });
      yield* store.update({ id: first.id, scope: "this_machine" });
      yield* forge.signInWithToken(first.id, Redacted.make("glpat-local"));
      const saved = yield* settings.getSettings;
      assert.strictEqual(saved.localForgeHostAccounts[host], first.id);
      assert.isUndefined(saved.forgeHostAccounts[host]);
    }),
  );
  it.effect("makes the first account signed in on a host its default, and keeps it", () =>
    Effect.gen(function* () {
      const store = yield* AccountStore.AccountStore;
      const forge = yield* ForgeAccounts.ForgeAccounts;
      const settings = yield* ServerSettingsService;
      const host = "gitlab.default.example";
      const first = yield* store.add({ kind: "gitlab", host });
      const second = yield* store.add({ kind: "gitlab", host });

      yield* forge.signInWithToken(first.id, Redacted.make("glpat-first"));
      assert.strictEqual((yield* settings.getSettings).forgeHostAccounts[host], first.id);

      yield* forge.signInWithToken(second.id, Redacted.make("glpat-second"));
      assert.strictEqual((yield* accountOf(second.id))?.state, "ready");
      assert.strictEqual((yield* settings.getSettings).forgeHostAccounts[host], first.id);
    }),
  );
});
