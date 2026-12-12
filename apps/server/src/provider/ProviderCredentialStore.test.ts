import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import { assert, it } from "@effect/vitest";
import { AccountId, accountInstanceId } from "@noli/contracts";
import * as Digest from "effect/crypto/Digest";
import * as Effect from "effect/Effect";
import * as Hex from "effect/encoding/Hex";
import * as Option from "effect/Option";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ProviderCredentialStore from "./ProviderCredentialStore.ts";

const makeVault = () => {
  const data = new Map<string, Uint8Array>();
  const secretStore = ServerSecretStore.ServerSecretStore.of({
    get: (name) => Effect.sync(() => Option.fromUndefinedOr(data.get(name))),
    set: (name, value) =>
      Effect.sync(() => {
        data.set(name, value);
      }),
    remove: (name) =>
      Effect.sync(() => {
        data.delete(name);
      }),
    create: () => Effect.die("unused"),
    getOrCreateRandom: () => Effect.die("unused"),
  });
  return { data, secretStore };
};

it.effect("isolates provider bindings and preserves opaque credentials", () =>
  Effect.gen(function* () {
    const { secretStore } = makeVault();
    const a = yield* ProviderCredentialStore.make("codex", "../../personal").pipe(
      Effect.provideService(ServerSecretStore.ServerSecretStore, secretStore),
    );
    const b = yield* ProviderCredentialStore.make("codex", "work").pipe(
      Effect.provideService(ServerSecretStore.ServerSecretStore, secretStore),
    );
    const c = yield* ProviderCredentialStore.make("other", "../../personal").pipe(
      Effect.provideService(ServerSecretStore.ServerSecretStore, secretStore),
    );
    const bytes = Uint8Array.from([0, 255, 128, 1]);
    yield* a.set(bytes);
    assert.deepStrictEqual(Option.getOrThrow(yield* a.get), bytes);
    assert.isTrue(Option.isNone(yield* b.get));
    assert.isTrue(Option.isNone(yield* c.get));
    assert.isFalse(a.binding.key.includes("/"));
    // Stored credentials are found by this name, so it must not change between releases.
    assert.strictEqual(
      a.binding.key,
      "provider-auth-412a8c3fd9c7bf332646d92e95473053728479d67ffec40fb45a6f8949360149",
    );
    const long = yield* ProviderCredentialStore.make("a".repeat(64), "b".repeat(64)).pipe(
      Effect.provideService(ServerSecretStore.ServerSecretStore, secretStore),
    );
    assert.isBelow(long.binding.key.length, 255);
    const delimiter = yield* ProviderCredentialStore.make("cod", "ex../../personal").pipe(
      Effect.provideService(ServerSecretStore.ServerSecretStore, secretStore),
    );
    assert.notStrictEqual(delimiter.binding.key, a.binding.key);
    yield* a.remove;
    assert.isTrue(Option.isNone(yield* a.get));
  }).pipe(Effect.provide(NodeCrypto.layer)),
);

it.effect("keys an account's credentials by account id and moves a legacy key on first read", () =>
  Effect.gen(function* () {
    const { data, secretStore } = makeVault();
    const accountId = AccountId.make("0f8b2c1e-3d4a-4b5c-9d6e-7f8091a2b3c4");
    const instanceId = accountInstanceId(accountId);
    const make = (namespace: string) =>
      ProviderCredentialStore.make(namespace, instanceId).pipe(
        Effect.provideService(ServerSecretStore.ServerSecretStore, secretStore),
      );
    const store = yield* make("codex-chatgpt");
    assert.strictEqual(store.binding.key, `account:${accountId}:codex-chatgpt`);
    assert.match(store.binding.key, /^[^/\\\0]+$/);

    // What the hashed scheme stored for this binding before accounts keyed the vault.
    const namespace = "codex-chatgpt";
    const legacyHash = yield* (yield* Digest.Digest)
      .digest(
        Digest.sha256,
        new TextEncoder().encode(`${namespace.length}:${namespace}${instanceId}`),
      )
      .pipe(Effect.map(Hex.encode));
    const legacyName = `provider-auth-${legacyHash}`;
    const legacy = Uint8Array.from([7, 7, 7]);
    data.set(legacyName, legacy);
    assert.deepStrictEqual(Option.getOrThrow(yield* store.get), legacy);
    assert.deepStrictEqual(data.get(store.binding.key), legacy);
    assert.isFalse(data.has(legacyName));
    // The second read finds it under the account's ref.
    assert.deepStrictEqual(Option.getOrThrow(yield* store.get), legacy);

    const registration = yield* make("codex-chatgpt-registration");
    yield* registration.set(Uint8Array.from([1]));
    yield* ProviderCredentialStore.removeAccount(accountId).pipe(
      Effect.provideService(ServerSecretStore.ServerSecretStore, secretStore),
    );
    assert.strictEqual(data.size, 0);
  }).pipe(Effect.provide(NodeCrypto.layer)),
);
