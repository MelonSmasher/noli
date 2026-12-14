import type { OrchestrationV2ProviderFailureReason } from "@noli/contracts";

const CODEX_REASON_BY_ERROR_CODE: Partial<Record<string, OrchestrationV2ProviderFailureReason>> = {
  usageLimitExceeded: "usage_limit",
  rateLimitExceeded: "rate_limited",
  serverOverloaded: "overloaded",
  internalServerError: "transient",
  unauthorized: "auth",
  badRequest: "validation",
  contextWindowExceeded: "validation",
  modelNotFound: "not_found",
  misalignmentPolicyViolation: "refused_prompt",
  httpConnectionFailed: "transient",
  responseStreamConnectionFailed: "transient",
  responseStreamDisconnected: "transient",
};

/** OpenAI error codes inside the failure text, as Noli's `provider/openai/errors.rs` reads them. */
const CODEX_TEXT_REASONS: ReadonlyArray<
  readonly [ReadonlyArray<string>, OrchestrationV2ProviderFailureReason]
> = [
  [
    [
      "insufficient_quota",
      "usage_limit_reached",
      "usage_not_included",
      "billing_hard_limit_reached",
    ],
    "usage_limit",
  ],
  [["context_length_exceeded", "context_window_exceeded", "context_too_large"], "validation"],
  // The last two are Codex's own words when its auth.json holds no usable sign-in (spike S2).
  [
    [
      "invalid_api_key",
      "token_revoked",
      "account_deactivated",
      "token_expired",
      "not logged in",
      "unauthenticated",
    ],
    "auth",
  ],
  [["model_not_found"], "not_found"],
];

function codexHttpStatusReason(status: number): OrchestrationV2ProviderFailureReason {
  if (status === 401) return "auth";
  if (status === 403) return "forbidden";
  if (status === 404) return "not_found";
  if (status === 429) return "rate_limited";
  if (status === 503) return "overloaded";
  if (status === 408 || status >= 500) return "transient";
  return status >= 400 ? "validation" : "transient";
}

/**
 * Classifies a Codex failure into the router's cooldown reasons: OpenAI's codes in the text first,
 * then Codex's error code, then the HTTP status it forwarded. Undefined leaves the class's default.
 */
export function codexFailureReason(
  status: number | null,
  code: string | null | undefined,
  text: string | undefined,
): OrchestrationV2ProviderFailureReason | undefined {
  const lowered = text?.toLowerCase() ?? "";
  const textReason = CODEX_TEXT_REASONS.find(([codes]) =>
    codes.some((entry) => lowered.includes(entry)),
  )?.[1];
  if (textReason !== undefined) return textReason;
  const codeReason = code == null ? undefined : CODEX_REASON_BY_ERROR_CODE[code];
  // A transport variant that carries a status reports what the server answered.
  if (codeReason !== undefined && !(codeReason === "transient" && status !== null)) {
    return codeReason;
  }
  return status === null ? undefined : codexHttpStatusReason(status);
}

/** The `reason` field for `makeProviderFailure`, omitted when Codex's failure names none. */
export function codexReasonField(
  status: number | null,
  code: string | null | undefined,
  text: string | undefined,
): { readonly reason?: OrchestrationV2ProviderFailureReason } {
  const reason = codexFailureReason(status, code, text);
  return reason === undefined ? {} : { reason };
}
