//! This tool needs its own producer guard and attributed session relay.
use serde_json::{Value, json};

pub(super) const TOOL: &str = "noli_model_roles";
pub(super) const API: &str = "session-v1";

pub(super) fn permitted(capabilities: &Value) -> bool {
    let capability = &capabilities["capabilities"]["host.model_roles"];
    capability["available"] == true && capability["api"] == API
}

pub(super) fn registered(receipt: &Value) -> bool {
    receipt["toolNames"].as_array().is_some_and(|names| names.iter().any(|name| name == TOOL))
}

pub(super) fn definition() -> Value {
    json!({"name":TOOL,"label":"Noli Model Roles",
        "description":"Read this machine's resolved gateway model roles, configured state, primary provider/model, thinking effort and ordered fallback chain. Unset council roles are unconfigured; never assume they inherit Main. Takes no arguments. Available to this session's main agent, attributed live subagents and advisor.",
        "parameters":{"type":"object","properties":{},"additionalProperties":false}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_roles_tool_schema_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/noli-model-roles-tool.schema.json");
        let generated = format!("{}\n", serde_json::to_string_pretty(&definition()["parameters"]).unwrap());
        if std::env::var_os("NOLI_UPDATE_SCHEMAS").is_some() {
            std::fs::write(path, generated).unwrap();
        } else {
            assert_eq!(std::fs::read_to_string(path).unwrap_or_default(), generated);
        }
    }

    #[test]
    fn requires_separate_session_policy_and_registration_receipt() {
        for capabilities in [
            json!({}),
            json!({"capabilities":{"host.forge_read":{"available":true,"api":"session-v1"}}}),
            json!({"capabilities":{"host.model_roles":{"available":true,"api":"main-only-v1"}}}),
            json!({"capabilities":{"host.model_roles":{"available":false,"api":API}}}),
            json!({"capabilities":{"host.model_roles":{"available":true,"api":"unrestricted"}}})] {
            assert!(!permitted(&capabilities));
        }
        assert!(permitted(&json!({"capabilities":{"host.model_roles":{"available":true,"api":API}}})));
        assert!(!registered(&json!({"toolNames":["noli_forge_read_v1"]})));
        assert!(registered(&json!({"toolNames":[TOOL]})));
        assert_eq!(definition()["parameters"], json!({"type":"object","properties":{},"additionalProperties":false}));
    }
}
