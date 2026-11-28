//! Native context pricing is resolved once with each immutable catalog snapshot.
//! Dynamic flat and unsupported/absent pricing are deliberately different states.
use std::collections::BTreeMap;
use crate::{provider::ProviderFamily, pricing::{card::PriceCard, feed::FeedSnapshot, native}};
use super::resolve::Catalog;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ContextPricing {
    pub above_tokens: Option<u64>,
    pub source: String,
    pub fetched_ms: Option<i64>,
    pub stale: bool,
    /// feed, bundled, or unknown. Unsupported feed evidence never falls back.
    pub provenance: &'static str,
    /// tiered, flat, or unknown. Unknown does not mean no premium.
    pub pricing: &'static str,
}

pub fn boundary(family: ProviderFamily, upstream: &str) -> Option<(u64, &'static str)> {
    native::threshold(family, upstream).map(|tokens| (tokens, native::source(family)))
}

fn bundled(family: ProviderFamily, upstream: &str) -> ContextPricing {
    let above_tokens = native::threshold(family, upstream);
    let known = above_tokens.is_some() || native::flat(family, upstream);
    ContextPricing {
        above_tokens, source: native::source(family).into(),
        fetched_ms: None, stale: false,
        provenance: if known { "bundled" } else { "unknown" },
        pricing: if above_tokens.is_some() { "tiered" } else if known { "flat" } else { "unknown" },
    }
}

fn from_card(card: &PriceCard, feed: &FeedSnapshot) -> ContextPricing {
    let unknown = card.unsupported_above.is_some()
        || card.rates.input.is_none() || card.rates.output.is_none();
    let mut previous = card.rates.clone();
    let mut above_tokens = None;
    for tier in &card.tiers {
        let rates = tier.rates.inherit(&card.rates);
        // A same-price context tier is explicit flat evidence, not a premium.
        let increases = [
            (rates.input, previous.input), (rates.output, previous.output),
            (rates.cache_read, previous.cache_read), (rates.cache_write, previous.cache_write),
            (rates.cache_write_5m, previous.cache_write_5m), (rates.cache_write_1h, previous.cache_write_1h),
            (rates.reasoning, previous.reasoning), (rates.image, previous.image),
            (rates.web_search, previous.web_search),
        ].into_iter().any(|(new, old)| new.zip(old).is_some_and(|(new, old)| new > old));
        if increases && above_tokens.is_none() {
            above_tokens = Some(tier.above_prompt_tokens);
        }
        previous = rates;
    }
    ContextPricing {
        above_tokens: if unknown { None } else { above_tokens },
        source: feed.source.clone().unwrap_or_else(|| "unknown".into()),
        fetched_ms: feed.fetched_ms, stale: feed.stale,
        provenance: "feed", pricing: if unknown { "unknown" } else if above_tokens.is_some() { "tiered" } else { "flat" },
    }
}

impl Catalog {
    /// Captures provider+exact upstream prices; aliases only choose real candidates.
    pub(crate) fn capture_pricing(&mut self, feed: &FeedSnapshot) {
        let mut prices = BTreeMap::new();
        for candidate in self.models.values().chain(self.unavailable.values()).flatten() {
            if !native::native(candidate.family) {
                continue;
            }
            let by_id: &mut BTreeMap<String, ContextPricing> = prices.entry(candidate.family).or_default();
            by_id.entry(candidate.upstream_model.clone()).or_insert_with(|| {
                let id = crate::pricing::card::model_ref(candidate.family, &candidate.upstream_model);
                feed.cards.get(&id).map_or_else(
                    || bundled(candidate.family, &candidate.upstream_model),
                    |card| from_card(card, feed),
                )
            });
        }
        self.pricing = prices;
    }

    /// Earliest premium across transparently routed native accounts: any of
    /// them may serve a request. All pricing inputs are already captured.
    pub fn context_pricing(&self, model: &str) -> Option<ContextPricing> {
        let candidates = self.models.get(model).or_else(|| self.unavailable.get(model))?;
        let mut earliest: Option<ContextPricing> = None;
        let mut nonpremium: Option<ContextPricing> = None;
        for candidate in candidates {
            if !native::native(candidate.family) {
                continue;
            }
            let value = self.pricing.get(&candidate.family)
                .and_then(|by_id| by_id.get(&candidate.upstream_model)).cloned()
                .unwrap_or_else(|| bundled(candidate.family, &candidate.upstream_model));
            if let Some(tokens) = value.above_tokens {
                if earliest.as_ref().is_none_or(|current| Some(tokens) < current.above_tokens) {
                    earliest = Some(value);
                }
            } else if nonpremium.as_ref().is_none_or(|current| current.pricing == "flat" && value.pricing == "unknown") {
                nonpremium = Some(value);
            }
        }
        earliest.or(nonpremium)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_exact_verified_native_models_receive_boundaries() {
        assert_eq!(boundary(ProviderFamily::Anthropic, "claude-haiku-5-5").map(|v| v.0), Some(100_000));
        assert_eq!(boundary(ProviderFamily::OpenAi, "gpt-5.5-2026-04-23").map(|v| v.0), Some(272_000));
        assert!(boundary(ProviderFamily::OpenAi, "gpt-5.4-mini").is_none());
        assert_eq!(bundled(ProviderFamily::Anthropic, "claude-sonnet-5-5").pricing, "flat");
        for (family, id) in [
            (ProviderFamily::Anthropic, "claude-haiku-5-5-future"),
            (ProviderFamily::OpenAi, "gpt-5.6-cyber"),
            (ProviderFamily::OpenAi, "gpt-5.6-sol-pro"),
            (ProviderFamily::OpenAi, "gpt-5.5-2026-04-24"),
            (ProviderFamily::OpenAiCompatible, "gpt-6.1-sol"),
        ] {
            assert!(boundary(family, id).is_none());
            assert_eq!(bundled(family, id).pricing, "unknown");
        }
    }
}
