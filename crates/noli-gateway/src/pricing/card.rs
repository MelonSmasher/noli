//! Price versions are insert-only. User overrides take precedence over feed versions.
use crate::{ledger::store::GatewayStore, provider::ProviderFamily, store::StoreError};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// USD per million tokens, except image and search rates (USD per call).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rates {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cache_read: Option<f64>,
    /// Provider default rate when cache-write TTL attribution is unavailable.
    pub cache_write: Option<f64>,
    pub cache_write_5m: Option<f64>,
    pub cache_write_1h: Option<f64>,
    pub reasoning: Option<f64>,
    pub image: Option<f64>,
    pub web_search: Option<f64>,
}
impl Rates {
    pub fn validate(&self) -> Result<(), StoreError> {
        if [
            self.input,
            self.output,
            self.cache_read,
            self.cache_write,
            self.cache_write_5m,
            self.cache_write_1h,
            self.reasoning,
            self.image,
            self.web_search,
        ]
        .into_iter()
        .flatten()
        .any(|v| !v.is_finite() || v < 0.0)
        {
            return Err(invalid("Rates must be finite and nonnegative."));
        }
        Ok(())
    }
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
    pub fn inherit(&self, base: &Self) -> Self {
        Self {
            input: self.input.or(base.input),
            output: self.output.or(base.output),
            cache_read: self.cache_read.or(base.cache_read),
            cache_write: self.cache_write.or(base.cache_write),
            cache_write_5m: self.cache_write_5m.or(base.cache_write_5m),
            cache_write_1h: self.cache_write_1h.or(base.cache_write_1h),
            reasoning: self.reasoning.or(base.reasoning),
            image: self.image.or(base.image),
            web_search: self.web_search.or(base.web_search),
        }
    }
}
/// Above this strict prompt threshold the entire request uses these rates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tier {
    pub above_prompt_tokens: u64,
    pub rates: Rates,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceSource {
    Feed,
    User,
}
impl PriceSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Feed => "feed",
            Self::User => "user",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriceCard {
    pub model: String,
    pub rates: Rates,
    pub tiers: Vec<Tier>,
    pub unsupported_above: Option<u64>,
    pub source: PriceSource,
}
impl PriceCard {
    pub fn validate(&self) -> Result<(), StoreError> {
        if self.model.is_empty() || self.model.len() > 512 {
            return Err(invalid("A model identifier is required."));
        }
        self.rates.validate()?;
        let mut prev = 0;
        for tier in &self.tiers {
            if tier.above_prompt_tokens <= prev {
                return Err(invalid(
                    "Context thresholds must be positive and increasing.",
                ));
            }
            tier.rates.validate()?;
            prev = tier.above_prompt_tokens;
        }
        Ok(())
    }
    /// Stable digest of a struct-ordered canonical JSON representation.
    pub fn id(&self) -> Result<String, StoreError> {
        self.validate()?;
        Ok(format!(
            "rc_{:x}",
            Sha256::digest(serde_json::to_vec(self).map_err(db)?)
        ))
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct PriceVersion {
    pub id: String,
    pub card: PriceCard,
    pub effective_from_ms: i64,
}
#[derive(Debug, Clone)]
pub struct Pricing {
    store: Arc<GatewayStore>,
}
impl Pricing {
    pub fn new(store: Arc<GatewayStore>) -> Self {
        Self { store }
    }
    pub fn set(
        &self,
        model: String,
        rates: Rates,
        effective_from_ms: i64,
        now_ms: i64,
    ) -> Result<PriceVersion, StoreError> {
        if effective_from_ms < now_ms {
            return Err(invalid("Prices cannot be backdated."));
        }
        let card = PriceCard {
            model,
            rates,
            tiers: vec![],
            unsupported_above: None,
            source: PriceSource::User,
        };
        card.validate()?;
        self.store.write_blocking(move |conn| {
            let tx = conn.transaction().map_err(db)?;
            let version = insert(&tx, card, effective_from_ms, now_ms)?;
            tx.commit().map_err(db)?;
            Ok(version)
        })
    }
    pub fn at(&self, model: &str, at_ms: i64) -> Result<Option<PriceVersion>, StoreError> {
        let model = model.to_owned();
        self.store
            .read_blocking(move |conn| at(conn, &model, at_ms))
    }
    /// Current and scheduled versions; history remains available through `at`.
    pub fn list(
        &self,
        model: Option<String>,
        now_ms: i64,
    ) -> Result<Vec<PriceVersion>, StoreError> {
        self.store.read_blocking(move |conn| {
            let mut stmt=conn.prepare("SELECT DISTINCT model_ref FROM price_versions WHERE (?1 IS NULL OR model_ref=?1) ORDER BY model_ref").map_err(db)?;
            let models=stmt.query_map([model],|r|r.get::<_,String>(0)).map_err(db)?.collect::<Result<Vec<_>,_>>().map_err(db)?;
            let mut out=Vec::new();
            for model in models {
                if let Some(version)=at(conn,&model,now_ms)? {out.push(version);}
                let mut future=conn.prepare("SELECT c.id,c.card_json,v.effective_from_ms FROM price_versions v JOIN price_cards c ON c.id=v.card_id WHERE v.model_ref=?1 AND v.source='user' AND v.effective_from_ms>?2 ORDER BY v.effective_from_ms").map_err(db)?;
                for row in future.query_map(params![model,now_ms],decode_row).map_err(db)? {out.push(decode_version(row.map_err(db)?)?);}
            }
            Ok(out)
        })
    }
}
pub(crate) fn at(
    conn: &Connection,
    model: &str,
    at_ms: i64,
) -> Result<Option<PriceVersion>, StoreError> {
    let row=conn.query_row("SELECT c.id,c.card_json,v.effective_from_ms FROM price_versions v JOIN price_cards c ON c.id=v.card_id WHERE v.model_ref=?1 AND v.effective_from_ms<=?2 ORDER BY (v.source='user') DESC,v.effective_from_ms DESC LIMIT 1",params![model,at_ms],decode_row).optional().map_err(db)?;
    row.map(decode_version).transpose()
}
fn decode_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(String, String, i64)> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
}
fn decode_version(
    (id, json, effective_from_ms): (String, String, i64),
) -> Result<PriceVersion, StoreError> {
    Ok(PriceVersion {
        id,
        card: serde_json::from_str(&json).map_err(db)?,
        effective_from_ms,
    })
}
pub(crate) fn insert(
    conn: &Connection,
    card: PriceCard,
    effective: i64,
    now: i64,
) -> Result<PriceVersion, StoreError> {
    let id = card.id()?;
    conn.execute(
        "INSERT OR IGNORE INTO price_cards(id,model_ref,card_json,source) VALUES (?1,?2,?3,?4)",
        params![
            id,
            card.model,
            serde_json::to_string(&card).map_err(db)?,
            card.source.as_str()
        ],
    )
    .map_err(db)?;
    conn.execute("INSERT INTO price_versions(model_ref,card_id,effective_from_ms,source,created_ms) VALUES (?1,?2,?3,?4,?5)",params![card.model,id,effective,card.source.as_str(),now]).map_err(db)?;
    Ok(PriceVersion {
        id,
        card,
        effective_from_ms: effective,
    })
}
/// Custom models have their own namespace: never inherit a vendor's feed price
/// merely because a local or hosted endpoint reuses that vendor's model id.
pub fn model_ref(provider: ProviderFamily, model: &str) -> String {
    // A native upstream ID is exact. `openai/gpt-5.5` is not the native
    // `gpt-5.5` merely because its spelling resembles our storage namespace.
    if matches!(provider, ProviderFamily::Anthropic | ProviderFamily::OpenAi) {
        let prefix = if provider == ProviderFamily::Anthropic { "anthropic" } else { "openai" };
        return format!("{prefix}/{model}");
    }
    let prefix = match provider {
        ProviderFamily::Anthropic => "anthropic",
        ProviderFamily::OpenAi => "openai",
        ProviderFamily::Gemini => "google",
        ProviderFamily::Xai => "xai",
        ProviderFamily::Kimi => "moonshotai",
        ProviderFamily::Meta => "meta",
        ProviderFamily::Devin => "devin",
        ProviderFamily::OpenCode => "opencode-zen",
        ProviderFamily::OpenCodeGo => "opencode-go",
        ProviderFamily::Cursor => "cursor",
        ProviderFamily::OpenAiCompatible => "openai-compatible",
    };
    if model.starts_with(&format!("{prefix}/")) {
        model.to_owned()
    } else {
        format!("{prefix}/{model}")
    }
}
pub(crate) fn db(e: impl std::fmt::Display) -> StoreError {
    StoreError::Database(e.to_string())
}
pub(crate) fn invalid(message: &str) -> StoreError {
    StoreError::Corrupt(message.into())
}
