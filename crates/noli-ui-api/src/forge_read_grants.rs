//! Human-only, session-local consent for native CI content reads. Consent is
//! asked and answered in the message dock (`InputPrompt::ForgeReadConsent`).
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReadContentClass {
    Log,
    Report { artifact_id: Option<String> },
}
