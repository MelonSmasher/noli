//! Transient key entry and human-facing validation results.
use super::ProviderKind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Wire-only credential input. Debug always redacts it; never put it in a receipt.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct KeySecret(#[schemars(with = "String")] zeroize::Zeroizing<String>);
impl KeySecret {
    pub fn new(value: String) -> Self {
        Self(zeroize::Zeroizing::new(value))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for KeySecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeySecret([REDACTED])")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeyDetection {
    FromKey,
    Checked,
    AsGiven,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum KeyResult {
    Works {
        models: u32,
        examples: Vec<String>,
        suggested_label: String,
    },
    Rejected {
        message: String,
    },
    CouldNotReach {
        message: String,
    },
    NeedsProvider {
        choices: Vec<ProviderKind>,
    },
    UseSignIn {
        provider: ProviderKind,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeyCheck {
    pub provider: Option<ProviderKind>,
    pub provider_label: Option<String>,
    pub detected: KeyDetection,
    pub result: KeyResult,
}
