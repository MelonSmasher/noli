//! Prompt-cache controls stay caller-owned, including their order and TTL.
//! Usage is decoded by the shared Messages codec (5m and 1h writes separately).

/// Documented model controls shared by the SDK projection.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ConversationControls {
    pub tool_changes: bool,
    pub effort_changes: bool,
    /// Catalogued default output limit, projected as the SDK `maxTokens`.
    pub default_max_tokens: u32,
    /// Whether `thinking:{type:"disabled"}` is accepted (SDK `disabledThinking`).
    pub accepts_disabled: bool,
}
impl ConversationControls {
    /// Identity for folding several candidate upstream models.
    pub(crate) const ALL: Self = Self { tool_changes: true, effort_changes: true, default_max_tokens: u32::MAX, accepts_disabled: true };
    pub(crate) fn shared(self, other: Self) -> Self {
        Self {
            tool_changes: self.tool_changes && other.tool_changes,
            effort_changes: self.effort_changes && other.effort_changes,
            default_max_tokens: self.default_max_tokens.min(other.default_max_tokens),
            accepts_disabled: self.accepts_disabled && other.accepts_disabled,
        }
    }
}

pub(crate) fn conversation_controls(model: &str) -> ConversationControls {
    let catalog = super::models::current();
    let conversation = catalog.model(model).map(|model| &model.conversation);
    ConversationControls {
        tool_changes: conversation.is_some_and(|conversation| conversation.tool_changes),
        effort_changes: conversation.is_some_and(|conversation| conversation.effort_changes),
        default_max_tokens: catalog.model(model).map_or(u32::MAX, |model| model.default_max_tokens),
        accepts_disabled: catalog.model(model).is_some_and(|model| model.thinking.disabled),
    }
}


