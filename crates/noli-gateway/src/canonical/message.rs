//! Conversation messages.

use serde::{Deserialize, Serialize};

use super::content::ContentPart;

/// Who authored a message. System instructions live in
/// [`super::CanonicalRequest::system`]; tool results are
/// [`ContentPart::ToolResult`] parts inside [`Role::User`] messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The end user, including tool results returned to the model.
    User,
    /// The model.
    Assistant,
    /// Mid-conversation developer instructions (OpenAI `developer`).
    Developer,
}

/// One conversation turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// Author of the turn.
    pub role: Role,
    /// Ordered content parts.
    pub content: Vec<ContentPart>,
}
