import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import { assert, it } from "@effect/vitest";
import {
  AccountId,
  type AccountRecord,
  accountInstanceId,
  CodexSettings,
  ProviderDriverKind,
} from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerSettings from "../serverSettings.ts";
import { RETIRED_SIGN_IN_DETAIL, retireCodexTokenSharing } from "./CodexTokenSharingRetirement.ts";

const accountId = AccountId.make("0f5d2c4e-8a1b-4c3d-9e7f-1a2b3c4d5e6f");
const instanceId = accountInstanceId(accountId);
const codex = ProviderDriverKind.make("codex");
const decodeCodexSettings = Schema.decodeUnknownEffect(CodexSettings);

it.effect("turns a stored managed ChatGPT instance into a Codex account awaiting sign-in", () => {
  const vault = new Map<string, Uint8Array>([
    [`account:${accountId}:codex-chatgpt`, Uint8Array.from([1])],
    [`account:${accountId}:codex-chatgpt-registration`, Uint8Array.from([2])],
    [`account:${accountId}:codex`, Uint8Array.from([3])],
  ]);
  let account: AccountRecord = {
    id: accountId,
    kind: "codex",
    label: "me@example.com",
    identity: { email: "me@example.com" },
    state: "ready",
    scope: "fleet",
    enabled: true,
    order: 0,
    weight: 1,
    credentialGeneration: 1,
  };
  let reports = 0;
  const unused = () => Effect.die("unused");
  // One account in memory; a sign-in report goes through the store's own rule.
  const accounts = AccountStore.AccountStore.of({
    list: Effect.sync(() => [account]),
    changes: Stream.empty,
    add: unused,
    update: unused,
    remove: unused,
    reportSignIn: (_id, report) =>
      Effect.sync(() => {
        reports += 1;
        account = AccountStore.applySignInReport(account, report);
      }),
    noteCredentialReplaced: unused,
    apiKey: unused,
  });
  const secrets = ServerSecretStore.ServerSecretStore.of({
    get: (name) => Effect.sync(() => Option.fromUndefinedOr(vault.get(name))),
    set: (name, value) => Effect.sync(() => void vault.set(name, value)),
    remove: (name) => Effect.sync(() => void vault.delete(name)),
    create: unused,
    getOrCreateRandom: unused,
  });
  const layer = Layer.mergeAll(
    ServerSettings.ServerSettingsService.layerTest({
      providerInstances: {
        [instanceId]: { driver: codex, config: { setupMode: "managed", launchArgs: "--verbose" } },
      },
    }),
    Layer.succeed(AccountStore.AccountStore, accounts),
    Layer.succeed(ServerSecretStore.ServerSecretStore, secrets),
    NodeCrypto.layer,
  );
  return Effect.gen(function* () {
    const settings = yield* ServerSettings.ServerSettingsService;
    const stored = (yield* settings.getSettings).providerInstances[instanceId];
    assert.deepStrictEqual(yield* decodeCodexSettings(stored?.config), {
      enabled: true,
      launchArgs: "--verbose",
      customModels: [],
    });

    yield* retireCodexTokenSharing();
    assert.strictEqual(account.state, "needs_sign_in");
    assert.strictEqual(account.stateDetail, RETIRED_SIGN_IN_DETAIL);
    assert.deepStrictEqual([...vault.keys()], [`account:${accountId}:codex`]);
    assert.deepStrictEqual((yield* settings.getSettings).providerInstances[instanceId]?.config, {
      launchArgs: "--verbose",
    });

    // Once: the next start finds nothing to retire.
    yield* retireCodexTokenSharing();
    assert.strictEqual(reports, 1);
  }).pipe(Effect.provide(layer));
});
