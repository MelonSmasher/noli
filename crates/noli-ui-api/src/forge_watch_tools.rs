//! Main-agent watch intents scoped by the owning thread, never caller authority.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::ForgeResourceHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ForgeWatchUntil {
    Ready,
    Green,
    PipelineSuccess,
    AnyChange,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeWatchToolRequest {
    /// Start or update a review, git reference, or exact CI run watch in the selected repository.
    Start {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        number: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        git_ref: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<ForgeResourceHandle>,
        until: ForgeWatchUntil,
    },
    Stop { watch_id: String },
    List {},
}

impl ForgeWatchToolRequest {
    /// Validate before resolving provider targets or creating retained watch state.
    pub fn validate(&self) -> Result<(), &'static str> {
        if let Self::Start { number, git_ref, run, until } = self {
            match (number, git_ref, run) {
                (Some(number), None, None) if !number.trim().is_empty() => {},
                (None, Some(git_ref), None) if !git_ref.trim().is_empty() => {
                    if *until == ForgeWatchUntil::Ready {
                        return Err("CI-only watches support green, pipeline-success or any-change, not ready");
                    }
                },
                (None, None, Some(run)) if run.kind == crate::ForgeResourceKind::Pipeline => {
                    if *until == ForgeWatchUntil::Ready {
                        return Err("CI-only watches support green, pipeline-success or any-change, not ready");
                    }
                },
                _ => return Err("Provide exactly one nonempty number, git_ref, or pipeline run"),
            }
        }
        Ok(())
    }

    pub fn model_parameters() -> Result<serde_json::Value, serde_json::Error> {
        let mut schema = schemars::schema_for!(Self);
        schema.insert("type".into(), serde_json::Value::String("object".into()));
        let mut schema = serde_json::to_value(schema)?;
        if let Some(branches) = schema.get_mut("oneOf").and_then(serde_json::Value::as_array_mut) {
            for branch in branches {
                if branch["properties"]["action"]["const"] == "start" {
                    branch["oneOf"] = serde_json::json!([
                        {"required":["number"],"not":{"anyOf":[{"required":["git_ref"]},{"required":["run"]}]}},
                        {"required":["git_ref"],"not":{"anyOf":[{"required":["number"]},{"required":["run"]}]},
                         "properties":{"until":{"enum":["green","pipeline-success","any-change"]}}},
                        {"required":["run"],"not":{"anyOf":[{"required":["number"]},{"required":["git_ref"]}]},
                         "properties":{"until":{"enum":["green","pipeline-success","any-change"]}}}
                    ]);
                }
            }
        }
        Ok(schema)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn watch_intents_are_typed_and_reject_caller_authority() {
        for until in ["ready", "green", "any-change", "pipeline-success"] {
            assert!(serde_json::from_value::<ForgeWatchToolRequest>(json!({"action":"start","number":"42","until":until})).is_ok());
        }
        assert!(serde_json::from_value::<ForgeWatchToolRequest>(json!({"action":"list"})).is_ok());
        assert!(serde_json::from_value::<ForgeWatchToolRequest>(json!({"action":"stop","watch_id":"watch"})).is_ok());
        for invalid in [json!({"action":"start","number":42,"until":"ready"}),
            json!({"action":"start","number":"42","until":"forever"}),
            json!({"action":"list","session":"forged"}),
            json!({"action":"stop"})] {
            assert!(serde_json::from_value::<ForgeWatchToolRequest>(invalid).is_err());
        }
        for until in ["green", "any-change", "pipeline-success"] {
            let request: ForgeWatchToolRequest = serde_json::from_value(json!({"action":"start","git_ref":"refs/heads/main","until":until})).unwrap();
            assert!(request.validate().is_ok());
        }
        for invalid in [json!({"action":"start","until":"green"}),
            json!({"action":"start","number":"42","git_ref":"main","until":"green"}),
            json!({"action":"start","git_ref":"main","until":"ready"}),
            json!({"action":"start","git_ref":" ","until":"green"})] {
            let request: ForgeWatchToolRequest = serde_json::from_value(invalid).unwrap();
            assert!(request.validate().is_err());
        }
    }
}
