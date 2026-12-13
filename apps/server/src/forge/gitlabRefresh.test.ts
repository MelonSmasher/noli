import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import {
  AccountId,
  type AccountRecord,
  DEFAULT_SERVER_SETTINGS,
  accountInstanceId,
} from "@noli/contracts";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import * as HostProcess from "@noli/shared/HostProcess";
import * as ManagedCli from "@noli/source-control-core/server/ManagedCli";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import type * as Duration from "effect/Duration";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import { parse as parseYaml } from "yaml";

import * as AccountRefresher from "../accounts/AccountRefresher.ts";
import { layerSoloFleet } from "../accounts/AccountRefresher.testkit.ts";
import * as AccountStore from "../accounts/AccountStore.ts";
import * as ServerConfig from "../config.ts";
import {
  decodeForgeCredential,
  encodeForgeCredential,
  type ForgeCredentialRecord,
} from "./ForgeCredential.ts";
import { gitlabExpiresAt, makeGitlabRefreshWith } from "./gitlabRefresh.ts";

const ACCOUNT = AccountId.make("5d6e7f80-91a2-4b3c-8d4e-5f6071829304");
const MINUTE = 60_000;
const iso = (millis: number) => DateTime.formatIso(DateTime.makeUnsafe(millis));

// Each run is logged as `<subcommand>|<config dir>|<GITLAB_TOKEN>|<GLAB_USE_KEYRING>|<D-Bus>`,
// and the profile it was given is kept as `given.yml`. A file named `refuse` makes GitLab refuse
// the refresh token; otherwise glab rotates the pair as gitlab.com does, and with a file named
// `hang` it then never finishes.
const FAKE_GLAB = `#!/bin/sh
dir="$(dirname "$0")"
printf '%s|%s|%s|%s|%s\\n' "$1 $2" "$GLAB_CONFIG_DIR" "\${GITLAB_TOKEN-unset}" "$GLAB_USE_KEYRING" "$DBUS_SESSION_BUS_ADDRESS" >> "$dir/calls.log"
cp "$GLAB_CONFIG_DIR/config.yml" "$dir/given.yml"
if [ -e "$dir/refuse" ]; then
  echo "ERROR: invalid_grant: The provided authorization grant is invalid, expired or revoked." >&2
  exit 1
fi
cat > "$GLAB_CONFIG_DIR/config.yml" <<'EOF'
hosts:
    gitlab.com:
        token: glo-access-2
        user: tanuki
        api_host: gitlab.com
        api_protocol: https
        is_oauth2: "true"
        oauth2_refresh_token: glrt-refresh-2
        oauth2_expiry_date: "2026-12-12T14:00:00Z"
        oauth2_issuing_client_id: issuing-client
EOF
if [ -e "$dir/hang" ]; then exec sleep 30; fi
echo '{"username":"tanuki","id":7}'
`;

class FakeGlab extends Context.Service<FakeGlab, { readonly dir: string }>()(
  "noli/forge/gitlabRefresh.test/FakeGlab",
) {}

const layerFakeGlab = Layer.effect(
  FakeGlab,
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const dir = yield* fs.makeTempDirectoryScoped({ prefix: "gitlab-refresh-fake" });
    yield* fs.writeFileString(path.join(dir, "glab"), FAKE_GLAB, { mode: 0o755 });
    return FakeGlab.of({ dir });
  }),
);

const layerServices = Layer.mergeAll(
  Layer.effect(
    ManagedCli.ManagedCli,
    Effect.gen(function* () {
      const { dir } = yield* FakeGlab;
      const path = yield* Path.Path;
      return ManagedCli.ManagedCli.of({
        resolve: (tool) => Effect.succeed(path.join(dir, tool)),
        environment: () => Effect.die("unused"),
        login: () => Effect.die("unused"),
        boundHosts: () => Effect.succeed([]),
      });
    }),
  ),
).pipe(
  Layer.provideMerge(layerFakeGlab),
  Layer.provideMerge(
    Layer.mergeAll(
      ServerConfig.layerTest(process.cwd(), { prefix: "gitlab-refresh-test" }),
      Layer.succeed(HostProcess.Platform, "linux"),
      // The server's own GitLab token and config, which the refresh must not see.
      Layer.succeed(HostProcess.Environment, {
        PATH: process.env.PATH ?? "/usr/bin:/bin",
        HOME: "/home/owner",
        GITLAB_TOKEN: "server-gitlab-token",
        GLAB_CONFIG_DIR: "/home/owner/.config/glab-cli",
        DBUS_SESSION_BUS_ADDRESS: "unix:path=/run/user/1000/bus",
      }),
    ),
  ),
  Layer.provideMerge(NodeServices.layer),
);

const gitlabRecord = (expiresAt: number): ForgeCredentialRecord => ({
  kind: "gitlab",
  format: "gitlab-device",
  account: { host: "gitlab.com", login: "tanuki", method: "device", clientId: "noli-client" },
  data: {
    accessToken: "glo-access-1",
    expiresAt: iso(expiresAt),
    refreshToken: "glrt-refresh-1",
  },
  obtainedAt: iso(0),
});

const account = (kind: "gitlab" | "github"): AccountRecord => ({
  id: ACCOUNT,
  kind,
  label: kind,
  identity: {},
  state: "needs_sign_in",
  scope: "this_machine",
  enabled: true,
  order: 0,
  weight: 1,
  credentialGeneration: 1,
});

/** The refresher with the GitLab refresh alone, over a vault holding `record` for the account. */
const makeWorld = Effect.fn("gitlabRefresh.test.makeWorld")(function* (
  kind: "gitlab" | "github",
  record: ForgeCredentialRecord,
  timeout: Duration.Input = "60 seconds",
) {
  const harness = yield* makeGitlabRefreshWith(timeout);
  const vault = new Map<string, Uint8Array>([
    [`${kind}:${accountInstanceId(ACCOUNT)}`, encodeForgeCredential(record)],
  ]);
  const accounts = yield* SubscriptionRef.make<ReadonlyArray<AccountRecord>>([account(kind)]);
  const layerHost = Layer.succeed(
    ProviderHost.ProviderHost,
    ProviderHost.ProviderHost.of({
      compatibility: () => Effect.undefined,
      paths: {
        cwd: "/",
        baseDir: "/noli",
        stateDir: "/noli/userdata",
        providerStatusCacheDir: "/noli/caches",
        attachmentsDir: "/noli/userdata/attachments",
      },
      settings: {
        get: Effect.succeed(DEFAULT_SERVER_SETTINGS),
        withSnapshot: (use) => use(DEFAULT_SERVER_SETTINGS),
        changes: Stream.empty,
        subscribe: Effect.succeed(Stream.empty),
      },
      shouldRunBackgroundWork: () => Effect.succeed(true),
      resolveAttachmentPath: () => null,
      credentials: (namespace, bindingId) => {
        const key = `${namespace}:${bindingId}`;
        return Effect.succeed({
          binding: { owner: "noli" as const, key },
          get: Effect.sync(() => Option.fromUndefinedOr(vault.get(key))),
          set: (bytes: Uint8Array) => Effect.sync(() => void vault.set(key, bytes)),
          remove: Effect.sync(() => void vault.delete(key)),
        });
      },
    }),
  );
  const layerAccounts = Layer.succeed(
    AccountStore.AccountStore,
    AccountStore.AccountStore.of({
      list: SubscriptionRef.get(accounts),
      changes: SubscriptionRef.changes(accounts),
      add: () => Effect.die("unused"),
      update: () => Effect.die("unused"),
      remove: () => Effect.die("unused"),
      reportSignIn: () => Effect.void,
      noteCredentialReplaced: () => Effect.void,
      apiKey: () => Effect.die("unused"),
    }),
  );
  // A machine with no fleet holds every account's refresh lease.
  const layer = AccountRefresher.layerWith([harness]).pipe(
    Layer.provide(Layer.mergeAll(layerHost, layerAccounts, layerSoloFleet)),
  );
  const stored = () => {
    const bytes = vault.get(`${kind}:${accountInstanceId(ACCOUNT)}`);
    assert.isDefined(bytes);
    return Option.getOrThrow(decodeForgeCredential(bytes));
  };
  return { layer, stored };
});

const calls = Effect.gen(function* () {
  const { dir } = yield* FakeGlab;
  const text = yield* (yield* FileSystem.FileSystem)
    .readFileString((yield* Path.Path).join(dir, "calls.log"))
    .pipe(Effect.orElseSucceed(() => ""));
  return text
    .split("\n")
    .filter((line) => line.length > 0)
    .map((line) => {
      const [command, configDir, token, keyring, bus] = line.split("|");
      return { command, configDir, token, keyring, bus };
    });
});

const refreshIfDue = AccountRefresher.AccountRefresher.pipe(
  Effect.flatMap((refresher) => refresher.refreshIfDue(ACCOUNT)),
);

it.effect("renews a GitLab sign-in near expiry in a private profile and vaults the new pair", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const { dir } = yield* FakeGlab;
    const { stateDir } = yield* ServerConfig.ServerConfig;
    // The test clock starts at 0; ten minutes left is inside the 15 minute margin.
    const world = yield* makeWorld("gitlab", gitlabRecord(10 * MINUTE));

    assert.strictEqual(yield* refreshIfDue.pipe(Effect.provide(world.layer)), "rotated");

    const renewed = world.stored();
    assert.deepStrictEqual(renewed.data, {
      accessToken: "glo-access-2",
      expiresAt: "2026-12-12T14:00:00Z",
      refreshToken: "glrt-refresh-2",
    });
    assert.strictEqual(renewed.account.clientId, "noli-client");
    assert.strictEqual(renewed.account.issuingClientId, "issuing-client");

    // glab got the full pair, with the expiry put behind it so it refreshes first.
    const given = parseYaml(yield* fs.readFileString(path.join(dir, "given.yml"))).hosts[
      "gitlab.com"
    ];
    assert.strictEqual(given.token, "glo-access-1");
    assert.strictEqual(given.oauth2_refresh_token, "glrt-refresh-1");
    assert.strictEqual(given.client_id, "noli-client");
    assert.isBelow(Date.parse(given.oauth2_expiry_date), 0);

    // One call, in a profile of its own, from scratch: no server token, no keyring, a dead bus.
    const runs = yield* calls;
    assert.strictEqual(runs.length, 1);
    const [run] = runs;
    assert.strictEqual(run?.command, "api user");
    const refreshRoot = path.join(stateDir, "forge-refresh");
    assert.isTrue(run?.configDir?.startsWith(refreshRoot));
    assert.strictEqual(run?.token, "unset");
    assert.strictEqual(run?.keyring, "false");
    assert.isTrue(run?.bus?.startsWith(`unix:path=${refreshRoot}`));
    // The profile holding the refresh token is gone once the refresh ends.
    assert.isFalse(yield* fs.exists(path.dirname(run?.configDir ?? refreshRoot)));
  }).pipe(Effect.provide(layerServices)),
);

it.effect("leaves a GitLab sign-in outside the margin alone", () =>
  Effect.gen(function* () {
    const world = yield* makeWorld("gitlab", gitlabRecord(60 * MINUTE));
    assert.strictEqual(yield* refreshIfDue.pipe(Effect.provide(world.layer)), "not_due");
    assert.lengthOf(yield* calls, 0);
  }).pipe(Effect.provide(layerServices)),
);

it.effect("asks for a sign-in when GitLab refuses the refresh token", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const { dir } = yield* FakeGlab;
    yield* fs.writeFileString(path.join(dir, "refuse"), "");
    const world = yield* makeWorld("gitlab", gitlabRecord(10 * MINUTE));

    const refused = yield* refreshIfDue.pipe(Effect.provide(world.layer), Effect.flip);
    assert.strictEqual(refused.reason, "rejected");
    assert.strictEqual(world.stored().data.accessToken, "glo-access-1");
  }).pipe(Effect.provide(layerServices)),
);

// A live clock: the timeout has to cut off a real process that already rotated the pair.
it.live("keeps the pair glab rotated even when glab is cut off by the timeout", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const { dir } = yield* FakeGlab;
    yield* fs.writeFileString(path.join(dir, "hang"), "");
    const now = yield* Clock.currentTimeMillis;
    const world = yield* makeWorld("gitlab", gitlabRecord(now + 10 * MINUTE), "1 second");

    assert.strictEqual(yield* refreshIfDue.pipe(Effect.provide(world.layer)), "rotated");
    assert.strictEqual(world.stored().data.accessToken, "glo-access-2");
    assert.strictEqual(world.stored().data.refreshToken, "glrt-refresh-2");
  }).pipe(Effect.provide(layerServices)),
);

it.effect("has no refresh for GitHub, whose tokens from gh do not expire", () =>
  Effect.gen(function* () {
    const github: ForgeCredentialRecord = {
      kind: "github",
      format: "github-device",
      account: { host: "github.com", login: "octo", method: "device" },
      data: {
        accessToken: "gho-access",
        expiresAt: iso(MINUTE),
        refreshToken: "ghr-refresh",
      },
      obtainedAt: iso(0),
    };
    assert.isNull(gitlabExpiresAt(encodeForgeCredential(github)));
    const world = yield* makeWorld("github", github);
    assert.strictEqual(yield* refreshIfDue.pipe(Effect.provide(world.layer)), "no_credential");
    assert.lengthOf(yield* calls, 0);
    assert.strictEqual(world.stored().data.accessToken, "gho-access");
  }).pipe(Effect.provide(layerServices)),
);

it("renews only a GitLab record that holds a refresh token", () => {
  const pair = gitlabRecord(Date.parse("2026-12-12T12:00:00Z"));
  assert.strictEqual(
    gitlabExpiresAt(encodeForgeCredential(pair)),
    Date.parse("2026-12-12T12:00:00Z"),
  );
  const { refreshToken: _refreshToken, ...accessOnly } = pair.data;
  assert.isNull(gitlabExpiresAt(encodeForgeCredential({ ...pair, data: accessOnly })));
});
