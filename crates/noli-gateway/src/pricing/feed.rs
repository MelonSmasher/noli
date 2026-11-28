//! Conditional, size-bounded catalog refresh with a durable last-good snapshot.
use super::{card::{self, PriceCard, PriceSource, Rates, Tier, db, invalid}, native};
use crate::{ledger::store::GatewayStore, provider::ProviderFamily, store::StoreError};
use futures::StreamExt;
use parking_lot::RwLock;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use std::{collections::BTreeMap, io::Read, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;
/// Canonical provider-specific costs, including native context tiers.
pub const DEFAULT_URL: &str = "https://models.dev/api.json";
pub const MAX_BYTES: usize = 64 * 1024 * 1024;
pub const REFRESH_MS: i64 = 86_400_000;
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeedStatus {
    pub updated_ms: Option<i64>,
    pub refreshing: bool,
    pub stale: bool,
    pub models: u32,
    pub message: Option<String>,
}
#[derive(Debug)]
pub struct Feed {
    store: Arc<GatewayStore>,
    client: reqwest::Client,
    url: String,
    status: RwLock<FeedStatus>,
    gate: tokio::sync::Mutex<()>,
    changed: tokio::sync::watch::Sender<FeedStatus>,
}
impl Feed {
    pub fn new(store: Arc<GatewayStore>, url: String, now_ms: i64) -> Result<Self, StoreError> {
        let source = url.clone();
        let snapshot = store.read_blocking(move |conn| {
            conn.query_row(
                "SELECT fetched_ms,body FROM pricing_feed WHERE singleton=1 AND url=?1",
                [source],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)),
            )
            .optional()
            .map_err(db)
        })?;
        let mut status = FeedStatus {
            stale: true,
            ..Default::default()
        };
        if let Some((at, body)) = snapshot {
            let cards = parse(&decode(body)?)?;
            status.updated_ms = Some(at);
            status.models = cards.len().try_into().map_err(db)?;
            status.stale = now_ms.saturating_sub(at) > REFRESH_MS;
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| invalid("Cannot initialize pricing feed client."))?;
        let changed = tokio::sync::watch::channel(status.clone()).0;
        Ok(Self {
            store,
            client,
            url,
            status: RwLock::new(status),
            gate: tokio::sync::Mutex::new(()),
            changed,
        })
    }
    pub fn status(&self, now_ms: i64) -> FeedStatus {
        let mut s = self.status.read().clone();
        s.stale |= s
            .updated_ms
            .is_none_or(|at| now_ms.saturating_sub(at) > REFRESH_MS);
        s
    }
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<FeedStatus> {
        self.changed.subscribe()
    }
    fn publish(&self, status: FeedStatus) {
        *self.status.write() = status.clone();
        self.changed.send_replace(status);
    }
    /// Durable last-good cards plus process-local failed-refresh freshness.
    /// Called only while publishing a catalog snapshot, never for a request.
    pub fn snapshot(&self, now_ms: i64) -> Result<FeedSnapshot, StoreError> {
        let mut snapshot = snapshot(&self.store, now_ms)?;
        if snapshot.source.as_deref() == Some(self.url.as_str()) {
            let status = self.status(now_ms);
            snapshot.fetched_ms = status.updated_ms;
            snapshot.stale = status.stale;
        } else {
            // Retain a previous feed during source migration, but do not claim
            // it was successfully fetched from the currently configured API.
            snapshot.stale = true;
        }
        Ok(snapshot)
    }
    pub async fn refresh(&self, now_ms: i64) -> FeedStatus {
        // Single flight across the fetch: a concurrent refresh waits for the
        // running one instead of downloading the feed twice or racing the
        // last-good save. Status, snapshots and pricing reads never take it.
        let _guard = self.gate.lock().await;
        let before = self.status.read().clone();
        let mut state = self.status(now_ms);
        let mut prices_changed = false;
        state.refreshing = true;
        self.publish(state.clone());
        match self.fetch(now_ms).await {
            Ok((at, models, changed)) => {
                prices_changed = changed;
                state.updated_ms = Some(at);
                state.models = models;
                state.stale = false;
                state.message = None;
            }
            Err(_) => {
                state.stale = true;
                state.message = Some(
                    "Prices could not be refreshed. Last saved prices remain available.".into(),
                );
            }
        }
        state.refreshing = false;
        let changed = prices_changed || before.updated_ms != state.updated_ms
            || before.stale != state.stale || before.models != state.models;
        self.publish(state.clone());
        if changed {
            self.store.bump_catalog_generation();
        }
        state
    }
    async fn fetch(&self, now_ms: i64) -> Result<(i64, u32, bool), StoreError> {
        let source = self.url.clone();
        let previous = self
            .store
            .read(move |conn| {
                conn.query_row(
                    "SELECT etag,body,fetched_ms FROM pricing_feed WHERE singleton=1 AND url=?1",
                    [source],
                    |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, i64>(2)?)),
                )
                .optional()
                .map_err(db)
            })
            .await?;
        let mut request = self
            .client
            .get(&self.url)
            .header("Accept", "application/zstd, application/json");
        if let Some((Some(etag), _, _)) = &previous {
            request = request.header("If-None-Match", etag);
        }
        let response = request
            .send()
            .await
            .map_err(|_| invalid("Pricing feed unavailable."))?;
        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            let Some((Some(_), body, fetched_ms)) = previous else {
                return Err(invalid("Unexpected catalog response."));
            };
            let models = parse(&decode(body)?)?.len().try_into().map_err(db)?;
            // Revalidation freshness is exact in memory. Persist at most once
            // per refresh interval, when the saved snapshot would become stale
            // after a restart; repeated manual 304 refreshes cause no writes.
            if now_ms.saturating_sub(fetched_ms) >= REFRESH_MS {
                self.store.write(move |conn| {
                    conn.execute(
                        "UPDATE pricing_feed SET fetched_ms=?1 WHERE singleton=1 AND fetched_ms<=?2",
                        params![now_ms, now_ms.saturating_sub(REFRESH_MS)],
                    ).map_err(db)?;
                    Ok(())
                }).await?;
            }
            return Ok((now_ms, models, false));
        }
        if response.status() != reqwest::StatusCode::OK
            || response
                .content_length()
                .is_some_and(|n| n > MAX_BYTES as u64)
        {
            return Err(invalid("Invalid catalog response."));
        }
        let etag = response
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .filter(|s| s.len() <= 1024)
            .map(str::to_owned);
        let mut stream = response.bytes_stream();
        let mut body = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| invalid("Pricing feed interrupted."))?;
            if chunk.len() > MAX_BYTES.saturating_sub(body.len()) {
                return Err(invalid("Catalog too large."));
            }
            body.extend_from_slice(&chunk);
        }
        let (body, cards) = tokio::task::spawn_blocking(move || {
            let body = decode(body)?;
            let cards = parse(&body)?;
            Ok::<_, StoreError>((body, cards))
        })
        .await
        .map_err(db)??;
        let models = cards.len().try_into().map_err(db)?;
        let url = self.url.clone();
        let prices_changed = self.store.write(move|conn|{
            let tx=conn.transaction().map_err(db)?;
            let mut changed = false;
            for card in cards {
                let id=card.id()?;
                let last:Option<String>=tx.query_row("SELECT card_id FROM price_versions WHERE model_ref=?1 AND source='feed' ORDER BY effective_from_ms DESC LIMIT 1",[&card.model],|r|r.get(0)).optional().map_err(db)?;
                if last.as_deref()!=Some(&id){card::insert(&tx,card,now_ms,now_ms)?;changed=true;}
            }
            tx.execute("INSERT INTO pricing_feed(singleton,url,etag,fetched_ms,body) VALUES (1,?1,?2,?3,?4) ON CONFLICT(singleton) DO UPDATE SET url=excluded.url,etag=excluded.etag,fetched_ms=excluded.fetched_ms,body=excluded.body",params![url,etag,now_ms,body]).map_err(db)?;
            pin_native_defaults(&tx, now_ms)?;
            tx.commit().map_err(db)?;Ok(changed)
        }).await?;
        Ok((now_ms, models, prices_changed))
    }
    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        loop {
            let now = now_ms();
            let s = self.status(now);
            let mut random = [0_u8; 2];
            let _ = getrandom::fill(&mut random);
            let jitter =
                i64::from(u16::from_le_bytes(random)) * REFRESH_MS / 65535 / 10 - REFRESH_MS / 20;
            let wait = if s.message.is_some() {
                900_000
            } else {
                s.updated_ms.map_or(0, |at| {
                    (at.saturating_add(REFRESH_MS + jitter).saturating_sub(now)).max(0)
                })
            };
            tokio::select! {biased; _=cancel.cancelled()=>return,_=tokio::time::sleep(Duration::from_millis(wait as u64))=>{}}
            tokio::select! {biased; _=cancel.cancelled()=>return,_=self.refresh(now_ms())=>{}}
        }
    }
}
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64)
}
pub fn decode(body: Vec<u8>) -> Result<Vec<u8>, StoreError> {
    if body.len() > MAX_BYTES {
        return Err(invalid("Catalog too large."));
    }
    if !body.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return Ok(body);
    }
    let mut decoder = zstd::stream::read::Decoder::new(body.as_slice()).map_err(db)?;
    decoder.window_log_max(26).map_err(db)?;
    let mut decoded = Vec::new();
    decoder
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut decoded)
        .map_err(db)?;
    if decoded.len() > MAX_BYTES {
        return Err(invalid("Decoded catalog too large."));
    }
    Ok(decoded)
}

/// Immutable pricing inputs captured with the provider catalog publication.
#[derive(Debug, Clone, Default)]
pub struct FeedSnapshot {
    pub source: Option<String>,
    pub fetched_ms: Option<i64>,
    pub stale: bool,
    pub(crate) cards: BTreeMap<String, PriceCard>,
}

pub(crate) fn snapshot(store: &GatewayStore, now_ms: i64) -> Result<FeedSnapshot, StoreError> {
    store.read_blocking(|conn| snapshot_connection(conn, now_ms))
}

fn snapshot_connection(conn: &rusqlite::Connection, now_ms: i64) -> Result<FeedSnapshot, StoreError> {
    let row = conn.query_row("SELECT url,fetched_ms,body FROM pricing_feed WHERE singleton=1", [], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Vec<u8>>(2)?))
    }).optional().map_err(db)?;
    let Some((source, fetched_ms, body)) = row else {
        return Ok(FeedSnapshot { stale: true, ..Default::default() });
    };
    Ok(FeedSnapshot {
        source: Some(source), fetched_ms: Some(fetched_ms),
        stale: now_ms.saturating_sub(fetched_ms) > REFRESH_MS,
        cards: parse(&decode(body)?)?.into_iter().map(|c| (c.model.clone(), c)).collect(),
    })
}

/// Pin normalized native/default prices when discovery or the feed changes,
/// never while reading the catalog or preparing a send. Startup repairs saved
/// snapshots from older parser versions before admitting requests.
pub(crate) fn pin_native_defaults(conn: &rusqlite::Connection, now_ms: i64) -> Result<(), StoreError> {
    let pricing = snapshot_connection(conn, now_ms)?;
    let mut query = conn.prepare("SELECT a.family,s.models_json FROM catalog_snapshots s JOIN accounts a ON a.id=s.account_id").map_err(db)?;
    let rows = query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))).map_err(db)?;
    let mut defaults = BTreeMap::new();
    for row in rows {
        let (family, models) = row.map_err(db)?;
        let family: ProviderFamily = serde_json::from_str(&family).map_err(db)?;
        if !native::native(family) { continue; }
        let models: Vec<crate::provider::DiscoveredModel> = serde_json::from_str(&models).map_err(db)?;
        for model in models {
            let id = card::model_ref(family, &model.id);
            defaults.entry(id.clone()).or_insert_with(|| pricing.cards.get(&id).cloned().unwrap_or_else(|| {
                native::bundled_card(family, &model.id).unwrap_or(PriceCard {
                    model: id, rates: Rates::default(), tiers: vec![], unsupported_above: Some(0), source: PriceSource::Feed,
                })
            }));
        }
    }
    for card in defaults.into_values() {
        let id = card.id()?;
        let last: Option<String> = conn.query_row("SELECT card_id FROM price_versions WHERE model_ref=?1 AND source='feed' ORDER BY effective_from_ms DESC LIMIT 1", [&card.model], |row| row.get(0)).optional().map_err(db)?;
        if last.as_deref() != Some(&id) { card::insert(conn, card, now_ms, now_ms)?; }
    }
    Ok(())
}
#[derive(Deserialize)]
struct Provider {
    #[serde(default)]
    models: BTreeMap<String, Model>,
}
#[derive(Deserialize)]
struct Model {
    cost: Option<FeedCost>,
}
#[derive(Deserialize)]
struct FeedCost {
    #[serde(flatten)]
    rates: Rates,
    #[serde(default)]
    tiers: Vec<FeedTier>,
    context_over_200k: Option<Rates>,
    #[serde(flatten)]
    unsupported: BTreeMap<String, serde_json::Value>,
}
#[derive(Deserialize)]
struct FeedTier {
    #[serde(flatten)]
    rates: Rates,
    tier: Threshold,
    #[serde(flatten)]
    unsupported: BTreeMap<String, serde_json::Value>,
}
#[derive(Deserialize)]
struct Threshold {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    size: u64,
}
pub fn parse(body: &[u8]) -> Result<Vec<PriceCard>, StoreError> {
    let providers: BTreeMap<String, Provider> = serde_json::from_slice(body).map_err(db)?;
    let mut out = Vec::new();
    for (provider, p) in providers {
        for (model, m) in p.models {
            let family = match provider.as_str() {
                "openai" => Some(ProviderFamily::OpenAi),
                "anthropic" => Some(ProviderFamily::Anthropic),
                _ => None,
            };
            let Some(c) = m.cost else {
                if family.is_some() {
                    // A present native model without costs is not a missing ID.
                    out.push(PriceCard {
                        model: format!("{provider}/{model}"), rates: Rates::default(),
                        tiers: vec![], unsupported_above: Some(0), source: PriceSource::Feed,
                    });
                }
                continue;
            };
            c.rates.validate()?;
            let mut card = PriceCard {
                model: format!("{provider}/{model}"), rates: c.rates,
                tiers: vec![], unsupported_above: None, source: PriceSource::Feed,
            };
            if card.rates.is_empty() || !c.unsupported.is_empty() {
                card.unsupported_above = Some(0);
            }
            let verified_threshold = family.and_then(|f| native::threshold(f, &model));
            if family == Some(ProviderFamily::Anthropic) {
                native::complete_anthropic_rates(&model, &mut card.rates);
            }
            for t in c.tiers {
                t.rates.validate()?;
                if t.tier.size == 0 {
                    return Err(invalid("Invalid catalog tier."));
                }
                let context = t.tier.kind.as_deref() == Some("context")
                    || (t.tier.kind.is_none() && verified_threshold == Some(t.tier.size));
                if context && t.unsupported.is_empty() {
                    let mut rates = t.rates;
                    if let Some(family) = family.filter(|_| verified_threshold == Some(t.tier.size)) {
                        // Inheritance alone would leave omitted cache buckets at
                        // short prices. Published native multipliers supply only
                        // the dimensions actually supported by the base card.
                        rates = rates.inherit(&native::premium_rates(family, &card.rates));
                    }
                    card.tiers.push(Tier { above_prompt_tokens: t.tier.size, rates });
                } else {
                    card.unsupported_above = Some(card.unsupported_above.map_or(t.tier.size, |n| n.min(t.tier.size)));
                }
            }
            if card.tiers.is_empty() && card.unsupported_above.is_none()
                && let Some(rates) = c.context_over_200k
            {
                // This legacy key loses non-200K boundaries. Exact native
                // evidence restores only documented identities; resellers stay
                // in their own namespace with the legacy feed threshold.
                let size = verified_threshold.unwrap_or(200_000);
                let rates = family.filter(|_| verified_threshold.is_some())
                    .map_or_else(|| rates.clone(), |f| rates.inherit(&native::premium_rates(f, &card.rates)));
                card.tiers.push(Tier { above_prompt_tokens: size, rates });
            }
            card.tiers.sort_by_key(|t| t.above_prompt_tokens);
            card.validate()?;
            out.push(card);
        }
    }
    if out.is_empty() {
        return Err(invalid("Catalog contains no priced models."));
    }
    Ok(out)
}
