//! A subscription's API-equivalent value is never an API charge.
use super::card::PriceVersion;
use super::normalize::{AccountingReport, Counter};
use crate::{
    ledger::{AttemptCost, CostKind},
    provider::Channel,
};

pub fn cost_kind(channel: &Channel) -> CostKind {
    match channel {
        Channel::Subscription | Channel::GeminiCli | Channel::Antigravity => {
            CostKind::SubscriptionEquiv
        }
        _ => CostKind::ApiEstimate,
    }
}
/// Price the observed counters without discarding incomplete evidence. The
/// report's completeness travels with this amount: Partial/Unknown amounts are
/// retained for conservative budget debits, never advertised as final charges.
pub fn compute(
    version: Option<&PriceVersion>,
    usage: &AccountingReport,
    channel: &Channel,
) -> AttemptCost {
    let cost_micros = version.and_then(|v| value(v, usage));
    AttemptCost {
        price_card_id: version.map(|v| v.id.clone()),
        cost_partial: cost_micros.is_some() && usage.web_search_calls.value().is_none(),
        cost_micros,
        kind: cost_kind(channel),
    }
}
fn priced(count: Counter, rate: Option<f64>, unit: f64) -> Option<f64> {
    let count = count.value()?;
    if count == 0 {
        Some(0.0)
    } else {
        Some(count as f64 * rate? * unit)
    }
}
fn value(version: &PriceVersion, u: &AccountingReport) -> Option<u64> {
    let prompt = u
        .input
        .value()?
        .checked_add(u.cache_read.value()?)?
        .checked_add(u.cache_write.value()?)?;
    if version
        .card
        .unsupported_above
        .is_some_and(|threshold| prompt > threshold)
    {
        return None;
    }
    let rates = version
        .card
        .tiers
        .iter()
        .rev()
        .find(|t| prompt > t.above_prompt_tokens)
        .map(|t| t.rates.inherit(&version.card.rates));
    let r = rates.as_ref().unwrap_or(&version.card.rates);
    let output = u.output.value()?;
    let output_cost = if let Some(reasoning_rate) = r.reasoning {
        let thinking = u.reasoning.value()?;
        priced(
            Counter::Reported(output.checked_sub(thinking)?),
            r.output,
            1.0,
        )? + priced(u.reasoning, Some(reasoning_rate), 1.0)?
    } else {
        priced(u.output, r.output, 1.0)?
    };
    let cache_write_cost =
        if u.cache_write_5m.value().is_some() && u.cache_write_1h.value().is_some() {
            priced(u.cache_write_5m, r.cache_write_5m, 1.0)?
                + priced(u.cache_write_1h, r.cache_write_1h, 1.0)?
        } else {
            priced(u.cache_write, r.cache_write, 1.0)?
        };
    let cost = priced(u.input, r.input, 1.0)?
        + output_cost
        + priced(u.cache_read, r.cache_read, 1.0)?
        + cache_write_cost
        + priced(u.images, r.image, 1_000_000.0)?
        + match u.web_search_calls.value() {
            Some(_) => priced(u.web_search_calls, r.web_search, 1_000_000.0)?,
            // Preserve the known token/cache amount, not a fabricated search zero.
            // compute marks the result partial; the counter stays Unknown.
            None => 0.0,
        };
    if !cost.is_finite() || cost < 0.0 || cost >= i64::MAX as f64 {
        return None;
    }
    Some(cost.round() as u64)
}
/// Ratio is meaningful only with a user-entered positive monthly plan price.
pub fn plan_value_ratio(
    equivalent_usd: f64,
    monthly_plan_usd: Option<f64>,
    period_ms: u64,
) -> Option<f64> {
    let monthly = monthly_plan_usd.filter(|v| v.is_finite() && *v > 0.0)?;
    if period_ms == 0 || !equivalent_usd.is_finite() || equivalent_usd < 0.0 {
        return None;
    }
    Some(equivalent_usd / (monthly * period_ms as f64 / (30.4375 * 86_400_000.0)))
}
