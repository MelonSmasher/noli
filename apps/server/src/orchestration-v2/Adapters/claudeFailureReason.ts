import type { SDKAssistantMessageError, SDKResultMessage } from "@anthropic-ai/claude-agent-sdk";
import type { OrchestrationV2ProviderFailureReason } from "@noli/contracts";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

const decodeClaudeApiErrorEnvelope = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      error: Schema.Struct({
        type: Schema.optional(Schema.String),
        message: Schema.optional(Schema.String),
      }),
    }),
  ),
);

/** Anthropic's error type, and its message lower-cased, from a CLI `API Error: <status> {…}` result. */
function claudeApiError(result: string): { readonly type: string; readonly message: string } {
  const body = /^API Error: (?:\d{3} )?(\{[\s\S]*\})\s*$/.exec(result.trim())?.[1];
  const error =
    body === undefined
      ? undefined
      : Option.getOrUndefined(decodeClaudeApiErrorEnvelope(body))?.error;
  return { type: error?.type ?? "", message: (error?.message ?? result).toLowerCase() };
}

/**
 * Anthropic refuses an API key with no credit as 400 `invalid_request_error` ("Your credit balance
 * is too low…") or 402, and other accounts can still serve: a spent allowance, not a bad request.
 * Port of Noli's billing rule (`exec/error.rs`, `provider/anthropic/errors.rs`).
 */
function isClaudeCreditRefusal(
  status: number | null,
  error: { readonly type: string; readonly message: string },
): boolean {
  return (
    status === 402 ||
    error.type === "billing_error" ||
    error.message.includes("credit balance is too low")
  );
}

/** Text in a 429 that names a spent allowance rather than a request rate (Noli's list). */
const CLAUDE_USAGE_LIMIT_TEXT = [
  "usage limit",
  "weekly limit",
  "7-day",
  "5-hour",
  "quota",
  "credit balance",
  "insufficient credit",
];

const CLAUDE_ASSISTANT_ERROR_REASONS: Partial<
  Record<SDKAssistantMessageError, OrchestrationV2ProviderFailureReason>
> = {
  authentication_failed: "auth",
  verification_required: "auth",
  cloud_credential_error: "auth",
  oauth_org_not_allowed: "forbidden",
  account_on_hold: "forbidden",
  billing_error: "usage_limit",
  rate_limit: "rate_limited",
  overloaded: "overloaded",
  invalid_request: "validation",
  model_not_found: "not_found",
  server_error: "transient",
};

/**
 * Classifies a Claude failure into the router's cooldown reasons, a port of Noli's
 * `provider/anthropic/errors.rs`. Undefined leaves the class's default.
 */
export function claudeFailureReason(input: {
  readonly status: number | null;
  readonly result: string;
  readonly terminalReason?: SDKResultMessage["terminal_reason"] | null;
  readonly assistantError?: SDKAssistantMessageError | null;
  /** The CLI reported a rejected subscription window (rate_limit_info). */
  readonly usageLimited?: boolean;
}): OrchestrationV2ProviderFailureReason | undefined {
  if (input.usageLimited === true) return "usage_limit";
  const { status } = input;
  const error = claudeApiError(input.result);
  if (status === 529 || error.type === "overloaded_error") return "overloaded";
  if (status === 401 || error.type === "authentication_error") return "auth";
  if (status === 403 || error.type === "permission_error") {
    return error.message.includes("revoked") || error.message.includes("disabled")
      ? "auth"
      : "forbidden";
  }
  if (status === 429 || error.type === "rate_limit_error") {
    return CLAUDE_USAGE_LIMIT_TEXT.some((text) => error.message.includes(text))
      ? "usage_limit"
      : "rate_limited";
  }
  if (isClaudeCreditRefusal(status, error)) return "usage_limit";
  const assistantReason =
    input.assistantError == null ? undefined : CLAUDE_ASSISTANT_ERROR_REASONS[input.assistantError];
  if (assistantReason !== undefined) return assistantReason;
  if (
    status === 404 ||
    error.type === "not_found_error" ||
    error.message.includes("issue with the selected model")
  ) {
    return "not_found";
  }
  if (
    status === 400 ||
    status === 413 ||
    error.type === "invalid_request_error" ||
    error.type === "request_too_large"
  ) {
    return "validation";
  }
  if (status === 503) return "overloaded";
  if (
    error.type === "api_error" ||
    status === 408 ||
    status === 409 ||
    status === 425 ||
    (status !== null && status >= 500 && status <= 599)
  ) {
    return "transient";
  }
  switch (input.terminalReason) {
    case "prompt_too_long":
    case "blocking_limit":
    case "image_error":
      return "validation";
    default:
      return undefined;
  }
}
