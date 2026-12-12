import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import { AccountId, type AccountRecord, accountInstanceId } from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Redacted from "effect/Redacted";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerConfig from "../config.ts";
import * as FleetAccounts from "../fleet/FleetAccounts.ts";
import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as FleetIdentity from "../fleet/FleetIdentity.ts";
import * as FleetJournal from "../fleet/FleetJournal.ts";
import * as FleetPolicy from "../fleet/FleetPolicy.ts";
import * as FleetSecrets from "../fleet/FleetSecrets.ts";
import * as FleetSecretSync from "../fleet/FleetSecretSync.ts";
import { codexManagedShadowHome } from "../provider/managedHomes.ts";
import * as AccountStore from "./AccountStore.ts";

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

const layerDeps = Layer.mergeAll(
  ServerConfig.layerTest(process.cwd(), { prefix: "account-store-test" }),
  layerVault,
  FleetJournal.layer.pipe(
    Layer.provideMerge(FleetDatabase.layerMemory),
    Layer.provideMerge(FleetIdentity.layerFromSeed(new Uint8Array(32).fill(1))),
  ),
).pipe(Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)));

// Fresh on every build, over the same journal and state directory, as after a restart.
const layerFleetAccounts = Layer.fresh(
  FleetSecretSync.layer.pipe(
    Layer.provideMerge(FleetAccounts.layer),
    Layer.provideMerge(Layer.fresh(FleetPolicy.layer)),
    Layer.provide(FleetSecrets.layer),
  ),
);

/** A fresh store over the same state directory and journal, as after a restart. */
const openStore = Layer.build(
  Layer.fresh(AccountStore.layer).pipe(Layer.provideMerge(layerFleetAccounts)),
).pipe(Effect.map((context) => Context.get(context, AccountStore.AccountStore)));

const openFleet = Layer.build(layerFleetAccounts).pipe(
  Effect.map((context) => Context.get(context, FleetAccounts.FleetAccounts)),
);

it.layer(layerDeps)("AccountStore", (it) => {
  it.effect("adds an account waiting for its sign-in and keeps it across a restart", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const added = yield* store.add({ kind: "claude" });
      assert.strictEqual(added.state, "needs_sign_in");
      assert.strictEqual(added.scope, "fleet");
      assert.isTrue(added.enabled);

      const reopened = yield* openStore;
      assert.deepStrictEqual(
        (yield* reopened.list).find((account) => account.id === added.id),
        added,
      );
    }).pipe(Effect.scoped),
  );

  it.effect("keeps the id, so the instance a thread selected, when an account is renamed", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const added = yield* store.add({ kind: "codex" });
      const selectedInstance = accountInstanceId(added.id);

      const renamed = yield* store.update({ id: added.id, label: "Work", weight: 3, order: 9 });
      assert.strictEqual(renamed.label, "Work");
      assert.strictEqual(renamed.weight, 3);
      assert.strictEqual(accountInstanceId(renamed.id), selectedInstance);
    }).pipe(Effect.scoped),
  );

  it.effect("writes nothing for an update that changes nothing", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const added = yield* store.add({ kind: "codex" });
      const config = yield* ServerConfig.ServerConfig;
      const file = (yield* Path.Path).join(config.stateDir, "accounts.json");
      const fileSystem = yield* FileSystem.FileSystem;
      const before = (yield* fileSystem.stat(file)).mtime;

      const same = yield* store.update({ id: added.id, enabled: true });
      assert.strictEqual(
        same,
        (yield* store.list).find((account) => account.id === added.id),
      );
      assert.deepStrictEqual((yield* fileSystem.stat(file)).mtime, before);
    }).pipe(Effect.scoped),
  );

  it.effect("becomes ready with the reported identity, and asks again after a sign-out", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const added = yield* store.add({ kind: "codex" });
      const find = store.list.pipe(
        Effect.map((accounts) => accounts.find((account) => account.id === added.id)!),
      );

      yield* store.reportSignIn(added.id, {
        status: "authenticated",
        email: "me@example.com",
        plan: "ChatGPT Pro",
      });
      const ready = yield* find;
      assert.strictEqual(ready.state, "ready");
      assert.deepStrictEqual(ready.identity, { email: "me@example.com", plan: "ChatGPT Pro" });
      // The default label gives way to the email; a chosen one would stay.
      assert.strictEqual(ready.label, "me@example.com");
      assert.strictEqual(ready.credentialGeneration, 1);

      yield* store.reportSignIn(added.id, { status: "unknown" });
      assert.strictEqual(yield* find, ready);

      yield* store.reportSignIn(added.id, { status: "unauthenticated" });
      assert.strictEqual((yield* find).state, "needs_sign_in");
    }).pipe(Effect.scoped),
  );

  it.effect("removes an account and its vault entries", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const added = yield* store.add({ kind: "codex" });
      vault.set(`account:${added.id}:codex-chatgpt`, Uint8Array.from([1]));
      vault.set(`account:${added.id}:antigravity`, Uint8Array.from([2]));

      yield* store.remove(added.id);
      assert.isUndefined((yield* store.list).find((account) => account.id === added.id));
      assert.isFalse(vault.has(`account:${added.id}:codex-chatgpt`));
      assert.isFalse(vault.has(`account:${added.id}:antigravity`));
      const missing = yield* store.remove(added.id).pipe(Effect.flip);
      assert.strictEqual(missing._tag, "AccountNotFoundError");
    }).pipe(Effect.scoped),
  );

  it.effect.each(["claude-api-key", "codex-api-key", "antigravity-api-key"] as const)(
    "keeps a %s only in the vault, ready at once, and removes it with the account",
    (kind) =>
      Effect.gen(function* () {
        const store = yield* openStore;
        const added = yield* store.add({ kind, apiKey: Redacted.make("sk-secret-key") });
        const ref = `account:${added.id}:${kind}`;
        assert.strictEqual(added.state, "ready");
        assert.strictEqual(added.credentialGeneration, 1);
        assert.strictEqual(new TextDecoder().decode(vault.get(ref)), "sk-secret-key");
        const lent = yield* store.apiKey(added.id);
        assert.strictEqual(lent.kind, kind);
        assert.strictEqual(Redacted.value(lent.apiKey), "sk-secret-key");

        const config = yield* ServerConfig.ServerConfig;
        const file = (yield* Path.Path).join(config.stateDir, "accounts.json");
        assert.notInclude(yield* (yield* FileSystem.FileSystem).readFileString(file), "sk-secret");
        const shared = (yield* (yield* openFleet).snapshot).get(added.id);
        assert.notInclude(JSON.stringify(shared), "sk-secret");

        // A rejected key leaves the account ready: there is no sign-in to ask for.
        yield* store.reportSignIn(added.id, { status: "unauthenticated" });
        assert.strictEqual(
          (yield* store.list).find((account) => account.id === added.id)?.state,
          "ready",
        );

        yield* store.remove(added.id);
        assert.isFalse(vault.has(ref));
        const gone = yield* store.apiKey(added.id).pipe(Effect.flip);
        assert.strictEqual(gone.reason, "not_found");
      }).pipe(Effect.scoped),
  );

  it.effect("lends no key from a sign-in account, a turned-off one or an empty vault", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const signIn = yield* store.add({ kind: "claude" });
      assert.strictEqual((yield* store.apiKey(signIn.id).pipe(Effect.flip)).reason, "not_api_key");

      const keyed = yield* store.add({ kind: "codex-api-key", apiKey: Redacted.make("sk-key") });
      yield* store.update({ id: keyed.id, enabled: false });
      assert.strictEqual((yield* store.apiKey(keyed.id).pipe(Effect.flip)).reason, "disabled");

      yield* store.update({ id: keyed.id, enabled: true });
      vault.delete(`account:${keyed.id}:codex-api-key`);
      assert.strictEqual((yield* store.apiKey(keyed.id).pipe(Effect.flip)).reason, "missing");
    }).pipe(Effect.scoped),
  );

  it.effect("removes a Codex account's auth.json from its shadow home", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const added = yield* store.add({ kind: "codex-api-key", apiKey: Redacted.make("sk-key") });
      const path = yield* Path.Path;
      const fileSystem = yield* FileSystem.FileSystem;
      const home = codexManagedShadowHome(
        path,
        (yield* ServerConfig.ServerConfig).stateDir,
        accountInstanceId(added.id),
      );
      yield* fileSystem.makeDirectory(home, { recursive: true });
      yield* fileSystem.writeFileString(path.join(home, "auth.json"), "{}");

      yield* store.remove(added.id);
      assert.isFalse(yield* fileSystem.exists(path.join(home, "auth.json")));
    }).pipe(Effect.scoped),
  );

  it.effect("raises the credential generation on this machine only", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const added = yield* store.add({ kind: "antigravity" });
      const sharedBefore = (yield* (yield* openFleet).snapshot).get(added.id);

      yield* store.noteCredentialReplaced(added.id);
      const after = (yield* store.list).find((account) => account.id === added.id);
      assert.strictEqual(after?.credentialGeneration, added.credentialGeneration + 1);
      assert.deepStrictEqual((yield* (yield* openFleet).snapshot).get(added.id), sharedBefore);
    }).pipe(Effect.scoped),
  );

  it.effect("never publishes a This machine only account, and withdraws one switched to it", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const sharedNow = Effect.flatMap(openFleet, (fleet) =>
        Effect.map(fleet.snapshot, (snapshot) => ({ author: fleet.author, snapshot })),
      );
      const added = yield* store.add({ kind: "codex" });
      assert.isDefined((yield* sharedNow).snapshot.get(added.id)?.fields);

      yield* store.update({ id: added.id, scope: "this_machine", label: "Private" });
      const { author, snapshot } = yield* sharedNow;
      const withdrawn = snapshot.get(added.id);
      assert.strictEqual(withdrawn?.withdrawnBy, author);
      // The withdrawal carries no fields, so the new label never leaves this machine.
      assert.notStrictEqual(withdrawn?.fields?.label, "Private");
      const kept = (yield* store.list).find((account) => account.id === added.id);
      assert.strictEqual(kept?.scope, "this_machine");
      assert.strictEqual(kept?.label, "Private");
    }).pipe(Effect.scoped),
  );

  it.effect("keeps a shared edit made just before a restart that missed the file", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const added = yield* store.add({ kind: "codex" });
      // The journal took the edit; the process stopped before accounts.json was written.
      yield* (yield* openFleet).publish(added.id, {
        kind: "codex",
        label: "Renamed in the journal",
        identity: {},
        enabled: true,
        order: added.order,
        weight: 3,
      });

      const reopened = yield* openStore;
      const shown = (yield* reopened.list).find((account) => account.id === added.id);
      assert.strictEqual(shown?.label, "Renamed in the journal");
      assert.strictEqual(shown?.weight, 3);
      assert.strictEqual(shown?.state, "needs_sign_in");
    }).pipe(Effect.scoped),
  );
});

it("leaves a disabled or withdrawn account's state to its owner", () => {
  for (const state of ["disabled", "withdrawn"] as const) {
    const account: AccountRecord = {
      id: AccountId.make("0f8b2c1e-3d4a-4b5c-9d6e-7f8091a2b3c4"),
      kind: "claude",
      label: "Claude",
      identity: {},
      state,
      scope: "fleet",
      enabled: true,
      order: 0,
      weight: 1,
      credentialGeneration: 0,
    };
    assert.strictEqual(
      AccountStore.applySignInReport(account, { status: "authenticated", email: "a@b.c" }),
      account,
    );
  }
});
