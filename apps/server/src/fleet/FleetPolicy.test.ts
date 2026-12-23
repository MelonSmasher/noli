import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import {
  DEFAULT_SERVER_SETTINGS,
  FLEET_ACCOUNTS_DOMAIN,
  FLEET_GATED_CAPABILITIES,
  FLEET_POLICY_DOMAIN,
  type FleetDesiredValue,
  type FleetEnvelope,
  type ManagedPolicyDocument,
  type McpServerConfig,
  type ServerSettings,
} from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerConfig from "../config.ts";
import * as SqlitePersistence from "../persistence/Sqlite.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import * as ServerSettingsModule from "../serverSettings.ts";
import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import * as FleetPolicy from "./FleetPolicy.ts";

const GROUP = "fleet-test";
const seedOf = (byte: number) => new Uint8Array(32).fill(byte);
const set = (value: unknown) => ({ mode: "set", value }) as FleetDesiredValue;

const layerFleet = (seed: Uint8Array) =>
  FleetPolicy.layer.pipe(
    Layer.provideMerge(FleetJournal.layer),
    Layer.provideMerge(FleetDatabase.layerMemory),
    Layer.provideMerge(FleetIdentity.layerFromSeed(seed)),
  );

interface Machine {
  readonly transport: string;
  readonly policy: FleetPolicy.FleetPolicy["Service"];
  readonly journal: FleetJournal.FleetJournal["Service"];
  readonly db: FleetDatabase.FleetDatabase["Service"];
  readonly identity: FleetIdentity.FleetIdentity["Service"];
}

const start = (transport: string, seed: Uint8Array) =>
  Effect.gen(function* () {
    const context = yield* Layer.build(layerFleet(seed));
    return yield* Effect.gen(function* () {
      const machine: Machine = {
        transport,
        policy: yield* FleetPolicy.FleetPolicy,
        journal: yield* FleetJournal.FleetJournal,
        db: yield* FleetDatabase.FleetDatabase,
        identity: yield* FleetIdentity.FleetIdentity,
      };
      return machine;
    }).pipe(Effect.provide(context));
  });

const join = (machine: Machine, peers: ReadonlyArray<Machine>) =>
  machine.policy.join({
    group: GROUP,
    members: new Map(
      peers.map((peer) => [
        peer.transport,
        FleetJournal.fleetMember(peer.transport, peer.identity.publicKey.bytes)!,
      ]),
    ),
  });

const send = (from: Machine, to: Machine) =>
  Effect.gen(function* () {
    const envelope: FleetEnvelope = yield* from.journal.page({
      authority: yield* from.policy.authority,
      peer: to.transport,
      known: yield* from.journal.peerFrontier(to.transport),
      accepted: yield* from.journal.peerAuthors(to.transport),
    });
    yield* to.journal.receive({
      authority: yield* to.policy.authority,
      peer: from.transport,
      envelope,
    });
    yield* to.policy.applyReceived;
  });

const sync = (a: Machine, b: Machine) =>
  Effect.gen(function* () {
    for (let round = 0; round < 3; round += 1) {
      yield* send(a, b);
      yield* send(b, a);
    }
  });

const policyKeys = (machine: Machine) =>
  machine.db.sql<{ readonly key: string }>`SELECT key FROM ops ORDER BY seq`.pipe(
    Effect.map((rows) => rows.map((row) => row.key)),
  );

it("lays the file, then the fleet, then this machine's profile; local-only fields stay the file's", () => {
  const baseline: ServerSettings = {
    ...DEFAULT_SERVER_SETTINGS,
    branchNamePrefix: "file",
    worktreesDirectory: "/from/file",
    snoozeLimitedThreads: true,
  };
  const snapshot: FleetPolicy.FleetPolicySnapshot = {
    fleet: new Map<string, FleetDesiredValue>([
      ["/branchNamePrefix", set("fleet")],
      ["/reviewGuidesEnabled", set(true)],
      ["/snoozeLimitedThreads", { mode: "default" }],
      ["/worktreesDirectory", set("/from/fleet")],
      ["/newerSetting", set("x")],
      [
        "/defaultModelSelection",
        set({ instanceId: "account-6f1d3c2b-8a4e-4f5d-9c7b-0e1a2b3c4d5e", model: "m" }),
      ],
    ]),
    machine: new Map<string, FleetDesiredValue>([
      ["/branchNamePrefix", set("mine")],
      ["/reviewGuidesEnabled", { mode: "inherit" }],
    ]),
    excluded: new Set(),
  };
  const shown = FleetPolicy.applyPolicySnapshot(baseline, snapshot);
  assert.strictEqual(shown.branchNamePrefix, "mine");
  assert.isTrue(shown.reviewGuidesEnabled);
  assert.strictEqual(shown.snoozeLimitedThreads, DEFAULT_SERVER_SETTINGS.snoozeLimitedThreads);
  assert.strictEqual(shown.worktreesDirectory, "/from/file");
  assert.isFalse("newerSetting" in shown);
  // An instance id names one account everywhere, so a selection applies even before it exists here.
  assert.strictEqual(
    shown.defaultModelSelection?.instanceId,
    "account-6f1d3c2b-8a4e-4f5d-9c7b-0e1a2b3c4d5e",
  );
  assert.strictEqual(
    FleetPolicy.applyPolicySnapshot(baseline, FleetPolicy.EMPTY_POLICY_SNAPSHOT),
    baseline,
  );
});

it.effect("appends a changed portable field and never a local-only one", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const a = yield* start("mesh-a", seedOf(1));
      const stored: ServerSettings = { ...DEFAULT_SERVER_SETTINGS, branchNamePrefix: "file" };
      const after: ServerSettings = {
        ...stored,
        branchNamePrefix: "team",
        worktreesDirectory: "/new/worktrees",
        githubStarPromptDismissed: true,
      };
      const written = yield* a.policy.recordSettingsEdit({ before: stored, after, stored });
      assert.strictEqual(written.branchNamePrefix, "file");
      assert.strictEqual(written.worktreesDirectory, "/new/worktrees");
      assert.isTrue(written.githubStarPromptDismissed);
      assert.deepEqual(yield* policyKeys(a), ["/branchNamePrefix"]);
      assert.deepEqual((yield* a.policy.snapshot).fleet.get("/branchNamePrefix"), set("team"));

      // Nothing portable changed: nothing is signed.
      yield* a.policy.recordSettingsEdit({
        before: stored,
        after: { ...stored, githubStarPromptDismissed: false },
        stored,
      });
      assert.deepEqual(yield* policyKeys(a), ["/branchNamePrefix"]);
    }),
  ),
);

it.effect("puts an edit where the user chose: this machine, or every machine", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const a = yield* start("mesh-a", seedOf(1));
      const stored: ServerSettings = DEFAULT_SERVER_SETTINGS;
      const edit = (branchNamePrefix: string, scope: "machine" | "fleet") =>
        Effect.gen(function* () {
          const before = FleetPolicy.applyPolicySnapshot(stored, yield* a.policy.snapshot);
          yield* a.policy.recordSettingsEdit({
            before,
            after: { ...before, branchNamePrefix },
            stored,
            scope,
          });
          return yield* a.policy.snapshot;
        });
      // "Only on this machine" never reaches the fleet's value.
      const mine = yield* edit("mine", "machine");
      assert.deepEqual(mine.machine.get("/branchNamePrefix"), set("mine"));
      assert.isUndefined(mine.fleet.get("/branchNamePrefix"));
      // "All my machines" sets the fleet's value and this machine follows it again.
      const all = yield* edit("team", "fleet");
      assert.deepEqual(all.fleet.get("/branchNamePrefix"), set("team"));
      assert.deepEqual(all.machine.get("/branchNamePrefix"), { mode: "inherit" });
      assert.strictEqual(FleetPolicy.applyPolicySnapshot(stored, all).branchNamePrefix, "team");

      // This machine already shows the value every machine should get, from its own layer: the
      // fleet's value still changes.
      yield* edit("mine", "machine");
      const before = FleetPolicy.applyPolicySnapshot(stored, yield* a.policy.snapshot);
      assert.strictEqual(before.branchNamePrefix, "mine");
      yield* a.policy.recordSettingsEdit({
        before,
        after: before,
        stored,
        scope: "fleet",
        requested: ["branchNamePrefix"],
      });
      const shared = yield* a.policy.snapshot;
      assert.deepEqual(shared.fleet.get("/branchNamePrefix"), set("mine"));
      assert.deepEqual(shared.machine.get("/branchNamePrefix"), { mode: "inherit" });

      // The same edit again finds every layer already holding it and signs nothing.
      const signed = (yield* policyKeys(a)).length;
      const current = FleetPolicy.applyPolicySnapshot(stored, yield* a.policy.snapshot);
      yield* a.policy.recordSettingsEdit({
        before: current,
        after: current,
        stored,
        scope: "fleet",
        requested: ["branchNamePrefix"],
      });
      assert.strictEqual((yield* policyKeys(a)).length, signed);
    }),
  ),
);

it.effect(
  "editing MCP servers keeps the shared ones a machine-only server of that name hides",
  () =>
    Effect.scoped(
      Effect.gen(function* () {
        const a = yield* start("a", seedOf(1));
        const author = a.identity.author;
        const server = (command: string, machineOnly?: boolean): McpServerConfig => ({
          enabled: true,
          transport: { type: "stdio", command, args: [], env: [] },
          ...(machineOnly === undefined ? {} : { machineOnly }),
        });
        const commands = (desired: FleetDesiredValue | undefined) =>
          desired?.mode === "set"
            ? Object.fromEntries(
                Object.entries(desired.value as Record<string, McpServerConfig>).map(
                  ([name, { transport }]) => [
                    name,
                    transport.type === "stdio" && transport.command,
                  ],
                ),
              )
            : undefined;
        const field = "/mcpServers";
        let stored: ServerSettings = {
          ...DEFAULT_SERVER_SETTINGS,
          mcpServers: { tool: server("here", true) },
        };
        const write = (mcpServers: ServerSettings["mcpServers"], scope?: "fleet") =>
          Effect.gen(function* () {
            const before = FleetPolicy.applyPolicySnapshot(stored, yield* a.policy.snapshot);
            stored = yield* a.policy.recordSettingsEdit({
              before,
              after: { ...before, mcpServers },
              stored,
              ...(scope === undefined ? {} : { scope, requested: ["mcpServers"] }),
            });
          });
        yield* a.policy.edit({ field, desired: set({ tool: server("theirs") }), scope: "fleet" });

        yield* write({ tool: server("here", true), other: server("other") });
        assert.deepEqual(commands((yield* a.policy.snapshot).fleet.get(field)), {
          tool: "theirs",
          other: "other",
        });

        // Sharing the hiding server replaces theirs; keeping it here again takes it from the others.
        yield* write({ tool: server("here"), other: server("other") });
        assert.deepEqual(commands((yield* a.policy.snapshot).fleet.get(field)), {
          tool: "here",
          other: "other",
        });
        yield* write({ tool: server("here", true), other: server("other") });
        assert.deepEqual(commands((yield* a.policy.snapshot).fleet.get(field)), { other: "other" });

        // A machine the fleet's list skips writes both lists; each keeps its own hidden server.
        yield* a.policy.edit({ field, desired: set({ tool: server("theirs") }), scope: "fleet" });
        yield* a.policy.edit({ field, desired: set({ tool: server("mine") }), scope: "machine" });
        yield* a.policy.setTargets({ setting: "mcpServers", except: [author] });
        yield* write({ tool: server("here", true), new: server("new") }, "fleet");
        const both = yield* a.policy.snapshot;
        assert.deepEqual(commands(both.fleet.get(field)), { tool: "theirs", new: "new" });
        assert.deepEqual(commands(both.machine.get(field)), { tool: "mine", new: "new" });
      }),
    ),
);

it.effect("shares a fractional value and shows it back as the number it was", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const a = yield* start("mesh-a", seedOf(1));
      const stored: ServerSettings = DEFAULT_SERVER_SETTINGS;
      const after: ServerSettings = { ...stored, sidebarAutoSettleAfterDays: 1.5 };
      yield* a.policy.recordSettingsEdit({ before: stored, after, stored });
      const shown = FleetPolicy.applyPolicySnapshot(stored, yield* a.policy.snapshot);
      assert.strictEqual(shown.sidebarAutoSettleAfterDays, 1.5);
    }),
  ),
);

it.effect("moves a theme and when it was set between layers together", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const a = yield* start("mesh-a", seedOf(1));
      const shown: ServerSettings = {
        ...DEFAULT_SERVER_SETTINGS,
        defaultTheme: "solarized",
        defaultThemeSetAt: "2026-12-01T00:00:00.000Z",
        defaultAppearance: "dark",
        defaultAppearanceSetAt: "2026-12-02T00:00:00.000Z",
      };
      yield* a.policy.setScope({ setting: "defaultTheme", scope: "machine", shown });
      const machine = (yield* a.policy.snapshot).machine;
      assert.deepEqual(machine.get("/defaultTheme"), set("solarized"));
      assert.deepEqual(machine.get("/defaultThemeSetAt"), set("2026-12-01T00:00:00.000Z"));
      assert.isUndefined(machine.get("/defaultAppearance"));

      yield* a.policy.setScope({ setting: "defaultAppearanceSetAt", scope: "machine", shown });
      yield* a.policy.setScope({ setting: "defaultThemeSetAt", scope: "fleet", shown });
      const after = (yield* a.policy.snapshot).machine;
      assert.deepEqual(after.get("/defaultTheme"), { mode: "inherit" });
      assert.deepEqual(after.get("/defaultThemeSetAt"), { mode: "inherit" });
      assert.deepEqual(after.get("/defaultAppearance"), set("dark"));
      assert.deepEqual(after.get("/defaultAppearanceSetAt"), set("2026-12-02T00:00:00.000Z"));
    }),
  ),
);

it.effect("republishes solo choices on joining, then shows a conflict until one is chosen", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const a = yield* start("mesh-a", seedOf(1));
      const b = yield* start("mesh-b", seedOf(2));
      yield* a.policy.edit({ field: "/reviewGuidesEnabled", desired: set(true), scope: "fleet" });
      yield* join(a, [b]);
      yield* join(b, [a]);
      yield* sync(a, b);
      assert.deepEqual((yield* b.policy.snapshot).fleet.get("/reviewGuidesEnabled"), set(true));

      yield* a.policy.edit({ field: "/branchNamePrefix", desired: set("alpha"), scope: "fleet" });
      yield* b.policy.edit({ field: "/branchNamePrefix", desired: set("beta"), scope: "fleet" });
      yield* sync(a, b);
      for (const machine of [a, b]) {
        const conflicts = yield* machine.policy.conflicts;
        assert.strictEqual(conflicts.length, 1);
        assert.strictEqual(conflicts[0]?.field, "/branchNamePrefix");
        assert.strictEqual(conflicts[0]?.candidates.length, 2);
        // Disagreeing heads leave the file's value in effect.
        assert.isUndefined((yield* machine.policy.snapshot).fleet.get("/branchNamePrefix"));
      }

      const [conflict] = yield* a.policy.conflicts;
      const beta = conflict!.candidates.find(
        (candidate) => candidate.id.author === b.identity.author,
      )!;
      yield* a.policy.resolveConflict({
        profile: "fleet",
        field: "/branchNamePrefix",
        choice: beta.id,
      });
      yield* sync(a, b);
      for (const machine of [a, b]) {
        assert.deepEqual(yield* machine.policy.conflicts, []);
        assert.deepEqual(
          (yield* machine.policy.snapshot).fleet.get("/branchNamePrefix"),
          set("beta"),
        );
      }
    }),
  ),
);

it.effect("refuses gated paths until every member holding the domain advertised them", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const a = yield* start("mesh-a", seedOf(1));
      const b = yield* start("mesh-b", seedOf(2));
      const c = yield* start("mesh-c", seedOf(3));
      yield* join(a, [b, c]);
      assert.deepEqual(yield* a.policy.capabilities, { targets: false, client: false });
      const refused = yield* Effect.flip(
        a.policy.edit({
          field: "/targets/branchNamePrefix",
          desired: set({ except: [] }),
          scope: "fleet",
        }),
      );
      assert.strictEqual(refused._tag, "FleetRpcError");
      if (refused._tag !== "FleetRpcError") return;
      assert.strictEqual(refused.reason, "invalid");
      assert.strictEqual(refused.capability, "targets");
      assert.strictEqual(
        refused.message,
        "A paired machine needs updating before this can be shared.",
      );
      assert.deepEqual(yield* policyKeys(a), []);

      yield* a.policy.advertise("mesh-b", FLEET_GATED_CAPABILITIES);
      yield* a.policy.advertise("mesh-c", ["targets"]);
      assert.deepEqual(yield* a.policy.capabilities, { targets: true, client: false });

      // A member this machine shares no policy with never receives the path, so it does not count.
      yield* a.journal.setGrant({
        authority: yield* a.policy.authority,
        peer: "mesh-c",
        domain: FLEET_POLICY_DOMAIN,
        granted: false,
      });
      assert.deepEqual(yield* a.policy.capabilities, { targets: true, client: true });

      // Accounts count only the members granted accounts, which none is by default.
      assert.isTrue(yield* a.policy.supports("accounts.endpoint", FLEET_ACCOUNTS_DOMAIN));
      yield* a.journal.setGrant({
        authority: yield* a.policy.authority,
        peer: "mesh-c",
        domain: FLEET_ACCOUNTS_DOMAIN,
        granted: true,
      });
      assert.isFalse(yield* a.policy.supports("accounts.endpoint", FLEET_ACCOUNTS_DOMAIN));

      // A peer that probes again without the capability blocks the path again.
      yield* a.policy.advertise("mesh-b", []);
      assert.deepEqual(yield* a.policy.capabilities, { targets: false, client: false });
    }),
  ),
);

const pairAll = (machines: ReadonlyArray<Machine>) =>
  Effect.gen(function* () {
    for (const machine of machines) {
      const peers = machines.filter((peer) => peer !== machine);
      yield* join(machine, peers);
      for (const peer of peers) {
        yield* machine.policy.advertise(peer.transport, FLEET_GATED_CAPABILITIES);
      }
    }
  });

const fileWith = (branchNamePrefix: string): ServerSettings => ({
  ...DEFAULT_SERVER_SETTINGS,
  branchNamePrefix,
});

const shownOn = (machine: Machine, file: ServerSettings) =>
  machine.policy.snapshot.pipe(
    Effect.map((snapshot) => FleetPolicy.applyPolicySnapshot(file, snapshot).branchNamePrefix),
  );

it.effect(
  "an excluded machine keeps its own value and edits it there; a new machine is included",
  () =>
    Effect.scoped(
      Effect.gen(function* () {
        const a = yield* start("mesh-a", seedOf(1));
        const b = yield* start("mesh-b", seedOf(2));
        yield* pairAll([a, b]);
        yield* sync(a, b);
        yield* a.policy.edit({ field: "/branchNamePrefix", desired: set("team"), scope: "fleet" });
        yield* a.policy.setTargets({ setting: "branchNamePrefix", except: [b.identity.author] });
        yield* sync(a, b);
        assert.strictEqual(yield* shownOn(a, fileWith("file-a")), "team");
        assert.strictEqual(yield* shownOn(b, fileWith("file-b")), "file-b");

        // Choosing the same machines again signs nothing.
        const signed = (yield* policyKeys(a)).length;
        yield* a.policy.setTargets({ setting: "branchNamePrefix", except: [b.identity.author] });
        assert.strictEqual((yield* policyKeys(a)).length, signed);

        // B's own edit stays B's: the fleet's value is untouched for everyone else.
        const before = FleetPolicy.applyPolicySnapshot(
          fileWith("file-b"),
          yield* b.policy.snapshot,
        );
        yield* b.policy.recordSettingsEdit({
          before,
          after: { ...before, branchNamePrefix: "b-only" },
          stored: fileWith("file-b"),
        });
        yield* sync(a, b);
        assert.deepEqual(
          (yield* b.policy.snapshot).machine.get("/branchNamePrefix"),
          set("b-only"),
        );
        assert.strictEqual(yield* shownOn(b, fileWith("file-b")), "b-only");
        assert.deepEqual((yield* a.policy.snapshot).fleet.get("/branchNamePrefix"), set("team"));
        assert.deepEqual(yield* a.policy.overrides, [
          { setting: "branchNamePrefix", machines: [b.identity.author] },
        ]);

        const c = yield* start("mesh-c", seedOf(3));
        yield* pairAll([a, b, c]);
        yield* sync(a, c);
        yield* sync(b, c);
        assert.strictEqual(yield* shownOn(c, fileWith("file-c")), "team");

        // Including B again still leaves its own value in place until it hands it back.
        yield* a.policy.setTargets({ setting: "branchNamePrefix", except: [] });
        yield* sync(a, b);
        assert.strictEqual((yield* b.policy.snapshot).excluded.size, 0);
        assert.strictEqual(yield* shownOn(b, fileWith("file-b")), "b-only");
      }),
    ),
);

it.effect("a theme's machines move with when it was set", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const a = yield* start("mesh-a", seedOf(1));
      yield* a.policy.setTargets({ setting: "defaultTheme", except: ["m2", "m1", "m2"] });
      const fleet = (yield* a.policy.snapshot).fleet;
      for (const field of ["/targets/defaultTheme", "/targets/defaultThemeSetAt"]) {
        assert.deepEqual(fleet.get(field), set({ except: ["m1", "m2"] }));
      }
    }),
  ),
);

const clientOn = (machine: Machine) =>
  machine.policy.snapshot.pipe(Effect.map(FleetPolicy.appliedClientSettings));

it.effect(
  "a client setting waits for every member to understand it, then follows the fleet's machines",
  () =>
    Effect.scoped(
      Effect.gen(function* () {
        const a = yield* start("mesh-a", seedOf(1));
        const b = yield* start("mesh-b", seedOf(2));
        yield* join(a, [b]);
        yield* a.policy.advertise("mesh-b", ["targets"]);
        const refused = yield* Effect.flip(
          a.policy.setClientSettings([{ setting: "confirmQuit", value: "hold" }]),
        );
        assert.strictEqual(refused.reason, "invalid");
        assert.strictEqual(refused.capability, "client");
        assert.deepEqual(yield* policyKeys(a), []);

        yield* pairAll([a, b]);
        yield* sync(a, b);
        yield* a.policy.setClientSettings([
          { setting: "confirmQuit", value: "hold" },
          { setting: "browserDefaultZoomFactor", value: 1.25 },
        ]);
        // The value already in effect is not signed again.
        yield* a.policy.setClientSettings([{ setting: "confirmQuit", value: "hold" }]);
        assert.deepEqual(yield* policyKeys(a), [
          "/client/confirmQuit",
          "/client/browserDefaultZoomFactor",
        ]);
        yield* sync(a, b);
        assert.deepEqual(yield* clientOn(b), [
          { setting: "browserDefaultZoomFactor", value: 1.25 },
          { setting: "confirmQuit", value: "hold" },
        ]);

        // A value that is not the setting's is refused before anything is signed.
        const invalid = yield* Effect.flip(
          a.policy.setClientSettings([{ setting: "confirmQuit", value: "sometimes" }]),
        );
        assert.strictEqual(invalid.reason, "invalid");

        yield* a.policy.setTargets({ setting: "client/confirmQuit", except: [b.identity.author] });
        yield* sync(a, b);
        assert.deepEqual(yield* clientOn(b), [
          { setting: "browserDefaultZoomFactor", value: 1.25 },
        ]);
        // An excluded machine's edit stays its own.
        yield* b.policy.setClientSettings([{ setting: "confirmQuit", value: "direct" }]);
        yield* sync(a, b);
        assert.deepEqual((yield* clientOn(b)).at(-1), { setting: "confirmQuit", value: "direct" });
        assert.deepEqual((yield* clientOn(a)).at(-1), { setting: "confirmQuit", value: "hold" });
      }),
    ),
);

it.effect("concurrent target edits stay a visible conflict and leave every machine included", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const a = yield* start("mesh-a", seedOf(1));
      const b = yield* start("mesh-b", seedOf(2));
      yield* pairAll([a, b]);
      yield* sync(a, b);
      yield* a.policy.edit({ field: "/branchNamePrefix", desired: set("team"), scope: "fleet" });
      yield* sync(a, b);
      yield* a.policy.setTargets({ setting: "branchNamePrefix", except: [b.identity.author] });
      yield* b.policy.setTargets({ setting: "branchNamePrefix", except: [a.identity.author] });
      yield* sync(a, b);
      for (const machine of [a, b]) {
        const conflicts = yield* machine.policy.conflicts;
        assert.deepEqual(
          conflicts.map((conflict) => conflict.field),
          ["/targets/branchNamePrefix"],
        );
        assert.strictEqual((yield* machine.policy.snapshot).excluded.size, 0);
        assert.strictEqual(yield* shownOn(machine, fileWith("file")), "team");
      }

      // Choosing a set again ends the conflict.
      yield* a.policy.setTargets({ setting: "branchNamePrefix", except: [b.identity.author] });
      yield* sync(a, b);
      assert.deepEqual(yield* b.policy.conflicts, []);
      assert.strictEqual(yield* shownOn(b, fileWith("file-b")), "file-b");
    }),
  ),
);

it.effect("an old peer blocks choosing machines", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const a = yield* start("mesh-a", seedOf(1));
      const b = yield* start("mesh-b", seedOf(2));
      yield* join(a, [b]);
      yield* a.policy.advertise("mesh-b", []);
      const refused = yield* Effect.flip(
        a.policy.setTargets({ setting: "branchNamePrefix", except: [b.identity.author] }),
      );
      assert.strictEqual(refused.reason, "invalid");
      assert.strictEqual(refused.capability, "targets");
      assert.deepEqual(yield* policyKeys(a), []);
    }),
  ),
);

const layerSettings = (policy?: ManagedPolicyDocument) =>
  ServerSettingsModule.layer.pipe(
    Layer.provideMerge(layerFleet(seedOf(1))),
    Layer.provideMerge(ServerSecretStore.layer),
    Layer.provide(ManagedPolicy.layerTest(policy)),
    Layer.provideMerge(Layer.fresh(SqlitePersistence.layerMemory)),
    Layer.provideMerge(
      Layer.fresh(ServerConfig.layerTest(process.cwd(), { prefix: "noli-fleet-settings-test-" })),
    ),
  );

it.layer(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer))("settings over the fleet", (it) => {
  it.effect("writes local-only fields to settings.json and replicated ones to the journal", () =>
    Effect.gen(function* () {
      const service = yield* ServerSettingsModule.ServerSettingsService;
      const policy = yield* FleetPolicy.FleetPolicy;
      const config = yield* ServerConfig.ServerConfig;
      const fs = yield* FileSystem.FileSystem;

      yield* service.updateSettings({ branchNamePrefix: "team", githubStarPromptDismissed: true });
      const file = yield* fs.readFileString(config.settingsPath);
      assert.include(file, '"githubStarPromptDismissed"');
      assert.notInclude(file, "branchNamePrefix");
      assert.deepEqual((yield* policy.snapshot).fleet.get("/branchNamePrefix"), set("team"));
      const settings = yield* service.getSettings;
      assert.strictEqual(settings.branchNamePrefix, "team");
      assert.isTrue(settings.githubStarPromptDismissed);
    }).pipe(Effect.provide(layerSettings())),
  );

  it.effect("a managed key wins over a replicated value", () =>
    Effect.gen(function* () {
      const service = yield* ServerSettingsModule.ServerSettingsService;
      const policy = yield* FleetPolicy.FleetPolicy;
      assert.strictEqual((yield* service.getSettings).defaultRuntimeMode, "approval-required");

      yield* policy.edit({
        field: "/defaultRuntimeMode",
        desired: set("full-access"),
        scope: "fleet",
      });
      yield* policy.edit({ field: "/branchNamePrefix", desired: set("fleet"), scope: "fleet" });
      const settings = yield* service.getSettings;
      assert.strictEqual(settings.defaultRuntimeMode, "approval-required");
      assert.strictEqual(settings.branchNamePrefix, "fleet");

      const refused = yield* service
        .updateSettings({ defaultRuntimeMode: "full-access" })
        .pipe(Effect.flip);
      assert.strictEqual(refused.operation, "write-managed-setting");
    }).pipe(
      Effect.provide(
        layerSettings({
          schemaVersion: 1,
          organization: "Example Corp",
          settings: { defaultRuntimeMode: { value: "approval-required", locked: true } },
        }),
      ),
    ),
  );
});
