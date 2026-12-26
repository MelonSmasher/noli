import * as CodexSampleUsage from "./CodexSampleUsage.ts";
// oxlint-disable effecttsgo/node-builtin-import -- the suite seeds and grows real
// transcript trees on disk, outside the service's Effect FileSystem.
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import * as NodeZlib from "node:zlib";

import { assert, describe, it } from "@effect/vitest";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as HostProcess from "@noli/shared/HostProcess";
import { mergeUsage } from "@noli/shared/usageMerge";
import {
  EnvironmentId,
  ProviderDriverKind,
  type ProviderInstanceConfig,
  ProviderInstanceId,
  UsageDay,
  type UsageSummary,
  type UsageSummaryInput,
} from "@noli/contracts";
import * as Clock from "effect/Clock";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Scheduler from "effect/Scheduler";
import * as Schema from "effect/Schema";
import * as TestClock from "effect/testing/TestClock";
import * as Tracer from "effect/Tracer";
import * as SqlClient from "effect/sql/SqlClient";
import * as Statement from "effect/sql/Statement";

import * as ServerConfig from "../config.ts";
import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as Sqlite from "../persistence/Sqlite.ts";
import * as CodexUsageHistory from "./CodexUsageHistory.ts";
import * as JudgeUsage from "./JudgeUsage.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as BackgroundPolicy from "../background/BackgroundPolicy.ts";
import * as HostPowerMonitor from "../background/HostPowerMonitor.ts";
import * as AntigravityUsage from "../provider/Drivers/AntigravityUsage.ts";
import * as ProviderHostLive from "../provider/ProviderHostLive.ts";
import * as BenchmarkFeed from "../routing/BenchmarkFeed.ts";
import * as Benchmarks from "../routing/benchmarks.ts";
import { benchmarkRow, makeBenchmarkSigner } from "../routing/benchmarks.testkit.ts";
import * as UsageService from "./UsageService.ts";
import * as CursorAccountReader from "@noli/provider-cursor/server/CursorAccountReader";
import * as CursorUsageAccounts from "@noli/provider-cursor/server/CursorUsageAccounts";
import { MuseUsageHome } from "@noli/provider-muse/server";
import { SCAN_CACHE_FILE_NAME } from "./usageScanCache.ts";

const encodeUnknownJsonString = Schema.encodeSync(Schema.fromJsonString(Schema.Unknown));
const decodeUnknownJsonString = Schema.decodeSync(Schema.fromJsonString(Schema.Unknown));

function claudeLine(
  id: number,
  outputTokens: number,
  model = "claude-fable-5",
  sessionId = "session-1",
): string {
  return `${JSON.stringify({
    type: "assistant",
    timestamp: "2026-08-01T10:00:00Z",
    requestId: `req_${id}`,
    sessionId,
    message: {
      id: `msg_${id}`,
      model,
      usage: { input_tokens: 10, output_tokens: outputTokens },
    },
  })}\n`;
}

/** One content-block line of message `msg_1`; Claude Code writes several per message. */
function claudeCopy(usage: Readonly<Record<string, unknown>>): string {
  return `${JSON.stringify({
    type: "assistant",
    timestamp: "2026-08-01T10:00:00Z",
    requestId: "req_1",
    sessionId: "session-1",
    message: { id: "msg_1", model: "claude-fable-5", usage },
  })}\n`;
}

// A subagent message: its stream-start copy, then its final copy.
const PARTIAL_USAGE = {
  input_tokens: 2,
  cache_creation_input_tokens: 1097,
  cache_read_input_tokens: 67934,
  output_tokens: 3,
};
const COMPLETE_USAGE = {
  ...PARTIAL_USAGE,
  output_tokens: 264,
  output_tokens_details: { thinking_tokens: 120 },
};
const { publicKeyHex, signed } = makeBenchmarkSigner();
/** A price-feed row; prices are USD per million tokens. */
const feedRow = (
  model: string,
  inputPrice: number,
  outputPrice: number,
  cacheReadPrice: number,
  cacheWritePrice?: number,
) =>
  benchmarkRow({
    id: `${model}-high`,
    family: model,
    inputPrice,
    outputPrice,
    cacheReadPrice,
    ...(cacheWritePrice === undefined ? {} : { cacheWritePrice }),
  });
const COPY_FEED = [feedRow("claude-fable-5", 10, 50, 1, 12.5)];
// Feed rates carry no speed tiers, so speed tests price every speed alike and weigh the per-speed
// costs: priority counts twice and ultrafast six times.
const ASTRA_FEED = [feedRow("gpt-6-astra", 0, 1, 0)];
const speedWeightedMicros = (summary: UsageSummary) =>
  Math.round(
    summary.buckets.reduce(
      (sum, bucket) =>
        sum + bucket.costUsd + (bucket.fastCostUsd ?? 0) + 5 * (bucket.ultrafastCostUsd ?? 0),
      0,
    ) * 1e6,
  );
const COMPLETE_COST_USD = 2 * 1e-5 + 67934 * 1e-6 + 1097 * 1.25e-5 + 264 * 5e-5;
const COMPLETE_TOTALS = {
  uncachedInputTokens: 2,
  cachedInputTokens: 67934,
  cacheCreationTokens: 1097,
  outputTokens: 264,
  reasoningTokens: 120,
};

const WINDOW: UsageSummaryInput = {
  timeZone: "UTC",
  sinceDay: UsageDay.make("2026-07-31"),
  untilDay: UsageDay.make("2026-08-02"),
};

const setup = Effect.gen(function* () {
  const home = yield* Effect.promise(() =>
    NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "usage-service-test-")),
  );
  yield* Effect.addFinalizer(() =>
    Effect.promise(() => NodeFSP.rm(home, { recursive: true, force: true })),
  );
  const transcriptDir = NodePath.join(home, "claude", "projects", "proj");
  yield* Effect.promise(() => NodeFSP.mkdir(transcriptDir, { recursive: true }));
  return {
    home,
    transcript: NodePath.join(transcriptDir, "session.jsonl"),
    settings: {
      providerInstances: {
        [ProviderInstanceId.make("claudeAgent")]: {
          driver: ProviderDriverKind.make("claudeAgent"),
        },
        [ProviderInstanceId.make("codex")]: { driver: ProviderDriverKind.make("codex") },
      },
    },
  };
});

// One Antigravity step with 100 input and 7 output tokens on 2026-08-01T10:00Z.
const writeAntigravityStep = async (conversations: string) => {
  await NodeFSP.mkdir(conversations, { recursive: true });
  const db = new NodeSqlite.DatabaseSync(NodePath.join(conversations, "profile.db"));
  try {
    db.exec("CREATE TABLE steps (idx INTEGER, metadata BLOB)");
    const metadata = new Uint8Array([
      0x4a,
      4,
      0x10,
      100,
      0x18,
      7,
      ...Buffer.from("420608a087b7d306", "hex"),
    ]);
    db.prepare("INSERT INTO steps VALUES (?, ?)").run(0, metadata);
  } finally {
    db.close();
  }
};

// Usage reads only enabled instances the user allowed; most cases test reading, so they grant both.
const grantUsageAccess = (
  settings: Parameters<typeof ServerSettings.layerTest>[0],
): Parameters<typeof ServerSettings.layerTest>[0] =>
  settings?.providerInstances === undefined
    ? settings
    : {
        ...settings,
        providerInstances: Object.fromEntries(
          Object.entries(settings.providerInstances).map(([id, instance]) => [
            id,
            instance?.usageAccess === undefined
              ? { enabled: true, usageAccess: "allowed", ...instance }
              : instance,
          ]),
        ),
      };

// Usage never reads an unconfigured default instance, so cases that read one add it explicitly.
const withDefaultInstances = <S extends { readonly providerInstances: object }>(
  settings: S,
  ...drivers: ReadonlyArray<string>
): S => ({
  ...settings,
  providerInstances: {
    ...Object.fromEntries(
      drivers.map((driver) => [
        ProviderInstanceId.make(driver),
        { driver: ProviderDriverKind.make(driver), usageAccess: "allowed" },
      ]),
    ),
    ...settings.providerInstances,
  },
});

const layerFeed = (rows: ReadonlyArray<unknown>) => {
  const models = signed(rows.length === 0 ? [benchmarkRow({})] : rows);
  const provenance = Benchmarks.benchmarkProvenance(
    Benchmarks.decodeBenchmarkDocument(models, publicKeyHex),
    publicKeyHex,
  );
  return Layer.effectContext(
    BenchmarkFeed.make({
      publicKeyHex,
      bundled: Effect.succeed({
        models,
        provenance: new TextEncoder().encode(JSON.stringify(provenance)),
      }),
    }),
  );
};

const layerService = (input: {
  readonly prefix: string;
  readonly home: string;
  readonly settings: Parameters<typeof ServerSettings.layerTest>[0];
  readonly feedRows?: ReadonlyArray<unknown>;
  readonly environment?: NodeJS.ProcessEnv;
  readonly platform?: NodeJS.Platform;
  readonly museUsageHome?: MuseUsageHome.MuseUsageHome["Service"];
}) =>
  // Cursor and Muse are not qualified, so their usage readers never run; the service still needs them.
  Layer.fresh(CursorUsageAccounts.layer).pipe(
    Layer.provide(Layer.mock(CursorAccountReader.CursorAccountReader)({})),
    Layer.provideMerge(AntigravityUsage.layer),
    Layer.provideMerge(
      Layer.succeed(
        MuseUsageHome.MuseUsageHome,
        input.museUsageHome ??
          MuseUsageHome.MuseUsageHome.of({
            resolve: () => Effect.succeedSome(undefined),
          }),
      ),
    ),
    Layer.provideMerge(ProviderHostLive.layerWithoutAccounts),
    Layer.provideMerge(
      Layer.merge(
        CodexUsageHistory.layer,
        JudgeUsage.layer.pipe(Layer.provide(FleetDatabase.layerMemory)),
      ).pipe(Layer.provideMerge(Sqlite.layerMemory)),
    ),
    Layer.provideMerge(Layer.mock(BackgroundPolicy.BackgroundPolicy)({})),
    Layer.provideMerge(
      BackgroundPolicy.layer.pipe(
        Layer.provide(Layer.effect(HostPowerMonitor.HostPowerMonitor, HostPowerMonitor.make())),
      ),
    ),
    Layer.provideMerge(layerFeed(input.feedRows ?? [])),
    Layer.provideMerge(ServerSecretStore.layer),
    Layer.provideMerge(
      ServerConfig.layerTest(process.cwd(), NodePath.join(input.home, input.prefix)),
    ),
    Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
    Layer.provideMerge(Layer.succeed(HostProcess.Platform, input.platform ?? "linux")),
    Layer.provideMerge(Layer.succeed(HostProcess.Hostname, "usage-test-host")),
    Layer.provideMerge(Layer.succeed(HostProcess.HomeDirectory, input.home)),
    Layer.provideMerge(ServerSettings.layerTest(grantUsageAccess(input.settings))),
    // Usage reads Noli's own homes under the state dir; they are linked to `home/claude` and
    // `home/codex`, where the cases write transcripts.
    Layer.provideMerge(
      Layer.effectDiscard(
        Effect.gen(function* () {
          const { stateDir } = yield* ServerConfig.ServerConfig;
          yield* Effect.promise(async () => {
            await NodeFSP.mkdir(stateDir, { recursive: true });
            for (const driver of ["claude", "codex"]) {
              const managedHome = NodePath.join(stateDir, "providers", driver, "home");
              await NodeFSP.mkdir(NodePath.dirname(managedHome), { recursive: true });
              await NodeFSP.rm(managedHome, { recursive: true, force: true });
              await NodeFSP.symlink(NodePath.join(input.home, driver), managedHome, "junction");
            }
          });
        }),
      ).pipe(
        Layer.provide(
          ServerConfig.layerTest(process.cwd(), NodePath.join(input.home, input.prefix)),
        ),
        Layer.provide(NodeServices.layer),
      ),
    ),
    Layer.provideMerge(
      Layer.succeed(HostProcess.Environment, {
        HOME: input.home,
        ANTIGRAVITY_DATA_DIR: NodePath.join(input.home, "antigravity"),
        XDG_CONFIG_HOME: NodePath.join(input.home, "config"),
        APPDATA: NodePath.join(input.home, "config"),
        ...input.environment,
      }),
    ),
  );

function totalOutputTokens(summary: { buckets: readonly { totals: { outputTokens: number } }[] }) {
  return summary.buckets.reduce((sum, bucket) => sum + bucket.totals.outputTokens, 0);
}

const seedCodexHistory = (input: {
  id: string;
  sessionId?: string;
  options?: readonly { id: string; value: string | boolean }[];
}) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    const { id } = input;
    const selection = {
      instanceId: "codex",
      model: "gpt-6-astra",
      options: input.options ?? [{ id: "serviceTier", value: "priority" }],
    };
    const run = {
      id: `run-${id}`,
      activeAttemptId: `attempt-${id}`,
      status: "running",
      modelSelection: selection,
    };
    yield* sql`INSERT INTO orchestration_v2_projection_run_attempts ${sql.insert({
      attempt_id: run.activeAttemptId,
      thread_id: `thread-${id}`,
      run_id: run.id,
      attempt_ordinal: 1,
      root_node_id: `node-${id}`,
      provider: "codex",
      provider_thread_id: `provider-thread-${id}`,
      provider_turn_id: `turn-${id}`,
      status: "completed",
      payload_json: encodeUnknownJsonString({ nativeThreadId: input.sessionId ?? "session" }),
    })}`;
    yield* sql`INSERT INTO orchestration_v2_projection_provider_turns ${sql.insert({
      provider_turn_id: `turn-${id}`,
      thread_id: `thread-${id}`,
      provider_thread_id: `provider-thread-${id}`,
      node_id: `node-${id}`,
      run_attempt_id: run.activeAttemptId,
      ordinal: 1,
      status: "completed",
      payload_json: encodeUnknownJsonString({
        nativeTurnRef: { driver: "codex", nativeId: id, strength: "strong" },
      }),
    })}`;
    const changedSelection = {
      ...selection,
      options: [{ id: "serviceTier", value: "ultrafast" }],
    };
    // These selections disagree so reading the current projection or the wrong event is visible.
    yield* sql`INSERT INTO orchestration_v2_projection_runs ${sql.insert({
      run_id: run.id,
      thread_id: `thread-${id}`,
      ordinal: 1,
      provider: "codex",
      provider_thread_id: `provider-thread-${id}`,
      status: "completed",
      requested_at: "2026-08-01T10:00:00Z",
      payload_json: encodeUnknownJsonString({
        ...run,
        status: "completed",
        modelSelection: { ...selection, options: [] },
      }),
    })}`;
    for (const [index, payload] of [
      { ...run, activeAttemptId: "earlier-attempt", modelSelection: changedSelection },
      { ...run, status: "queued", modelSelection: changedSelection },
      run,
      { ...run, modelSelection: changedSelection },
    ].entries()) {
      yield* sql`INSERT INTO orchestration_events ${sql.insert({
        event_id: `event-${id}-${index}`,
        aggregate_kind: "thread",
        stream_id: `thread-${id}`,
        stream_version: index + 1,
        event_type: "run.updated",
        occurred_at: "2026-08-01T10:00:00Z",
        actor_kind: "system",
        metadata_json: "{}",
        application_event_version: 2,
        payload_json: encodeUnknownJsonString(payload),
      })}`;
    }
  });

describe("Codex usage history", () => {
  const historyLayer = CodexUsageHistory.layer.pipe(Layer.provideMerge(Sqlite.layerMemory));
  const request = (nativeTurnId: string) => ({
    sessionId: "session",
    nativeTurnId,
    model: "gpt-6-astra",
  });

  it.effect("resolves a batch from each attempt's first running selection", () =>
    Effect.gen(function* () {
      yield* seedCodexHistory({ id: "fast" });
      yield* seedCodexHistory({
        id: "ultrafast",
        options: [{ id: "serviceTier", value: "ultrafast" }],
      });
      yield* seedCodexHistory({ id: "legacy-option", options: [{ id: "fastMode", value: true }] });
      yield* seedCodexHistory({ id: "standard", options: [] });
      yield* seedCodexHistory({ id: "missing-first" });
      const sql = yield* SqlClient.SqlClient;
      yield* sql`
        UPDATE orchestration_events
        SET payload_json = json_remove(payload_json, '$.modelSelection')
        WHERE event_id = 'event-missing-first-2'
      `;
      const requests = [
        "fast",
        "ultrafast",
        "legacy-option",
        "standard",
        "fast",
        "missing-first",
      ].map(request);
      const history = yield* CodexUsageHistory.CodexUsageHistory;
      const statements: Array<readonly [string, ReadonlyArray<unknown>]> = [];
      const resolved = yield* history.resolve(requests).pipe(
        Effect.provideService(Statement.CurrentTransformer, (statement) => {
          statements.push(statement.compile());
          return Effect.succeed(statement);
        }),
      );
      assert.strictEqual(resolved.size, requests.length - 1);
      assert.deepStrictEqual(
        requests.map((item) => resolved.get(item)),
        ["fast", "ultrafast", "fast", "standard", "fast", undefined],
      );
      assert.strictEqual(statements.length, 1);
      const [query, params] = statements[0]!;
      const plan = (yield* sql.unsafe<{ readonly detail: string }>(
        `EXPLAIN QUERY PLAN ${query}`,
        params,
      ))
        .map((row) => row.detail)
        .join("\n");
      assert.notInclude(plan, "CORRELATED SCALAR SUBQUERY");
      assert.match(
        plan,
        /SEARCH event USING INDEX orchestration_events_v2_run_updated_idx \(stream_id=\?\)/,
      );
    }).pipe(Effect.provide(historyLayer)),
  );
});

describe("UsageService", () => {
  it.effect(
    "isolates sample receipts when another Codex instance is unasked, denied or disabled",
    () =>
      Effect.gen(function* () {
        const { home, settings } = yield* setup;
        yield* TestClock.setTime(Date.parse("2026-08-01T10:00:00Z"));
        yield* Effect.gen(function* () {
          const receipts = yield* CodexSampleUsage.CodexSampleUsage.pipe(
            Effect.provide(CodexSampleUsage.layer),
          );
          // Differs from the allowed "codex" only by case.
          const hiddenId = ProviderInstanceId.make("Codex");
          const hidden = {
            driver: ProviderDriverKind.make("codex"),
            enabled: true,
            config: { homePath: NodePath.join(home, "codex-hidden") },
          };
          const config = yield* ServerSettings.ServerSettingsService;
          const setHidden = (instance: ProviderInstanceConfig) =>
            Effect.flatMap(config.getSettings, (current) =>
              config.updateSettings({
                providerInstances: { ...current.providerInstances, [hiddenId]: instance },
              }),
            );
          for (const [instanceId, outputTokens] of [
            [ProviderInstanceId.make("codex"), 5],
            [hiddenId, 13],
          ] as const) {
            yield* receipts.record({
              instanceId,
              nativeThreadId: String(instanceId),
              nativeTurnId: "turn",
              model: "gpt-6-astra",
              serviceTier: undefined,
              response: {
                responseId: String(instanceId),
                inputTokens: 100,
                cachedInputTokens: 80,
                outputTokens,
              },
            });
          }
          const { stateDir } = yield* ServerConfig.ServerConfig;
          const folded = (id: string) =>
            CodexSampleUsage.instanceDirectory(NodePath, stateDir, id).toLowerCase();
          assert.notStrictEqual(folded("codex"), folded(hiddenId));
          const service = yield* UsageService.make;
          yield* setHidden(hidden);
          const unasked = yield* service.readSummary(WINDOW);
          assert.strictEqual(totalOutputTokens(unasked), 5);
          assert.isTrue(unasked.accessRequests?.some((request) => request.instanceId === hiddenId));
          yield* setHidden({ ...hidden, usageAccess: "allowed" });
          assert.strictEqual(totalOutputTokens(yield* service.readSummary(WINDOW)), 18);
          yield* setHidden({ ...hidden, usageAccess: "denied" });
          assert.strictEqual(totalOutputTokens(yield* service.readSummary(WINDOW)), 5);
          yield* setHidden({ ...hidden, enabled: false, usageAccess: "allowed" });
          assert.strictEqual(totalOutputTokens(yield* service.readSummary(WINDOW)), 5);
        }).pipe(Effect.provide(layerService({ prefix: "sample-isolation", home, settings })));
      }).pipe(Effect.scoped),
  );

  it.effect("counts Codex samples once across refreshes, native copies, and cache restarts", () =>
    Effect.gen(function* () {
      const { home, settings } = yield* setup;
      yield* TestClock.setTime(Date.parse("2026-08-01T10:00:00Z"));
      yield* Effect.gen(function* () {
        const receipts = yield* CodexSampleUsage.CodexSampleUsage.pipe(
          Effect.provide(CodexSampleUsage.layer),
        );
        const sample = {
          instanceId: ProviderInstanceId.make("codex"),
          nativeThreadId: "sample-session",
          nativeTurnId: "sample-turn",
          model: "gpt-6-astra",
          serviceTier: "priority",
          response: {
            responseId: "sample-response",
            inputTokens: 100,
            cachedInputTokens: 80,
            outputTokens: 17,
            text: null,
          },
        };
        const service = yield* UsageService.make;
        assert.strictEqual(totalOutputTokens(yield* service.readSummary(WINDOW)), 0);
        // A sample that emits no suggestion still consumes tokens.
        yield* receipts.record(sample);
        const first = yield* service.readSummary(WINDOW);
        assert.strictEqual(totalOutputTokens(first), 17);
        const bucket = first.buckets.find((item) => item.provider === "codex");
        assert.ok(bucket);
        assert.strictEqual(bucket.totals.uncachedInputTokens, 20);
        assert.strictEqual(bucket.totals.cachedInputTokens, 80);
        assert.strictEqual(Math.round(bucket.costUsd * 1e6), 17);
        assert.strictEqual(Math.round((bucket.fastCostUsd ?? 0) * 1e6), 17);
        yield* receipts.record(sample);
        const fs = yield* FileSystem.FileSystem;
        const { stateDir } = yield* ServerConfig.ServerConfig;
        const receipt = yield* fs.readFileString(
          NodePath.join(
            CodexSampleUsage.instanceDirectory(NodePath, stateDir, "codex"),
            "sample-session.jsonl",
          ),
        );
        const sessions = NodePath.join(home, "codex", "sessions");
        yield* fs.makeDirectory(sessions, { recursive: true });
        yield* fs.writeFileString(NodePath.join(sessions, "native-copy.jsonl"), receipt);
        assert.strictEqual(totalOutputTokens(yield* service.readSummary(WINDOW)), 17);
        yield* service.awaitPersisted;
        const restarted = yield* UsageService.make;
        assert.strictEqual(totalOutputTokens(yield* restarted.readSummary(WINDOW)), 17);
      }).pipe(
        Effect.provide(
          layerService({
            prefix: "sample-usage",
            home,
            settings,
            feedRows: ASTRA_FEED,
          }),
        ),
      );
    }).pipe(Effect.scoped),
  );

  it.effect("counts compressed Codex rollouts across refresh, rewrites, and cache restarts", () =>
    Effect.gen(function* () {
      const { home, settings } = yield* setup;
      const sessions = NodePath.join(home, "codex", "sessions");
      const compressedPath = NodePath.join(sessions, "compressed.jsonl.zst");
      const usage = (output_tokens: number, timestamp = "2026-08-01T10:00:00Z") =>
        encodeUnknownJsonString({
          type: "event_msg",
          timestamp,
          payload: {
            type: "token_count",
            info: { last_token_usage: { input_tokens: 10, output_tokens } },
          },
        }) + "\n";
      const rollout = (id: string, output: number) =>
        [
          { type: "session_meta", payload: { id } },
          { type: "turn_context", payload: { model: "gpt-6-astra" } },
        ]
          .map((line) => encodeUnknownJsonString(line))
          .join("\n") +
        "\n" +
        usage(output);
      const compressed = rollout("compressed-session", 23);
      yield* Effect.promise(async () => {
        await NodeFSP.mkdir(sessions, { recursive: true });
        await NodeFSP.writeFile(
          NodePath.join(sessions, "plain.jsonl"),
          rollout("plain-session", 17),
        );
        await NodeFSP.writeFile(compressedPath, NodeZlib.zstdCompressSync(compressed));
      });
      yield* Effect.gen(function* () {
        const service = yield* UsageService.make;
        const first = yield* service.readSummary(WINDOW);
        assert.strictEqual(totalOutputTokens(first), 40);
        assert.strictEqual(
          first.sources.find((source) => source.fingerprint.provider === "codex")?.distinctSessions,
          2,
        );
        assert.deepStrictEqual((yield* service.readSummary(WINDOW)).buckets, first.buckets);
        yield* service.awaitPersisted;
        // The same rollout may remain in a plain file while compression finishes.
        yield* Effect.promise(() =>
          NodeFSP.writeFile(NodePath.join(sessions, "copy.jsonl"), compressed),
        );
        assert.strictEqual(totalOutputTokens(yield* service.readSummary(WINDOW)), 40);
        yield* Effect.promise(() =>
          NodeFSP.writeFile(
            compressedPath,
            NodeZlib.zstdCompressSync(compressed + usage(31, "2026-08-01T10:00:05Z")),
          ),
        );
        const rewritten = yield* service.readSummary(WINDOW);
        assert.strictEqual(totalOutputTokens(rewritten), 71);
        assert.deepStrictEqual((yield* service.readSummary(WINDOW)).buckets, rewritten.buckets);
        yield* service.awaitPersisted;
        const { stateDir } = yield* ServerConfig.ServerConfig;
        const cachePath = NodePath.join(stateDir, SCAN_CACHE_FILE_NAME);
        const originalPath = (yield* Effect.promise(() => NodeFSP.realpath(compressedPath))).slice(
          0,
          -4,
        );
        yield* Effect.promise(async () => {
          const document = decodeUnknownJsonString(await NodeFSP.readFile(cachePath, "utf8")) as {
            files: Record<
              string,
              { cs: Record<string, unknown>; r: unknown[]; t: unknown[]; mr: number }
            >;
          };
          const archived = document.files[await NodeFSP.realpath(compressedPath)];
          assert.ok(archived);
          document.files[originalPath] = {
            ...archived,
            r: [],
            t: [],
            mr: 1,
            cs: { ...archived.cs, malformedRecords: 1 },
          };
          await NodeFSP.writeFile(cachePath, encodeUnknownJsonString(document));
        });
        const restarted = yield* UsageService.make;
        const restored = yield* restarted.readSummary(WINDOW);
        assert.deepStrictEqual(restored.buckets, rewritten.buckets);
        assert.strictEqual(
          restored.sources.find((source) => source.fingerprint.provider === "codex")
            ?.malformedRecords,
          0,
        );
        yield* restarted.awaitPersisted;
        yield* Effect.promise(async () => {
          const document = decodeUnknownJsonString(await NodeFSP.readFile(cachePath, "utf8")) as {
            files: Record<string, unknown>;
          };
          assert.strictEqual(document.files[originalPath], undefined);
          await NodeFSP.rm(compressedPath);
        });
        const removed = yield* UsageService.make;
        const retained = yield* removed.readSummary(WINDOW);
        assert.deepStrictEqual(retained.buckets, rewritten.buckets);
        assert.strictEqual(
          retained.sources.find((source) => source.fingerprint.provider === "codex")
            ?.malformedRecords,
          0,
        );
        yield* removed.awaitPersisted;
      }).pipe(
        Effect.scoped,
        Effect.provide(layerService({ prefix: "usage-compressed-codex", home, settings })),
      );
    }),
  );

  it.effect(
    "repairs initial Codex prices after unchanged-file retries, persists evidence and corrections, and honors later native tiers",
    () =>
      Effect.gen(function* () {
        const { home, settings } = yield* setup;
        const sessions = NodePath.join(home, "codex", "sessions");
        const fastPath = NodePath.join(sessions, "fast.jsonl");
        const ultraPath = NodePath.join(sessions, "ultra.jsonl");
        const meta = (id: string) => ({
          type: "session_meta",
          payload: { id, model_provider: "openai" },
        });
        const context = (turn_id?: string) => ({
          type: "turn_context",
          payload: { model: "gpt-6-astra", turn_id },
        });
        const usage = (output_tokens: number) => ({
          type: "event_msg",
          timestamp: "2026-08-01T10:00:00Z",
          payload: {
            type: "token_count",
            info: { last_token_usage: { input_tokens: 0, output_tokens } },
          },
        });
        const tier = (service_tier?: string) => ({
          type: "event_msg",
          payload: { type: "thread_settings_applied", thread_settings: { service_tier } },
        });
        const lines = (records: readonly unknown[]) =>
          records.map((record) => encodeUnknownJsonString(record)).join("\n") + "\n";
        const verify = (summary: UsageSummary, output: number, cost: number) => {
          assert.strictEqual(totalOutputTokens(summary), output);
          assert.strictEqual(speedWeightedMicros(summary), cost);
        };
        yield* Effect.promise(async () => {
          await NodeFSP.mkdir(sessions, { recursive: true });
          await NodeFSP.writeFile(
            fastPath,
            lines([meta("fast-session"), context("fast-turn"), usage(1)]) +
              encodeUnknownJsonString(usage(2)),
          );
          await NodeFSP.writeFile(
            ultraPath,
            lines([meta("ultra-session"), context("ultra-turn"), usage(4)]),
          );
        });
        yield* Effect.gen(function* () {
          const first = yield* UsageService.make;
          verify(yield* first.readSummary(WINDOW), 7, 7);
          yield* first.awaitPersisted;
          const pending = yield* UsageService.make;
          verify(yield* pending.readSummary(WINDOW), 7, 7);
          yield* seedCodexHistory({ id: "fast-turn", sessionId: "fast-session" });
          yield* seedCodexHistory({
            id: "ultra-turn",
            sessionId: "ultra-session",
            options: [{ id: "serviceTier", value: "ultrafast" }],
          });
          const sql = yield* SqlClient.SqlClient;
          yield* sql`ALTER TABLE orchestration_events RENAME TO unavailable_events`;
          verify(yield* pending.readSummary(WINDOW), 7, 7);
          yield* pending.awaitPersisted;
          const retry = yield* UsageService.make;
          verify(yield* retry.readSummary(WINDOW), 7, 7);
          yield* sql`ALTER TABLE unavailable_events RENAME TO orchestration_events`;
          // History repair must touch both the committed record and tentative tail.
          verify(yield* retry.readSummary(WINDOW), 7, 30);
          yield* retry.awaitPersisted;
          yield* sql`ALTER TABLE orchestration_events RENAME TO resolved_events`;
          verify(yield* retry.readSummary(WINDOW), 7, 30);
          const resolved = yield* UsageService.make;
          verify(yield* resolved.readSummary(WINDOW), 7, 30);
          yield* sql`ALTER TABLE resolved_events RENAME TO orchestration_events`;

          // Completing the tail reparses it; neither an absent turn ID nor a new
          // turn with no retained attempt may inherit the inferred Fast speed.
          yield* Effect.promise(() =>
            NodeFSP.appendFile(
              fastPath,
              "\n" + lines([context(), usage(3), context("unretained-turn"), usage(4)]),
            ),
          );
          verify(yield* resolved.readSummary(WINDOW), 14, 37);
          yield* seedCodexHistory({
            id: "native-turn",
            sessionId: "fast-session",
            options: [{ id: "serviceTier", value: "ultrafast" }],
          });
          yield* seedCodexHistory({ id: "later-native-turn", sessionId: "fast-session" });
          yield* Effect.promise(() =>
            NodeFSP.appendFile(
              fastPath,
              lines([
                context("native-turn"),
                tier(),
                usage(5),
                context("later-native-turn"),
                usage(6),
                tier("priority"),
              ]) + encodeUnknownJsonString(usage(7)),
            ),
          );
          verify(yield* resolved.readSummary(WINDOW), 32, 62);
          yield* resolved.awaitPersisted;
          const native = yield* UsageService.make;
          verify(yield* native.readSummary(WINDOW), 32, 62);
          yield* seedCodexHistory({
            id: "after-restart-native",
            sessionId: "fast-session",
            options: [{ id: "serviceTier", value: "ultrafast" }],
          });
          yield* Effect.promise(() =>
            NodeFSP.appendFile(
              fastPath,
              "\n" +
                lines([context("after-restart-native"), usage(8), tier("ultrafast"), usage(9)]),
            ),
          );
          verify(yield* native.readSummary(WINDOW), 49, 132);
          yield* native.awaitPersisted;
          yield* Effect.promise(async () => {
            await NodeFSP.rm(fastPath);
            await NodeFSP.rm(ultraPath);
          });
          yield* sql`DELETE FROM orchestration_events`;
          const deleted = yield* UsageService.make;
          verify(yield* deleted.readSummary(WINDOW), 49, 132);
        }).pipe(
          Effect.provide(
            layerService({
              prefix: "usage-initial-tier",
              home,
              settings,
              feedRows: ASTRA_FEED,
            }),
          ),
        );
      }),
  );

  it.effect("reads Antigravity history from the default instance's Noli-managed profile", () =>
    Effect.gen(function* () {
      const { settings, home } = yield* setup;
      const prefix = "usage-service-antigravity-default-profile-test";
      const stateDir = NodePath.join(home, prefix, "userdata");
      const conversations = NodePath.join(
        stateDir,
        "providers",
        "antigravity",
        // sha256("antigravity"), the default instance's profile key.
        "ac0a3dfd6dddb20962cecff6ee5fe65e19d3923be20e52c5ab52ff877f7e4c32",
        "antigravity-acp",
        "conversations",
      );
      yield* Effect.promise(() => writeAntigravityStep(conversations));
      yield* Effect.gen(function* () {
        assert.strictEqual((yield* ServerConfig.ServerConfig).stateDir, stateDir);
        const service = yield* UsageService.make;
        const summary = yield* service.readSummary(WINDOW);
        const root = yield* Effect.promise(() => NodeFSP.realpath(conversations));
        assert.include(
          summary.sources
            .filter((source) => source.fingerprint.provider === "antigravity")
            .map((source) => source.fingerprint.resolvedHomePath),
          root,
        );
        assert.strictEqual(
          summary.buckets
            .filter((bucket) => bucket.provider === "antigravity" && bucket.sourcePath === root)
            .reduce((sum, bucket) => sum + bucket.totals.outputTokens, 0),
          7,
        );
      }).pipe(
        Effect.provide(
          layerService({ prefix, home, settings: withDefaultInstances(settings, "antigravity") }),
        ),
      );
    }),
  );

  it.effect(
    "does not count a denied Antigravity instance's Noli-managed profile beside an allowed one",
    () =>
      Effect.gen(function* () {
        const { settings, home } = yield* setup;
        const prefix = "usage-service-antigravity-denied-test";
        const conversations = NodePath.join(
          home,
          prefix,
          "userdata",
          "providers",
          "antigravity",
          // sha256("antigravity"), the default instance's profile key.
          "ac0a3dfd6dddb20962cecff6ee5fe65e19d3923be20e52c5ab52ff877f7e4c32",
          "antigravity-acp",
          "conversations",
        );
        yield* Effect.promise(() => writeAntigravityStep(conversations));
        const denied = {
          ...settings,
          providerInstances: {
            ...settings.providerInstances,
            [ProviderInstanceId.make("antigravity")]: {
              driver: ProviderDriverKind.make("antigravity"),
              usageAccess: "denied" as const,
            },
            // Allowed, so the scan runs and has to skip the denied instance's profile.
            [ProviderInstanceId.make("antigravity-work")]: {
              driver: ProviderDriverKind.make("antigravity"),
            },
          },
        };
        yield* Effect.gen(function* () {
          const summary = yield* (yield* UsageService.make).readSummary(WINDOW);
          assert.isFalse(summary.buckets.some((bucket) => bucket.provider === "antigravity"));
          assert.notInclude(
            summary.sources.map((source) => source.fingerprint.resolvedHomePath),
            conversations,
          );
        }).pipe(Effect.provide(layerService({ prefix, home, settings: denied })));
      }),
  );

  it.effect("reads the home every instance of a driver shares once", () =>
    Effect.gen(function* () {
      const { transcript, settings, home } = yield* setup;
      const codexHome = NodePath.join(home, "codex");
      yield* Effect.promise(async () => {
        await NodeFSP.writeFile(transcript, claudeLine(1, 5));
        await NodeFSP.mkdir(NodePath.join(codexHome, "sessions"), { recursive: true });
        await NodeFSP.writeFile(
          NodePath.join(codexHome, "sessions", "rollout.jsonl"),
          [
            { type: "session_meta", payload: { id: "codex-account-session" } },
            { type: "turn_context", payload: { model: "gpt-5.6-sol" } },
            ...[11, 12, 11].map((outputTokens) => ({
              type: "event_msg",
              timestamp: "2026-08-01T10:00:00Z",
              payload: {
                type: "token_count",
                info: { last_token_usage: { input_tokens: 10, output_tokens: outputTokens } },
              },
            })),
          ]
            .map((line) => encodeUnknownJsonString(line))
            .join("\n") + "\n",
        );
      });
      const service = yield* UsageService.make.pipe(
        Effect.provide(
          layerService({
            prefix: "usage-service-accounts-test",
            home,
            settings: {
              ...settings,
              providerInstances: {
                ...settings.providerInstances,
                [ProviderInstanceId.make("claude-work")]: {
                  driver: ProviderDriverKind.make("claudeAgent"),
                  enabled: false,
                },
                [ProviderInstanceId.make("codex-work")]: {
                  driver: ProviderDriverKind.make("codex"),
                },
                [ProviderInstanceId.make("codex-personal")]: {
                  driver: ProviderDriverKind.make("codex"),
                },
              },
            },
          }),
        ),
      );
      const summary = yield* service.readSummary(WINDOW);
      // claude-work is disabled and is not offered for access either.
      assert.strictEqual(totalOutputTokens(summary), 39);
      assert.deepStrictEqual(summary.accessRequests, []);
      yield* Effect.promise(() =>
        NodeFSP.rename(
          NodePath.join(codexHome, "sessions", "rollout.jsonl"),
          NodePath.join(codexHome, "sessions", "moved.jsonl"),
        ),
      );
      const moved = yield* service.readSummary(WINDOW);
      assert.deepStrictEqual(moved.buckets, summary.buckets);
      yield* Effect.promise(() =>
        NodeFSP.rm(NodePath.join(codexHome, "sessions"), { recursive: true }),
      );
      const removed = yield* service.readSummary(WINDOW);
      assert.deepStrictEqual(removed.buckets, summary.buckets);

      const sources = summary.sources.filter((source) => source.status === "ok");
      assert.strictEqual(sources.length, 2);
      assert.strictEqual(
        sources.reduce((sum, source) => sum + source.scannedFiles, 0),
        2,
      );
      assert.strictEqual(
        sources.filter((source) => source.fingerprint.provider === "codex").length,
        1,
      );
    }),
  );

  it.effect("asks before reading an enabled instance's history and reads it once allowed", () =>
    Effect.gen(function* () {
      const { transcript, settings, home } = yield* setup;
      yield* Effect.promise(() => NodeFSP.writeFile(transcript, claudeLine(1, 5)));
      const claude = { driver: ProviderDriverKind.make("claudeAgent") };
      yield* Effect.gen(function* () {
        const settingsService = yield* ServerSettings.ServerSettingsService;
        const { stateDir } = yield* ServerConfig.ServerConfig;
        const setClaude = (instance: ProviderInstanceConfig) =>
          Effect.flatMap(settingsService.getSettings, (current) =>
            settingsService.updateSettings({
              providerInstances: {
                ...current.providerInstances,
                [ProviderInstanceId.make("claudeAgent")]: instance,
              },
            }),
          );
        // layerService grants every initial instance, so the grant is withdrawn here.
        yield* setClaude({ ...claude, enabled: true });
        const service = yield* UsageService.make;
        const asked = yield* service.readSummary(WINDOW);
        assert.isFalse(asked.buckets.some((bucket) => bucket.provider === "claude"));
        assert.isFalse(asked.sources.some((source) => source.fingerprint.provider === "claude"));
        assert.deepStrictEqual(asked.accessRequests, [
          {
            instanceId: ProviderInstanceId.make("claudeAgent"),
            driver: ProviderDriverKind.make("claudeAgent"),
            provider: "claude",
            paths: [NodePath.join(stateDir, "providers", "claude", "home", "projects")],
          },
        ]);

        yield* setClaude({ ...claude, enabled: true, usageAccess: "allowed" });
        const allowed = yield* service.readSummary(WINDOW);
        assert.strictEqual(totalOutputTokens(allowed), 5);
        assert.deepStrictEqual(allowed.accessRequests, []);

        // Denying stops counting history already scanned, and a denied agent is not asked again.
        yield* setClaude({ ...claude, enabled: true, usageAccess: "denied" });
        const denied = yield* service.readSummary(WINDOW);
        assert.isFalse(denied.buckets.some((bucket) => bucket.provider === "claude"));
        assert.deepStrictEqual(denied.accessRequests, []);
      }).pipe(
        Effect.scoped,
        Effect.provide(
          layerService({
            prefix: "usage-service-access-request-test",
            home,
            settings,
          }),
        ),
      );
    }),
  );

  it.effect(
    "answers a provisional read from the last scan, then the exact read adds what changed",
    () =>
      Effect.gen(function* () {
        const { transcript, settings, home } = yield* setup;
        yield* Effect.promise(() => NodeFSP.writeFile(transcript, claudeLine(1, 5)));
        const provisional = { ...WINDOW, provisional: true };
        const claude = (summary: UsageSummary) =>
          summary.sources.find((source) => source.fingerprint.provider === "claude");
        yield* Effect.gen(function* () {
          // With nothing persisted, the first answer is a full scan.
          const service = yield* UsageService.make;
          const loop = NodePath.join(NodePath.dirname(transcript), "loop.jsonl");
          yield* Effect.promise(() => NodeFSP.symlink(loop, loop, "junction"));
          assert.strictEqual(claude(yield* service.readSummary(provisional))?.status, "partial");
          yield* Effect.promise(() => NodeFSP.rm(loop));
          // A scan that missed a path covers nothing, so this is a full scan too.
          assert.isUndefined(claude(yield* service.readSummary(provisional))?.refreshing);
          yield* service.awaitPersisted;

          yield* Effect.promise(() => NodeFSP.appendFile(transcript, claudeLine(2, 7)));
          const restarted = yield* UsageService.make;
          const saved = yield* restarted.readSummary(provisional);
          assert.strictEqual(totalOutputTokens(saved), 5);
          assert.isTrue(claude(saved)?.refreshing);
          // A window that starts before the saved scan could only show part of its usage.
          const wider = yield* restarted.readSummary({
            ...provisional,
            sinceDay: UsageDay.make("2026-07-01"),
          });
          assert.strictEqual(totalOutputTokens(wider), 12);
          assert.isUndefined(claude(wider)?.refreshing);
          const refreshed = yield* restarted.readSummary({ ...WINDOW, awaitRefresh: true });
          assert.strictEqual(totalOutputTokens(refreshed), 12);
          assert.isUndefined(claude(refreshed)?.refreshing);
          // Saved usage with nothing to show marks nothing refreshing, so it must not be the answer.
          yield* Effect.promise(() =>
            NodeFSP.appendFile(transcript, claudeLine(3, 11, "claude-other")),
          );
          const unseen = yield* restarted.readSummary({
            ...provisional,
            modelFilter: { include: [{ model: "claude-other" }] },
          });
          assert.strictEqual(totalOutputTokens(unseen), 11);
          yield* restarted.awaitPersisted;

          // A saved scan with an entry this server cannot read covers nothing.
          const { stateDir } = yield* ServerConfig.ServerConfig;
          const cachePath = NodePath.join(stateDir, SCAN_CACHE_FILE_NAME);
          yield* Effect.promise(async () => {
            const document = decodeUnknownJsonString(await NodeFSP.readFile(cachePath, "utf8")) as {
              files: Record<string, Record<string, unknown>>;
            };
            const [entry] = Object.values(document.files);
            document.files[NodePath.join(NodePath.dirname(transcript), "broken.jsonl")] = {
              ...entry,
              r: "broken",
            };
            await NodeFSP.writeFile(cachePath, JSON.stringify(document));
          });
          const reloaded = yield* UsageService.make;
          assert.isUndefined(claude(yield* reloaded.readSummary(provisional))?.refreshing);
        }).pipe(
          Effect.scoped,
          Effect.provide(layerService({ prefix: "usage-service-provisional", home, settings })),
        );
      }),
  );

  it.effect("filters original model IDs before aliases, pricing, buckets and session counts", () =>
    Effect.gen(function* () {
      const { transcript, settings, home } = yield* setup;
      yield* Effect.promise(() =>
        NodeFSP.writeFile(
          transcript,
          claudeLine(1, 3, "orbit-1", "mixed") +
            claudeLine(2, 5, "orbit-2", "mixed") +
            claudeLine(3, 7, "drift-9", "mixed") +
            claudeLine(4, 11, "drift-9", "excluded-only"),
        ),
      );
      const feedRows = [feedRow("orbit-1", 1, 10, 1), feedRow("orbit-2", 2, 20, 2)];
      const include = {
        // The codex selector must not match the Claude drift-9 records.
        include: [
          { provider: "claude", model: "orbit-1" },
          { model: "orbit-2" },
          { provider: "codex", model: "drift-9" },
        ],
      };
      const exclude = { exclude: [{ model: "drift-9" }] };
      const HOURLY: UsageSummaryInput = {
        ...WINDOW,
        resolution: "hour",
        sinceTime: "2026-08-01T09:00:00Z",
        untilTime: "2026-08-01T11:00:00Z",
      };
      const cells = (summary: UsageSummary) =>
        summary.buckets.map(({ model, totals, costUsd, records, sessions }) => ({
          model,
          outputTokens: totals.outputTokens,
          costUsd: Math.round(costUsd * 1e6),
          records,
          sessions,
        }));

      yield* Effect.gen(function* () {
        const service = yield* UsageService.make;
        // Same service, concurrent reads: the in-flight key must keep these scans apart.
        const [unfiltered, noOp, keepNothing, included, reordered, excluded, hourly] =
          yield* Effect.all(
            [
              service.readSummary(WINDOW),
              service.readSummary({ ...WINDOW, modelFilter: { exclude: [] } }),
              service.readSummary({ ...WINDOW, modelFilter: { include: [] } }),
              service.readSummary({ ...WINDOW, modelFilter: include }),
              service.readSummary({
                ...WINDOW,
                modelFilter: { include: [...include.include].reverse() },
              }),
              service.readSummary({ ...WINDOW, modelFilter: exclude }),
              service.readSummary({ ...HOURLY, modelFilter: include }),
            ],
            { concurrency: "unbounded" },
          );

        // Unfiltered keeps today's behavior: the alias folds drift-9 into orbit-1.
        assert.deepStrictEqual(cells(unfiltered), [
          { model: "orbit-1", outputTokens: 21, costUsd: 240, records: 3, sessions: 2 },
          { model: "orbit-2", outputTokens: 5, costUsd: 120, records: 1, sessions: 1 },
        ]);
        assert.strictEqual(unfiltered.sources[0]?.distinctSessions, 2);
        assert.strictEqual(unfiltered.modelFilter, undefined);
        assert.strictEqual(noOp, unfiltered);
        assert.deepStrictEqual(keepNothing.buckets, []);
        assert.strictEqual(keepNothing.sources[0]?.distinctSessions, 0);

        const kept = [
          { model: "orbit-1", outputTokens: 3, costUsd: 40, records: 1, sessions: 1 },
          { model: "orbit-2", outputTokens: 5, costUsd: 120, records: 1, sessions: 1 },
        ];
        assert.deepStrictEqual(cells(included), kept);
        assert.deepStrictEqual(cells(excluded), kept);
        assert.deepStrictEqual(cells(hourly), kept);
        assert.strictEqual(hourly.buckets[0]?.hourStart, "2026-08-01T10:00:00.000Z");
        for (const summary of [included, excluded, hourly]) {
          assert.strictEqual(summary.sources[0]?.distinctSessions, 1);
        }
        // Equal filters share one scan and echo one canonical form.
        assert.strictEqual(reordered, included);
        assert.deepStrictEqual(included.modelFilter, {
          include: [
            { provider: "claude", model: "orbit-1" },
            { provider: "codex", model: "drift-9" },
            { model: "orbit-2" },
          ],
        });
      }).pipe(
        Effect.scoped,
        Effect.provide(
          layerService({
            prefix: "usage-service-model-filter-test",
            home,
            settings: { ...settings, usageModelAliases: { "drift-9": "orbit-1" } },
            feedRows,
          }),
        ),
      );
    }),
  );

  it.effect("reprices unchanged transcripts when custom prices are added, edited, or removed", () =>
    Effect.gen(function* () {
      const { transcript, settings, home } = yield* setup;
      yield* Effect.promise(() => NodeFSP.writeFile(transcript, claudeLine(1, 5, "example-model")));

      yield* Effect.gen(function* () {
        const settingsService = yield* ServerSettings.ServerSettingsService;
        const service = yield* UsageService.make;

        const original = yield* service.readSummary(WINDOW);
        assert.strictEqual(original.buckets[0]?.costUsd, 0);
        assert.strictEqual(original.buckets[0]?.unpricedRecords, 1);

        yield* settingsService.updateSettings({
          usagePriceOverrides: {
            "example-model": { inputCostPerMillionTokens: 2, outputCostPerMillionTokens: 8 },
          },
        });
        const overridden = yield* service.readSummary(WINDOW);
        assert.closeTo(overridden.buckets[0]?.costUsd ?? -1, 0.00006, 1e-12);
        assert.strictEqual(overridden.buckets[0]?.costSource, "modelPriced");
        assert.strictEqual(overridden.buckets[0]?.unpricedRecords, 0);
        assert.deepStrictEqual(overridden.buckets[0]?.totals, original.buckets[0]?.totals);

        yield* settingsService.updateSettings({
          usagePriceOverrides: {
            "example-model": { inputCostPerMillionTokens: 4, outputCostPerMillionTokens: 16 },
          },
        });
        const edited = yield* service.readSummary(WINDOW);
        assert.closeTo(edited.buckets[0]?.costUsd ?? -1, 0.00012, 1e-12);

        yield* settingsService.updateSettings({ usagePriceOverrides: { "example-model": null } });
        const restored = yield* service.readSummary(WINDOW);
        assert.deepStrictEqual(restored.buckets, original.buckets);
      }).pipe(
        Effect.scoped,
        Effect.provide(
          layerService({ prefix: "usage-service-price-overrides-test", home, settings }),
        ),
      );
    }),
  );

  it.effect(
    "retains Codex reconciliation and partial coverage through persisted restart, append and repair",
    () =>
      Effect.gen(function* () {
        const { home, settings } = yield* setup;
        const dir = NodePath.join(home, "codex", "sessions");
        const transcript = NodePath.join(dir, "rollout.jsonl");
        const usage = (input: number, output: number) => ({
          input_tokens: input,
          output_tokens: output,
          total_tokens: input + output,
        });
        const counted = (input: number, output: number, totalInput: number, totalOutput: number) =>
          encodeUnknownJsonString({
            type: "event_msg",
            timestamp: "2026-08-01T10:00:00Z",
            payload: {
              type: "token_count",
              info: {
                last_token_usage: usage(input, output),
                total_token_usage: usage(totalInput, totalOutput),
              },
            },
          });
        const tier = (service_tier: string) =>
          encodeUnknownJsonString({
            type: "event_msg",
            payload: { type: "thread_settings_applied", thread_settings: { service_tier } },
          });
        const firstUsage = counted(100, 20, 100, 20);
        const bad = counted(10, 2, 130, 28);
        // Cross the reader's projection threshold so cumulative fields must survive selection.
        const stale = counted(20, 5, 100, 20).replace(
          '"payload":',
          '"padding":' + encodeUnknownJsonString("x".repeat(9 * 1024 * 1024)) + ',"payload":',
        );
        let content = [
          encodeUnknownJsonString({ type: "turn_context", payload: { model: "gpt-6-astra" } }),
          firstUsage,
          stale,
          tier("priority"),
          bad,
        ].join("\n");
        const initialMtimeSeconds = yield* Effect.promise(async () => {
          await NodeFSP.mkdir(dir, { recursive: true });
          await NodeFSP.writeFile(transcript, content);
          const stat = await NodeFSP.stat(transcript);
          const wholeSecond = Math.floor(stat.mtimeMs / 1000);
          await NodeFSP.utimes(transcript, wholeSecond, wholeSecond);
          return wholeSecond;
        });
        yield* Effect.gen(function* () {
          const verify = (
            summary: UsageSummary,
            output: number,
            cost: number,
            malformed: number,
          ) => {
            assert.strictEqual(totalOutputTokens(summary), output);
            assert.strictEqual(speedWeightedMicros(summary), cost);
            const source = summary.sources.find(
              (source) => source.fingerprint.provider === "codex",
            );
            assert.strictEqual(source?.status, malformed === 0 ? "ok" : "partial");
            assert.strictEqual(source?.malformedRecords, malformed);
            if (malformed > 0) assert.match(source?.message ?? "", /1 malformed or inconsistent/);
            else assert.notMatch(source?.message ?? "", /malformed|inconsistent/);
          };
          const first = yield* UsageService.make;
          const cold = yield* first.readSummary(WINDOW);
          verify(cold, 20, 20, 1);
          yield* first.awaitPersisted;
          const restarted = yield* UsageService.make;
          // Blank the file at the exact same size and mtime: any re-read would drop all 20 tokens.
          yield* Effect.promise(async () => {
            await NodeFSP.writeFile(transcript, Buffer.alloc(Buffer.byteLength(content), 0x20));
            await NodeFSP.utimes(transcript, initialMtimeSeconds, initialMtimeSeconds);
          });
          verify(yield* first.readSummary(WINDOW), 20, 20, 1);
          verify(yield* restarted.readSummary(WINDOW), 20, 20, 1);

          // Leave the earlier usage line blanked while restoring the guard bytes and appending:
          // only incremental resume from the persisted offset retains the original 20 tokens.
          const append = "\n" + counted(10, 2, 140, 30) + "\n";
          const resumedPrefix = content.replace(
            firstUsage,
            " ".repeat(Buffer.byteLength(firstUsage)),
          );
          content += append;
          yield* Effect.promise(() => NodeFSP.writeFile(transcript, resumedPrefix + append));
          verify(yield* restarted.readSummary(WINDOW), 22, 24, 1);
          yield* restarted.awaitPersisted;
          const resumed = yield* UsageService.make;
          verify(yield* resumed.readSummary(WINDOW), 22, 24, 1);
          const next = tier("ultrafast") + "\n" + counted(10, 2, 150, 32) + "\n";
          content += next;
          yield* Effect.promise(() => NodeFSP.appendFile(transcript, next));
          verify(yield* resumed.readSummary(WINDOW), 24, 36, 1);

          const repaired = content.replace(bad, counted(30, 8, 130, 28));
          assert.strictEqual(Buffer.byteLength(repaired), Buffer.byteLength(content));
          yield* Effect.promise(async () => {
            const stat = await NodeFSP.stat(transcript);
            await NodeFSP.writeFile(transcript, repaired);
            await NodeFSP.utimes(transcript, stat.atime, stat.mtimeMs / 1000 + 1);
          });
          verify(yield* resumed.readSummary(WINDOW), 32, 52, 0);
        }).pipe(
          Effect.provide(
            layerService({
              prefix: "usage-codex-reconciliation",
              home,
              settings,
              feedRows: ASTRA_FEED,
            }),
          ),
        );
      }),
  );

  it.effect(
    "merges partial Claude copies through tail replacement, newline completion and restart",
    () =>
      Effect.gen(function* () {
        const { transcript, settings, home } = yield* setup;
        const partial = claudeCopy(PARTIAL_USAGE);
        const complete = claudeCopy(COMPLETE_USAGE);
        yield* Effect.promise(() => NodeFSP.writeFile(transcript, partial));
        yield* Effect.gen(function* () {
          const first = yield* UsageService.make;
          assert.strictEqual(totalOutputTokens(yield* first.readSummary(WINDOW)), 3);
          yield* first.awaitPersisted;

          yield* Effect.promise(() => NodeFSP.appendFile(transcript, complete.trimEnd()));
          const resumed = yield* UsageService.make;
          const tail = yield* resumed.readSummary(WINDOW);
          assert.deepStrictEqual(tail.buckets[0]?.totals, COMPLETE_TOTALS);
          assert.strictEqual(tail.buckets[0]?.records, 1);
          assert.closeTo(tail.buckets[0]?.costUsd ?? 0, COMPLETE_COST_USD, 1e-12);
          yield* resumed.awaitPersisted;
          const restarted = yield* UsageService.make;
          assert.deepStrictEqual((yield* restarted.readSummary(WINDOW)).buckets, tail.buckets);

          // Grow the file without changing its settled prefix: the old tail must be discarded.
          yield* Effect.promise(() =>
            NodeFSP.writeFile(transcript, partial + claudeLine(2, 7) + claudeLine(3, 5)),
          );
          const replaced = yield* restarted.readSummary(WINDOW);
          assert.strictEqual(totalOutputTokens(replaced), 3 + 7 + 5);
          assert.strictEqual(replaced.buckets[0]?.totals.reasoningTokens, 0);
          assert.strictEqual(replaced.buckets[0]?.records, 3);

          yield* Effect.promise(() => NodeFSP.appendFile(transcript, complete.trimEnd()));
          const grown = yield* restarted.readSummary(WINDOW);
          assert.deepStrictEqual(grown.buckets[0]?.totals, {
            ...COMPLETE_TOTALS,
            uncachedInputTokens: 22,
            outputTokens: 264 + 7 + 5,
          });
          assert.strictEqual(grown.buckets[0]?.records, 3);
          yield* Effect.promise(() => NodeFSP.appendFile(transcript, "\n"));
          assert.deepStrictEqual((yield* restarted.readSummary(WINDOW)).buckets, grown.buckets);
          yield* restarted.awaitPersisted;
          assert.deepStrictEqual(
            (yield* (yield* UsageService.make).readSummary(WINDOW)).buckets,
            grown.buckets,
          );
        }).pipe(
          Effect.provide(
            layerService({
              prefix: "usage-service-copy-lifecycle-test",
              home,
              settings,
              feedRows: COPY_FEED,
            }),
          ),
        );
      }),
  );

  it.effect.each([4, 14])(
    "upgrades a v%s cache: reparses live Codex usage, keeps deleted rollouts, removes the old file",
    (version) =>
      Effect.gen(function* () {
        yield* TestClock.setTime(Date.parse("2026-08-02T12:00:00Z"));
        const { home, settings } = yield* setup;
        const sessions = NodePath.join(home, "codex", "sessions");
        const rollout = (sessionId: string, outputTokens: number) =>
          [
            { type: "session_meta", payload: { id: sessionId } },
            { type: "turn_context", payload: { model: "gpt-6-astra" } },
            {
              type: "event_msg",
              payload: {
                type: "thread_settings_applied",
                thread_settings: { service_tier: "ultrafast" },
              },
            },
            {
              type: "event_msg",
              timestamp: "2026-08-01T10:00:00Z",
              payload: {
                type: "token_count",
                info: {
                  last_token_usage: { input_tokens: 0, output_tokens: outputTokens },
                  total_token_usage: { input_tokens: 100, output_tokens: outputTokens + 30 },
                },
              },
            },
          ]
            .map((line) => encodeUnknownJsonString(line))
            .join("\n") + "\n";
        const live = NodePath.join(sessions, "live.jsonl");
        const deleted = NodePath.join(sessions, "deleted.jsonl");
        yield* Effect.promise(async () => {
          await NodeFSP.mkdir(sessions, { recursive: true });
          await NodeFSP.writeFile(live, rollout("live", 10));
          await NodeFSP.writeFile(deleted, rollout("deleted", 20));
        });

        yield* Effect.gen(function* () {
          const { stateDir } = yield* ServerConfig.ServerConfig;
          const cachePath = NodePath.join(stateDir, SCAN_CACHE_FILE_NAME);
          const legacyPath = NodePath.join(
            stateDir,
            version === 4 ? "usage-scan-cache.json" : `usage-scan-cache-v${version}.json`,
          );
          const first = yield* UsageService.make;
          yield* first.readSummary(WINDOW);
          yield* first.awaitPersisted;

          yield* Effect.promise(async () => {
            const livePath = await NodeFSP.realpath(live);
            const document = decodeUnknownJsonString(await NodeFSP.readFile(cachePath, "utf8")) as {
              files: Record<string, { r: unknown[][]; mr: number; cs: Record<string, unknown> }>;
            };
            for (const [path, file] of Object.entries(document.files)) {
              file.r = file.r.map((row) => [
                ...row.slice(0, 6),
                path === livePath ? 99 : row[6],
                ...row.slice(7, 10),
                version === 4 ? 0 : 1,
              ]);
              if (version === 4) {
                delete file.cs.speed;
                delete file.cs.lastCumulativeUsage;
                delete file.cs.malformedRecords;
              } else if (path === livePath) {
                file.r = [];
                file.mr = 1;
                file.cs.malformedRecords = 1;
              }
            }
            const text = encodeUnknownJsonString({ ...document, version });
            await NodeFSP.rm(cachePath);
            await NodeFSP.writeFile(legacyPath, text);
            await NodeFSP.rm(deleted);
            await NodeFSP.mkdir(`${cachePath}.stale`);
            await NodeFSP.utimes(`${cachePath}.stale`, 0, 0);
            await NodeFSP.mkdir(`${cachePath}.active`);
            const abandonedWrite = NodePath.join(stateDir, "noli-write-abandoned");
            await NodeFSP.mkdir(abandonedWrite);
            await NodeFSP.writeFile(NodePath.join(abandonedWrite, "contents.tmp"), "partial");
            await NodeFSP.utimes(abandonedWrite, 0, 0);
          });

          const upgraded = yield* UsageService.make;
          const summary = yield* upgraded.readSummary(WINDOW);
          assert.strictEqual(totalOutputTokens(summary), 30);
          assert.strictEqual(speedWeightedMicros(summary), 60 + 20 * (version === 4 ? 1 : 2));
          yield* upgraded.awaitPersisted;
          assert.deepStrictEqual(
            (yield* Effect.promise(() => NodeFSP.readdir(stateDir)))
              .filter((name) => name.startsWith("usage-scan-cache"))
              .toSorted(),
            [SCAN_CACHE_FILE_NAME, `${SCAN_CACHE_FILE_NAME}.active`],
          );
          assert.deepStrictEqual(
            (yield* Effect.promise(() => NodeFSP.readdir(stateDir))).filter((name) =>
              name.startsWith("noli-write-"),
            ),
            [],
          );
        }).pipe(
          Effect.provide(
            layerService({
              prefix: "usage-service-cache-upgrade-test",
              home,
              settings,
              feedRows: ASTRA_FEED,
            }),
          ),
        );
      }),
  );

  it.effect("preserves saved tokens, costs and sessions after transcript cleanup and restart", () =>
    Effect.gen(function* () {
      const { transcript, settings, home } = yield* setup;
      const content = claudeLine(1, 5);
      yield* Effect.promise(() => NodeFSP.writeFile(transcript, content));
      yield* Effect.gen(function* () {
        const service = yield* UsageService.make;
        const first = yield* service.readSummary(WINDOW);
        assert.strictEqual(totalOutputTokens(first), 5);
        assert.isAbove(first.buckets[0]?.costUsd ?? 0, 0);

        yield* Effect.promise(() => NodeFSP.rm(transcript));
        const deleted = yield* service.readSummary(WINDOW);
        assert.deepStrictEqual(deleted.buckets, first.buckets);
        assert.deepStrictEqual(deleted.sources, first.sources);

        yield* service.awaitPersisted;
        const restarted = yield* UsageService.make;
        const restored = yield* restarted.readSummary(WINDOW);
        assert.deepStrictEqual(restored.buckets, first.buckets);
        assert.deepStrictEqual(restored.sources, first.sources);

        yield* Effect.promise(() => NodeFSP.writeFile(transcript + ".jsonl", content));
        const moved = yield* restarted.readSummary(WINDOW);
        assert.deepStrictEqual(moved.buckets, first.buckets);
        assert.strictEqual(moved.sources[0]?.distinctSessions, 1);
        yield* restarted.awaitPersisted;

        const replacementProjects = NodePath.join(home, "replacement-projects");
        yield* Effect.promise(() => NodeFSP.mkdir(replacementProjects));
        yield* Effect.promise(() =>
          NodeFSP.rm(NodePath.join(home, "claude", "projects"), { recursive: true }),
        );
        const afterRootCleanup = yield* UsageService.make;
        const missingRoot = yield* afterRootCleanup.readSummary(WINDOW);
        assert.deepStrictEqual(missingRoot.buckets, first.buckets);
        assert.strictEqual(missingRoot.sources[0]?.distinctSessions, 1);
        assert.strictEqual(missingRoot.sources[0]?.status, "ok");
        assert.deepStrictEqual(missingRoot.sources[0]?.fingerprint, first.sources[0]?.fingerprint);
        yield* Effect.promise(async () => {
          const projects = NodePath.join(home, "claude", "projects");
          await NodeFSP.rename(replacementProjects, projects);
          await NodeFSP.writeFile(NodePath.join(projects, "new.jsonl"), claudeLine(2, 7));
        });
        const recreated = yield* afterRootCleanup.readSummary(WINDOW);
        assert.strictEqual(totalOutputTokens(recreated), 12);
        assert.deepStrictEqual(recreated.sources[0]?.fingerprint, first.sources[0]?.fingerprint);

        const merged = mergeUsage(
          [
            {
              environmentId: EnvironmentId.make("cleanup-test"),
              label: "test",
              summary: recreated,
            },
            {
              environmentId: EnvironmentId.make("other-environment"),
              label: "before cleanup",
              summary: first,
            },
          ],
          missingRoot.contractVersion,
        );
        assert.strictEqual(merged.outputTokens, 12);
        assert.strictEqual(merged.sessions, 1);
        assert.strictEqual(merged.costUsd, recreated.buckets[0]?.costUsd);

        const outsideWindow = yield* restarted.readSummary({
          ...WINDOW,
          sinceDay: UsageDay.make("2026-08-02"),
        });
        assert.deepStrictEqual(outsideWindow.buckets, []);
        assert.strictEqual(outsideWindow.sources[0]?.distinctSessions, 0);
      }).pipe(
        Effect.scoped,
        Effect.provide(
          layerService({
            prefix: "usage-service-cleanup-test",
            home,
            settings,
            feedRows: [feedRow("claude-fable-5", 10, 50, 10)],
          }),
        ),
      );
    }),
  );

  it.effect.each([
    { label: "the default 92 days", retention: undefined, expected: 1 },
    { label: "unlimited", retention: "unlimited" as const, expected: 15 },
  ])(
    "retains deleted transcripts according to $label across restart and settings changes",
    ({ retention, expected }) =>
      Effect.gen(function* () {
        const { transcript, settings, home } = yield* setup;
        const now = Date.parse("2026-08-02T12:00:00Z");
        yield* TestClock.setTime(now);
        const window = { ...WINDOW, sinceDay: UsageDay.make("2024-01-01") };
        const files = [92, 93, 180, 730].map((days, index) => ({
          path: `${transcript}-${index}.jsonl`,
          timestamp: now - days * 86400000,
          content: claudeLine(index, 2 ** index).replace(
            "2026-08-01T10:00:00Z",
            DateTime.formatIso(DateTime.makeUnsafe(now - days * 86400000)),
          ),
        }));
        yield* Effect.promise(async () => {
          for (const file of files) {
            await NodeFSP.writeFile(file.path, file.content);
            await NodeFSP.utimes(file.path, file.timestamp / 1000, file.timestamp / 1000);
          }
        });
        yield* Effect.gen(function* () {
          const service = yield* UsageService.make;
          const first = yield* service.readSummary(window);
          assert.strictEqual(totalOutputTokens(first), 15);
          yield* service.awaitPersisted;
          yield* Effect.forEach(files, (file) => Effect.promise(() => NodeFSP.rm(file.path)), {
            concurrency: "unbounded",
            discard: true,
          });
          const restarted = yield* UsageService.make;
          const saved = yield* restarted.readSummary(window);
          assert.strictEqual(totalOutputTokens(saved), expected);
          assert.deepStrictEqual(saved.sources[0]?.fingerprint, first.sources[0]?.fingerprint);
          const narrow = yield* restarted.readSummary(WINDOW);
          assert.strictEqual(totalOutputTokens(narrow), 0);
          assert.strictEqual(narrow.sources[0]?.distinctSessions, 0);

          const config = yield* ServerSettings.ServerSettingsService;
          yield* config.updateSettings({ usageHistoryRetentionDays: 1 });
          assert.strictEqual(totalOutputTokens(yield* restarted.readSummary(window)), 0);
          yield* restarted.awaitPersisted;
          yield* config.updateSettings({ usageHistoryRetentionDays: "unlimited" });
          const afterPruning = yield* UsageService.make;
          assert.strictEqual(totalOutputTokens(yield* afterPruning.readSummary(window)), 0);
        }).pipe(
          Effect.provide(
            layerService({
              prefix: "usage-service-retention",
              home,
              settings: {
                ...settings,
                ...(retention === undefined ? {} : { usageHistoryRetentionDays: retention }),
              },
            }),
          ),
        );
      }),
  );

  it.effect("does not orphan an in-flight scan when its first caller is interrupted", () =>
    Effect.gen(function* () {
      const { settings, home } = yield* setup;
      const service = yield* UsageService.make.pipe(
        Effect.provide(layerService({ prefix: "usage-service-interruption-test", home, settings })),
      );

      let orphanedAt: number | undefined;
      // oxlint-disable-next-line noli/no-polling-loop-in-tests -- Fixed-count scheduler interruption matrix; each iteration exercises a different interruption point.
      for (let interruptAt = 1; interruptAt <= 31; interruptAt += 1) {
        const tasks: Array<() => void> = [];
        const dispatcher: Scheduler.SchedulerDispatcher = {
          scheduleTask: (task) => tasks.push(task),
          flush: () => {
            let task: (() => void) | undefined;
            while ((task = tasks.shift()) !== undefined) task();
          },
        };

        let requestFiber: Fiber.Fiber<unknown, unknown> | undefined;
        let requestChecks = 0;
        const scheduler: Scheduler.Scheduler = {
          executionMode: "async",
          makeDispatcher: () => dispatcher,
          shouldYield: (fiber) => {
            if (fiber !== requestFiber) return false;
            requestChecks += 1;
            if (requestChecks !== interruptAt) return false;
            fiber.interruptUnsafe();
            return true;
          },
        };

        const input: UsageSummaryInput = {
          ...WINDOW,
          sinceDay: UsageDay.make("2026-09-01"),
          untilDay: UsageDay.make(`2026-08-${String(interruptAt).padStart(2, "0")}`),
        };
        const first = yield* service
          .readSummary(input)
          .pipe(
            Effect.exit,
            Effect.provideService(Scheduler.Scheduler, scheduler),
            Effect.forkChild,
          );
        requestFiber = first;
        yield* Effect.yieldNow;
        dispatcher.flush();

        const second = yield* service.readSummary(input).pipe(
          Effect.match({
            onFailure: (error) => error.reason,
            onSuccess: () => "success" as const,
          }),
          Effect.provideService(Scheduler.Scheduler, scheduler),
          Effect.forkChild,
        );
        yield* Effect.yieldNow;
        dispatcher.flush();
        const secondExit = second.pollUnsafe();
        if (secondExit === undefined) {
          second.interruptUnsafe();
          orphanedAt = interruptAt;
          break;
        }
        if (Exit.isFailure(secondExit)) {
          assert.fail("the matching request fiber was interrupted");
        }
        assert.strictEqual(secondExit.value, "invalidWindow");
      }

      assert.isUndefined(
        orphanedAt,
        `interruption left the next matching request pending at scheduler check ${orphanedAt}`,
      );
    }),
  );

  it.effect(
    "parses each cold transcript once across overlapping windows and keeps the settled summary cached",
    () =>
      Effect.gen(function* () {
        const { transcript, settings, home } = yield* setup;
        const paths = Array.from({ length: 12 }, (_, i) =>
          NodePath.join(NodePath.dirname(transcript), `session-${i}.jsonl`),
        );
        yield* Effect.forEach(paths, (file, i) =>
          Effect.promise(() =>
            NodeFSP.writeFile(file, claudeLine(i, i + 1, "claude-fable-5", `session-${i % 5}`)),
          ),
        );
        const windows = ["2026-07-01", "2026-07-20", "2026-07-31"].map(
          (sinceDay): UsageSummaryInput => ({ ...WINDOW, sinceDay: UsageDay.make(sinceDay) }),
        );
        const serviceLayer = (prefix: string) =>
          layerService({ prefix, home, settings, feedRows: COPY_FEED });
        const sequential = yield* Effect.gen(function* () {
          const service = yield* UsageService.make;
          return yield* Effect.forEach(windows, (input) => service.readSummary(input));
        }).pipe(Effect.provide(serviceLayer("overlap-sequential")));

        const parsedFiles: unknown[] = [];
        let dirScans = 0;
        const parseTracer = Tracer.make({
          span(options) {
            const span = new Tracer.NativeSpan(options);
            const end = span.end.bind(span);
            span.end = (endTime, exit) => {
              end(endTime, exit);
              if (options.name === "UsageService.scanTranscriptDir") {
                dirScans += 1;
                const parsed = span.attributes.get("usage.files_parsed");
                if (parsed !== undefined) parsedFiles.push(parsed);
              }
            };
            return span;
          },
        });
        const { overlapping, followUpDirScans } = yield* Effect.gen(function* () {
          const service = yield* UsageService.make;
          const overlapping = yield* Effect.forEach(
            windows,
            (input) => service.readSummary(input),
            {
              concurrency: "unbounded",
            },
          );
          // Every overlapping window reused the settled cold cache entries, so a follow-up maxStaleMs read hits summaryCache.
          const scansBefore = dirScans;
          const cached = yield* Effect.forEach(windows, (input) =>
            service.readSummary({ ...input, maxStaleMs: 60_000 }),
          );
          for (const [index, summary] of cached.entries()) {
            assert.strictEqual(summary.revision, overlapping[index]!.revision);
          }
          return { overlapping, followUpDirScans: dirScans - scansBefore };
        }).pipe(Effect.withTracer(parseTracer), Effect.provide(serviceLayer("overlap-concurrent")));

        // Each window scans the same 12 cold transcripts; only one scan parses each.
        assert.strictEqual(
          parsedFiles.reduce((sum: number, count) => sum + Number(count), 0),
          paths.length,
        );
        assert.strictEqual(followUpDirScans, 0);
        for (const [index, summary] of overlapping.entries()) {
          assert.strictEqual(totalOutputTokens(summary), 78);
          assert.deepStrictEqual(summary.buckets, sequential[index]!.buckets);
          // Noli's Codex home is in each service's own state directory.
          assert.deepStrictEqual(
            summary.sources.map(({ fingerprint: { resolvedHomePath: _, ...rest }, ...source }) => ({
              ...source,
              fingerprint: rest,
            })),
            sequential[index]!.sources.map(
              ({ fingerprint: { resolvedHomePath: _, ...rest }, ...source }) => ({
                ...source,
                fingerprint: rest,
              }),
            ),
          );
        }
      }).pipe(Effect.scoped),
  );

  it.effect("persists only changed transcripts and restores their usage after deletion", () =>
    Effect.gen(function* () {
      const { transcript, settings, home } = yield* setup;
      const paths = Array.from({ length: 16 }, (_, i) =>
        NodePath.join(NodePath.dirname(transcript), `session-${i}.jsonl`),
      );
      yield* Effect.forEach(paths, (file, i) =>
        Effect.promise(() => NodeFSP.writeFile(file, claudeLine(i, 1))),
      );
      yield* Effect.gen(function* () {
        const { stateDir } = yield* ServerConfig.ServerConfig;
        const cachePath = NodePath.join(stateDir, SCAN_CACHE_FILE_NAME);
        const service = yield* UsageService.make;
        assert.strictEqual(totalOutputTokens(yield* service.readSummary(WINDOW)), 16);
        yield* service.awaitPersisted;
        const base = yield* Effect.promise(() => NodeFSP.stat(cachePath));
        for (const i of [0, 1]) {
          yield* Effect.promise(() => NodeFSP.appendFile(paths[i]!, claudeLine(20 + i, 2)));
          const current = i === 0 ? service : yield* UsageService.make;
          assert.strictEqual(totalOutputTokens(yield* current.readSummary(WINDOW)), 18 + i * 2);
          yield* current.awaitPersisted;
          const saved = yield* Effect.promise(() => NodeFSP.stat(cachePath));
          assert.strictEqual(saved.ino, base.ino);
          assert.strictEqual(saved.size, base.size);
          const changes = yield* Effect.promise(() => NodeFSP.stat(`${cachePath}.changes`));
          assert.isBelow(changes.size, base.size);
        }
        yield* Effect.forEach(paths, (file) => Effect.promise(() => NodeFSP.rm(file)));
        const restored = yield* UsageService.make;
        assert.strictEqual(totalOutputTokens(yield* restored.readSummary(WINDOW)), 20);
        yield* restored.awaitPersisted;
      }).pipe(
        Effect.scoped,
        Effect.provide(layerService({ prefix: "usage-incremental", home, settings })),
      );
    }),
  );

  it.effect.each(["readable", "malformed", "unreadable"] as const)(
    "upgrades a v20 cache with the usage saved in its %s changes file",
    (changesFile) =>
      Effect.gen(function* () {
        const { transcript, settings, home } = yield* setup;
        const paths = Array.from({ length: 16 }, (_, i) =>
          NodePath.join(NodePath.dirname(transcript), `session-${i}.jsonl`),
        );
        yield* Effect.forEach(paths, (file, i) =>
          Effect.promise(() => NodeFSP.writeFile(file, claudeLine(i, 1))),
        );
        yield* Effect.gen(function* () {
          const { stateDir } = yield* ServerConfig.ServerConfig;
          const cachePath = NodePath.join(stateDir, SCAN_CACHE_FILE_NAME);
          const legacyPath = NodePath.join(stateDir, "usage-scan-cache-v20.json");
          const cacheFiles = Effect.promise(async () =>
            (await NodeFSP.readdir(stateDir))
              .filter((name) => name.startsWith("usage-scan-cache-v20"))
              .toSorted(),
          );
          const service = yield* UsageService.make;
          yield* service.readSummary(WINDOW);
          yield* service.awaitPersisted;
          yield* Effect.promise(() => NodeFSP.appendFile(paths[0]!, claudeLine(20, 2)));
          assert.strictEqual(totalOutputTokens(yield* service.readSummary(WINDOW)), 18);
          yield* service.awaitPersisted;

          let legacyChanges = "";
          yield* Effect.promise(async () => {
            for (const suffix of ["", ".changes"]) {
              const document = decodeUnknownJsonString(
                await NodeFSP.readFile(`${cachePath}${suffix}`, "utf8"),
              ) as object;
              legacyChanges = encodeUnknownJsonString({ ...document, version: 20 });
              await NodeFSP.writeFile(`${legacyPath}${suffix}`, legacyChanges);
              await NodeFSP.rm(`${cachePath}${suffix}`);
            }
            for (const file of paths) await NodeFSP.rm(file);
            if (changesFile === "readable") return;
            await NodeFSP.rm(`${legacyPath}.changes`);
            if (changesFile === "malformed") await NodeFSP.writeFile(`${legacyPath}.changes`, "{");
            else await NodeFSP.mkdir(`${legacyPath}.changes`);
          });

          if (changesFile !== "readable") {
            const upgraded = yield* UsageService.make;
            assert.strictEqual(totalOutputTokens(yield* upgraded.readSummary(WINDOW)), 16);
            yield* upgraded.awaitPersisted;
            yield* Effect.promise(() => NodeFSP.stat(cachePath));
            assert.deepStrictEqual(yield* cacheFiles, [
              "usage-scan-cache-v20.json",
              "usage-scan-cache-v20.json.changes",
            ]);
            yield* Effect.promise(async () => {
              await NodeFSP.rm(`${legacyPath}.changes`, { recursive: true });
              await NodeFSP.writeFile(`${legacyPath}.changes`, legacyChanges);
            });
          }

          const merged = yield* UsageService.make;
          assert.strictEqual(totalOutputTokens(yield* merged.readSummary(WINDOW)), 18);
          yield* merged.awaitPersisted;
          assert.deepStrictEqual(yield* cacheFiles, []);
          const restarted = yield* UsageService.make;
          assert.strictEqual(totalOutputTokens(yield* restarted.readSummary(WINDOW)), 18);
        }).pipe(
          Effect.scoped,
          Effect.provide(layerService({ prefix: "usage-v20-changes-upgrade", home, settings })),
        );
      }),
  );

  it.effect("keeps usage that only an older server's v20 snapshot holds", () =>
    Effect.gen(function* () {
      const { transcript, settings, home } = yield* setup;
      const deleted = NodePath.join(NodePath.dirname(transcript), "deleted.jsonl");
      yield* Effect.promise(async () => {
        await NodeFSP.writeFile(transcript, claudeLine(1, 10));
        await NodeFSP.writeFile(deleted, claudeLine(2, 5));
      });
      yield* Effect.gen(function* () {
        const { stateDir } = yield* ServerConfig.ServerConfig;
        const cachePath = NodePath.join(stateDir, SCAN_CACHE_FILE_NAME);
        const legacyPath = NodePath.join(stateDir, "usage-scan-cache-v20.json");
        const older = yield* UsageService.make;
        assert.strictEqual(totalOutputTokens(yield* older.readSummary(WINDOW)), 15);
        yield* older.awaitPersisted;
        const legacySnapshot = yield* Effect.promise(async () => {
          const document = decodeUnknownJsonString(
            await NodeFSP.readFile(cachePath, "utf8"),
          ) as object;
          await NodeFSP.rm(cachePath);
          await NodeFSP.rm(deleted);
          return encodeUnknownJsonString({ ...document, version: 20 });
        });

        const current = yield* UsageService.make;
        assert.strictEqual(totalOutputTokens(yield* current.readSummary(WINDOW)), 10);
        yield* current.awaitPersisted;
        yield* Effect.promise(() => NodeFSP.writeFile(legacyPath, legacySnapshot));

        const merged = yield* UsageService.make;
        assert.strictEqual(totalOutputTokens(yield* merged.readSummary(WINDOW)), 15);
        yield* merged.awaitPersisted;
        assert.notInclude(
          yield* Effect.promise(() => NodeFSP.readdir(stateDir)),
          "usage-scan-cache-v20.json",
        );
        const restarted = yield* UsageService.make;
        assert.strictEqual(totalOutputTokens(yield* restarted.readSummary(WINDOW)), 15);
      }).pipe(
        Effect.scoped,
        Effect.provide(layerService({ prefix: "usage-v20-snapshot-merge", home, settings })),
      );
    }),
  );

  it.effect(
    "reuses fresh superset scans and cached summaries under maxStaleMs while bypassing them on explicit refresh",
    () =>
      Effect.gen(function* () {
        yield* TestClock.setTime(Date.parse("2026-08-02T15:00:00Z"));
        const { transcript, settings, home } = yield* setup;
        const earlier = NodePath.join(NodePath.dirname(transcript), "earlier.jsonl");
        yield* Effect.promise(async () => {
          await NodeFSP.writeFile(earlier, claudeLine(1, 5));
          await NodeFSP.writeFile(
            transcript,
            claudeLine(2, 7).replace("2026-08-01T10:00:00Z", "2026-08-02T12:00:00Z"),
          );
        });
        const service = yield* UsageService.make.pipe(
          Effect.provide(layerService({ prefix: "usage-service-max-stale", home, settings })),
        );

        const wide = yield* service.readSummary(WINDOW);
        assert.strictEqual(totalOutputTokens(wide), 12);

        // Append new usage on disk; a maxStaleMs read reuses the fresh scan without walking disk.
        yield* Effect.promise(() =>
          NodeFSP.appendFile(
            transcript,
            claudeLine(3, 9).replace("2026-08-01T10:00:00Z", "2026-08-02T13:00:00Z"),
          ),
        );
        yield* TestClock.adjust("10 seconds");
        const cachedWide = yield* service.readSummary({ ...WINDOW, maxStaleMs: 60_000 });
        assert.strictEqual(totalOutputTokens(cachedWide), 12);
        // A reused answer keeps its scan time, so a newer scan of the same directory still wins a merge.
        assert.strictEqual(cachedWide.readAt, wide.readAt);

        // Narrower window reuses the fresh wide scan's cached files and pre-aggregated rollups.
        const narrow = yield* service.readSummary({
          ...WINDOW,
          sinceDay: UsageDay.make("2026-08-02"),
          untilDay: UsageDay.make("2026-08-02"),
          maxStaleMs: 60_000,
        });
        assert.strictEqual(totalOutputTokens(narrow), 7);
        assert.strictEqual(Date.parse(narrow.readAt), Date.parse(wide.readAt));

        // Explicit refresh (no maxStaleMs) scans disk immediately and sees the new record.
        const refreshed = yield* service.readSummary(WINDOW);
        assert.strictEqual(totalOutputTokens(refreshed), 21);

        // Once maxStaleMs expires, stale reuse stops and a fresh scan runs again.
        yield* Effect.promise(() =>
          NodeFSP.appendFile(
            transcript,
            claudeLine(4, 4).replace("2026-08-01T10:00:00Z", "2026-08-02T14:00:00Z"),
          ),
        );
        yield* TestClock.adjust("65 seconds");
        const expired = yield* service.readSummary({ ...WINDOW, maxStaleMs: 60_000 });
        assert.strictEqual(totalOutputTokens(expired), 25);
      }),
  );

  it.effect(
    "matches exact aggregation with pre-aggregated daily rollups across duplicates, aliases, overrides, filters, and malformed lines",
    () =>
      Effect.gen(function* () {
        yield* TestClock.setTime(Date.parse("2026-09-05T12:00:00Z"));
        const { transcript, settings, home } = yield* setup;
        const dir = NodePath.dirname(transcript);
        const dupFile = NodePath.join(dir, "dup.jsonl");
        const isolatedFile = NodePath.join(dir, "isolated.jsonl");
        const malformedFile = NodePath.join(dir, "malformed.jsonl");
        yield* Effect.promise(async () => {
          await NodeFSP.writeFile(transcript, claudeLine(1, 5, "model-a"));
          await NodeFSP.writeFile(
            dupFile,
            claudeLine(1, 8, "model-a") + claudeLine(2, 3, "model-b"),
          );
          await NodeFSP.writeFile(
            isolatedFile,
            claudeLine(10, 11, "model-alias") + claudeLine(11, 4, "model-b"),
          );
          await NodeFSP.writeFile(malformedFile, "{bad json\n" + claudeLine(12, 2, "model-a"));
        });
        const configuredSettings = {
          ...settings,
          usageModelAliases: { "model-alias": "model-a" },
          usagePriceOverrides: {
            "model-a": { inputCostPerMillionTokens: 2, outputCostPerMillionTokens: 4 },
            "model-b": { inputCostPerMillionTokens: 1, outputCostPerMillionTokens: 2 },
          },
        };
        const service = yield* UsageService.make.pipe(
          Effect.provide(
            layerService({
              prefix: "usage-service-rollup-equivalence",
              home,
              settings: configuredSettings,
            }),
          ),
        );

        const full = yield* service.readSummary(WINDOW);
        const filtered = yield* service.readSummary({
          ...WINDOW,
          modelFilter: { exclude: [{ model: "model-b" }] },
        });
        // Re-reading exercises the cached PreAggregatedFileRollup path on isolated files.
        const secondFull = yield* service.readSummary(WINDOW);
        assert.deepStrictEqual(secondFull.buckets, full.buckets);
        assert.deepStrictEqual(
          secondFull.sources.map((s) => [
            s.scannedFiles,
            s.skippedFiles,
            s.malformedRecords,
            s.distinctSessions,
          ]),
          full.sources.map((s) => [
            s.scannedFiles,
            s.skippedFiles,
            s.malformedRecords,
            s.distinctSessions,
          ]),
        );
        // Cross-file duplicate msg-1 merged max(5, 8) = 8; total = 8 + 3 + 11 + 4 + 2 = 28.
        assert.strictEqual(totalOutputTokens(full), 28);
        // model-a: 30 in * $2/1M + 21 out * $4/1M = 0.000144; model-b: 20 in * $1/1M + 7 out * $2/1M = 0.000034.
        assert.closeTo(
          full.buckets.reduce((sum, bucket) => sum + bucket.costUsd, 0),
          0.000178,
          1e-12,
        );
        assert.strictEqual(
          full.sources.find((source) => source.fingerprint.provider === "claude")?.distinctSessions,
          1,
        );
        // Filtered excludes model-b (3 + 4 = 7), keeping 8 + 11 + 2 = 21 and cost 0.000144.
        assert.strictEqual(totalOutputTokens(filtered), 21);
        assert.closeTo(
          filtered.buckets.reduce((sum, bucket) => sum + bucket.costUsd, 0),
          0.000144,
          1e-12,
        );
      }),
  );

  it.effect(
    "answers cold provisional reads from the persisted summary snapshot, omits secrets from its cache key, and invalidates it when rates change",
    () =>
      Effect.gen(function* () {
        const { transcript, settings, home } = yield* setup;
        yield* Effect.promise(() => NodeFSP.writeFile(transcript, claudeLine(1, 5)));
        const mcpSecret = "mcp-header-super-secret-value";
        const settingsWithSecrets = {
          ...settings,
          mcpServers: {
            secretServer: {
              enabled: true,
              transport: {
                type: "stdio" as const,
                command: "node",
                args: [],
                env: [{ name: "MCP_SECRET_TOKEN", value: mcpSecret, sensitive: true }],
              },
            },
          },
        };
        const serviceLayer = layerService({
          prefix: "usage-service-persisted-summary",
          home,
          settings: settingsWithSecrets,
          feedRows: [feedRow("claude-fable-5", 10, 50, 10)],
        });

        yield* Effect.gen(function* () {
          const service = yield* UsageService.make;
          const initial = yield* service.readSummary(WINDOW);
          assert.strictEqual(totalOutputTokens(initial), 5);
          assert.deepStrictEqual(initial.pricing, {
            status: "cached",
            source: "feed",
            fetchedAt: null,
            knownModels: 1,
          });
          yield* service.awaitPersisted;

          const { stateDir } = yield* ServerConfig.ServerConfig;
          const summaryPath = NodePath.join(stateDir, "usage-summary-cache-v1.json");
          const fileSystem = yield* FileSystem.FileSystem;
          assert.isTrue(yield* fileSystem.exists(summaryPath));
          const persistedText = yield* fileSystem.readFileString(summaryPath);
          assert.notInclude(persistedText, mcpSecret);

          // Restart serves provisional directly from usage-summary-cache-v1.json with refreshing: true.
          yield* Effect.promise(() => NodeFSP.appendFile(transcript, claudeLine(2, 9)));
          const restarted = yield* UsageService.make;
          const fast = yield* restarted.readSummary({ ...WINDOW, provisional: true });
          assert.strictEqual(totalOutputTokens(fast), 5);
          assert.strictEqual(
            fast.sources.find((source) => source.fingerprint.provider === "claude")?.refreshing,
            true,
          );

          // A new feed snapshot invalidates the persisted summary snapshot.
          const fetchedAtMs = yield* Clock.currentTimeMillis;
          yield* (yield* BenchmarkFeed.BenchmarkFeed).adopt(
            signed([feedRow("claude-fable-5", 20, 100, 20)]),
          );
          const repriced = yield* UsageService.make;
          const savedRepriced = yield* repriced.readSummary({ ...WINDOW, provisional: true });
          assert.strictEqual(totalOutputTokens(savedRepriced), 5);
          assert.closeTo(savedRepriced.buckets[0]?.costUsd ?? -1, 10 * 2e-5 + 5 * 1e-4, 1e-12);
          assert.deepStrictEqual(savedRepriced.pricing, {
            status: "fresh",
            source: "feed",
            fetchedAt: DateTime.formatIso(DateTime.makeUnsafe(fetchedAtMs)),
            knownModels: 1,
          });
        }).pipe(Effect.scoped, Effect.provide(serviceLayer));
      }),
  );

  it.effect(
    "counts archived Codex rollouts once across active, archived, copied, and moved sessions",
    () =>
      Effect.gen(function* () {
        yield* TestClock.setTime(Date.parse("2026-08-02T12:00:00Z"));
        const { home, settings } = yield* setup;
        const codexHome = NodePath.join(home, "codex");
        const sessions = NodePath.join(codexHome, "sessions");
        const archived = NodePath.join(codexHome, "archived_sessions");
        const copied = NodePath.join(sessions, "copied.jsonl");
        const subagent = NodePath.join(sessions, "subagent.jsonl");
        const usageLine = (outputTokens: number, timestamp = "2026-08-01T10:00:00Z") =>
          encodeUnknownJsonString({
            type: "event_msg",
            timestamp,
            payload: {
              type: "token_count",
              info: { last_token_usage: { input_tokens: 0, output_tokens: outputTokens } },
            },
          }) + "\n";
        const rollout = (sessionId: string, outputTokens: number) =>
          [
            { type: "session_meta", payload: { id: sessionId } },
            { type: "turn_context", payload: { model: "gpt-6-astra" } },
          ]
            .map((line) => encodeUnknownJsonString(line))
            .join("\n") +
          "\n" +
          usageLine(outputTokens);
        yield* Effect.promise(async () => {
          await NodeFSP.mkdir(sessions, { recursive: true });
          await NodeFSP.mkdir(archived, { recursive: true });
          await NodeFSP.writeFile(NodePath.join(sessions, "live.jsonl"), rollout("live", 10));
          await NodeFSP.writeFile(NodePath.join(archived, "old.jsonl"), rollout("old", 20));
          await NodeFSP.writeFile(copied, rollout("copy", 40));
          await NodeFSP.copyFile(copied, NodePath.join(archived, "copied.jsonl"));
          await NodeFSP.writeFile(subagent, rollout("subagent", 15));
        });
        const realSessions = yield* Effect.promise(() => NodeFSP.realpath(sessions));

        yield* Effect.gen(function* () {
          const service = yield* UsageService.make;
          const first = yield* service.readSummary(WINDOW);
          assert.strictEqual(totalOutputTokens(first), 85);
          const codexSources = first.sources.filter(
            (source) => source.fingerprint.provider === "codex",
          );
          assert.strictEqual(codexSources.length, 1);
          assert.strictEqual(codexSources[0]?.status, "ok");
          assert.strictEqual(codexSources[0]?.distinctSessions, 4);
          assert.strictEqual(codexSources[0]?.fingerprint.resolvedHomePath, realSessions);
          yield* service.awaitPersisted;

          // Delegated subagents often write a final turn and move to archived_sessions before the next scan.
          yield* Effect.promise(async () => {
            await NodeFSP.appendFile(subagent, usageLine(25, "2026-08-01T10:05:00Z"));
            await NodeFSP.rename(subagent, NodePath.join(archived, "subagent.jsonl"));
            await NodeFSP.unlink(copied);
          });

          const moved = yield* service.readSummary(WINDOW);
          assert.strictEqual(totalOutputTokens(moved), 110);
          assert.strictEqual(
            moved.sources.find((source) => source.fingerprint.provider === "codex")
              ?.distinctSessions,
            4,
          );
          yield* service.awaitPersisted;

          const restarted = yield* UsageService.make;
          const afterRestart = yield* restarted.readSummary(WINDOW);
          assert.strictEqual(totalOutputTokens(afterRestart), 110);
          assert.strictEqual(
            afterRestart.sources.find((source) => source.fingerprint.provider === "codex")
              ?.distinctSessions,
            4,
          );
          yield* restarted.awaitPersisted;

          // Removing archived_sessions still retains cached archived rollouts within the retention window.
          yield* Effect.promise(() => NodeFSP.rm(archived, { recursive: true }));
          const retained = yield* restarted.readSummary(WINDOW);
          assert.strictEqual(totalOutputTokens(retained), 110);
        }).pipe(
          Effect.scoped,
          Effect.provide(layerService({ prefix: "usage-codex-archived", home, settings })),
        );
      }),
  );

  it.effect("marks Codex partial when archived_sessions is unreadable or sessions is missing", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(Date.parse("2026-08-02T12:00:00Z"));
      const { home, settings } = yield* setup;
      const codexHome = NodePath.join(home, "codex");
      const sessions = NodePath.join(codexHome, "sessions");
      const archived = NodePath.join(codexHome, "archived_sessions");
      const rollout = (sessionId: string, outputTokens: number) =>
        [
          { type: "session_meta", payload: { id: sessionId } },
          { type: "turn_context", payload: { model: "gpt-6-astra" } },
          {
            type: "event_msg",
            timestamp: "2026-08-01T10:00:00Z",
            payload: {
              type: "token_count",
              info: { last_token_usage: { input_tokens: 0, output_tokens: outputTokens } },
            },
          },
        ]
          .map((line) => encodeUnknownJsonString(line))
          .join("\n") + "\n";
      yield* Effect.promise(async () => {
        await NodeFSP.mkdir(sessions, { recursive: true });
        await NodeFSP.mkdir(archived, { recursive: true });
        await NodeFSP.writeFile(NodePath.join(sessions, "live.jsonl"), rollout("live", 10));
        await NodeFSP.writeFile(NodePath.join(archived, "old.jsonl"), rollout("old", 20));
      });

      yield* Effect.gen(function* () {
        const service = yield* UsageService.make;
        const complete = yield* service.readSummary(WINDOW);
        assert.strictEqual(totalOutputTokens(complete), 30);
        assert.strictEqual(
          complete.sources.find((source) => source.fingerprint.provider === "codex")?.status,
          "ok",
        );
        yield* service.awaitPersisted;

        yield* Effect.promise(async () => {
          await NodeFSP.rm(archived, { recursive: true });
          await NodeFSP.writeFile(archived, "not a directory");
        });
        const unreadable = yield* service.readSummary(WINDOW);
        assert.strictEqual(
          unreadable.sources.find((source) => source.fingerprint.provider === "codex")?.status,
          "partial",
        );
        assert.strictEqual(totalOutputTokens(unreadable), 30);

        // An archive-only scan without the active sessions directory reports partial, not ok.
        yield* Effect.promise(async () => {
          await NodeFSP.rm(archived, { force: true });
          await NodeFSP.mkdir(archived, { recursive: true });
          await NodeFSP.writeFile(NodePath.join(archived, "old.jsonl"), rollout("old", 20));
          await NodeFSP.rm(sessions, { recursive: true });
        });
        const archiveOnly = yield* Effect.gen(function* () {
          return yield* (yield* UsageService.make).readSummary(WINDOW);
        }).pipe(
          Effect.scoped,
          Effect.provide(layerService({ prefix: "usage-codex-archive-only", home, settings })),
        );
        assert.strictEqual(totalOutputTokens(archiveOnly), 20);
        assert.strictEqual(
          archiveOnly.sources.find((source) => source.fingerprint.provider === "codex")?.status,
          "partial",
        );
      }).pipe(
        Effect.scoped,
        Effect.provide(layerService({ prefix: "usage-codex-partial", home, settings })),
      );
    }),
  );

  it.effect(
    "returns a deterministic revision, omits buckets on matching ifRevision, coalesces conditional and plain scans, and works with maxStaleMs",
    () =>
      Effect.gen(function* () {
        yield* TestClock.setTime(Date.parse("2026-08-02T15:00:00Z"));
        const { transcript, home, settings } = yield* setup;
        yield* Effect.promise(() => NodeFSP.writeFile(transcript, claudeLine(1, 5)));
        yield* Effect.gen(function* () {
          const service = yield* UsageService.make;
          const first = yield* service.readSummary(WINDOW);
          assert.isString(first.revision);
          assert.isUndefined(first.notModified);
          assert.isAbove(first.buckets.length, 0);

          const unchanged = yield* service.readSummary({
            ...WINDOW,
            ifRevision: first.revision,
          });
          assert.strictEqual(unchanged.revision, first.revision);
          assert.strictEqual(unchanged.notModified, true);
          assert.deepStrictEqual(unchanged.buckets, []);
          assert.isAbove(unchanged.sources.length, 0);

          const [conditionalConcurrent, plainConcurrent] = yield* Effect.all(
            [
              service.readSummary({ ...WINDOW, ifRevision: first.revision }),
              service.readSummary(WINDOW),
            ],
            { concurrency: "unbounded" },
          );
          assert.strictEqual(conditionalConcurrent.notModified, true);
          assert.deepStrictEqual(conditionalConcurrent.buckets, []);
          assert.isUndefined(plainConcurrent.notModified);
          assert.deepStrictEqual(plainConcurrent.buckets, first.buckets);

          // Cached summary reuse under maxStaleMs preserves revision and honors ifRevision.
          yield* Effect.promise(() => NodeFSP.appendFile(transcript, claudeLine(2, 15)));
          yield* TestClock.adjust("10 seconds");
          const staleNotModified = yield* service.readSummary({
            ...WINDOW,
            maxStaleMs: 60_000,
            ifRevision: first.revision,
          });
          assert.strictEqual(staleNotModified.revision, first.revision);
          assert.strictEqual(staleNotModified.notModified, true);
          assert.deepStrictEqual(staleNotModified.buckets, []);

          // Explicit fresh read (no maxStaleMs) sees the new disk record and returns full buckets.
          const changed = yield* service.readSummary({
            ...WINDOW,
            ifRevision: first.revision,
          });
          assert.isString(changed.revision);
          assert.notStrictEqual(changed.revision, first.revision);
          assert.isUndefined(changed.notModified);
          assert.isAbove(changed.buckets.length, 0);
          assert.strictEqual(totalOutputTokens(changed), 20);
        }).pipe(
          Effect.scoped,
          Effect.provide(layerService({ prefix: "usage-service-revision-test", home, settings })),
        );
      }),
  );
});
