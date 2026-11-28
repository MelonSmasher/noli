use crate::canonical::{ErrorClass, GatewayError};
use serde_json::Value;

pub(crate) fn classify(status: u16, body: &[u8]) -> ErrorClass {
    // Local servers often report OpenAI's numeric HTTP code rather than its
    // symbolic context code. Recognize their context-specific type/messages,
    // never return an upstream body to the client.
    let value = value(body);
    let error = error(&value);
    let message = message(error).to_ascii_lowercase();
    if error["type"] == "exceed_context_size_error"
        || error["code"] == "exceed_context_size_error"
        || (matches!(status, 400 | 413 | 422 | 502)
            && (message.contains("exceeds the available context size")
                || message.contains("exceeds the context window")
                || message.contains("exceed context size")
                || message.contains("maximum context length")
                || message.contains("greater than the context length")
                || ((message.contains("context") || message.contains("n_ctx"))
                    && (message.contains("requested token")
                        || message.contains("input")
                        || message.contains("prompt"))
                    && (message.contains("too long")
                        || message.contains("too large")
                        || message.contains("exceed")))
                || (message.contains("trying to keep the first")
                    && message.contains("context length"))))
    {
        return ErrorClass::ContextTooLong;
    }
    super::super::openai::errors::classify_value(status, &value, crate::auth::lifecycle::now_ms())
}
pub(crate) fn value(body: &[u8]) -> Value {
    serde_json::from_slice(body).unwrap_or(Value::Null)
}
pub(crate) fn error(value: &Value) -> &Value {
    if value["error"].is_object() {
        &value["error"]
    } else {
        value
    }
}
pub(crate) fn message(value: &Value) -> &str {
    value["message"]
        .as_str()
        .or_else(|| value["error"].as_str())
        .unwrap_or("")
}
pub(crate) fn stream(value: &Value) -> GatewayError {
    stream_with(value, classify)
}
pub(crate) fn stream_with(value: &Value, classify: fn(u16, &[u8]) -> ErrorClass) -> GatewayError {
    let value = if value["type"] == "response.failed" {
        &value["response"]
    } else {
        value
    };
    let status = super::super::openai::errors::stream_status(value);
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    GatewayError::Upstream {
        class: classify(status, &bytes),
        status,
        retry_after_ms: None,
        diagnostic: None,
    }
}
