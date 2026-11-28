//! The machine's model catalog, read with OMP's CLI instead of a session:
//! `omp models --json` lists the chat models and `omp config get modelRoles
//! --json` the roles. No agent process or thread is needed, so a server can
//! list them at startup and keep them warm for pickers.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use noli_protocol::ModelInfo;
use serde_json::Value;

use crate::translate::{owned, str_field, strings};
use crate::{LaunchCommand, Launcher};

/// Thinking selectors OMP accepts as a `:level` suffix on a model selector.
const LEVELS: [&str; 9] = [
    "off", "minimal", "low", "medium", "high", "xhigh", "max", "auto", "inherit",
];

/// One `modelRoles` entry that resolves to a listed chat model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleInfo {
    pub name: String,
    /// The configured selector, as written.
    pub selector: String,
    /// `provider/model` it resolves to.
    pub model: String,
    /// The `:level` suffix found while resolving, if any.
    pub thinking: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Catalog {
    pub models: Vec<ModelInfo>,
    pub roles: Vec<RoleInfo>,
}

/// Runs both OMP commands through `launcher` in `working_dir`, each within
/// `limit`. Errors are short and safe to show: stderr is never included.
pub async fn read_catalog(
    launcher: &Arc<dyn Launcher>,
    working_dir: PathBuf,
    limit: Duration,
) -> Result<Catalog, String> {
    let (models, roles) = tokio::join!(
        run_json(launcher, &working_dir, &["models", "--json"], limit),
        run_json(
            launcher,
            &working_dir,
            &["config", "get", "modelRoles", "--json"],
            limit
        ),
    );
    let models = parse_models(&models?);
    let roles = parse_roles(&roles?, &models);
    Ok(Catalog { models, roles })
}

async fn run_json(
    launcher: &Arc<dyn Launcher>,
    working_dir: &std::path::Path,
    args: &[&str],
    limit: Duration,
) -> Result<Value, String> {
    let what = format!("omp {}", args[..args.len() - 1].join(" "));
    let run = async {
        let child = launcher
            .launch(LaunchCommand {
                binary: None,
                args: args.iter().map(|a| (*a).to_owned()).collect(),
                working_dir: working_dir.to_owned(),
                env: Vec::new(),
                env_remove: Vec::new(),
            })
            .await
            .map_err(|e| format!("{what} could not start: {e}"))?;
        let output = child
            .wait_with_output()
            .await
            .map_err(|e| format!("{what} could not be read: {e}"))?;
        if !output.status.success() {
            return Err(format!("{what} failed ({})", output.status));
        }
        serde_json::from_slice::<Value>(&output.stdout)
            .map_err(|_| format!("{what} did not print JSON"))
    };
    tokio::time::timeout(limit, run)
        .await
        .map_err(|_| format!("{what} timed out"))?
}

/// Chat models from `omp models --json`, in OMP's order.
pub(crate) fn parse_models(data: &Value) -> Vec<ModelInfo> {
    let Some(models) = data.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    models
        .iter()
        .filter(|m| str_field(m, "kind").is_none_or(|k| k == "chat"))
        .filter_map(|model| {
            let id = str_field(model, "id")?;
            let provider = str_field(model, "provider")?;
            let reasoning = model
                .get("reasoning")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            // `thinking` is the effort list here (an object with `efforts`
            // in RPC's `get_available_models`); accept both.
            let efforts = match model.get("thinking") {
                Some(Value::Array(_)) => strings(model.get("thinking")),
                Some(t) => strings(t.get("efforts")),
                None => Vec::new(),
            };
            let thinking_levels = if reasoning {
                std::iter::once("off".to_owned()).chain(efforts).collect()
            } else {
                Vec::new()
            };
            Some(ModelInfo {
                id: format!("{provider}/{id}"),
                name: owned(model, "name").unwrap_or_else(|| id.to_owned()),
                provider: provider.to_owned(),
                reasoning,
                thinking_levels,
                context_window: model.get("contextWindow").and_then(Value::as_u64),
            })
        })
        .collect()
}

/// Roles from `omp config get modelRoles --json` that resolve to one of
/// `models`, by name; roles for other model kinds (search, speech) drop out.
pub(crate) fn parse_roles(data: &Value, models: &[ModelInfo]) -> Vec<RoleInfo> {
    let Some(map) = data.get("value").and_then(Value::as_object) else {
        return Vec::new();
    };
    let selectors: HashMap<&str, &str> = map
        .iter()
        .filter_map(|(name, v)| Some((name.as_str(), v.as_str()?)))
        .collect();
    let known: HashSet<&str> = models.iter().map(|m| m.id.as_str()).collect();
    map.iter()
        .filter_map(|(name, value)| {
            let selector = value.as_str()?;
            let (model, thinking) = resolve(
                selector,
                &selectors,
                &known,
                &mut HashSet::from([name.as_str()]),
            )?;
            Some(RoleInfo {
                name: name.clone(),
                selector: selector.to_owned(),
                model,
                thinking,
            })
        })
        .collect()
}

/// The first candidate of a comma-separated selector that names a listed
/// model, following `@role` aliases (`*` is `@default`). An outer `:level`
/// wins over one found deeper.
fn resolve<'a>(
    selector: &'a str,
    roles: &HashMap<&str, &'a str>,
    known: &HashSet<&str>,
    seen: &mut HashSet<&'a str>,
) -> Option<(String, Option<String>)> {
    selector.split(',').map(str::trim).find_map(|candidate| {
        let (target, level) = match candidate.rsplit_once(':') {
            Some((target, level)) if LEVELS.contains(&level) => (target, Some(level.to_owned())),
            _ => (candidate, None),
        };
        let alias = if target == "*" {
            Some("default")
        } else {
            target.strip_prefix('@')
        };
        if let Some(role) = alias {
            let next = roles.get(role)?;
            if !seen.insert(role) {
                return None;
            }
            let (model, inner) = resolve(next, roles, known, seen)?;
            Some((model, level.or(inner)))
        } else {
            known.contains(target).then(|| (target.to_owned(), level))
        }
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn catalog_models() -> Vec<ModelInfo> {
        parse_models(&json!({ "models": [
            { "provider": "p", "kind": "chat", "id": "big", "name": "Big", "reasoning": true,
              "thinking": ["low", "high"], "contextWindow": 200000 },
            { "provider": "p", "kind": "chat", "id": "auto:free", "reasoning": false, "thinking": null },
            { "provider": "web", "kind": "search", "id": "searxng" },
        ]}))
    }

    #[test]
    fn models_keep_chat_only_with_levels_after_off() {
        let models = catalog_models();
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["p/big", "p/auto:free"]
        );
        assert_eq!(models[0].thinking_levels, ["off", "low", "high"]);
        assert_eq!(models[1].name, "auto:free");
        assert!(models[1].thinking_levels.is_empty());
    }

    #[test]
    fn roles_follow_aliases_suffixes_and_fallbacks() {
        let models = catalog_models();
        let roles = parse_roles(
            &json!({ "value": {
                "default": "p/big:high",
                "task": "@default",
                "smol": "missing/model, p/auto:free",
                "commit": "@smol:low",
                "any": "*",
                "loop": "@loop",
                "web": "web/searxng",
            }}),
            &models,
        );
        let got: Vec<_> = roles
            .iter()
            .map(|r| (r.name.as_str(), r.model.as_str(), r.thinking.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("any", "p/big", Some("high")),
                ("commit", "p/auto:free", Some("low")),
                ("default", "p/big", Some("high")),
                ("smol", "p/auto:free", None),
                ("task", "p/big", Some("high")),
            ]
        );
    }
}
