//! Claude model facts: embedded offline profiles plus Anthropic's live catalog.
//!
//! The public Claude Code catalog supplies new identities and runtime facts
//! without a Noli release. Exact embedded profiles retain compatibility and
//! pricing facts the upstream selector does not publish. Unknown prices and
//! optional controls are never inherited from a similarly named model.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};

use arc_swap::ArcSwap;
use serde::{Deserialize, Deserializer};
use tokio::sync::watch;

use crate::canonical::Effort;
use crate::provider::{DiscoveredModel, ModelCapabilities, ModelControls, ModelMetadata};
use crate::translate::effort::{EffortEncoding, EffortMapping};

#[path = "models_upstream.rs"]
mod upstream;

/// The embedded offline floor; byte-identical to the published repository copy.
pub const EMBEDDED: &str = include_str!("../../../claude-models/claude-models.json");
/// JSON Schema of [`EMBEDDED`] (schema_version 1), published beside it.
pub const SCHEMA: &str = include_str!("../../../claude-models/claude-models.schema.json");
/// A published document larger than this is rejected before parsing.
pub const MAX_DOCUMENT_BYTES: usize = 1024 * 1024;
const SCHEMA_VERSION: u32 = 1;
const MAX_MODELS: usize = 512;
const MAX_ALIASES: usize = 16;
const MAX_ID: usize = 128;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// Why a catalog document was refused (no document content is echoed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidCatalog(pub &'static str);
impl std::fmt::Display for InvalidCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid Claude model catalog: {}", self.0)
    }
}
impl std::error::Error for InvalidCatalog {}

/// A model's lifecycle on the Claude API. Retired models are never listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status { Active, Deprecated, Retired }

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Thinking {
    pub supported: bool,
    pub adaptive: bool,
    pub budget_tokens: bool,
    pub disabled: bool,
    pub interleaved: bool,
    pub display: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Level { Low, Medium, High, Xhigh, Max }
impl Level {
    fn effort(self) -> Effort {
        match self { Self::Low => Effort::Low, Self::Medium => Effort::Medium, Self::High => Effort::High, Self::Xhigh => Effort::Xhigh, Self::Max => Effort::Max }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct EffortFacts {
    levels: Vec<Level>,
    #[serde(deserialize_with = "present")]
    default: Option<Level>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sampling { pub temperature: bool, pub top_p: bool }

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inputs { pub image: bool, pub file: bool }

/// Mid-conversation controls (`wer` q0 / Bkn capability gates).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conversation {
    pub tool_changes: bool,
    pub effort_changes: bool,
    pub per_turn_control: bool,
    pub system_clear_at: bool,
}

/// Rates above a total-input threshold (USD per million tokens).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LongContext {
    pub above_input_tokens: u64,
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
}

/// Standard API rates (USD per million tokens; web search per search).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pricing {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
    pub web_search: f64,
    /// `None`: verified flat pricing.
    #[serde(deserialize_with = "present")]
    pub long_context: Option<LongContext>,
}

/// One catalogued Claude model.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaudeModel {
    pub id: String,
    pub display_name: String,
    pub family: String,
    pub aliases: Vec<String>,
    pub status: Status,
    #[serde(deserialize_with = "present")]
    pub retirement: Option<String>,
    #[serde(deserialize_with = "present")]
    pub replacement: Option<String>,
    pub context_window: u64,
    #[serde(deserialize_with = "present")]
    pub max_context_window: Option<u64>,
    pub max_output_tokens: u32,
    /// Claude Code's default output limit (`Wce`), not the model's ceiling.
    pub default_max_tokens: u32,
    pub thinking: Thinking,
    #[serde(deserialize_with = "present")]
    effort: Option<EffortFacts>,
    pub sampling: Sampling,
    pub inputs: Inputs,
    pub structured_outputs: bool,
    pub strict_tools: bool,
    pub context_management: bool,
    pub conversation: Conversation,
    #[serde(deserialize_with = "required_price")]
    pub pricing: Option<Pricing>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct PricingOnly {
    id: String,
    /// Informational lifecycle; pricing-only identities are never listed.
    #[serde(rename = "status")]
    _status: Status,
    #[serde(deserialize_with = "present")]
    long_context: Option<LongContext>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Defaults {
    /// First-party default main model; informational (Noli routing policy owns the choice).
    #[serde(rename = "main")]
    _main: String,
    small_fast: String,
    verify: String,
    best: String,
    families: BTreeMap<String, String>,
    latest_per_family: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    #[serde(rename = "$schema")]
    schema: String,
    schema_version: u32,
    catalog_version: u64,
    published: String,
    source: String,
    defaults: Defaults,
    models: Vec<ClaudeModel>,
    pricing_only: Vec<PricingOnly>,
}

/// Verified long-context pricing facts of one exact identity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PriceFacts<'a> {
    /// Bundled Standard rates, when the identity is a catalogued model.
    pub rates: Option<&'a Pricing>,
    /// `None`: verified flat; `Some`: premium above a threshold.
    pub long_context: Option<&'a LongContext>,
}

/// A validated catalog document with its lookup indexes.
#[derive(Debug, Clone)]
pub struct ClaudeCatalog {
    pub catalog_version: u64,
    pub published: String,
    upstream: bool,
    small_fast: String,
    verify: String,
    models: Vec<ClaudeModel>,
    /// Model ids and aliases, exact.
    index: BTreeMap<String, usize>,
    pricing_only: BTreeMap<String, Option<LongContext>>,
    listed: Arc<[DiscoveredModel]>,
}

impl ClaudeCatalog {
    /// Strictly parses and validates one published document.
    pub fn parse(bytes: &[u8]) -> Result<Self, InvalidCatalog> {
        if bytes.len() > MAX_DOCUMENT_BYTES { return Err(InvalidCatalog("document exceeds 1 MiB")); }
        let document: Document = serde_json::from_slice(bytes).map_err(|_| InvalidCatalog("document does not match schema_version 1"))?;
        Self::validate(document)
    }

    fn validate(document: Document) -> Result<Self, InvalidCatalog> {
        if document.schema_version != SCHEMA_VERSION { return Err(InvalidCatalog("unsupported schema_version")); }
        if document.schema.len() > 512 || document.schema.chars().any(char::is_control) { return Err(InvalidCatalog("$schema")); }
        if !(1..=MAX_SAFE_INTEGER).contains(&document.catalog_version) { return Err(InvalidCatalog("catalog_version")); }
        if !date(&document.published) { return Err(InvalidCatalog("published")); }
        if !text(&document.source, 512) { return Err(InvalidCatalog("source")); }
        if document.models.is_empty() || document.models.len() > MAX_MODELS || document.pricing_only.len() > MAX_MODELS {
            return Err(InvalidCatalog("model count"));
        }
        let mut index = BTreeMap::new();
        let mut names = BTreeSet::new();
        for (position, model) in document.models.iter().enumerate() {
            model.check()?;
            for name in std::iter::once(&model.id).chain(&model.aliases) {
                if !names.insert(name.clone()) { return Err(InvalidCatalog("duplicate model id or alias")); }
                index.insert(name.clone(), position);
            }
        }
        let mut pricing_only = BTreeMap::new();
        for entry in document.pricing_only {
            if !id(&entry.id) || !names.insert(entry.id.clone()) { return Err(InvalidCatalog("pricing_only id")); }
            if entry.long_context.as_ref().is_some_and(|long| !long.valid()) { return Err(InvalidCatalog("pricing_only long_context")); }
            pricing_only.insert(entry.id, entry.long_context);
        }
        let current = |name: &str| document.models.iter().any(|model| model.id == name && model.status != Status::Retired);
        for model in &document.models {
            if model.replacement.as_deref().is_some_and(|replacement| !current(replacement) || replacement == model.id) {
                return Err(InvalidCatalog("replacement"));
            }
        }
        let defaults = &document.defaults;
        if !current(&defaults._main) || !current(&defaults.small_fast) { return Err(InvalidCatalog("defaults model")); }
        // The verification id is sent verbatim (`MLe` hard-wires a dated id): an
        // exact id or alias of a non-retired model.
        if !index.get(&defaults.verify).is_some_and(|position| document.models[*position].status != Status::Retired) {
            return Err(InvalidCatalog("defaults.verify"));
        }
        for map in [&defaults.families, &defaults.latest_per_family] {
            if map.len() > 32 || map.iter().any(|(family, model)| !family_name(family) || !current(model)) {
                return Err(InvalidCatalog("defaults family map"));
            }
        }
        if !defaults.latest_per_family.contains_key(&defaults.best) { return Err(InvalidCatalog("defaults.best")); }
        let listed: Arc<[DiscoveredModel]> = document.models.iter()
            .filter(|model| model.status != Status::Retired)
            .map(|model| DiscoveredModel { id: model.id.clone(), display_name: Some(model.display_name.clone()), capabilities: Some(model.capabilities()) })
            .collect();
        Ok(Self {
            catalog_version: document.catalog_version,
            upstream: false,
            published: document.published,
            small_fast: document.defaults.small_fast,
            verify: document.defaults.verify,
            models: document.models,
            index,
            pricing_only,
            listed,
        })
    }

    /// Capability lookup: `-latest` and a trailing `-YYYYMMDD` resolve to the
    /// catalogued id or alias (retired models included, for history).
    pub fn model(&self, id: &str) -> Option<&ClaudeModel> {
        let id = id.strip_suffix("-latest").unwrap_or(id);
        let position = self.index.get(id).or_else(|| {
            let (base, date) = id.rsplit_once('-')?;
            (date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit())).then(|| self.index.get(base)).flatten()
        })?;
        self.models.get(*position)
    }

    /// Pricing lookup: exact ids and aliases only (no suffix stripping).
    pub fn price(&self, id: &str) -> Option<PriceFacts<'_>> {
        if let Some(model) = self.index.get(id).and_then(|position| self.models.get(*position)) {
            let pricing = model.pricing.as_ref()?;
            return Some(PriceFacts { rates: Some(pricing), long_context: pricing.long_context.as_ref() });
        }
        self.pricing_only.get(id).map(|long_context| PriceFacts { rates: None, long_context: long_context.as_ref() })
    }

    /// Every non-retired model, as the account model list.
    pub fn listed(&self) -> Arc<[DiscoveredModel]> { self.listed.clone() }

    /// Native small-fast helper model (`ub()`/`GL()`; titles).
    pub fn small_fast(&self) -> &str { &self.small_fast }

    /// Native API-key verification model id (`MLe()`), sent verbatim.
    pub fn verify(&self) -> &str { &self.verify }

    /// Upstream and embedded publication counters are separate namespaces.
    /// Once upstream is installed, only a newer upstream version replaces it.
    pub fn is_newer_than(&self, other: &Self) -> bool {
        (self.upstream, self.catalog_version) > (other.upstream, other.catalog_version)
    }
}

impl ClaudeModel {
    fn check(&self) -> Result<(), InvalidCatalog> {
        if !id(&self.id) || !text(&self.display_name, 128) || !family_name(&self.family) { return Err(InvalidCatalog("model identity")); }
        if self.aliases.len() > MAX_ALIASES || self.aliases.iter().any(|alias| !id(alias)) { return Err(InvalidCatalog("model aliases")); }
        let lifecycle = match self.status {
            Status::Active => self.retirement.is_none() && self.replacement.is_none(),
            Status::Deprecated | Status::Retired => self.retirement.as_deref().is_some_and(date),
        };
        if !lifecycle || self.replacement.as_deref().is_some_and(|replacement| !id(replacement)) { return Err(InvalidCatalog("model lifecycle")); }
        if !(1024..=10_000_000).contains(&self.context_window)
            || self.max_context_window.is_some_and(|maximum| maximum < self.context_window || maximum > 10_000_000)
            || !(1..=1_000_000).contains(&self.max_output_tokens)
            || !(1..=self.max_output_tokens).contains(&self.default_max_tokens)
        {
            return Err(InvalidCatalog("model limits"));
        }
        let thinking = &self.thinking;
        if !thinking.supported && (thinking.adaptive || thinking.budget_tokens || thinking.disabled || thinking.interleaved || thinking.display) {
            return Err(InvalidCatalog("thinking facts"));
        }
        if thinking.budget_tokens && self.max_output_tokens <= 1024 { return Err(InvalidCatalog("thinking budget")); }
        match &self.effort {
            None if thinking.adaptive => return Err(InvalidCatalog("adaptive model without effort levels")),
            Some(_) if !thinking.supported => return Err(InvalidCatalog("effort levels without thinking")),
            Some(effort) if effort.levels.is_empty()
                || !effort.levels.windows(2).all(|pair| pair[0] < pair[1])
                || effort.default.is_some_and(|level| !effort.levels.contains(&level)) => return Err(InvalidCatalog("effort levels")),
            _ => {}
        }
        if self.pricing.as_ref().is_some_and(|pricing| !pricing.valid()) { return Err(InvalidCatalog("model pricing")); }
        Ok(())
    }

    /// Whether the model accepts `output_config.effort` (native `hw()`).
    pub fn accepts_effort(&self) -> bool { self.effort.is_some() }

    /// `ModelCapabilities` for this model on a first-party Claude account.
    /// Adaptive models map efforts to native levels; other thinking models
    /// keep the budget ladder.
    pub fn capabilities(&self) -> ModelCapabilities {
        let reasoning = self.thinking.supported;
        let max_output = self.max_output_tokens;
        let adaptive = self.effort.as_ref().filter(|_| self.thinking.adaptive);
        let mut efforts = if reasoning { vec![Effort::None] } else { Vec::new() };
        let effort_mapping = reasoning.then(|| {
            let mut levels = BTreeMap::from([(Effort::None, EffortEncoding::Level(Effort::None))]);
            if let Some(effort) = adaptive {
                for level in &effort.levels {
                    efforts.push(level.effort());
                    levels.insert(level.effort(), EffortEncoding::Level(level.effort()));
                }
            } else if self.thinking.budget_tokens {
                // Exact translation ladder; native acceptance is the full range,
                // not only these curated effort budgets. Never clamp a user level.
                for (effort, budget) in [(Effort::Minimal, 1024), (Effort::Low, 2048), (Effort::Medium, 8192),
                    (Effort::High, 16384), (Effort::Xhigh, 32768), (Effort::Max, 32768)]
                {
                    if budget < max_output {
                        efforts.push(effort);
                        levels.insert(effort, EffortEncoding::Budget(budget));
                    }
                }
            }
            EffortMapping { levels, budget_range: self.thinking.budget_tokens.then_some((1024, max_output - 1)) }
        });
        let default_effort = adaptive.and_then(|effort| effort.default).map(Level::effort);
        ModelCapabilities {
            context_window: Some(self.context_window),
            max_output_tokens: Some(max_output),
            tools: true,
            strict_tools: Some(self.strict_tools),
            parallel_tools: true,
            reasoning,
            efforts,
            effort_mapping,
            controls: Some(ModelControls {
                max_tokens: true,
                temperature: self.sampling.temperature,
                top_p: self.sampling.top_p,
                stop: true,
                service_tier: false,
            }),
            image_in: self.inputs.image,
            file_in: self.inputs.file,
            structured_output: self.structured_outputs,
            prompt_cache: true,
            metadata: (default_effort.is_some() || self.max_context_window.is_some()).then(|| ModelMetadata {
                default_effort,
                max_context_window: self.max_context_window,
                ..Default::default()
            }),
            ..Default::default()
        }
    }
}

impl Pricing {
    fn valid(&self) -> bool {
        [self.input, self.output, self.cache_read, self.cache_write_5m, self.cache_write_1h, self.web_search].into_iter().all(rate)
            && self.long_context.as_ref().is_none_or(LongContext::valid)
    }
}
impl LongContext {
    fn valid(&self) -> bool {
        (1..=10_000_000).contains(&self.above_input_tokens)
            && [self.input, self.output, self.cache_read, self.cache_write_5m, self.cache_write_1h].into_iter().all(rate)
    }
}

/// A required JSON member whose value may be `null`.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}
// Embedded documents must still supply real rates; only upstream runtime-only
// records, constructed in Rust, can have unknown pricing.
fn required_price<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Pricing>, D::Error> {
    Pricing::deserialize(deserializer).map(Some)
}
fn rate(value: f64) -> bool { value.is_finite() && (0.0..=1000.0).contains(&value) }
fn text(value: &str, maximum: usize) -> bool { !value.is_empty() && value.len() <= maximum && !value.chars().any(char::is_control) }
fn family_name(value: &str) -> bool {
    (1..=32).contains(&value.len()) && value.as_bytes()[0].is_ascii_lowercase()
        && value.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}
/// `^claude-[a-z0-9]+(?:[-.][a-z0-9]+)*$`, at most 128 bytes.
fn id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("claude-") else { return false };
    value.len() <= MAX_ID && !rest.is_empty()
        && rest.split(['-', '.']).all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()))
}
/// `YYYY-MM-DD` with a plausible month and day.
fn date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-'
        || !bytes.iter().enumerate().all(|(at, byte)| at == 4 || at == 7 || byte.is_ascii_digit())
    {
        return false;
    }
    let number = |range: std::ops::Range<usize>| value[range].parse::<u32>().unwrap_or(0);
    (1..=12).contains(&number(5..7)) && (1..=31).contains(&number(8..10))
}

/// The catalog in effect for this process: the embedded floor until a newer
/// verified document is installed.
static CURRENT: LazyLock<ArcSwap<ClaudeCatalog>> = LazyLock::new(|| ArcSwap::from(embedded()));
static REVISION: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::channel(0).0);
static EMBEDDED_CATALOG: LazyLock<Arc<ClaudeCatalog>> = LazyLock::new(|| match ClaudeCatalog::parse(EMBEDDED.as_bytes()) {
    Ok(catalog) => Arc::new(catalog),
    // Unreachable for a release (a unit test parses EMBEDDED); never panic.
    Err(error) => {
        tracing::error!(%error, "embedded Claude model catalog rejected");
        Arc::new(ClaudeCatalog { catalog_version: 0, upstream: false, published: String::new(), small_fast: String::new(), verify: String::new(), models: Vec::new(),
            index: BTreeMap::new(), pricing_only: BTreeMap::new(), listed: Arc::from([]) })
    }
});

/// The embedded offline floor.
pub fn embedded() -> Arc<ClaudeCatalog> { EMBEDDED_CATALOG.clone() }

/// The catalog in effect.
pub fn current() -> Arc<ClaudeCatalog> { CURRENT.load_full() }

/// Installs a newer catalog, with upstream taking precedence over embedded facts.
/// Returns whether it was installed.
pub fn install(catalog: Arc<ClaudeCatalog>) -> bool {
    let mut installed = false;
    CURRENT.rcu(|current| {
        installed = catalog.is_newer_than(current);
        if installed { catalog.clone() } else { current.clone() }
    });
    if installed { REVISION.send_modify(|revision| *revision += 1); }
    installed
}

/// Wakes after each installed catalog (model list or facts may differ).
pub fn subscribe() -> watch::Receiver<u64> { REVISION.subscribe() }

#[cfg(test)]
#[path = "models_tests.rs"]
mod tests;
