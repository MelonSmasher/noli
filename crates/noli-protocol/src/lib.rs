//! Noli agent protocol, boundary B (ARCHITECTURE.md section 1).
//!
//! This crate has no I/O. It defines the messages every agent adapter speaks,
//! the in-process `Agent` trait, the wire envelope for child-process adapters,
//! and the JSON Schema that is the language-neutral form of the contract.

pub mod agent;
pub mod capability;
pub mod children;
pub mod ids;
mod image;
pub use image::validate_prompt;
pub mod message;
pub use children::*;

pub use agent::{
    AdapterFrame, Agent, AgentError, HostFrame, Outcome, PROTOCOL_VERSION, RequestSeq, SESSION_GONE,
};
pub use capability::{Capabilities, Capability, CapabilityState, UnavailableReason};
pub use ids::*;
pub use message::*;

/// Everything that crosses boundary B, as one schema root. The committed file
/// `protocol/noli-agent.schema.json` must equal this; a test enforces it.
#[derive(Debug, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ProtocolSchemaRoot {
    Host(HostFrame),
    Adapter(AdapterFrame),
}

/// The protocol's JSON Schema, pretty-printed, with a trailing newline.
pub fn schema_json() -> String {
    let schema = schemars::schema_for!(ProtocolSchemaRoot);
    let mut text = serde_json::to_string_pretty(&schema).unwrap_or_default();
    text.push('\n');
    text
}
