//! Chat Completions shares HTTP transport/accounting with Responses. Explicit
//! Chat passthrough always uses this endpoint, even for newer Responses models.
pub(crate) const PATH: &str = "chat/completions";
pub(crate) fn legacy_model(model: &str) -> bool {
    model.starts_with("gpt-3.5")
        || model.starts_with("gpt-4-")
        || model == "gpt-4"
        || model.starts_with("chatgpt-")
}
