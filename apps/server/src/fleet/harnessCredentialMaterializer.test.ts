import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import {
  type AccountId,
  type ProviderInstanceId,
  DEFAULT_SERVER_SETTINGS,
  FLEET_ACCOUNTS_DOMAIN,
  FLEET_SECRETS_DOMAIN,
  type FleetSyncStatus,
  accountIdOfInstance,
  accountInstanceId,
} from "@noli/contracts";
import type { ProviderInstance } from "@noli/provider-core/server/driver";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Digest from "effect/crypto/Digest";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as FetchHttpClient from "effect/http/FetchHttpClient";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as TestClock from "effect/testing/TestClock";

import * as AccountRefresher from "../accounts/AccountRefresher.ts";
import * as AccountStore from "../accounts/AccountStore.ts";
import { AccountRefreshError, type HarnessRefresh } from "../accounts/harnessRefresh.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerConfig from "../config.ts";
import { decodeCodexCredential, encodeCodexCredential } from "../provider/accountApiKey.ts";
import { codexExpiresAt } from "../provider/codexRefresh.ts";
import { codexManagedShadowHome } from "../provider/managedHomes.ts";
import * as ProviderCredentialStore from "../provider/ProviderCredentialStore.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as FleetAccounts from "./FleetAccounts.ts";
import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import * as FleetPolicy from "./FleetPolicy.ts";
import * as FleetSecrets from "./FleetSecrets.ts";
import * as FleetSecretSync from "./FleetSecretSync.ts";
import * as FleetSync from "./FleetSync.ts";
import * as HarnessCredentialMaterializer from "./harnessCredentialMaterializer.ts";

const GROUP = "fleet-test";
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;

/** A Codex access token: a JWT whose `exp` the refresher reads, named so a test can tell them apart. */
const accessToken = (name: string, expiresMs: number) =>
  `h.${Buffer.from(JSON.stringify({ exp: expiresMs / 1000, name })).toString("base64url")}.s`;
const codexRecord = (name: string, expiresMs: number, refreshToken: string) =>
  encodeCodexCredential({
    auth_mode: "chatgpt",
    tokens: { access_token: accessToken(name, expiresMs), refresh_token: refreshToken },
  });
const claudeRecord = new TextEncoder().encode(
  JSON.stringify({
    format: "claude-code",
    data: {
      claudeAiOauth: { accessToken: "claude-access", refreshToken: "claude-rt", expiresAt: HOUR },
    },
  }),
);
const antigravityRecord = new TextEncoder().encode(
  JSON.stringify({
    format: "antigravity",
    data: {
      token: {
        access_token: "agy-access",
        refresh_token: "agy-rt",
        expiry: "1970-01-01T01:00:00.000Z",
      },
    },
  }),
);
const text = (bytes: Uint8Array) => new TextDecoder().decode(bytes);

type MachineServices =
  | AccountStore.AccountStore
  | AccountRefresher.AccountRefresher
  | ProviderHost.ProviderHost
  | FleetSecretSync.FleetSecretSync
  | FleetAccounts.FleetAccounts
  | FleetPolicy.FleetPolicy
  | FleetJournal.FleetJournal
  | FleetIdentity.FleetIdentity
  | ServerConfig.ServerConfig
  | FileSystem.FileSystem
  | Path.Path
  | Digest.Digest;

interface Machine {
  readonly transport: string;
  readonly context: Context.Context<MachineServices>;
  /** Everything this machine's vault holds. */
  readonly vault: Map<string, Uint8Array>;
  /** Accounts whose credential went through the provider host's generation path. */
  readonly writes: Queue.Queue<AccountId>;
  /** Files renamed into place or removed, as the materializer's writes land. */
  readonly files: Queue.Queue<string>;
  readonly status: SubscriptionRef.SubscriptionRef<FleetSyncStatus>;
  /** Each refresh the vendor client ran here. */
  readonly refreshes: Array<AccountId>;
  /** Each instance asked to check its sign-in again. */
  readonly looks: Queue.Queue<ProviderInstanceId>;
}

/** A machine whose vendor client cannot renew (`renews: false`) stands for one that is down. */
const start = (transport: string, seed: number, renews = true) =>
  Effect.gen(function* () {
    const vault = new Map<string, Uint8Array>();
    const writes = yield* Queue.unbounded<AccountId>();
    const files = yield* Queue.unbounded<string>();
    const status = yield* SubscriptionRef.make<FleetSyncStatus>({
      group: GROUP,
      recovering: false,
      peers: [],
    });
    const refreshes: Array<AccountId> = [];
    const looks = yield* Queue.unbounded<ProviderInstanceId>();
    // Every instance still says "sign in", as one built before its sign-in arrived does.
    const layerInstances = Layer.succeed(
      ProviderInstanceRegistry.ProviderInstanceRegistry,
      ProviderInstanceRegistry.ProviderInstanceRegistry.of({
        getInstance: (instanceId) =>
          Effect.succeed({
            snapshot: { getSnapshot: Effect.succeed({ auth: { status: "unauthenticated" } }) },
            refreshModels: () => Queue.offer(looks, instanceId).pipe(Effect.asVoid),
          } as unknown as ProviderInstance),
        listInstances: Effect.succeed([]),
        listUnavailable: Effect.succeed([]),
        streamChanges: Stream.empty,
        subscribeChanges: Effect.die("unused"),
      }),
    );

    const layerVault = Layer.succeed(
      ServerSecretStore.ServerSecretStore,
      ServerSecretStore.ServerSecretStore.of({
        get: (name) => Effect.sync(() => Option.fromUndefinedOr(vault.get(name))),
        set: (name, value) => Effect.sync(() => void vault.set(name, Uint8Array.from(value))),
        remove: (name) => Effect.sync(() => void vault.delete(name)),
        create: () => Effect.die("unused"),
        getOrCreateRandom: (name, bytes) =>
          Effect.sync(() => {
            const value = vault.get(name) ?? crypto.getRandomValues(new Uint8Array(bytes));
            vault.set(name, value);
            return value;
          }),
      }),
    );
    // Reports each file the code under test puts in place or removes.
    const layerFiles = Layer.effect(
      FileSystem.FileSystem,
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        return FileSystem.FileSystem.of({
          ...fs,
          rename: (from, to) => fs.rename(from, to).pipe(Effect.tap(() => Queue.offer(files, to))),
          remove: (file, options) =>
            fs.remove(file, options).pipe(Effect.tap(() => Queue.offer(files, file))),
        });
      }),
    ).pipe(Layer.provide(NodeServices.layer));
    const layerPlatform = Layer.merge(
      Layer.mergeAll(NodeServices.layer, NodeCrypto.layer),
      layerFiles,
    );
    const layerConfig = ServerConfig.layerTest(process.cwd(), { prefix: `fleet-${transport}` });

    // As the live host does: a credential written for an account raises its generation and seals it.
    const layerHost = Layer.effect(
      ProviderHost.ProviderHost,
      Effect.gen(function* () {
        const accounts = yield* AccountStore.AccountStore;
        const config = yield* ServerConfig.ServerConfig;
        const services = yield* Effect.context<
          ServerSecretStore.ServerSecretStore | Digest.Digest
        >();
        return ProviderHost.ProviderHost.of({
          compatibility: () => Effect.undefined,
          paths: {
            cwd: "/",
            baseDir: config.baseDir,
            stateDir: config.stateDir,
            providerStatusCacheDir: config.stateDir,
            attachmentsDir: config.attachmentsDir,
          },
          settings: {
            get: Effect.succeed(DEFAULT_SERVER_SETTINGS),
            withSnapshot: (use) => use(DEFAULT_SERVER_SETTINGS),
            changes: Stream.empty,
            subscribe: Effect.succeed(Stream.empty),
          },
          shouldRunBackgroundWork: () => Effect.succeed(true),
          resolveAttachmentPath: () => null,
          credentials: (namespace, bindingId) =>
            ProviderCredentialStore.make(namespace, bindingId).pipe(
              Effect.map((store) => ({
                binding: store.binding,
                get: store.get.pipe(Effect.orDie),
                set: (bytes: Uint8Array) =>
                  Effect.gen(function* () {
                    yield* store.set(bytes).pipe(Effect.orDie);
                    const accountId = accountIdOfInstance(bindingId);
                    if (accountId === undefined) return;
                    yield* accounts.noteCredentialReplaced(accountId).pipe(Effect.orDie);
                    yield* Queue.offer(writes, accountId);
                  }),
                remove: store.remove.pipe(Effect.orDie),
              })),
              Effect.provide(services),
            ),
        });
      }),
    );
    const layerFleetSync = Layer.succeed(
      FleetSync.FleetSync,
      FleetSync.FleetSync.of({
        status: SubscriptionRef.get(status),
        statusChanges: SubscriptionRef.changes(status),
        serve: () => Effect.die("unused"),
        view: Stream.empty,
        approveKey: () => Effect.die("unused"),
        setGrant: () => Effect.die("unused"),
        resolveConflict: () => Effect.die("unused"),
        setScope: () => Effect.die("unused"),
        syncNow: Effect.void,
      }),
    );
    // Codex's vendor client, faked: a new access token for ten hours and a rotated refresh token.
    const codex: HarnessRefresh = {
      kind: "codex",
      namespace: ProviderCredentialStore.CODEX_CREDENTIAL_NAMESPACE,
      margin: Duration.hours(1),
      expiresAt: codexExpiresAt,
      refresh: ({ accountId, credential }) =>
        Effect.gen(function* () {
          if (!renews) {
            return yield* new AccountRefreshError({ reason: "transient", detail: "Down." });
          }
          refreshes.push(accountId);
          const auth = decodeCodexCredential(credential)!;
          const now = yield* Clock.currentTimeMillis;
          return encodeCodexCredential({
            ...auth,
            tokens: {
              ...auth.tokens,
              access_token: accessToken(`${transport}-renewed`, now + 10 * HOUR),
              refresh_token: `${auth.tokens.refresh_token}-rotated`,
            },
          });
        }),
    };

    const layerBase = FleetJournal.layer.pipe(
      Layer.provideMerge(FleetDatabase.layerMemory),
      Layer.provideMerge(FleetSecrets.layer),
      Layer.provideMerge(FleetIdentity.layerFromSeed(new Uint8Array(32).fill(seed))),
      Layer.provideMerge(layerVault),
    );
    const layer = Layer.mergeAll(
      HarnessCredentialMaterializer.layer,
      AccountRefresher.layerWith([codex]),
    ).pipe(
      Layer.provideMerge(layerHost),
      Layer.provideMerge(layerInstances),
      Layer.provideMerge(layerFleetSync),
      Layer.provideMerge(AccountStore.layer.pipe(Layer.provide(FetchHttpClient.layer))),
      Layer.provideMerge(
        FleetSecretSync.layer.pipe(
          Layer.provideMerge(FleetAccounts.layer),
          Layer.provideMerge(FleetPolicy.layer),
        ),
      ),
      Layer.provideMerge(layerBase),
      Layer.provideMerge(layerConfig),
      Layer.provideMerge(layerPlatform),
    );
    const context = yield* Layer.build(layer).pipe(Effect.orDie);
    return { transport, context, vault, writes, files, status, refreshes, looks } satisfies Machine;
  });

const service = <I extends MachineServices, S>(machine: Machine, key: Context.Key<I, S>) =>
  Context.get(machine.context, key);

const page = (from: Machine, to: Machine) =>
  Effect.gen(function* () {
    const journal = service(from, FleetJournal.FleetJournal);
    const envelope = yield* journal.page({
      authority: yield* service(from, FleetPolicy.FleetPolicy).authority,
      peer: to.transport,
      known: yield* journal.peerFrontier(to.transport),
      accepted: yield* journal.peerAuthors(to.transport),
    });
    yield* service(to, FleetJournal.FleetJournal).receive({
      authority: yield* service(to, FleetPolicy.FleetPolicy).authority,
      peer: from.transport,
      envelope,
    });
    yield* service(to, FleetAccounts.FleetAccounts).applyReceived;
    yield* service(to, FleetSecretSync.FleetSecretSync).applyReceived;
  });

const exchange = (a: Machine, b: Machine) =>
  Effect.gen(function* () {
    for (let round = 0; round < 4; round += 1) {
      yield* page(a, b);
      yield* page(b, a);
    }
  });

const authorOf = (machine: Machine) => service(machine, FleetIdentity.FleetIdentity).author;

/** Two machines in one fleet that share accounts and sign-ins both ways. */
const fleetOf = (aRenews = true) =>
  Effect.gen(function* () {
    const a = yield* start("mesh-0", 1, aRenews);
    const b = yield* start("mesh-1", 2);
    for (const [machine, peer] of [
      [a, b],
      [b, a],
    ] as const) {
      const identity = service(peer, FleetIdentity.FleetIdentity);
      yield* service(machine, FleetPolicy.FleetPolicy).join({
        group: GROUP,
        members: new Map([
          [peer.transport, FleetJournal.fleetMember(peer.transport, identity.publicKey.bytes)!],
        ]),
      });
    }
    yield* exchange(a, b);
    for (const [machine, peer] of [
      [a, b],
      [b, a],
    ] as const) {
      const journal = service(machine, FleetJournal.FleetJournal);
      const authority = yield* service(machine, FleetPolicy.FleetPolicy).authority;
      for (const domain of [FLEET_ACCOUNTS_DOMAIN, FLEET_SECRETS_DOMAIN]) {
        yield* journal.setGrant({ authority, peer: peer.transport, domain, granted: true });
      }
      yield* service(machine, FleetSecretSync.FleetSecretSync).setGrant(peer.transport, true);
    }
    yield* exchange(a, b);
    return [a, b] as const;
  });

const NAMESPACE: Record<"claude" | "codex" | "antigravity", string> = {
  claude: ProviderCredentialStore.CLAUDE_CREDENTIAL_NAMESPACE,
  codex: ProviderCredentialStore.CODEX_CREDENTIAL_NAMESPACE,
  antigravity: ProviderCredentialStore.ANTIGRAVITY_CREDENTIAL_NAMESPACE,
};

/** A sign-in on `machine`: the account is added, its record lands in the vault, and it is ready. */
const signIn = (machine: Machine, kind: keyof typeof NAMESPACE, record: Uint8Array) =>
  Effect.gen(function* () {
    const store = service(machine, AccountStore.AccountStore);
    const account = yield* store.add({ kind });
    const credentials = yield* service(machine, ProviderHost.ProviderHost).credentials(
      NAMESPACE[kind],
      accountInstanceId(account.id),
    );
    yield* credentials.set(record);
    yield* takeWrite(machine, account.id);
    yield* store.reportSignIn(account.id, { status: "authenticated" });
    return account.id;
  });

const takeWrite = (machine: Machine, accountId: AccountId) =>
  Queue.take(machine.writes).pipe(
    Effect.repeat({ until: (written) => written === accountId }),
    Effect.asVoid,
  );

/** Waits until every one of `files` was put in place or removed, in any order. */
const takeFiles = (machine: Machine, ...files: ReadonlyArray<string>) =>
  Effect.gen(function* () {
    const pending = new Set(files);
    while (pending.size > 0) pending.delete(yield* Queue.take(machine.files));
  });

/** Waits until the machine shows the account ready, as its refresher follows it. */
const awaitReady = (machine: Machine, accountId: AccountId) =>
  service(machine, AccountStore.AccountStore).changes.pipe(
    Stream.filter((list) =>
      list.some((account) => account.id === accountId && account.state === "ready"),
    ),
    Stream.runHead,
  );

const vaultRecord = (machine: Machine, kind: keyof typeof NAMESPACE, accountId: AccountId) => {
  const stored = machine.vault.get(`account:${accountId}:${NAMESPACE[kind]}`);
  return stored === undefined ? undefined : text(stored);
};
const vaultTokens = (machine: Machine, accountId: AccountId) =>
  JSON.parse(vaultRecord(machine, "codex", accountId)!).data.tokens;

const codexAuthPath = (machine: Machine, accountId: AccountId) =>
  service(machine, Path.Path).join(
    codexManagedShadowHome(
      service(machine, Path.Path),
      service(machine, ServerConfig.ServerConfig).stateDir,
      accountInstanceId(accountId),
    ),
    "auth.json",
  );

const antigravityTokenPath = (machine: Machine, accountId: AccountId) =>
  HarnessCredentialMaterializer.accountAntigravityLaunchTokenPath(
    service(machine, ServerConfig.ServerConfig).stateDir,
    accountId,
  ).pipe(Effect.provide(machine.context), Effect.orDie);

const readFile = (machine: Machine, file: string) =>
  service(machine, FileSystem.FileSystem).readFileString(file).pipe(Effect.option);

const holderOf = (machine: Machine, accountId: AccountId) =>
  service(machine, FleetSecretSync.FleetSecretSync).leases.pipe(
    Effect.map((leases) => leases.get(accountId)),
  );

/** The fleet worker's view of `peer`: reachable after an exchange, or failing. */
const seePeer = (machine: Machine, peer: Machine, reachable: boolean) =>
  SubscriptionRef.set(machine.status, {
    group: GROUP,
    recovering: false,
    peers: [
      {
        transport: peer.transport,
        direction: "server",
        name: peer.transport,
        author: authorOf(peer),
        problem: reachable ? null : "unreachable",
        lastExchangeMs: reachable ? 1 : null,
      },
    ],
  });

const refreshIfDue = (machine: Machine, accountId: AccountId) =>
  service(machine, AccountRefresher.AccountRefresher).refreshIfDue(accountId);

it.effect(
  "a sign-in on one machine reaches the other without its refresh token, with launch material",
  () =>
    Effect.scoped(
      Effect.gen(function* () {
        const [a, b] = yield* fleetOf();
        const codex = yield* signIn(a, "codex", codexRecord("a-1", 3 * HOUR, "codex-rt"));
        const antigravity = yield* signIn(a, "antigravity", antigravityRecord);
        const claude = yield* signIn(a, "claude", claudeRecord);
        yield* exchange(a, b);

        const authPath = codexAuthPath(b, codex);
        const tokenPath = yield* antigravityTokenPath(b, antigravity);
        yield* takeFiles(b, authPath, tokenPath);
        // Only Antigravity holds "sign in" from when it was built, so only it is asked again.
        assert.strictEqual(yield* Queue.take(b.looks), accountInstanceId(antigravity));
        assert.strictEqual(yield* Queue.size(b.looks), 0);

        const auth = JSON.parse(Option.getOrThrow(yield* readFile(b, authPath)));
        assert.strictEqual(auth.tokens.access_token, accessToken("a-1", 3 * HOUR));
        assert.strictEqual(auth.tokens.refresh_token, "");
        const token = JSON.parse(Option.getOrThrow(yield* readFile(b, tokenPath)));
        assert.strictEqual(token.token.access_token, "agy-access");
        assert.notProperty(token.token, "refresh_token");

        // B's vault keeps each record access-only; A, the lease holder, keeps the full one.
        assert.strictEqual(vaultTokens(b, codex).refresh_token, "");
        assert.notProperty(
          JSON.parse(vaultRecord(b, "claude", claude)!).data.claudeAiOauth,
          "refreshToken",
        );
        assert.strictEqual(
          JSON.parse(vaultRecord(b, "claude", claude)!).data.claudeAiOauth.accessToken,
          "claude-access",
        );
        assert.notProperty(
          JSON.parse(vaultRecord(b, "antigravity", antigravity)!).data.token,
          "refresh_token",
        );
        for (const value of b.vault.values()) {
          for (const secret of ["codex-rt", "claude-rt", "agy-rt"]) {
            assert.notInclude(text(value), secret);
          }
        }
        assert.include(vaultRecord(a, "codex", codex)!, "codex-rt");
        assert.strictEqual((yield* holderOf(b, codex))?.holder, authorOf(a));
      }),
    ),
);

it.effect("only the lease holder renews, and the other machine follows its new token", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = yield* fleetOf();
      const codex = yield* signIn(a, "codex", codexRecord("a-1", 3 * HOUR, "codex-rt"));
      yield* exchange(a, b);
      const authPath = codexAuthPath(b, codex);
      yield* takeFiles(b, authPath);
      yield* awaitReady(b, codex);
      yield* seePeer(b, a, true);

      // Within a minute of expiry, but the holder is reachable: B waits for it.
      yield* TestClock.adjust(3 * HOUR - MINUTE);
      assert.strictEqual(yield* refreshIfDue(b, codex), "not_due");
      assert.deepStrictEqual(b.refreshes, []);

      // A renews on its own schedule or now, once either way.
      yield* refreshIfDue(a, codex);
      assert.deepStrictEqual(a.refreshes, [codex]);
      const renewed = vaultTokens(a, codex);
      assert.notStrictEqual(renewed.access_token, accessToken("a-1", 3 * HOUR));
      assert.strictEqual(renewed.refresh_token, "codex-rt-rotated");
      yield* exchange(a, b);
      yield* takeFiles(b, authPath);

      const auth = JSON.parse(Option.getOrThrow(yield* readFile(b, authPath)));
      assert.strictEqual(auth.tokens.access_token, renewed.access_token);
      assert.strictEqual(auth.tokens.refresh_token, "");
      assert.strictEqual(vaultTokens(b, codex).access_token, renewed.access_token);
      assert.strictEqual(vaultTokens(b, codex).refresh_token, "");
      assert.deepStrictEqual(b.refreshes, []);
    }),
  ),
);

it.effect("takes the lease over once the holder is unreachable past the lease, near expiry", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = yield* fleetOf(false);
      // Already within the pull window when it arrives.
      const codex = yield* signIn(a, "codex", codexRecord("a-1", MINUTE, "codex-rt"));
      yield* exchange(a, b);
      yield* takeFiles(b, codexAuthPath(b, codex));
      yield* awaitReady(b, codex);
      yield* seePeer(b, a, false);

      assert.strictEqual(yield* refreshIfDue(b, codex), "not_due");
      yield* TestClock.adjust(14 * MINUTE);
      assert.strictEqual(yield* refreshIfDue(b, codex), "not_due");
      assert.deepStrictEqual(b.refreshes, []);

      // Unreachable for more than fifteen minutes: B claims the next epoch, lets the claim
      // settle, and renews, once.
      yield* TestClock.adjust(2 * MINUTE);
      assert.strictEqual(yield* refreshIfDue(b, codex), "not_due");
      assert.deepStrictEqual(b.refreshes, []);
      yield* TestClock.adjust(MINUTE);
      yield* refreshIfDue(b, codex);
      assert.deepStrictEqual(b.refreshes, [codex]);
      const lease = yield* holderOf(b, codex);
      assert.strictEqual(lease?.holder, authorOf(b));
      assert.strictEqual(lease?.epoch, 2);
      const renewed = vaultTokens(b, codex);
      assert.strictEqual(renewed.refresh_token, "codex-rt-rotated");

      // A comes back: it follows the new holder and keeps only the access token.
      yield* exchange(a, b);
      assert.strictEqual((yield* holderOf(a, codex))?.holder, authorOf(b));
      assert.strictEqual(vaultTokens(a, codex).access_token, renewed.access_token);
      assert.strictEqual(vaultTokens(a, codex).refresh_token, "");
      assert.deepStrictEqual(a.refreshes, []);
    }),
  ),
);

it.effect("a withdrawn account's launch material leaves the other machine", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = yield* fleetOf();
      const codex = yield* signIn(a, "codex", codexRecord("a-1", 3 * HOUR, "codex-rt"));
      const antigravity = yield* signIn(a, "antigravity", antigravityRecord);
      yield* exchange(a, b);
      const authPath = codexAuthPath(b, codex);
      const tokenPath = yield* antigravityTokenPath(b, antigravity);
      yield* takeFiles(b, authPath, tokenPath);

      const store = service(a, AccountStore.AccountStore);
      for (const id of [codex, antigravity] as const) {
        yield* store.update({ id, scope: "this_machine" });
      }
      yield* exchange(a, b);
      yield* takeFiles(b, authPath, tokenPath);

      assert.isTrue(Option.isNone(yield* readFile(b, authPath)));
      assert.isTrue(Option.isNone(yield* readFile(b, tokenPath)));
      assert.isUndefined(vaultRecord(b, "codex", codex));
      assert.isUndefined(vaultRecord(b, "antigravity", antigravity));
      // Kept on A alone, the account is its own lease again.
      assert.include(vaultRecord(a, "codex", codex)!, "codex-rt");
      assert.deepStrictEqual(
        yield* service(a, FleetSecretSync.FleetSecretSync).refreshRight(codex),
        { _tag: "Local" },
      );
    }),
  ),
);
