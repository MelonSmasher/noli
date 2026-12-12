import { assert } from "@effect/vitest";
import type { ProviderReplayTranscript } from "@noli/contracts";

import type { OrchestratorV2ScenarioResult } from "../../OrchestratorScenario.ts";
import {
  assertBaseProjection,
  assertSemanticProjectionIntegrity,
  assertUserMessagesInclude,
  CLAUDE_RESULT_IS_ERROR_FOLLOW_UP,
  CLAUDE_RESULT_IS_ERROR_PROMPT,
  projectionFor,
} from "../shared.ts";

const AUTH_ERROR_TEXT = "Failed to authenticate. API Error: 401 Invalid authentication credentials";
// Each account's sign-in lives in Noli's vault, so the hint points at Settings, not a terminal login.
const AUTH_FAILURE_PATTERN =
  /^Claude could not authenticate\. Sign in to this Claude account again in Settings → Providers, then send the message again\. For an API-key account, check its key\.$/;

export function assertClaudeResultIsErrorOutput(
  result: OrchestratorV2ScenarioResult,
  transcript: ProviderReplayTranscript,
) {
  assertBaseProjection({
    result,
    transcript,
    runCount: 2,
    runStatuses: ["failed", "completed"],
  });

  const projection = projectionFor(result, transcript.scenario);
  assertSemanticProjectionIntegrity(projection);
  assertUserMessagesInclude(projection, [
    CLAUDE_RESULT_IS_ERROR_PROMPT,
    CLAUDE_RESULT_IS_ERROR_FOLLOW_UP,
  ]);

  const failedRun = projection.runs.find((run) => run.ordinal === 1);
  assert.isDefined(failedRun);
  assert.equal(failedRun?.status, "failed");
  const failedTurn = projection.providerTurns.find(
    (turn) => turn.status !== "completed" && turn.status !== "running",
  );
  assert.equal(failedTurn?.status, "failed");
  // The API error's "<synthetic>" frame is a CLI notice, not a model that did work.
  assert.notProperty(failedTurn?.turnTokenUsage, "models");

  const errorItem = projection.turnItems.find(
    (item) => item.runId === failedRun?.id && item.type === "error",
  );
  assert.isDefined(errorItem);
  if (errorItem?.type !== "error") throw new Error("expected error item");
  assert.match(errorItem.failure.message, AUTH_FAILURE_PATTERN);
  assert.equal(errorItem.failure.code, "api_error_401");
  assert.equal(errorItem.failure.class, "provider_error");

  const run1AssistantTexts = projection.turnItems.flatMap((item) =>
    item.runId === failedRun?.id && item.type === "assistant_message" ? [item.text] : [],
  );
  assert.deepEqual(run1AssistantTexts, [AUTH_ERROR_TEXT]);

  const recoveredRun = projection.runs.find((run) => run.ordinal === 2);
  assert.isDefined(recoveredRun);
  assert.equal(recoveredRun?.status, "completed");
  const recoveredTexts = projection.turnItems.flatMap((item) =>
    item.runId === recoveredRun?.id && item.type === "assistant_message" ? [item.text] : [],
  );
  assert.deepEqual(recoveredTexts, ["claude result is_error fixture recovered"]);
}
