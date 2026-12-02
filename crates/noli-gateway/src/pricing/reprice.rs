//! Correct missing feed dimensions without rewriting signed usage observations.
//! Historical unknown search counters remain unknown; known token/cache amounts
//! are retained as explicit lower bounds instead of dropping the entire price.
use rusqlite::{Connection, OptionalExtension, params};

use super::{PriceCard, PriceSource, PriceVersion, card::db, compute, native};
use crate::{provider::Channel, replica::usage::UsageRecord, store::StoreError};

fn corrected(card: &PriceCard) -> Option<PriceVersion> {
    let model = card.model.strip_prefix("anthropic/")?;
    let mut next = card.clone();
    if card.source == PriceSource::Feed {
        native::complete_anthropic_rates(model, &mut next.rates);
    }
    Some(PriceVersion { id: next.id().ok()?, card: next, effective_from_ms: 0 })
}

fn retain_card(conn: &Connection, version: &PriceVersion) -> Result<(), StoreError> {
    // Historical corrections append a card, not an effective-dated version.
    // Current dispatch versions are installed by pin_native_defaults separately.
    conn.execute("INSERT OR IGNORE INTO price_cards(id,model_ref,card_json,source) VALUES (?1,?2,?3,?4)",
        params![version.id, version.card.model, serde_json::to_string(&version.card).map_err(db)?, match version.card.source { PriceSource::Feed => "feed", PriceSource::User => "user" }]).map_err(db)?;
    Ok(())
}

fn fleet_price(conn: &Connection, origin: &str, attempt: &str, record: &UsageRecord, version: &PriceVersion) -> Result<bool, StoreError> {
    let Some(accounting) = record.accounting.as_ref() else { return Ok(false) };
    let price = compute::compute(Some(version), accounting, &Channel::ApiKey { workspace_id: None });
    let Some(cost) = price.cost_micros else { return Ok(false) };
    retain_card(conn, version)?;
    let changed = conn.execute("INSERT INTO fleet_attempt_prices(origin,attempt_id,cost_micros,price_card_id,cost_partial) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(origin,attempt_id) DO UPDATE SET cost_micros=excluded.cost_micros,price_card_id=excluded.price_card_id,cost_partial=excluded.cost_partial WHERE fleet_attempt_prices.cost_micros IS NOT excluded.cost_micros OR fleet_attempt_prices.price_card_id IS NOT excluded.price_card_id OR fleet_attempt_prices.cost_partial IS NOT excluded.cost_partial",
        params![origin, attempt, i64::try_from(cost).map_err(db)?, version.id, price.cost_partial]).map_err(db)?;
    Ok(changed != 0)
}

/// Derive missing prices for incoming observations without rewriting evidence.
/// Called in the incoming usage transaction; the signed record stays byte-stable.
/// Only the independently derived pricing view changes.
pub(crate) fn incoming(conn: &Connection, origin: &str, attempt: &str, record: &UsageRecord) -> Result<bool, StoreError> {
    if record.cost_micros.is_some() || record.provider != "anthropic" {
        return Ok(false);
    }
    let Some(id) = record.price_card_id.as_ref() else { return Ok(false) };
    let card: Option<String> = conn.query_row("SELECT card_json FROM price_cards WHERE id=?1", [id], |row| row.get(0)).optional().map_err(db)?;
    let Some(card) = card else { return Ok(false) };
    let card: PriceCard = serde_json::from_str(&card).map_err(db)?;
    let Some(version) = corrected(&card) else { return Ok(false) };
    fleet_price(conn, origin, attempt, record, &version)
}

/// Checkpoints summarize the derived valuation, not the unpriced amount.
/// The signed attempt itself is never altered.
pub(crate) fn checkpoint_record(conn: &Connection, record: &mut UsageRecord) -> Result<(), StoreError> {
    if record.cost_micros.is_some() || record.provider != "anthropic" { return Ok(()) }
    let Some(id) = record.price_card_id.as_ref() else { return Ok(()) };
    let card: Option<String> = conn.query_row("SELECT card_json FROM price_cards WHERE id=?1", [id], |row| row.get(0)).optional().map_err(db)?;
    let Some(card) = card else { return Ok(()) };
    let card: PriceCard = serde_json::from_str(&card).map_err(db)?;
    let Some(version) = corrected(&card) else { return Ok(()) };
    let Some(accounting) = record.accounting.as_ref() else { return Ok(()) };
    let price = compute::compute(Some(&version), accounting, &Channel::ApiKey { workspace_id: None });
    if let Some(cost) = price.cost_micros {
        retain_card(conn, &version)?;
        record.cost_micros = Some(cost);
        record.cost_partial = price.cost_partial;
        record.price_card_id = Some(version.id);
    }
    Ok(())
}
