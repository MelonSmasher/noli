//! Accounting-only normalization; protocol codecs keep missing counters Unknown.
//!
//! Omission table, pinned @oh-my-pi/pi-ai 18.8.2 reference:
//! - OpenAI Chat cache/reasoning: providers/openai-completions.ts:2198-2242.
//! - OpenAI Responses/Codex cache/reasoning: providers/openai-shared.ts:4151-4173.
//! - Anthropic cache reads: providers/anthropic.ts:2673-2675; search:
//!   providers/anthropic.ts:1602-1606. TTL splits are never inferred.
//! - Gemini cached/thought tokens: providers/google-shared.ts:489-496.
//!
//! Defaults require observed usage from the named native provider/protocol.
//! Anthropic's omitted search counter is zero even for unclassified tools;
//! other defaults require explicit Applicable request metadata. Compatible
//! endpoints and null/invalid counters never inherit native omission rules.
//!
//! Anthropic write applicability is published by the adapter from final semantic
//! JSON, after request shaping and before compression. Before that boundary it
//! remains Unknown for both native and canonical requests. Missing counters may
//! use that evidence; explicit null/invalid values never become zero or absent.
//! An explicit aggregate is authoritative over inconsistent TTL splits, including
//! a single known split larger than the aggregate. Neither request markers nor
//! synthetic usage fixtures establish actual cache hits, charges or savings.
use crate::{canonical::Count, canonical::WireProtocol, provider::ProviderFamily};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(
    tag = "basis",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Counter {
    Reported(u64),
    Estimated(u64),
    ZeroByContract,
    NotApplicable,
    #[default]
    Unknown,
}
impl Counter {
    pub fn value(self) -> Option<u64> {
        match self {
            Self::Reported(n) | Self::Estimated(n) => Some(n),
            Self::ZeroByContract | Self::NotApplicable => Some(0),
            Self::Unknown => None,
        }
    }
    /// Inferred zeros never masquerade as provider-reported canonical counters.
    pub fn canonical(self) -> Count {
        match self {
            Self::Reported(n) => Count::Reported(n),
            Self::Estimated(n) => Count::Estimated(n),
            Self::ZeroByContract | Self::NotApplicable => Count::Unknown,
            Self::Unknown => Count::Unknown,
        }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Applicability {
    #[default]
    Unknown,
    Applicable,
    NotApplicable,
}
/// Cache-write evidence from the final semantic Anthropic request, before
/// compression. This says which writes are possible, never which were billed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheWriteApplicability {
    pub five_minutes: Applicability,
    pub one_hour: Applicability,
}
impl CacheWriteApplicability {
    /// Visit protocol positions, including nested tool-result content blocks.
    /// Schemas, tool inputs, examples and arbitrary `content` keys are caller data.
    /// Unknown or malformed controls cannot establish a negative applicability.
    pub fn from_anthropic_request(body: &Value) -> Self {
        let mut facts = Self {
            five_minutes: Applicability::NotApplicable,
            one_hour: Applicability::NotApplicable,
        };
        facts.marker(body);
        for key in ["system", "tools"] {
            if let Some(items) = body.get(key).and_then(Value::as_array) {
                for item in items {
                    facts.marker(item);
                }
            }
        }
        if let Some(messages) = body.get("messages").and_then(Value::as_array) {
            for message in messages {
                if let Some(content) = message.get("content") {
                    facts.content(content);
                }
            }
        }
        facts
    }

    fn content(&mut self, value: &Value) {
        if let Some(blocks) = value.as_array() {
            for block in blocks {
                self.marker(block);
                if block.get("type").and_then(Value::as_str) == Some("tool_result")
                    && let Some(content) = block.get("content")
                {
                    self.content(content);
                }
            }
        }
    }

    fn marker(&mut self, value: &Value) {
        let Some(control) = value.get("cache_control") else { return };
        let target = if control.get("type").and_then(Value::as_str) == Some("ephemeral") {
            match control.get("ttl") {
                None => Some(&mut self.five_minutes),
                Some(Value::String(ttl)) if ttl == "5m" => Some(&mut self.five_minutes),
                Some(Value::String(ttl)) if ttl == "1h" => Some(&mut self.one_hour),
                _ => None,
            }
        } else {
            None
        };
        if let Some(target) = target {
            *target = Applicability::Applicable;
        } else {
            // A recognized marker elsewhere still proves its own TTL possible.
            for target in [&mut self.five_minutes, &mut self.one_hour] {
                if *target == Applicability::NotApplicable {
                    *target = Applicability::Unknown;
                }
            }
        }
    }
}
/// Derive from the actual outbound request/capabilities, not the model name.
/// Unknown is conservative. Only explicit request evidence permits NotApplicable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageApplicability {
    pub cache_read: Applicability,
    pub cache_write_5m: Applicability,
    pub cache_write_1h: Applicability,
    pub reasoning: Applicability,
    pub images: Applicability,
    pub web_search_calls: Applicability,
    /// Complete stored outputs observed by the executor, never provider-reported usage.
    #[serde(default)]
    pub observed_output_images: Option<u64>,
}
impl UsageApplicability {
    pub fn with_cache_writes(mut self, facts: CacheWriteApplicability) -> Self {
        self.cache_write_5m = facts.five_minutes;
        self.cache_write_1h = facts.one_hour;
        self
    }
}
/// Finality of the usage evidence, independent of counter provenance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageCompleteness {
    #[default]
    Unknown,
    Partial,
    Complete,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct AccountingReport {
    /// Only explicit provider final-usage evidence permits Complete.
    #[serde(default)]
    pub completeness: UsageCompleteness,
    pub input: Counter,
    pub output: Counter,
    pub cache_read: Counter,
    /// Aggregate cache writes; never add this to its TTL components.
    #[serde(default)]
    pub cache_write: Counter,
    pub cache_write_5m: Counter,
    pub cache_write_1h: Counter,
    pub reasoning: Counter,
    pub images: Counter,
    pub web_search_calls: Counter,
}
fn read(
    value: &Value,
    path: &str,
    applicability: Applicability,
    zero: bool,
    observed: bool,
) -> Counter {
    let mut node = value;
    for segment in path.split('/').skip(1) {
        match node {
            Value::Object(object) => match object.get(segment) {
                Some(next) => node = next,
                None => {
                    return match applicability {
                        Applicability::NotApplicable => Counter::NotApplicable,
                        Applicability::Applicable if zero && observed => Counter::ZeroByContract,
                        _ => Counter::Unknown,
                    };
                }
            },
            _ => return Counter::Unknown,
        }
    }
    node.as_u64().map(Counter::Reported).unwrap_or_default()
}
fn combine(a: Counter, b: Counter, subtract: bool) -> Counter {
    let Some((a_value, b_value)) = a.value().zip(b.value()) else {
        return Counter::Unknown;
    };
    let value = if subtract {
        a_value.checked_sub(b_value)
    } else {
        a_value.checked_add(b_value)
    };
    match value {
        Some(n) if matches!(a, Counter::Reported(_)) && !matches!(b, Counter::Estimated(_)) => {
            Counter::Reported(n)
        }
        Some(n) => Counter::Estimated(n),
        None => Counter::Unknown,
    }
}
fn cache_write_total(five: Counter, hour: Counter) -> Counter {
    let Some(total) = five
        .value()
        .zip(hour.value())
        .and_then(|(a, b)| a.checked_add(b))
    else {
        return Counter::Unknown;
    };
    match (five, hour) {
        (Counter::Estimated(_), _) | (_, Counter::Estimated(_)) => Counter::Estimated(total),
        (Counter::Reported(_), _) | (_, Counter::Reported(_)) => Counter::Reported(total),
        (Counter::ZeroByContract, _) | (_, Counter::ZeroByContract) => Counter::ZeroByContract,
        _ => Counter::NotApplicable,
    }
}
/// The sole accounting entry point. Pass the original provider usage object
/// (not an already-normalized canonical UsageReport), provider/protocol and
/// applicability derived from the actual request. Accumulate raw stream usage
/// fields before calling: omissions in a later chunk must not erase earlier data.
/// Persist the returned report unchanged with AttemptOutcome; the ledger owns cost.
pub fn account(
    provider: ProviderFamily,
    protocol: WireProtocol,
    raw_usage: Option<&Value>,
    app: &UsageApplicability,
) -> AccountingReport {
    let value = raw_usage.unwrap_or(&Value::Null);
    let (input, output, cache, reasoning, native) = match protocol {
        WireProtocol::OpenAiChat => (
            "/prompt_tokens",
            "/completion_tokens",
            "/prompt_tokens_details/cached_tokens",
            "/completion_tokens_details/reasoning_tokens",
            provider == ProviderFamily::OpenAi,
        ),
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => (
            "/input_tokens",
            "/output_tokens",
            "/input_tokens_details/cached_tokens",
            "/output_tokens_details/reasoning_tokens",
            provider == ProviderFamily::OpenAi,
        ),
        WireProtocol::AnthropicMessages => (
            "/input_tokens",
            "/output_tokens",
            "/cache_read_input_tokens",
            "/thinking_tokens",
            provider == ProviderFamily::Anthropic,
        ),
        WireProtocol::GeminiGenerate => (
            "/promptTokenCount",
            "/candidatesTokenCount",
            "/cachedContentTokenCount",
            "/thoughtsTokenCount",
            provider == ProviderFamily::Gemini,
        ),
        _ => return AccountingReport::default(),
    };
    let observed = value.pointer(input).is_some_and(|v| v.as_u64().is_some())
        || value.pointer(output).is_some_and(|v| v.as_u64().is_some());
    let primary = Applicability::Applicable;
    let mut report = AccountingReport {
        input: read(value, input, primary, false, observed),
        output: read(value, output, primary, false, observed),
        cache_read: read(value, cache, app.cache_read, native, observed),
        reasoning: read(
            value,
            reasoning,
            app.reasoning,
            native && protocol != WireProtocol::AnthropicMessages,
            observed,
        ),
        images: read(value, "/images", app.images, false, observed),
        web_search_calls: read(
            value,
            if protocol == WireProtocol::AnthropicMessages {
                "/server_tool_use/web_search_requests"
            } else {
                "/web_search_calls"
            },
            // Native Anthropic omits this optional field when no search ran,
            // including requests with unfamiliar provider-native tool shapes.
            // Null/invalid counters still remain Unknown in read().
            if native && protocol == WireProtocol::AnthropicMessages && app.web_search_calls == Applicability::Unknown {
                Applicability::Applicable
            } else {
                app.web_search_calls
            },
            native && protocol == WireProtocol::AnthropicMessages,
            observed,
        ),
        ..Default::default()
    };
    if let Some(images) = app.observed_output_images
        && raw_usage.is_none_or(|usage| {
            usage
                .as_object()
                .is_some_and(|object| !object.contains_key("images"))
        })
    {
        report.images = Counter::Estimated(images);
    }
    let (five, hour) = if protocol == WireProtocol::AnthropicMessages {
        (
            "/cache_creation/ephemeral_5m_input_tokens",
            "/cache_creation/ephemeral_1h_input_tokens",
        )
    } else {
        ("/cache_write_5m", "/cache_write_1h")
    };
    report.cache_write_5m = read(value, five, app.cache_write_5m, false, observed);
    report.cache_write_1h = read(value, hour, app.cache_write_1h, false, observed);
    let total_path = match protocol {
        WireProtocol::AnthropicMessages => "/cache_creation_input_tokens",
        WireProtocol::OpenAiChat => "/prompt_tokens_details/cache_write_tokens",
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses =>
            "/input_tokens_details/cache_write_tokens",
        _ => "/cache_write",
    };
    report.cache_write = if value.pointer(total_path).is_some() {
        read(value, total_path, Applicability::Unknown, false, observed)
    } else {
        cache_write_total(report.cache_write_5m, report.cache_write_1h)
    };
    if report.cache_write.value().is_some_and(|total| {
        let five = report.cache_write_5m.value();
        let hour = report.cache_write_1h.value();
        // Even one known component cannot exceed an authoritative aggregate.
        five.is_some_and(|five| five > total)
            || hour.is_some_and(|hour| hour > total)
            || five.zip(hour).is_some_and(|(five, hour)| five.checked_add(hour) != Some(total))
    }) {
        report.cache_write_5m = Counter::Unknown;
        report.cache_write_1h = Counter::Unknown;
    }
    if protocol != WireProtocol::AnthropicMessages {
        report.input = combine(report.input, report.cache_read, true);
    }
    if matches!(protocol, WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses | WireProtocol::CodexResponses) {
        // OpenAI input includes both read hits and writes. TTL attribution is
        // not reported by OpenAI: charge reported writes at the aggregate rate.
        report.input = combine(report.input, report.cache_write, true);
        if matches!(report.cache_write, Counter::Reported(_) | Counter::Estimated(_)) {
            report.cache_write_5m = Counter::Unknown;
            report.cache_write_1h = Counter::Unknown;
        }
    }
    if protocol == WireProtocol::GeminiGenerate {
        report.output = combine(report.output, report.reasoning, false);
    }
    if report
        .reasoning
        .value()
        .zip(report.output.value())
        .is_some_and(|(r, o)| r > o)
    {
        report.output = Counter::Unknown;
        report.reasoning = Counter::Unknown;
    }
    report
}
