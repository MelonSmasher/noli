//! `gateway.serve` offers: which models a machine serves to granted peers.
//!
//! The domain grant is the authorization; this closed payload advertises each
//! served selector with the display and capability metadata a forwarding
//! machine needs to list and project it to its own clients. Offers never carry
//! accounts, credentials or endpoints.
use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::domains::{Authority, has_grant};
use super::{Domain, ReplicaError, Result};
use crate::canonical::{Effort, WireProtocol};
use crate::provider::{ModelCapabilities, ModelControls, ProviderFamily};
use crate::translate::effort::{EffortEncoding, EffortMapping};

/// The only key in the serve domain: each author's latest offer replaces the previous one.
pub const OFFER_KEY: &str = "offer";
const MAX_MODELS: usize = 4096;
const MAX_TEXT: usize = 256;
const MAX_LEVELS: usize = 16;

/// The models one machine serves, sorted by selector without duplicates.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServeOffer {
    pub models: Vec<ServedModel>,
}

/// One served selector with display and capability metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServedModel {
    pub selector: String,
    pub label: String,
    #[schemars(with = "String")]
    pub family: ProviderFamily,
    #[schemars(with = "String")]
    pub protocol: WireProtocol,
    pub capabilities: ServedCapabilities,
}

/// Closed mirror of [`ModelCapabilities`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServedCapabilities {
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u32>,
    pub tools: bool,
    #[serde(default)]
    pub strict_tools: Option<bool>,
    pub parallel_tools: bool,
    pub reasoning: bool,
    #[schemars(with = "Vec<String>")]
    pub efforts: Vec<Effort>,
    pub effort_mapping: Option<ServedEffortMapping>,
    pub controls: Option<ServedControls>,
    pub image_in: bool,
    pub file_in: bool,
    pub audio_in: bool,
    pub image_out: bool,
    pub structured_output: bool,
    pub prompt_cache: bool,
    #[serde(default)]
    pub metadata: Option<crate::provider::ModelMetadata>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServedEffortMapping {
    pub levels: Vec<ServedLevel>,
    pub budget_range: Option<[u32; 2]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServedLevel {
    #[schemars(with = "String")]
    pub effort: Effort,
    pub encoding: ServedEncoding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ServedEncoding {
    Level(#[schemars(with = "String")] Effort),
    Budget(u32),
    Disabled,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServedControls {
    pub max_tokens: bool,
    pub temperature: bool,
    pub top_p: bool,
    pub stop: bool,
    pub service_tier: bool,
}

impl From<&ModelCapabilities> for ServedCapabilities {
    fn from(caps: &ModelCapabilities) -> Self {
        Self {
            context_window: caps.context_window,
            max_output_tokens: caps.max_output_tokens,
            tools: caps.tools,
            strict_tools: caps.strict_tools,
            parallel_tools: caps.parallel_tools,
            reasoning: caps.reasoning,
            efforts: caps.efforts.clone(),
            effort_mapping: caps
                .effort_mapping
                .as_ref()
                .map(|mapping| ServedEffortMapping {
                    levels: mapping
                        .levels
                        .iter()
                        .map(|(effort, encoding)| ServedLevel {
                            effort: *effort,
                            encoding: match encoding {
                                EffortEncoding::Level(level) => ServedEncoding::Level(*level),
                                EffortEncoding::Budget(tokens) => ServedEncoding::Budget(*tokens),
                                EffortEncoding::Disabled => ServedEncoding::Disabled,
                            },
                        })
                        .collect(),
                    budget_range: mapping.budget_range.map(|(min, max)| [min, max]),
                }),
            controls: caps.controls.map(|c| ServedControls {
                max_tokens: c.max_tokens,
                temperature: c.temperature,
                top_p: c.top_p,
                stop: c.stop,
                service_tier: c.service_tier,
            }),
            image_in: caps.image_in,
            file_in: caps.file_in,
            audio_in: caps.audio_in,
            image_out: caps.image_out,
            structured_output: caps.structured_output,
            prompt_cache: caps.prompt_cache,
            metadata: caps.metadata.clone(),
        }
    }
}

impl From<&ServedCapabilities> for ModelCapabilities {
    fn from(caps: &ServedCapabilities) -> Self {
        Self {
            context_window: caps.context_window,
            max_output_tokens: caps.max_output_tokens,
            tools: caps.tools,
            strict_tools: caps.strict_tools,
            parallel_tools: caps.parallel_tools,
            reasoning: caps.reasoning,
            efforts: caps.efforts.clone(),
            effort_mapping: caps.effort_mapping.as_ref().map(|mapping| EffortMapping {
                levels: mapping
                    .levels
                    .iter()
                    .map(|level| {
                        (
                            level.effort,
                            match level.encoding {
                                ServedEncoding::Level(effort) => EffortEncoding::Level(effort),
                                ServedEncoding::Budget(tokens) => EffortEncoding::Budget(tokens),
                                ServedEncoding::Disabled => EffortEncoding::Disabled,
                            },
                        )
                    })
                    .collect(),
                budget_range: mapping.budget_range.map(|[min, max]| (min, max)),
            }),
            controls: caps.controls.map(|c| ModelControls {
                max_tokens: c.max_tokens,
                temperature: c.temperature,
                top_p: c.top_p,
                stop: c.stop,
                service_tier: c.service_tier,
            }),
            image_in: caps.image_in,
            file_in: caps.file_in,
            audio_in: caps.audio_in,
            image_out: caps.image_out,
            structured_output: caps.structured_output,
            prompt_cache: caps.prompt_cache,
            metadata: caps.metadata.clone(),
        }
    }
}

impl ServeOffer {
    pub fn validate(&self, key: &str) -> Result<()> {
        let text = |value: &str| {
            !value.is_empty() && value.len() <= MAX_TEXT && !value.chars().any(char::is_control)
        };
        let mut seen = BTreeSet::new();
        if key != OFFER_KEY
            || self.models.len() > MAX_MODELS
            || self.models.iter().any(|model| {
                !text(&model.selector)
                    || !text(&model.label)
                    || !seen.insert(model.selector.as_str())
                    || model.capabilities.efforts.len() > MAX_LEVELS
                    || model
                        .capabilities
                        .effort_mapping
                        .as_ref()
                        .is_some_and(|mapping| mapping.levels.len() > MAX_LEVELS)
                    || crate::catalog::resolve::validate_capabilities(&ModelCapabilities::from(&model.capabilities)).is_err()
            })
        {
            return Err(ReplicaError::Invalid);
        }
        Ok(())
    }
}

/// An applied offer from a member whose serve grant is currently live here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteOffer {
    /// Mesh transport identity used to dial the serving machine.
    pub transport: String,
    /// The serving machine's sync identity.
    pub author: String,
    pub offer: ServeOffer,
}

impl RemoteOffer {
    pub fn serves(&self, selector: &str) -> bool {
        self.offer
            .models
            .iter()
            .any(|model| model.selector == selector)
    }
}

/// Remote offers this machine may route to. A member whose serve grant is
/// revoked here is omitted: serving is a mutual fleet capability, and a
/// machine that stops serving a peer also stops sending it requests.
pub fn offers(db: &Connection, authority: &Authority) -> Result<Vec<RemoteOffer>> {
    let mut result = Vec::new();
    for member in authority.members.values() {
        if !has_grant(db, &member.transport, Domain::Serve)? {
            continue;
        }
        let payload: Option<String> = db
            .query_row(
                "SELECT o.payload_json FROM replica_ops o JOIN replica_applied a ON a.domain=o.domain AND a.author=o.author AND a.seq=o.seq
                 WHERE o.domain=?1 AND o.author=?2 AND o.group_id=?3 ORDER BY o.seq DESC LIMIT 1",
                params![Domain::Serve.as_str(), member.author, authority.group],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(payload) = payload {
            let offer: ServeOffer = serde_json::from_str(&payload)?;
            result.push(RemoteOffer {
                transport: member.transport.clone(),
                author: member.author.clone(),
                offer,
            });
        }
    }
    Ok(result)
}

/// The latest offer this machine published.
pub fn own(db: &Connection, authority: &Authority) -> Result<Option<ServeOffer>> {
    let payload: Option<String> = db
        .query_row(
            "SELECT payload_json FROM replica_ops WHERE domain=?1 AND author=?2 AND group_id=?3 ORDER BY seq DESC LIMIT 1",
            params![Domain::Serve.as_str(), authority.local_author, authority.group],
            |row| row.get(0),
        )
        .optional()?;
    payload
        .map(|payload| serde_json::from_str(&payload).map_err(ReplicaError::from))
        .transpose()
}
