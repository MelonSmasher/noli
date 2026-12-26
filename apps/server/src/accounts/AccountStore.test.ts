// oxlint-disable effecttsgo/node-builtin-import -- a real model API on loopback proves the private endpoint is reached and listed
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeHttp from "node:http";
import * as NodeNet from "node:net";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import { AccountId, type AccountRecord, accountInstanceId } from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as FetchHttpClient from "effect/http/FetchHttpClient";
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
import { forgeProfile, forgeSignInProfile } from "../forge/ForgeProfiles.ts";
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
  Layer.fresh(AccountStore.layer).pipe(
    Layer.provideMerge(layerFleetAccounts),
    Layer.provide(FetchHttpClient.layer),
  ),
).pipe(Effect.map((context) => Context.get(context, AccountStore.AccountStore)));

const openFleet = Layer.build(layerFleetAccounts).pipe(
  Effect.map((context) => Context.get(context, FleetAccounts.FleetAccounts)),
);

interface LoopbackRequest {
  readonly path: string | undefined;
  readonly auth: string | undefined;
}

/** A model API on this machine's loopback that lists `models` and records each request. */
const loopbackModels = (models: ReadonlyArray<string>) =>
  Effect.acquireRelease(
    Effect.promise(() => {
      const requests: Array<LoopbackRequest> = [];
      const server = NodeHttp.createServer((request, response) => {
        requests.push({ path: request.url, auth: request.headers.authorization });
        response.setHeader("content-type", "application/json");
        response.end(JSON.stringify({ data: models.map((id) => ({ id })) }));
      });
      const listening = Promise.withResolvers<{
        readonly server: NodeHttp.Server;
        readonly baseUrl: string;
        readonly requests: ReadonlyArray<LoopbackRequest>;
      }>();
      server.listen(0, "127.0.0.1", () => {
        const { port } = server.address() as NodeNet.AddressInfo;
        listening.resolve({ server, baseUrl: `http://127.0.0.1:${port}/v1`, requests });
      });
      return listening.promise;
    }),
    ({ server }) =>
      Effect.promise(() => {
        const closed = Promise.withResolvers<void>();
        server.close(() => closed.resolve());
        return closed.promise;
      }),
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
      vault.set(`account:${added.id}:codex`, Uint8Array.from([1]));
      vault.set(`account:${added.id}:antigravity`, Uint8Array.from([2]));

      yield* store.remove(added.id);
      assert.isUndefined((yield* store.list).find((account) => account.id === added.id));
      assert.isFalse(vault.has(`account:${added.id}:codex`));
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

  it.effect("marks only a received account with no record here as awaiting its credential", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const added = yield* store.add({ kind: "codex" });
      const received = AccountId.make("2b3c4d5e-6f70-4a81-9b2c-3d4e5f607182");
      yield* (yield* openFleet).publish(received, {
        kind: "antigravity",
        label: "From the laptop",
        identity: {},
        enabled: true,
        order: 7,
        weight: 1,
      });

      const reopened = yield* openStore;
      const shown = yield* reopened.list;
      const waiting = shown.find((account) => account.id === received);
      assert.strictEqual(waiting?.awaitingFleetCredential, true);
      assert.strictEqual(waiting?.state, "needs_sign_in");
      const local = shown.find((account) => account.id === added.id);
      assert.isDefined(local);
      assert.notProperty(local, "awaitingFleetCredential");
      assert.notProperty(added, "awaitingFleetCredential");

      // Its credential arriving gives it a record here, which a restart keeps unmarked.
      yield* reopened.noteCredentialReplaced(received);
      const arrived = (yield* reopened.list).find((account) => account.id === received);
      assert.strictEqual(arrived?.credentialGeneration, 1);
      assert.isDefined(arrived);
      assert.notProperty(arrived, "awaitingFleetCredential");
      const restarted = (yield* (yield* openStore).list).find((account) => account.id === received);
      assert.isDefined(restarted);
      assert.notProperty(restarted, "awaitingFleetCredential");
    }).pipe(Effect.scoped),
  );

  it.effect("adds GitHub and GitLab accounts on their host, waiting for a sign-in", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const github = yield* store.add({ kind: "github" });
      const gitlab = yield* store.add({ kind: "gitlab" });
      const selfManaged = yield* store.add({ kind: "gitlab", host: "gitlab.example.com:443" });

      assert.deepStrictEqual(
        [github, gitlab, selfManaged].map((account) => ({
          label: account.label,
          identity: account.identity,
          state: account.state,
          credentialGeneration: account.credentialGeneration,
        })),
        [
          {
            label: "GitHub",
            identity: { host: "github.com" },
            state: "needs_sign_in",
            credentialGeneration: 0,
          },
          {
            label: "GitLab",
            identity: { host: "gitlab.com" },
            state: "needs_sign_in",
            credentialGeneration: 0,
          },
          {
            label: "GitLab",
            identity: { host: "gitlab.example.com" },
            state: "needs_sign_in",
            credentialGeneration: 0,
          },
        ],
      );
      // The host is shared with the fleet, so every machine signs in to the same one.
      const shared = (yield* (yield* openFleet).snapshot).get(selfManaged.id);
      assert.deepStrictEqual(shared?.fields?.identity, { host: "gitlab.example.com" });
    }).pipe(Effect.scoped),
  );

  it.effect("removes a forge account's vault record and its client profiles", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const added = yield* store.add({ kind: "github" });
      const path = yield* Path.Path;
      const fileSystem = yield* FileSystem.FileSystem;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const ref = `account:${added.id}:github`;
      vault.set(ref, new TextEncoder().encode("{}"));
      const roots = [
        forgeProfile(path, stateDir, added.id).root,
        forgeSignInProfile(path, stateDir, added.id).root,
      ];
      for (const root of roots) {
        yield* fileSystem.makeDirectory(path.join(root, "gh"), { recursive: true });
        yield* fileSystem.writeFileString(path.join(root, "gh", "hosts.yml"), "github.com: {}\n");
      }

      yield* store.remove(added.id);
      assert.isFalse(vault.has(ref));
      for (const root of roots) assert.isFalse(yield* fileSystem.exists(root));
    }).pipe(Effect.scoped),
  );

  it.effect("adds an endpoint account with its listed models, shared without its key", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      let listed: ReadonlyArray<Record<string, unknown>> = [
        {
          id: "zeta-coder",
          max_model_len: "big",
          meta: { n_ctx: 524_288, n_ctx_train: 1_048_576 },
        },
        { id: "alpha-chat", context_length: 0, meta: null },
        { id: "mid-chat", context_length: 131_072 },
      ];
      const requests: Array<{ url: string; auth: string | null }> = [];
      const upstream: typeof fetch = async (url, init) => {
        requests.push({ url: String(url), auth: new Headers(init?.headers).get("authorization") });
        return Response.json({ data: listed });
      };
      const viaEndpoint = Effect.provideService(FetchHttpClient.Fetch, upstream);
      const baseUrl = "https://models.example.com/v1";

      const added = yield* store
        .add({ kind: "opencode-api-key", apiKey: Redacted.make("sk-endpoint-key"), baseUrl })
        .pipe(viaEndpoint);
      assert.deepStrictEqual(requests, [
        { url: `${baseUrl}/models`, auth: "Bearer sk-endpoint-key" },
      ]);
      assert.deepStrictEqual(added.endpoint, {
        api: "openaiCompatible",
        baseUrl,
        models: ["alpha-chat", "mid-chat", "zeta-coder"],
        contextWindows: { "mid-chat": 131_072, "zeta-coder": 524_288 },
      });
      assert.strictEqual(added.state, "ready");
      assert.strictEqual(added.scope, "fleet");
      assert.strictEqual(
        new TextDecoder().decode(vault.get(`account:${added.id}:opencode-api-key`)),
        "sk-endpoint-key",
      );

      const config = yield* ServerConfig.ServerConfig;
      const file = (yield* Path.Path).join(config.stateDir, "accounts.json");
      assert.notInclude(yield* (yield* FileSystem.FileSystem).readFileString(file), "sk-endpoint");
      const shared = (yield* (yield* openFleet).snapshot).get(added.id);
      assert.deepStrictEqual(shared?.fields?.endpoint, added.endpoint);
      assert.notInclude(JSON.stringify(shared), "sk-endpoint");

      // As shared while a member could not read context windows: this machine keeps its own, and
      // refreshing the same models shares them once every member can.
      const { contextWindows: _windows, ...withoutWindows } = added.endpoint!;
      yield* (yield* openFleet).publish(added.id, { ...shared!.fields!, endpoint: withoutWindows });
      const reopened = yield* openStore;
      assert.deepStrictEqual(
        (yield* reopened.list).find((account) => account.id === added.id),
        added,
      );
      yield* reopened.update({ id: added.id, refreshModels: true }).pipe(viaEndpoint);
      assert.deepStrictEqual(
        (yield* (yield* openFleet).snapshot).get(added.id)?.fields?.endpoint,
        added.endpoint,
      );
      const lent = yield* reopened.apiKey(added.id);
      assert.strictEqual(Redacted.value(lent.apiKey), "sk-endpoint-key");
      assert.deepStrictEqual("endpoint" in lent ? lent.endpoint : undefined, added.endpoint);

      listed = [{ id: "new-model" }];
      const refreshed = yield* reopened
        .update({ id: added.id, refreshModels: true })
        .pipe(viaEndpoint);
      assert.deepStrictEqual(refreshed.endpoint?.models, ["new-model"]);
      // Stated as none, so another machine's stored windows go too.
      assert.deepStrictEqual(refreshed.endpoint?.contextWindows, {});
      assert.notProperty(refreshed, "refreshModels");
      assert.deepStrictEqual(
        (yield* (yield* openFleet).snapshot).get(added.id)?.fields?.endpoint?.models,
        ["new-model"],
      );
    }).pipe(Effect.scoped),
  );

  it.effect("keeps an endpoint on a private network on this machine", () =>
    Effect.gen(function* () {
      const endpoint = yield* loopbackModels(["local-model"]);
      const store = yield* openStore;
      const added = yield* store.add({
        kind: "opencode-api-key",
        apiKey: Redacted.make("sk-local-key"),
        baseUrl: endpoint.baseUrl,
      });
      assert.deepStrictEqual(endpoint.requests, [
        { path: "/v1/models", auth: "Bearer sk-local-key" },
      ]);
      assert.deepStrictEqual(added.endpoint?.models, ["local-model"]);
      assert.strictEqual(added.scope, "this_machine");
      assert.isUndefined((yield* (yield* openFleet).snapshot).get(added.id));

      const refused = yield* store.update({ id: added.id, scope: "fleet" }).pipe(Effect.flip);
      assert.strictEqual(refused._tag, "AccountScopeRefusedError");
      assert.strictEqual("reason" in refused ? refused.reason : undefined, "machine_local");
      assert.isUndefined((yield* (yield* openFleet).snapshot).get(added.id));
    }).pipe(Effect.scoped),
  );

  it.effect("adds no endpoint account, and keeps no key, when its endpoint refuses the key", () =>
    Effect.gen(function* () {
      const store = yield* openStore;
      const before = yield* store.list;
      const vaultBefore = [...vault.keys()];
      const failure = yield* store
        .add({
          kind: "opencode-api-key",
          apiKey: Redacted.make("sk-wrong-key"),
          baseUrl: "https://models.example.com/v1",
        })
        .pipe(
          Effect.provideService(FetchHttpClient.Fetch, async () =>
            Response.json({ error: { message: "Invalid key" } }, { status: 401 }),
          ),
          Effect.flip,
        );
      assert.strictEqual(failure._tag, "AccountEndpointError");
      assert.include(failure.message, "rejected the API key");
      assert.deepStrictEqual(yield* store.list, before);
      assert.deepStrictEqual([...vault.keys()], vaultBefore);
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

it("signs a forge account in with its login, and shows why it needs a sign-in", () => {
  const account: AccountRecord = {
    id: AccountId.make("1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d"),
    kind: "gitlab",
    label: "GitLab",
    identity: { host: "gitlab.example.com" },
    state: "needs_sign_in",
    scope: "fleet",
    enabled: true,
    order: 0,
    weight: 1,
    credentialGeneration: 1,
  };
  const refused = AccountStore.applySignInReport(account, {
    status: "unauthenticated",
    detail: "401 Unauthorized",
  });
  assert.strictEqual(refused.state, "needs_sign_in");
  assert.strictEqual(refused.stateDetail, "401 Unauthorized");
  assert.strictEqual(
    AccountStore.applySignInReport(refused, {
      status: "unauthenticated",
      detail: "401 Unauthorized",
    }),
    refused,
  );

  const ready = AccountStore.applySignInReport(refused, {
    status: "authenticated",
    login: "tanuki",
    host: "gitlab.example.com",
  });
  assert.deepStrictEqual(ready, {
    ...account,
    state: "ready",
    label: "tanuki",
    identity: { host: "gitlab.example.com", login: "tanuki" },
    // The sign-in that replaced the vault's credential raised it already.
    credentialGeneration: 1,
  });
});
