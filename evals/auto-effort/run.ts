import * as NodeUtil from "node:util";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { ClaudeSettings, ProviderInstanceId } from "@noli/contracts";
import * as Clock from "effect/Clock";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Result from "effect/Result";
import * as Schema from "effect/Schema";
import * as FetchHttpClient from "effect/http/FetchHttpClient";

import * as ServerConfig from "../../apps/server/src/config.ts";
import {
  AUTO_EFFORT_SYSTEM,
  AutoEffortJudgment,
  judgePrompt,
} from "../../apps/server/src/routing/AutoEffort.ts";
import { makeClaudeTextGeneration } from "../../apps/server/src/textGeneration/ClaudeTextGeneration.ts";
import { evalClaudeBinary, evalClaudeHome } from "../shared/pathTools.ts";
import { autoEffortCases } from "./cases.ts";
import { caseFails, gradeRating, LEVELS, percentile } from "./grade.ts";

const { values } = NodeUtil.parseArgs({
  options: {
    out: { type: "string" },
    model: { type: "string" },
    baseline: { type: "string" },
    case: { type: "string", multiple: true },
    samples: { type: "string", default: "3" },
    cold: { type: "boolean", default: false },
  },
});
const { out, model } = values;
const samples = Number(values.samples);
if (!out || !model || !Number.isSafeInteger(samples) || samples < 1) {
  throw new Error(
    "Use --out <directory> --model <Claude model> [--case <id>] [--samples <count>] [--cold] [--baseline <results.json>].",
  );
}
const fixtures = autoEffortCases.filter(
  (fixture) => values.case === undefined || values.case.includes(fixture.id),
);
if (fixtures.length === 0) throw new Error("No case has that id.");

const Rows = Schema.fromJsonString(
  Schema.Array(
    Schema.Struct({
      id: Schema.String,
      sample: Schema.Number,
      grade: Schema.Literals(["right", "too-low", "too-high", "unsure", "failed"]),
      effort: Schema.optionalKey(Schema.String),
      confidence: Schema.optionalKey(Schema.Number),
      error: Schema.optionalKey(Schema.String),
      latencyMs: Schema.Number,
    }),
  ),
);
const decodeRows = Schema.decodeEffect(Rows);
const encodeRows = Schema.encodeEffect(Rows);
const decodeSettings = Schema.decodeEffect(ClaudeSettings);
type Row = (typeof Rows.Type)[number];

const passedCases = (rows: ReadonlyArray<Row>) =>
  new Set(
    fixtures
      .filter(
        (fixture) =>
          !caseFails(rows.filter((row) => row.id === fixture.id).map((row) => row.grade)),
      )
      .map((fixture) => fixture.id),
  );

await Effect.runPromise(
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const settings = {
      ...(yield* decodeSettings({})),
      binaryPath: evalClaudeBinary,
      homePath: evalClaudeHome,
    };
    const rate = (
      generation: Effect.Success<ReturnType<typeof makeClaudeTextGeneration>>,
      fixture: (typeof fixtures)[number],
    ) =>
      generation.judge({
        system: AUTO_EFFORT_SYSTEM,
        prompt: judgePrompt(LEVELS, { text: fixture.task, imageCount: fixture.imageCount ?? 0 }),
        outputSchema: AutoEffortJudgment,
        modelSelection: { instanceId: ProviderInstanceId.make("claudeAgent"), model },
        projectId: null,
        deadline: Duration.minutes(1),
      });
    const warm = yield* makeClaudeTextGeneration(settings);
    if (!values.cold) yield* rate(warm, fixtures[0]!).pipe(Effect.ignore);

    const rows: Array<Row> = [];
    for (const fixture of fixtures) {
      for (let sample = 1; sample <= samples; sample++) {
        const startedAt = yield* Clock.currentTimeMillis;
        const answer = yield* (
          values.cold
            ? makeClaudeTextGeneration(settings).pipe(
                Effect.flatMap((cold) => rate(cold, fixture)),
                Effect.scoped,
              )
            : rate(warm, fixture)
        ).pipe(Effect.result);
        const latencyMs = (yield* Clock.currentTimeMillis) - startedAt;
        const rating = Result.isSuccess(answer) ? answer.success.opinion : undefined;
        const row: Row = {
          id: fixture.id,
          sample,
          grade: gradeRating(fixture.accept, rating, fixture.previousLevel),
          ...rating,
          ...(Result.isFailure(answer) ? { error: answer.failure.message } : {}),
          latencyMs,
        };
        rows.push(row);
        yield* Effect.log(
          `${row.id} #${sample}: ${row.effort ?? "no answer"} (${row.confidence ?? "-"}) ${row.grade}, ${latencyMs} ms`,
        );
      }
    }
    const passed = passedCases(rows);
    const count = (grade: Row["grade"]) => rows.filter((row) => row.grade === grade).length;
    const latencies = rows.filter((row) => row.grade !== "failed").map((row) => row.latencyMs);
    const summary = [
      `${model}, ${values.cold ? "cold" : "warm"}: ${passed.size}/${fixtures.length} cases pass`,
      `ratings: ${count("right")} right, ${count("too-low")} too low, ${count("too-high")} too high, ${count("unsure")} unsure, ${count("failed")} failed`,
      `latency ms: p50 ${percentile(latencies, 0.5)}, p90 ${percentile(latencies, 0.9)}, max ${percentile(latencies, 1)}`,
      `failing: ${
        fixtures
          .filter((fixture) => !passed.has(fixture.id))
          .map((fixture) => fixture.id)
          .join(", ") || "none"
      }`,
    ];
    if (values.baseline) {
      const before = passedCases(
        yield* fs.readFileString(values.baseline).pipe(Effect.flatMap(decodeRows)),
      );
      summary.push(
        `fixed: ${[...passed].filter((id) => !before.has(id)).join(", ") || "none"}`,
        `broken: ${[...before].filter((id) => !passed.has(id)).join(", ") || "none"}`,
      );
    }
    yield* fs.makeDirectory(out, { recursive: true });
    yield* fs.writeFileString(path.join(out, "results.json"), yield* encodeRows(rows));
    yield* fs.writeFileString(path.join(out, "summary.txt"), `${summary.join("\n")}\n`);
    for (const line of summary) yield* Effect.log(line);
  }).pipe(
    Effect.provide(
      ServerConfig.layerTest(process.cwd(), { prefix: "noli-effort-eval-state-" }).pipe(
        Layer.provideMerge(
          Layer.mergeAll(NodeServices.layer, NodeCrypto.layer, FetchHttpClient.layer),
        ),
      ),
    ),
    Effect.scoped,
  ),
);
