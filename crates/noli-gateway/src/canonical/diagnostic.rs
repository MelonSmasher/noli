//! Closed, payload-free upstream error evidence safe for durable storage and clients.
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamPhase { HttpResponse, WebsocketHandshake, SseStream, WebsocketStream, Transport, Decode }
impl UpstreamPhase {
    pub fn as_str(self) -> &'static str { match self {
        Self::HttpResponse => "http_response", Self::WebsocketHandshake => "websocket_handshake",
        Self::SseStream => "sse_stream", Self::WebsocketStream => "websocket_stream",
        Self::Transport => "transport", Self::Decode => "decode",
    } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamEvent { Error, ResponseFailed, ConnectionClosed, InvalidFrame }
impl UpstreamEvent {
    pub fn as_str(self) -> &'static str { match self {
        Self::Error => "error", Self::ResponseFailed => "response.failed",
        Self::ConnectionClosed => "connection_closed", Self::InvalidFrame => "invalid_frame",
    } }
}

/// Exact allowlist: even a syntactically valid token can contain a credential.
/// Unknown values are marked, never copied, truncated, or hashed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamErrorCode {
    InvalidValue, InvalidRequestError, InvalidRequest, InvalidArgument,
    InvalidPreviousResponseId, PreviousResponseNotFound, ResponseNotFound,
    UnsupportedNativeInflightMessage, ServerError, InternalServerError,
    InternalError, UpstreamError, RateLimitExceeded, RateLimitError,
    InsufficientQuota, UsageLimitReached, UsageNotIncluded, BillingHardLimitReached,
    InvalidApiKey, TokenExpired, TokenRevoked, ExpiredToken, AccountDeactivated,
    AuthenticationError, PermissionError, ContextLengthExceeded,
    ContextWindowExceeded, ContextTooLarge, ModelNotFound, NotFoundError,
    OverloadedError, ApiError, RequestTooLarge, RequestTimeout, Timeout, Unrecognized,
}
impl UpstreamErrorCode {
    pub fn from_token(value: &str) -> Self { match value {
        "invalid_value" => Self::InvalidValue, "invalid_request_error" => Self::InvalidRequestError,
        "invalid_request" => Self::InvalidRequest, "invalid_argument" => Self::InvalidArgument,
        "invalid_previous_response_id" => Self::InvalidPreviousResponseId,
        "previous_response_not_found" => Self::PreviousResponseNotFound,
        "response_not_found" => Self::ResponseNotFound,
        "unsupported_native_inflight_message" => Self::UnsupportedNativeInflightMessage,
        "server_error" => Self::ServerError, "internal_server_error" => Self::InternalServerError,
        "internal_error" => Self::InternalError, "upstream_error" => Self::UpstreamError,
        "rate_limit_exceeded" => Self::RateLimitExceeded, "rate_limit_error" => Self::RateLimitError,
        "insufficient_quota" => Self::InsufficientQuota, "usage_limit_reached" => Self::UsageLimitReached,
        "usage_not_included" => Self::UsageNotIncluded, "billing_hard_limit_reached" => Self::BillingHardLimitReached,
        "invalid_api_key" => Self::InvalidApiKey, "token_expired" => Self::TokenExpired,
        "token_revoked" => Self::TokenRevoked, "expired_token" => Self::ExpiredToken,
        "account_deactivated" => Self::AccountDeactivated, "authentication_error" => Self::AuthenticationError,
        "permission_error" => Self::PermissionError, "context_length_exceeded" => Self::ContextLengthExceeded,
        "context_window_exceeded" => Self::ContextWindowExceeded, "context_too_large" => Self::ContextTooLarge,
        "model_not_found" => Self::ModelNotFound, "not_found_error" => Self::NotFoundError,
        "overloaded_error" => Self::OverloadedError, "request_timeout" => Self::RequestTimeout,
        "api_error" => Self::ApiError, "request_too_large" => Self::RequestTooLarge,
        "timeout" => Self::Timeout, _ => Self::Unrecognized,
    } }
    pub fn as_str(self) -> &'static str { match self {
        Self::InvalidValue => "invalid_value", Self::InvalidRequestError => "invalid_request_error",
        Self::InvalidRequest => "invalid_request", Self::InvalidArgument => "invalid_argument",
        Self::InvalidPreviousResponseId => "invalid_previous_response_id",
        Self::PreviousResponseNotFound => "previous_response_not_found", Self::ResponseNotFound => "response_not_found",
        Self::UnsupportedNativeInflightMessage => "unsupported_native_inflight_message",
        Self::ServerError => "server_error", Self::InternalServerError => "internal_server_error",
        Self::InternalError => "internal_error", Self::UpstreamError => "upstream_error",
        Self::RateLimitExceeded => "rate_limit_exceeded", Self::RateLimitError => "rate_limit_error",
        Self::InsufficientQuota => "insufficient_quota", Self::UsageLimitReached => "usage_limit_reached",
        Self::UsageNotIncluded => "usage_not_included", Self::BillingHardLimitReached => "billing_hard_limit_reached",
        Self::InvalidApiKey => "invalid_api_key", Self::TokenExpired => "token_expired",
        Self::TokenRevoked => "token_revoked", Self::ExpiredToken => "expired_token",
        Self::AccountDeactivated => "account_deactivated", Self::AuthenticationError => "authentication_error",
        Self::PermissionError => "permission_error", Self::ContextLengthExceeded => "context_length_exceeded",
        Self::ContextWindowExceeded => "context_window_exceeded", Self::ContextTooLarge => "context_too_large",
        Self::ModelNotFound => "model_not_found", Self::NotFoundError => "not_found_error",
        Self::OverloadedError => "overloaded_error", Self::RequestTimeout => "request_timeout",
        Self::ApiError => "api_error", Self::RequestTooLarge => "request_too_large",
        Self::Timeout => "timeout", Self::Unrecognized => "unrecognized",
    } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamStatusSource { Http, InBand, Inferred }

/// Transport evidence is a closed category, never an upstream error string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamTransportCategory {
    Eof, CloseFrame, IoReset, IoAborted, IoBrokenPipe, IoTimedOut, IoOther,
    Tls, Protocol, Capacity, ReadFailure,
}
impl UpstreamTransportCategory {
    pub fn as_str(self) -> &'static str { match self {
        Self::Eof => "eof", Self::CloseFrame => "close_frame", Self::IoReset => "io_reset",
        Self::IoAborted => "io_aborted", Self::IoBrokenPipe => "io_broken_pipe",
        Self::IoTimedOut => "io_timed_out", Self::IoOther => "io_other", Self::Tls => "tls",
        Self::Protocol => "protocol", Self::Capacity => "capacity", Self::ReadFailure => "read_failure",
    } }
    pub(crate) fn from_io_kind(kind: std::io::ErrorKind) -> Self { match kind {
        std::io::ErrorKind::UnexpectedEof => Self::Eof,
        std::io::ErrorKind::ConnectionReset => Self::IoReset,
        std::io::ErrorKind::ConnectionAborted => Self::IoAborted,
        std::io::ErrorKind::BrokenPipe => Self::IoBrokenPipe,
        std::io::ErrorKind::TimedOut => Self::IoTimedOut,
        _ => Self::IoOther,
    } }
}

macro_rules! detail_codes {
    ($($variant:ident => $token:literal,)+) => {
        /// Anthropic's `error.details.error_code` for `POST /v1/messages`, an exact
        /// allowlist of the documented codes. Unknown values are marked, never copied.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum UpstreamErrorDetail { $($variant,)+ Unrecognized }
        impl UpstreamErrorDetail {
            pub fn from_token(value: &str) -> Self { match value { $($token => Self::$variant,)+ _ => Self::Unrecognized } }
            pub fn as_str(self) -> &'static str { match self { $(Self::$variant => $token,)+ Self::Unrecognized => "unrecognized" } }
            #[cfg(test)]
            const KNOWN: &[Self] = &[$(Self::$variant,)+];
        }
    };
}
detail_codes! {
    AvailableToolsLimitExceeded => "available_tools_limit_exceeded",
    ClaudeCodeKeyCreatorNotMember => "claude_code_key_creator_not_member",
    ClaudeCodeVersionTooOld => "claude_code_version_too_old",
    CmekKeyDisabled => "cmek_key_disabled",
    CmekKeyNetworkBlocked => "cmek_key_network_blocked",
    CmekKeyUnreachable => "cmek_key_unreachable",
    CompactionBlockAmbiguous => "compaction_block_ambiguous",
    CompactionBlockMisplaced => "compaction_block_misplaced",
    CompactionContentMismatch => "compaction_content_mismatch",
    CompactionIncompleteTurn => "compaction_incomplete_turn",
    CompactionNothingToSummarize => "compaction_nothing_to_summarize",
    CompactionSignatureInvalid => "compaction_signature_invalid",
    CompactionTooManyToolReferences => "compaction_too_many_tool_references",
    CompactionToolChangesMismatch => "compaction_tool_changes_mismatch",
    CompactionUnavailable => "compaction_unavailable",
    ContractSpendLimitReached => "contract_spend_limit_reached",
    EnforcedSpendLimitReached => "enforced_spend_limit_reached",
    ImageDimensionsTooLarge => "image_dimensions_too_large",
    LinkedOrganizationBillingUnavailable => "linked_organization_billing_unavailable",
    LinkedOrganizationSpendLimitReached => "linked_organization_spend_limit_reached",
    OrganizationOnHold => "organization_on_hold",
    RampLimitExceeded => "ramp_limit_exceeded",
    RequestBodyEncodingInvalid => "request_body_encoding_invalid",
    RequestBodyEncodingUnsupported => "request_body_encoding_unsupported",
    RequestBodyTooLargeAfterDecoding => "request_body_too_large_after_decoding",
    SkillReadBlockedUndecryptable => "skill_read_blocked_undecryptable",
    StorageNotReady => "storage_not_ready",
    ThreadAlreadyContinued => "thread_already_continued",
    ThreadContinueInFlight => "thread_continue_in_flight",
    ThreadFingerprintMismatch => "thread_fingerprint_mismatch",
    ThreadNotFound => "thread_not_found",
    ThreadUnsupportedRequest => "thread_unsupported_request",
    ToolNameConflict => "tool_name_conflict",
    ToolReferenceUnresolved => "tool_reference_unresolved",
    UserProfileBillingNotAuthorized => "user_profile_billing_not_authorized",
    UserProfileNotBillable => "user_profile_not_billable",
    UserProfileRequired => "user_profile_required",
}

/// Anthropic's `req_…` correlation id, kept inline so diagnostics stay `Copy` and
/// small (only the part after `req_` is stored). Anything but `req_` and ASCII
/// alphanumerics within the bound is dropped, never truncated.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ProviderRequestId { len: std::num::NonZeroU8, bytes: [u8; ProviderRequestId::MAX - ProviderRequestId::PREFIX.len()] }
impl ProviderRequestId {
    const PREFIX: &str = "req_";
    /// The bound `ledger/claude_responses.rs` also applies.
    const MAX: usize = 36;
    pub fn parse(value: &str) -> Option<Self> {
        let rest = value.strip_prefix(Self::PREFIX)?;
        if value.len() > Self::MAX || !rest.bytes().all(|b| b.is_ascii_alphanumeric()) { return None; }
        let mut bytes = [0; Self::MAX - Self::PREFIX.len()];
        bytes[..rest.len()].copy_from_slice(rest.as_bytes());
        Some(Self { len: std::num::NonZeroU8::new(u8::try_from(rest.len()).ok()?)?, bytes })
    }
    fn rest(&self) -> &str {
        // Only `parse` constructs this, from validated ASCII.
        std::str::from_utf8(&self.bytes[..usize::from(self.len.get())]).unwrap_or_default()
    }
}
impl fmt::Display for ProviderRequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}{}", Self::PREFIX, self.rest()) }
}
impl fmt::Debug for ProviderRequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "\"{self}\"") }
}
impl Serialize for ProviderRequestId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(self) }
}
impl<'de> Deserialize<'de> for ProviderRequestId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        Self::parse(&value).ok_or_else(|| serde::de::Error::custom("invalid provider request id"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpstreamDiagnostic {
    pub phase: UpstreamPhase,
    pub event: Option<UpstreamEvent>,
    pub code: Option<UpstreamErrorCode>,
    pub error_type: Option<UpstreamErrorCode>,
    pub status_source: UpstreamStatusSource,
    pub reported_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_category: Option<UpstreamTransportCategory>,
    /// Numeric close-frame evidence only; the provider-controlled reason is discarded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub websocket_close_code: Option<u16>,
    /// Numeric prompt-too-long evidence (`N tokens > M maximum`); the provider text is discarded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<ContextTokens>,
    /// The provider's machine-readable rejection reason (`error.details.error_code`).
    /// Local ledger only: fleet usage strips it (`AttemptFailure::replicated`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<UpstreamErrorDetail>,
    /// The provider's request id, for correlating a rejection with its support logs.
    /// Local ledger only: fleet usage strips it (`AttemptFailure::replicated`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub request_id: Option<ProviderRequestId>,
    /// Numeric path of a thinking block rejected as bound to a different conversation
    /// prefix; the provider text is discarded.
    /// Local ledger only: fleet usage strips it (`AttemptFailure::replicated`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_binding: Option<BlockPath>,
}
/// The prompt size and the limit a context-length rejection reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextTokens {
    pub actual: u64,
    pub limit: u64,
}
fn digits(text: &str) -> (Option<u64>, &str) {
    let end = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    (text[..end].parse().ok(), &text[end..])
}
impl ContextTokens {
    /// Anthropic's `prompt is too long: N tokens > M maximum` (CC `C9e`'s grammar), numbers only.
    pub fn parse(message: &str) -> Option<Self> {
        let lower = message.to_ascii_lowercase();
        let rest = &lower[lower.find("prompt is too long")? + "prompt is too long".len()..];
        let (actual, rest) = digits(rest.trim_start_matches(|c: char| !c.is_ascii_digit()));
        let rest = rest.trim_start();
        let rest = rest.strip_prefix("tokens").or_else(|| rest.strip_prefix("token"))?;
        let (limit, _) = digits(rest.trim_start().strip_prefix('>')?.trim_start());
        Some(Self { actual: actual?, limit: limit? })
    }
}
/// A content block's position in the request body (`messages.N.content.M`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlockPath {
    pub message: u32,
    pub content: u32,
}
impl BlockPath {
    /// Anthropic's "messages.N.content.M: Invalid signature in thinking block. The
    /// block is bound to a different conversation…" rejection, numbers only. Opus 5.5
    /// binds a signed block to the exact prefix it was produced under, so a rewrite of
    /// an earlier message (OMP's image budget, for one) rejects every later block.
    pub fn thinking_binding(message: &str) -> Option<Self> {
        let lower = message.to_ascii_lowercase().replace('`', "");
        if !lower.contains("invalid signature in thinking block")
            || !lower.contains("bound to a different conversation")
            || lower.contains("compaction_")
        {
            return None;
        }
        let (message, rest) = digits(&lower[lower.find("messages.")? + "messages.".len()..]);
        let (content, _) = digits(rest.strip_prefix(".content.")?);
        Some(Self { message: u32::try_from(message?).ok()?, content: u32::try_from(content?).ok()? })
    }
}
impl UpstreamDiagnostic {
    pub fn inferred(phase: UpstreamPhase) -> Self {
        Self { phase, event: None, code: None, error_type: None, status_source: UpstreamStatusSource::Inferred, reported_status: None, transport_category: None, websocket_close_code: None, context_tokens: None, detail: None, request_id: None, thinking_binding: None }
    }
    pub fn http_status(self) -> Option<u16> {
        if self.status_source == UpstreamStatusSource::Http { self.reported_status } else { None }
    }
}
impl fmt::Display for UpstreamDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "phase={}", self.phase.as_str())?;
        if let Some(event) = self.event { write!(f, "; event={}", event.as_str())?; }
        // Diagnostic metadata must not impersonate the native `(code=...)`
        // control marker used by OMP's steering-rejection retry classifier.
        if let Some(code) = self.code { write!(f, "; code: {}", code.as_str())?; }
        if let Some(detail) = self.detail { write!(f, "; detail={}", detail.as_str())?; }
        if let Some(kind) = self.error_type { write!(f, "; type={}", kind.as_str())?; }
        if let Some(category) = self.transport_category { write!(f, "; transport={}", category.as_str())?; }
        if let Some(code) = self.websocket_close_code { write!(f, "; websocket_close={code}")?; }
        let source = match self.status_source { UpstreamStatusSource::Http => "http", UpstreamStatusSource::InBand => "in_band", UpstreamStatusSource::Inferred => "inferred" };
        write!(f, "; status={source}")?;
        if let Some(status) = self.reported_status { write!(f, ":{status}")?; }
        if let Some(id) = &self.request_id { write!(f, "; request_id={id}")?; }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn anthropic_error_types_are_exact_closed_tokens() {
        for (token, expected) in [("api_error", UpstreamErrorCode::ApiError), ("request_too_large", UpstreamErrorCode::RequestTooLarge)] {
            assert_eq!(UpstreamErrorCode::from_token(token), expected);
            assert_eq!(expected.as_str(), token);
            assert_eq!(serde_json::to_value(expected).unwrap(), token);
            assert_eq!(serde_json::from_value::<UpstreamErrorCode>(serde_json::json!(token)).unwrap(), expected);
        }
        assert_eq!(UpstreamErrorCode::from_token("api_error private"), UpstreamErrorCode::Unrecognized);
    }

    #[test]
    fn anthropic_rejection_details_and_request_ids_are_exact_closed_values() {
        for &detail in UpstreamErrorDetail::KNOWN.iter().chain([&UpstreamErrorDetail::Unrecognized]) {
            let token = detail.as_str();
            assert_eq!(serde_json::to_value(detail).unwrap(), token);
            assert_eq!(serde_json::from_value::<UpstreamErrorDetail>(serde_json::json!(token)).unwrap(), detail);
            if detail != UpstreamErrorDetail::Unrecognized { assert_eq!(UpstreamErrorDetail::from_token(token), detail); }
        }
        assert_eq!(UpstreamErrorDetail::from_token("image_dimensions_too_large "), UpstreamErrorDetail::Unrecognized);
        let id = ProviderRequestId::parse("req_011CSHoEeqs5C35K2UUqR7Fy").unwrap();
        assert_eq!(serde_json::from_value::<ProviderRequestId>(serde_json::to_value(id).unwrap()).unwrap(), id);
        assert!(serde_json::from_value::<ProviderRequestId>(serde_json::json!("req_x/../secret")).is_err());
        let diagnostic = UpstreamDiagnostic { detail: Some(UpstreamErrorDetail::RequestBodyTooLargeAfterDecoding), request_id: Some(id), ..UpstreamDiagnostic::inferred(UpstreamPhase::HttpResponse) };
        assert_eq!(serde_json::from_value::<UpstreamDiagnostic>(serde_json::to_value(diagnostic).unwrap()).unwrap(), diagnostic);
    }

    #[test]
    fn transport_diagnostic_categories_roundtrip_with_bounded_display() {
        for category in [
            UpstreamTransportCategory::Eof, UpstreamTransportCategory::CloseFrame,
            UpstreamTransportCategory::IoReset, UpstreamTransportCategory::IoAborted,
            UpstreamTransportCategory::IoBrokenPipe, UpstreamTransportCategory::IoTimedOut,
            UpstreamTransportCategory::IoOther, UpstreamTransportCategory::Tls,
            UpstreamTransportCategory::Protocol, UpstreamTransportCategory::Capacity,
            UpstreamTransportCategory::ReadFailure,
        ] {
            let diagnostic = UpstreamDiagnostic {
                event: Some(UpstreamEvent::ConnectionClosed),
                code: Some(UpstreamErrorCode::UnsupportedNativeInflightMessage),
                error_type: Some(UpstreamErrorCode::UnsupportedNativeInflightMessage),
                reported_status: Some(u16::MAX), transport_category: Some(category), websocket_close_code: Some(u16::MAX),
                ..UpstreamDiagnostic::inferred(UpstreamPhase::WebsocketHandshake)
            };
            let value = serde_json::to_value(diagnostic).unwrap();
            assert_eq!(value["transport_category"], category.as_str());
            assert_eq!(serde_json::from_value::<UpstreamDiagnostic>(value).unwrap(), diagnostic);
            assert!(diagnostic.to_string().len() < 256);
            assert!(!diagnostic.to_string().contains("(code="));
        }
    }
}
