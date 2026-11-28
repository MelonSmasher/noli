//! Projection of Anthropic's public selector schema, not executable settings.
//! Inner objects are deliberately open: upstream adds fields without bumping v1.
use super::*;

const SCHEMA_URL: &str = "https://downloads.claude.ai/model-catalog/v1/schema.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    #[serde(rename = "$schema")]
    schema: String,
    schema_version: u32,
    version: u64,
    issued_at: String,
    expires_at: String,
    key_id: String,
    surfaces: Surfaces,
}
#[derive(Deserialize)]
struct Surfaces { cc: Surface }
#[derive(Deserialize)]
struct Surface { model_selector_config: Vec<Config> }
#[derive(Deserialize)]
struct Config { id: String, models: Vec<Row> }
#[derive(Deserialize)]
struct Row {
    id: String,
    name: String,
    #[serde(default)]
    disabled: bool,
    offered_on: Option<Vec<String>>,
    runtime: Option<Runtime>,
    thinking: Option<ThinkingOptions>,
}
#[derive(Deserialize)]
struct ThinkingOptions {
    #[serde(rename = "type")]
    kind: String,
    mode_options: Option<Vec<Mode>>,
}
#[derive(Deserialize)]
struct Mode { id: String }
#[derive(Deserialize)]
struct Runtime {
    max_input_tokens: u64,
    max_output_tokens: u32,
    default_output_tokens: Option<u32>,
    #[serde(default)]
    effort_levels: Vec<Level>,
    default_effort: Option<Level>,
    #[serde(default)]
    capabilities: Vec<String>,
    family: String,
}

impl ClaudeCatalog {
    /// Reads the public Claude Code `cc` surface. First-party enabled entries
    /// augment the offline floor; omission from a CLI picker is not evidence
    /// that an API model retired. Explicit exclusions override embedded rows.
    /// Exact profiles retain additional facts, never family guesses.
    pub fn parse_upstream(bytes: &[u8]) -> Result<Self, InvalidCatalog> {
        if bytes.len() > MAX_DOCUMENT_BYTES { return Err(InvalidCatalog("document exceeds 1 MiB")); }
        let document: Document = serde_json::from_slice(bytes)
            .map_err(|_| InvalidCatalog("upstream document does not match schema_version 1"))?;
        if document.schema != SCHEMA_URL || document.schema_version != SCHEMA_VERSION {
            return Err(InvalidCatalog("upstream schema"));
        }
        if !(1..=MAX_SAFE_INTEGER).contains(&document.version) || !text(&document.key_id, 128) {
            return Err(InvalidCatalog("upstream version or key id"));
        }
        let timestamp = |value: &str| time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
            .map_err(|_| InvalidCatalog("upstream timestamp"));
        if timestamp(&document.issued_at)? >= timestamp(&document.expires_at)? {
            return Err(InvalidCatalog("upstream expiry"));
        }
        // Expiry is a freshness hint, not a reason to discard last-good data.
        let mut configs = document.surfaces.cc.model_selector_config.into_iter().filter(|config| config.id == "cc");
        let config = configs.next().ok_or(InvalidCatalog("missing cc selector"))?;
        if configs.next().is_some() || config.models.is_empty() || config.models.len() > MAX_MODELS {
            return Err(InvalidCatalog("upstream model count"));
        }
        let mut catalog = embedded().as_ref().clone();
        catalog.upstream = true;
        catalog.catalog_version = document.version;
        catalog.published = document.issued_at;
        let mut seen = BTreeSet::new();
        let mut selected = BTreeSet::new();
        let mut excluded = BTreeSet::new();
        for row in config.models {
            if !id(&row.id) || !seen.insert(row.id.clone()) || !text(&row.name, 121) {
                return Err(InvalidCatalog("upstream model identity"));
            }
            let position = catalog.index.get(&row.id).copied();
            if row.disabled || row.offered_on.as_ref().is_some_and(|providers| !providers.iter().any(|provider| provider == "first_party")) {
                if let Some(position) = position { excluded.insert(catalog.models[position].id.clone()); }
                continue;
            }
            let Some(runtime) = row.runtime else { continue };
            let mut model = match position {
                Some(position) => catalog.models[position].clone(),
                None => {
                    let Some(thinking) = row.thinking.as_ref() else { continue };
                    if !matches!(thinking.kind.as_str(), "effort" | "mode" | "none") { continue; }
                    let adaptive = thinking.kind == "effort";
                    let modes = thinking.mode_options.as_deref().unwrap_or_default();
                    let budget = thinking.kind == "mode" && modes.iter().any(|mode| mode.id == "extended");
                    ClaudeModel {
                        id: row.id.clone(), display_name: String::new(), family: runtime.family.clone(), aliases: Vec::new(),
                        status: Status::Active, retirement: None, replacement: None,
                        context_window: runtime.max_input_tokens, max_context_window: None,
                        max_output_tokens: runtime.max_output_tokens,
                        // Native default when the surface does not author one; bounded by its ceiling.
                        default_max_tokens: runtime.max_output_tokens.min(64_000),
                        thinking: Thinking { supported: adaptive || budget, adaptive, budget_tokens: budget,
                            disabled: modes.iter().any(|mode| mode.id == "off"), interleaved: false, display: false },
                        effort: None, sampling: Sampling { temperature: false, top_p: false },
                        inputs: Inputs { image: false, file: false }, structured_outputs: false, strict_tools: false,
                        context_management: false,
                        conversation: Conversation { tool_changes: false, effort_changes: false, per_turn_control: false, system_clear_at: false },
                        pricing: None,
                    }
                }
            };
            if model.status == Status::Retired { continue; }
            if !selected.insert(model.id.clone()) { return Err(InvalidCatalog("duplicate upstream alias")); }
            model.display_name = format!("Claude {}", row.name);
            model.context_window = runtime.max_input_tokens;
            model.max_output_tokens = runtime.max_output_tokens;
            model.default_max_tokens = runtime.default_output_tokens.unwrap_or(model.default_max_tokens.min(runtime.max_output_tokens));
            if model.max_context_window.is_some_and(|maximum| maximum <= model.context_window) { model.max_context_window = None; }
            let capability = |name: &str| runtime.capabilities.iter().any(|value| value == name);
            model.inputs = Inputs { image: capability("mm_images"), file: capability("mm_pdf") };
            if capability("rejects_disabled_thinking") { model.thinking.disabled = false; }
            if !runtime.effort_levels.is_empty() {
                model.thinking.supported = true;
                model.thinking.adaptive = true;
                model.effort = Some(EffortFacts { levels: runtime.effort_levels, default: runtime.default_effort });
            }
            model.check()?;
            if let Some(position) = position {
                catalog.models[position] = model;
            } else {
                catalog.index.insert(model.id.clone(), catalog.models.len());
                catalog.models.push(model);
            }
        }
        if selected.is_empty() { return Err(InvalidCatalog("no usable first-party models")); }
        catalog.listed = catalog.models.iter()
            .filter(|model| model.status != Status::Retired && !excluded.contains(&model.id))
            .map(|model| DiscoveredModel { id: model.id.clone(), display_name: Some(model.display_name.clone()), capabilities: Some(model.capabilities()) })
            .collect();
        Ok(catalog)
    }
}
