//! Signed publisher contract: compact sorted-key ECMAScript JSON.
//! Compact ECMAScript JSON, recursively sorted keys, top signature removed.
//! `cost` is USD/task; `costTotal` and token prices are never substitutes.
use std::collections::BTreeSet;
use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::canonical::Effort;
use crate::provider::ProviderFamily;
use crate::store::StoreError;

pub(super) const MAX_DOCUMENT_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAX_RECORDS: usize = 2048;
pub const SOURCE: &str = "Model benchmarks";
pub const PUBLISHER_PUBLIC_KEY_HEX: &str = "bc0baa31bf03d846f57bdcf8809f14132ca37a4e3680830e2f4f7b1680729cec";

/// Exact, measured configurations only. Unknown and unselectable rows remain
/// in Snapshot.original_models and Snapshot.exclusions, not as zero metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub id: String,
    pub family: ProviderFamily,
    pub upstream_models: Vec<String>,
    /// Explicit None is the publisher's nonreasoning `none`, never `default`.
    pub effort: Option<Effort>,
    pub intelligence_milli: u32,
    pub cost_per_task_micros: u64,
    pub estimated: bool,
    pub deprecated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordExclusion {
    pub id: String,
    pub name: String,
    pub dataset_family: String,
    pub variant: String,
    pub lab: String,
    pub original_effort: String,
    pub family: Option<ProviderFamily>,
    pub upstream_models: Vec<String>,
    pub effort: Option<Effort>,
    pub estimated: bool,
    pub deprecated: bool,
    pub intelligence_milli: Option<u32>,
    pub cost_per_task_micros: Option<u64>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub schema_version: u32,
    pub snapshot_id: String,
    /// Publisher intentionally omits publication timestamps and revisions.
    pub published_ms: Option<i64>,
    pub source: String,
    pub index_version: String,
    /// SHA-256 of the exact authenticated downloaded document bytes.
    pub digest: String,
    pub records: Vec<Record>,
    pub exclusions: Vec<RecordExclusion>,
    pub original_models: Vec<Value>,
}

pub(super) fn invalid(message: &'static str) -> StoreError {
    StoreError::Corrupt(message.into())
}

pub(super) fn identifier(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/')
    })
}

/// Reject duplicate object keys instead of accepting serde_json's last value.
struct UniqueValue(Value);
impl<'de> Deserialize<'de> for UniqueValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UniqueVisitor;
        impl<'de> Visitor<'de> for UniqueVisitor {
            type Value = UniqueValue;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("JSON without duplicate keys") }
            fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Self::Value, E> { Ok(UniqueValue(Value::Bool(value))) }
            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> { Ok(UniqueValue(value.into())) }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> { Ok(UniqueValue(value.into())) }
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Self::Value, E> {
                serde_json::Number::from_f64(value).map(|number| UniqueValue(Value::Number(number))).ok_or_else(|| E::custom("nonfinite JSON number"))
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> { Ok(UniqueValue(value.into())) }
            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> { Ok(UniqueValue(value.into())) }
            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> { Ok(UniqueValue(Value::Null)) }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> { Ok(UniqueValue(Value::Null)) }
            fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(UniqueValue(value)) = access.next_element()? { values.push(value); }
                Ok(UniqueValue(Value::Array(values)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut values = serde_json::Map::new();
                while let Some(key) = access.next_key::<String>()? {
                    if values.contains_key(&key) { return Err(serde::de::Error::custom("duplicate JSON key")); }
                    let UniqueValue(value) = access.next_value()?;
                    values.insert(key, value);
                }
                Ok(UniqueValue(Value::Object(values)))
            }
        }
        deserializer.deserialize_any(UniqueVisitor)
    }
}

fn array_index(key: &str) -> Option<u32> {
    let index = key.parse::<u32>().ok()?;
    (index != u32::MAX && index.to_string() == key).then_some(index)
}

/// Reproduce Object.keys(...).sort(), Object.fromEntries(), JSON.stringify().
/// ECMAScript enumerates array-index object keys first even after sorted insertion.
fn canonical(value: &Value, output: &mut Vec<u8>) -> Result<(), StoreError> {
    match value {
        Value::Object(object) => {
            let mut keys: Vec<_> = object.keys().collect();
            keys.sort_by(|a, b| match (array_index(a), array_index(b)) {
                (Some(a), Some(b)) => a.cmp(&b),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a.encode_utf16().cmp(b.encode_utf16()),
            });
            output.push(b'{');
            for (index, key) in keys.into_iter().enumerate() {
                if index != 0 { output.push(b','); }
                serde_jcs::to_writer(&mut *output, key).map_err(|_| invalid("benchmark canonicalization failed"))?;
                output.push(b':');
                canonical(&object[key], output)?;
            }
            output.push(b'}');
        }
        Value::Array(values) => {
            output.push(b'[');
            for (index, value) in values.iter().enumerate() {
                if index != 0 { output.push(b','); }
                canonical(value, output)?;
            }
            output.push(b']');
        }
        Value::Number(number) => {
            // JSON.parse in the publisher/verifier has binary64 numbers, including
            // integer lexemes. JCS supplies ECMAScript's shortest float spelling.
            let number = number.as_f64().ok_or_else(|| invalid("benchmark number is invalid"))?;
            serde_jcs::to_writer(output, &number).map_err(|_| invalid("benchmark canonicalization failed"))?;
        }
        _ => serde_jcs::to_writer(output, value).map_err(|_| invalid("benchmark canonicalization failed"))?,
    }
    Ok(())
}

pub(super) fn signature_payload(document: &Value) -> Result<Vec<u8>, StoreError> {
    let object = document.as_object().ok_or_else(|| invalid("benchmark document must be an object"))?;
    let mut output = Vec::new();
    // Public top-level contract has only models and signature, so unknown metadata
    // is never mistaken for authenticated freshness or a monotonic revision.
    if object.len() != 2 || !object.contains_key("models") || !object.contains_key("signature") {
        return Err(invalid("benchmark document has unsupported metadata"));
    }
    output.extend_from_slice(b"{\"models\":");
    canonical(&object["models"], &mut output)?;
    output.push(b'}');
    Ok(output)
}

/// Publisher labs whose first-party API is a Noli provider family. Rows from
/// other labs stay excluded; resellers never inherit a lab's measurements.
fn lab_family(lab: &str) -> Option<ProviderFamily> {
    match lab {
        "anthropic" => Some(ProviderFamily::Anthropic), "openai" => Some(ProviderFamily::OpenAi),
        "google" => Some(ProviderFamily::Gemini), "xai" => Some(ProviderFamily::Xai),
        "kimi" => Some(ProviderFamily::Kimi), "meta" => Some(ProviderFamily::Meta),
        _ => None,
    }
}

/// The publisher spells versions with hyphens (`gpt-6-1-terra`); providers use
/// that spelling (`claude-opus-5-5`) or dots (`gpt-6.1-terra`). Both are
/// candidates; only an exact provider model ID in the same family ever matches.
fn upstream_models(dataset_family: &str) -> Vec<String> {
    let bytes = dataset_family.as_bytes();
    let dotted: String = dataset_family.char_indices().map(|(index, character)| {
        let version = character == '-' && index > 0 && bytes[index - 1].is_ascii_digit()
            && bytes.get(index + 1).is_some_and(u8::is_ascii_digit);
        if version { '.' } else { character }
    }).collect();
    if dotted == dataset_family { vec![dotted] } else { vec![dataset_family.into(), dotted] }
}

fn text<'a>(row: &'a Value, key: &str, max: usize) -> Result<&'a str, StoreError> {
    row.get(key).and_then(Value::as_str).filter(|text| !text.is_empty() && text.len() <= max && !text.chars().any(char::is_control))
        .ok_or_else(|| invalid("benchmark record has invalid or missing text"))
}

fn metric(row: &Value, key: &str, max: f64) -> Result<Option<f64>, StoreError> {
    match row.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number.as_f64().filter(|value| value.is_finite() && *value >= 0.0 && *value <= max)
            .map(Some).ok_or_else(|| invalid("benchmark metric exceeds bounds")),
        _ => Err(invalid("benchmark metric is missing or invalid")),
    }
}

pub(super) fn verify(bytes: &[u8], key: &VerifyingKey) -> Result<Snapshot, StoreError> {
    if bytes.len() > MAX_DOCUMENT_BYTES { return Err(invalid("benchmark document exceeds bounds")); }
    let UniqueValue(mut document) = serde_json::from_slice(bytes).map_err(|_| invalid("benchmark document has invalid or duplicate JSON"))?;
    let signature = document.get("signature").and_then(Value::as_object).ok_or_else(|| invalid("benchmark signature is absent"))?;
    if signature.len() != 2 || signature.get("algorithm").and_then(Value::as_str) != Some("Ed25519") {
        return Err(invalid("benchmark signature algorithm is invalid"));
    }
    let encoded = signature.get("value").and_then(Value::as_str).ok_or_else(|| invalid("benchmark signature is absent"))?;
    if encoded.len() != 88 { return Err(invalid("benchmark signature exceeds bounds")); }
    let decoded = STANDARD.decode(encoded).map_err(|_| invalid("benchmark signature is not base64"))?;
    if STANDARD.encode(&decoded) != encoded { return Err(invalid("benchmark signature is not canonical base64")); }
    let signature = Signature::from_slice(&decoded).map_err(|_| invalid("benchmark signature has invalid length"))?;
    key.verify_strict(&signature_payload(&document)?, &signature).map_err(|_| invalid("benchmark signature verification failed"))?;
    let rows = document.get("models").and_then(Value::as_array).filter(|rows| !rows.is_empty() && rows.len() <= MAX_RECORDS)
        .ok_or_else(|| invalid("benchmark models are empty or exceed bounds"))?;
    let mut ids = BTreeSet::new();
    let mut records = Vec::new();
    let mut exclusions = Vec::new();
    for row in rows {
        let id = text(row, "id", 256)?;
        if !identifier(id, 256) || !ids.insert(id) { return Err(invalid("benchmark duplicates or invalidates a record id")); }
        let dataset_family = text(row, "family", 256)?;
        let lab = text(row, "lab", 128)?;
        let original_effort = text(row, "effort", 64)?;
        let name = text(row, "name", 512)?;
        let variant = text(row, "variant", 512)?;
        text(row, "labName", 256)?;
        text(row, "effortLabel", 128)?;
        for flag in ["estimated", "deprecated", "open"] {
            if row.get(flag).and_then(Value::as_bool).is_none() { return Err(invalid("benchmark record has invalid flags")); }
        }
        metric(row, "effortOrder", 1000.0)?.ok_or_else(|| invalid("benchmark effort order is null"))?;
        let intelligence = metric(row, "intelligence", 1000.0)?.map(|number| (number * 1000.0).round() as u32);
        let cost = metric(row, "cost", 1_000_000.0)?.map(|number| (number * 1_000_000.0).round() as u64);
        for (field, max) in [("costTotal", 1e12), ("tokens", 1e12), ("tokensTotal", 1e15), ("speed", 1e9),
            ("time", 1e12), ("inputPrice", 1e9), ("outputPrice", 1e9), ("context", 1e12)] { metric(row, field, max)?; }
        let estimated = row["estimated"] == true;
        let deprecated = row["deprecated"] == true;
        let effort = match original_effort {
            "none" => Some(None),
            "low" => Some(Some(Effort::Low)), "medium" => Some(Some(Effort::Medium)),
            "high" => Some(Some(Effort::High)), "xhigh" => Some(Some(Effort::Xhigh)),
            _ => None,
        };
        let family = lab_family(lab).filter(|_| identifier(dataset_family, 256));
        let reason = if deprecated { Some("deprecated") }
            else if estimated { Some("estimated_measurement") }
            else if intelligence.is_none() || cost.is_none() { Some("missing_measurement") }
            else if effort.is_none() { Some("unsupported_or_ambiguous_effort") }
            else if family.is_none() { Some("unmapped_exact_identity") }
            else { None };
        let upstream_models = if family.is_some() { upstream_models(dataset_family) } else { Vec::new() };
        if let Some(reason) = reason {
            exclusions.push(RecordExclusion { id: id.into(), name: name.into(), dataset_family: dataset_family.into(), variant: variant.into(), lab: lab.into(),
                original_effort: original_effort.into(), family, upstream_models, effort: effort.flatten(),
                estimated, deprecated, intelligence_milli: intelligence, cost_per_task_micros: cost, reason: reason.into() });
        } else if let (Some(family), Some(effort), Some(intelligence_milli), Some(cost_per_task_micros)) = (family, effort, intelligence, cost) {
            records.push(Record { id: id.into(), family, upstream_models, effort, intelligence_milli, cost_per_task_micros, estimated, deprecated });
        }
    }
    records.sort_by(|a, b| a.id.cmp(&b.id));
    exclusions.sort_by(|a, b| a.id.cmp(&b.id));
    let digest = super::hex(&Sha256::digest(bytes));
    let original_models = match document.get_mut("models").map(Value::take) {
        Some(Value::Array(rows)) => rows,
        _ => return Err(invalid("benchmark models are absent")),
    };
    Ok(Snapshot { schema_version: 1, snapshot_id: format!("sha256-{digest}"), published_ms: None, source: SOURCE.into(),
        index_version: "publisher-unspecified".into(), digest, records, exclusions, original_models })
}
