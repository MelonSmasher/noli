import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { AccountId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";

import * as ServerConfig from "../config.ts";
import { layerManagedToolsTest } from "../managedTools/managedExecutable.testkit.ts";
import {
  type ClaudeDiscovery,
  claudeRefreshProfile,
  makeClaudeRefreshWith,
} from "./claudeRefresh.ts";
import { decodeClaudeCredential, encodeClaudeCredential } from "./Drivers/ClaudeHome.ts";

const ACCOUNT = AccountId.make("00000000-0000-4000-8000-0000000000c2");
const ACCOUNT_IDS = {
  organizationUuid: "11111111-2222-4333-8444-555555555555",
  accountUuid: "66666666-7777-4888-9999-aaaaaaaaaaaa",
};

const layer = Layer.mergeAll(
  ServerConfig.layerTest(process.cwd(), { prefix: "claude-refresh-test" }),
  layerManagedToolsTest(),
).pipe(Layer.provideMerge(NodeServices.layer));

const vaultRecord = (expiresAt: number) =>
  encodeClaudeCredential({
    oauth: { accessToken: "access-1", refreshToken: "refresh-1", expiresAt },
    claudeAiOauth: {
      accessToken: "access-1",
      refreshToken: "refresh-1",
      expiresAt,
      subscriptionType: "max",
    },
    account: ACCOUNT_IDS,
  });

const NativeCredentials = Schema.fromJsonString(
  Schema.Struct({ claudeAiOauth: Schema.Record(Schema.String, Schema.Unknown) }),
);
const decodeNative = Schema.decodeUnknownEffect(NativeCredentials);
const encodeNative = Schema.encodeEffect(NativeCredentials);
// Under it.effect the clock starts at 0.
const EIGHT_HOURS = 8 * 3_600_000;

/** What Claude Code does on its promptless start in the refresh profile, faked. */
const fakeClient =
  (
    behaviour: (saved: typeof NativeCredentials.Type) => typeof NativeCredentials.Type | undefined,
    oauthAccount?: Record<string, string>,
  ) =>
  (seen: Array<Parameters<ClaudeDiscovery>[0]>): ClaudeDiscovery =>
  (input) =>
    Effect.gen(function* () {
      seen.push(input);
      const fileSystem = yield* FileSystem.FileSystem;
      const file = `${input.environment.CLAUDE_SECURESTORAGE_CONFIG_DIR}/.credentials.json`;
      const saved = yield* decodeNative(yield* fileSystem.readFileString(file));
      const next = behaviour(saved);
      if (next !== undefined) yield* fileSystem.writeFileString(file, yield* encodeNative(next));
      if (oauthAccount !== undefined) {
        yield* fileSystem.writeFileString(
          `${input.environment.CLAUDE_CONFIG_DIR}/.claude.json`,
          JSON.stringify({ oauthAccount }),
        );
      }
      return { signedIn: next !== undefined };
    }).pipe(Effect.orDie, Effect.provide(NodeServices.layer));

describe("Claude refresh", () => {
  it.effect("renews an expired-marked record in a private profile and removes the profile", () =>
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const seen: Array<Parameters<ClaudeDiscovery>[0]> = [];
      let savedExpiry = Number.POSITIVE_INFINITY;
      const refresh = yield* makeClaudeRefreshWith(
        fakeClient(
          (saved) => {
            savedExpiry = Number(saved.claudeAiOauth.expiresAt);
            return {
              claudeAiOauth: {
                ...saved.claudeAiOauth,
                accessToken: "access-2",
                refreshToken: "refresh-2",
                expiresAt: EIGHT_HOURS,
              },
            };
          },
          { ...ACCOUNT_IDS, emailAddress: "work@example.com" },
        )(seen),
      );
      const before = vaultRecord(10 * 60_000);
      assert.isNotNull(refresh.expiresAt(before));
      const rotated = yield* refresh.refresh({ accountId: ACCOUNT, credential: before });

      const after = decodeClaudeCredential(rotated);
      assert.strictEqual(after?.oauth.accessToken, "access-2");
      assert.strictEqual(after?.oauth.refreshToken, "refresh-2");
      assert.strictEqual(after?.claudeAiOauth.subscriptionType, "max");
      // A record kept without its email gains the one Claude recorded for the same account.
      assert.deepStrictEqual(after?.account, { ...ACCOUNT_IDS, emailAddress: "work@example.com" });
      // The client only renews a token it believes expired.
      assert.isBelow(savedExpiry, 0);

      const profile = claudeRefreshProfile(path, stateDir, ACCOUNT);
      const [input] = seen;
      assert.isTrue(input!.settings.homePath.startsWith(profile));
      assert.strictEqual(input!.environment.CLAUDE_CONFIG_DIR, input!.settings.homePath);
      assert.match(input!.environment.DBUS_SESSION_BUS_ADDRESS ?? "", /dead-bus$/);
      assert.isTrue(input!.environment.HOME?.startsWith(profile));
      assert.isUndefined(input!.environment.CLAUDE_CODE_OAUTH_TOKEN);
      assert.isFalse(yield* fileSystem.exists(profile));
    }).pipe(Effect.provideService(HostProcess.Platform, "linux"), Effect.provide(layer)),
  );

  it.effect("reports a refused refresh token as rejected", () =>
    Effect.gen(function* () {
      const path = yield* Path.Path;
      const fileSystem = yield* FileSystem.FileSystem;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const refresh = yield* makeClaudeRefreshWith(fakeClient(() => undefined)([]));
      const error = yield* Effect.flip(
        refresh.refresh({ accountId: ACCOUNT, credential: vaultRecord(0) }),
      );
      assert.strictEqual(error.reason, "rejected");
      assert.isFalse(yield* fileSystem.exists(claudeRefreshProfile(path, stateDir, ACCOUNT)));
    }).pipe(Effect.provideService(HostProcess.Platform, "linux"), Effect.provide(layer)),
  );

  it.effect("treats a start that changed nothing as transient", () =>
    Effect.gen(function* () {
      const refresh = yield* makeClaudeRefreshWith(fakeClient((saved) => saved)([]));
      const error = yield* Effect.flip(
        refresh.refresh({ accountId: ACCOUNT, credential: vaultRecord(0) }),
      );
      assert.strictEqual(error.reason, "transient");
    }).pipe(Effect.provideService(HostProcess.Platform, "linux"), Effect.provide(layer)),
  );

  it.effect("never schedules a record without a refresh token", () =>
    Effect.gen(function* () {
      const refresh = yield* makeClaudeRefreshWith(fakeClient(() => undefined)([]));
      const accessOnly = encodeClaudeCredential({
        oauth: { accessToken: "access-1", expiresAt: 1 },
        claudeAiOauth: { accessToken: "access-1", expiresAt: 1 },
      });
      assert.isNull(refresh.expiresAt(accessOnly));
    }).pipe(Effect.provide(layer)),
  );
});
