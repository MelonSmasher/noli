//! Tool declarations and tool choice.

use serde::{Deserialize, Serialize};

use super::WireProtocol;
use super::content::RawJson;

/// A tool the model may call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolDef {
    /// A client-executed function tool.
    Function {
        /// Tool name.
        name: String,
        /// Description shown to the model.
        description: Option<String>,
        /// JSON Schema for the arguments, kept verbatim.
        parameters: RawJson,
        /// Strict schema adherence (OpenAI `strict`).
        strict: Option<bool>,
    },
    /// A provider-hosted tool (web search, code interpreter, image
    /// generation, …) that only exists on one protocol. Kept verbatim and
    /// only emitted to that protocol.
    ProviderNative {
        /// Protocol the declaration belongs to.
        protocol: WireProtocol,
        /// The tool declaration exactly as received.
        raw: RawJson,
    },
}

impl ToolDef {
    /// The function name, or `None` for provider-native tools.
    pub fn function_name(&self) -> Option<&str> {
        match self {
            ToolDef::Function { name, .. } => Some(name),
            ToolDef::ProviderNative { .. } => None,
        }
    }
}

/// How the model must use tools.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    /// The model decides.
    Auto,
    /// No tool calls.
    None,
    /// At least one tool call.
    Required,
    /// Exactly this function.
    Tool {
        /// Function name.
        name: String,
    },
}
