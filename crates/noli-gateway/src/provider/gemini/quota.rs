//! Passive retry timing from metered Google API responses.
use super::errors;
use crate::quota::{QuotaObservation, QuotaSource};
use http::HeaderMap;
use serde_json::Value;

pub fn observe(headers: &HeaderMap, now_ms: i64) -> Option<QuotaObservation> {
    let retry_after_ms = errors::retry_after(headers, &Value::Null)?;
    Some(QuotaObservation {
        windows: Vec::new(),
        credits: Vec::new(),
        retry_after_ms: Some(retry_after_ms),
        observed_ms: now_ms,
        source: QuotaSource::Passive,
        unified: None,
    })
}
