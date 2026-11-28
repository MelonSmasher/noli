//! Capabilities: what an adapter can do right now.
//!
//! Same model as `omp-noli` protocol 1: each capability is available, or
//! unavailable with a stable reason code. The set is closed; an adapter that
//! can't support one reports it unavailable rather than omitting it.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Resume,
    Interrupt,
    Steer,
    FollowUp,
    AnswerInput,
    ReadHistory,
    BranchFrom,
    ModelSwitch,
    ThinkingLevels,
    Compact,
    Handoff,
    SlashCommands,
    Subagents,
    NativeControl,
}

impl Capability {
    pub const ALL: [Capability; 14] = [
        Capability::Resume,
        Capability::Interrupt,
        Capability::Steer,
        Capability::FollowUp,
        Capability::AnswerInput,
        Capability::ReadHistory,
        Capability::BranchFrom,
        Capability::ModelSwitch,
        Capability::ThinkingLevels,
        Capability::Compact,
        Capability::Handoff,
        Capability::SlashCommands,
        Capability::Subagents,
        Capability::NativeControl,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    /// The provider has no such feature.
    NotSupported,
    /// The provider has it, but a required part is missing (tool, export, plugin).
    Missing,
    /// A hook the adapter relies on no longer has the expected shape.
    HookChanged,
    /// The hook passed its shape check but misbehaved when used.
    RuntimeFailure,
    /// The session isn't ready yet.
    NotReady,
}

/// Tagged by `status` ("available" or "unavailable"). A string tag, not a boolean,
/// so the variant maps one-to-one onto Rust, JSON Schema and TypeScript unions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CapabilityState {
    Available {
        detail: String,
    },
    Unavailable {
        reason: UnavailableReason,
        detail: String,
    },
}

impl CapabilityState {
    pub fn is_available(&self) -> bool {
        matches!(self, CapabilityState::Available { .. })
    }
}

/// The full capability map. Every `Capability` must be present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Capabilities(pub BTreeMap<Capability, CapabilityState>);

impl Capabilities {
    /// Every capability unavailable with the same reason; adapters start from this.
    pub fn none(reason: UnavailableReason, detail: &str) -> Self {
        Self(
            Capability::ALL
                .iter()
                .map(|c| {
                    (
                        *c,
                        CapabilityState::Unavailable {
                            reason,
                            detail: detail.to_owned(),
                        },
                    )
                })
                .collect(),
        )
    }

    pub fn set(&mut self, capability: Capability, state: CapabilityState) {
        self.0.insert(capability, state);
    }

    pub fn get(&self, capability: Capability) -> Option<&CapabilityState> {
        self.0.get(&capability)
    }

    pub fn is_available(&self, capability: Capability) -> bool {
        self.get(capability)
            .is_some_and(CapabilityState::is_available)
    }

    /// True when every capability in `Capability::ALL` has an entry.
    pub fn is_complete(&self) -> bool {
        Capability::ALL.iter().all(|c| self.0.contains_key(c))
    }
}
