use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticsUpstreamCode {
    InvalidValue, InvalidRequestError, InvalidRequest, InvalidArgument,
    InvalidPreviousResponseId, PreviousResponseNotFound, ResponseNotFound,
    UnsupportedNativeInflightMessage, ServerError, InternalServerError,
    InternalError, UpstreamError, RateLimitExceeded, RateLimitError,
    InsufficientQuota, UsageLimitReached, UsageNotIncluded, BillingHardLimitReached,
    InvalidApiKey, TokenExpired, TokenRevoked, ExpiredToken, AccountDeactivated,
    AuthenticationError, PermissionError, ContextLengthExceeded,
    ContextWindowExceeded, ContextTooLarge, ModelNotFound, NotFoundError,
    OverloadedError, RequestTimeout, Timeout, Unrecognized,
}
