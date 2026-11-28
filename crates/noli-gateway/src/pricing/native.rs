//! Exact native identities. OpenAI rates were checked 2026-10-09 against
//! https://developers.openai.com/api/docs/pricing and /api/docs/models/<id>.
//! Anthropic facts come from the Claude model catalog (`claude-models.json`,
//! Claude Code's baked `C4r` rates), matched by exact id or alias.
//! No suffix stripping, family inheritance, synthetic Pro IDs or reseller canonical IDs.
use super::card::{PriceCard, PriceSource, Rates, Tier};
use crate::provider::ProviderFamily;

pub(crate) const OPENAI_SOURCE: &str = "https://developers.openai.com/api/docs/pricing";
pub(crate) const ANTHROPIC_SOURCE: &str =
    "https://platform.claude.com/docs/en/about-claude/pricing#long-context-pricing";

pub(crate) fn source(family: ProviderFamily) -> &'static str {
    match family {
        ProviderFamily::Anthropic => ANTHROPIC_SOURCE,
        ProviderFamily::OpenAi => OPENAI_SOURCE,
        _ => "unknown",
    }
}

pub(crate) fn native(family: ProviderFamily) -> bool {
    matches!(family, ProviderFamily::Anthropic | ProviderFamily::OpenAi)
}

/// Strict total-input threshold. Dated snapshots and aliases are individually documented.
pub(crate) fn threshold(family: ProviderFamily, id: &str) -> Option<u64> {
    match (family, id) {
        (ProviderFamily::Anthropic, id) => crate::provider::anthropic::models::current().price(id)?
            .long_context.map(|long| long.above_input_tokens),
        (ProviderFamily::OpenAi, "gpt-6-astra" | "gpt-6.1-sol" | "gpt-6-luna" | "gpt-6-sol"
            | "gpt-5.6-sol" | "gpt-5.6-terra" | "gpt-5.6-luna" | "gpt-5.6"
            | "gpt-5.5" | "gpt-5.5-2026-04-23" | "gpt-5.5-pro" | "gpt-5.5-pro-2026-04-23"
            | "gpt-5.4" | "gpt-5.4-2026-03-05" | "gpt-5.4-pro" | "gpt-5.4-pro-2026-03-05") => Some(272_000),
        _ => None,
    }
}

/// Published no-premium identities, not a promise that future pricing remains flat.
pub(crate) fn flat(family: ProviderFamily, id: &str) -> bool {
    match family {
        ProviderFamily::Anthropic => crate::provider::anthropic::models::current().price(id)
            .is_some_and(|facts| facts.long_context.is_none()),
        ProviderFamily::OpenAi => matches!(id,
            "gpt-5.4-mini" | "gpt-5.4-mini-2026-03-17" | "gpt-5.4-nano" | "gpt-5.4-nano-2026-03-17"
            | "gpt-5.2" | "gpt-5.2-2025-12-11" | "gpt-5.2-pro" | "gpt-5.2-pro-2025-12-11"
            | "gpt-5.1" | "gpt-5.1-2025-11-13" | "gpt-5" | "gpt-5-2025-08-07"
            | "gpt-5-mini" | "gpt-5-mini-2025-08-07" | "gpt-5-nano" | "gpt-5-nano-2025-08-07"
            | "gpt-5-pro" | "gpt-5-pro-2025-10-06" | "gpt-4.1" | "gpt-4.1-2025-04-14"
            | "gpt-4.1-mini" | "gpt-4.1-mini-2025-04-14" | "gpt-4.1-nano" | "gpt-4.1-nano-2025-04-14"
            | "gpt-4o" | "gpt-4o-2024-05-13" | "gpt-4o-2024-08-06" | "gpt-4o-2024-11-20"
            | "gpt-4o-mini" | "gpt-4o-mini-2024-07-18" | "o1" | "o1-2024-12-17"
            | "o1-pro" | "o1-pro-2025-03-19" | "o3" | "o3-2025-04-16" | "o3-pro" | "o3-pro-2025-06-10"
            | "o3-mini" | "o3-mini-2025-01-31" | "o4-mini" | "o4-mini-2025-04-16"
            | "gpt-5.3-codex" | "chat-latest" | "gpt-rosalind-research" | "gpt-5-search-api"
            | "gpt-4" | "gpt-4-0613" | "gpt-4-turbo" | "gpt-4-turbo-2024-04-09"
            | "gpt-3.5-turbo" | "gpt-3.5-turbo-0125"
            | "gpt-realtime-2.1" | "gpt-realtime-2.1-mini" | "gpt-realtime-2" | "gpt-realtime-1.5"
            | "gpt-realtime" | "gpt-realtime-2025-08-28" | "gpt-realtime-mini" | "gpt-realtime-mini-2025-12-15"
            | "gpt-audio-1.5" | "gpt-audio" | "gpt-audio-2025-08-28" | "gpt-audio-mini" | "gpt-audio-mini-2025-12-15"
            | "gpt-live-1" | "gpt-image-2.5-sunburst" | "gpt-image-2.5-sunburst-2026-09-08"
            | "gpt-image-2.5-flare" | "gpt-image-2.5-flare-2026-09-08" | "gpt-image-2" | "gpt-image-2-2026-04-21"
            | "gpt-image-1.5" | "gpt-image-1.5-2025-12-16" | "gpt-image-1" | "gpt-image-1-mini"
            | "chatgpt-image-latest" | "tts-1" | "tts-1-hd"),
        _ => false,
    }
}

/// Anthropic's current native API pricing: 5m writes 1.25× input, 1h writes
/// 2× input, and web search $10 per 1,000 successful searches. Fill only absent
/// feed dimensions for individually researched identities, never user overrides.
/// https://platform.claude.com/docs/en/about-claude/pricing#prompt-caching
/// https://platform.claude.com/docs/en/about-claude/pricing#web-search-tool
pub(crate) fn complete_anthropic_rates(id: &str, rates: &mut Rates) {
    if !flat(ProviderFamily::Anthropic, id) && threshold(ProviderFamily::Anthropic, id).is_none() {
        return;
    }
    rates.cache_write_5m = rates.cache_write_5m.or(rates.cache_write).or(rates.input.map(|input| input * 1.25));
    rates.cache_write_1h = rates.cache_write_1h.or(rates.input.map(|input| input * 2.0));
    rates.web_search = rates.web_search.or(Some(0.01));
}

/// Bundled Standard API rates; absence is unsupported, never zero.
pub(crate) fn bundled_card(family: ProviderFamily, id: &str) -> Option<PriceCard> {
    if family == ProviderFamily::Anthropic {
        let catalog = crate::provider::anthropic::models::current();
        let facts = catalog.price(id)?;
        let catalogued = facts.rates?;
        let mut rates = Rates {
            input: Some(catalogued.input), output: Some(catalogued.output), cache_read: Some(catalogued.cache_read),
            cache_write: Some(catalogued.cache_write_5m), cache_write_5m: Some(catalogued.cache_write_5m),
            cache_write_1h: Some(catalogued.cache_write_1h), web_search: Some(catalogued.web_search),
            ..Default::default()
        };
        complete_anthropic_rates(id, &mut rates);
        let tiers = facts.long_context.map(|long| Tier {
            above_prompt_tokens: long.above_input_tokens,
            rates: Rates {
                input: Some(long.input), output: Some(long.output), cache_read: Some(long.cache_read),
                cache_write: Some(long.cache_write_5m), cache_write_5m: Some(long.cache_write_5m),
                cache_write_1h: Some(long.cache_write_1h),
                ..Default::default()
            },
        }).into_iter().collect();
        return Some(PriceCard { model: super::card::model_ref(family, id), rates, tiers, unsupported_above: None, source: PriceSource::Feed });
    }
    let above_prompt_tokens = threshold(family, id)?;
    let rates = match (family, id) {
        (ProviderFamily::OpenAi, id) => {
            let (input, output, cache_read, cache_write) = match id {
                "gpt-6-astra" => (10.0, 50.0, Some(1.0), Some(12.5)),
                "gpt-6.1-sol" => (2.0, 10.0, Some(0.1), Some(2.5)),
                "gpt-6-sol" => (2.0, 10.0, Some(0.2), Some(2.5)),
                "gpt-6-luna" => (0.1, 0.5, Some(0.01), Some(0.125)),
                "gpt-5.6-sol" | "gpt-5.6" => (4.0, 20.0, Some(0.4), Some(5.0)),
                "gpt-5.6-terra" => (2.0, 12.0, Some(0.2), Some(2.5)),
                "gpt-5.6-luna" => (0.2, 1.2, Some(0.02), Some(0.25)),
                "gpt-5.5" | "gpt-5.5-2026-04-23" => (5.0, 30.0, Some(0.5), None),
                "gpt-5.4" | "gpt-5.4-2026-03-05" => (2.5, 15.0, Some(0.25), None),
                _ => (30.0, 180.0, None, None),
            };
            Rates { input: Some(input), output: Some(output), cache_read, cache_write, ..Default::default() }
        },
        _ => return None,
    };
    let long = premium_rates(family, &rates);
    Some(PriceCard {
        model: super::card::model_ref(family, id), rates,
        tiers: vec![Tier { above_prompt_tokens, rates: long }],
        unsupported_above: None, source: PriceSource::Feed,
    })
}

/// Only exact, researched native tier evidence permits correction of omitted rates.
pub(crate) fn premium_rates(family: ProviderFamily, rates: &Rates) -> Rates {
    let input_factor = if family == ProviderFamily::Anthropic { 5.0 } else { 2.0 };
    let output_factor = if family == ProviderFamily::Anthropic { 5.0 } else { 1.5 };
    Rates {
        input: rates.input.map(|v| v * input_factor),
        output: rates.output.map(|v| v * output_factor),
        cache_read: rates.cache_read.map(|v| v * input_factor),
        cache_write: rates.cache_write.map(|v| v * input_factor),
        cache_write_5m: rates.cache_write_5m.map(|v| v * input_factor),
        cache_write_1h: rates.cache_write_1h.map(|v| v * input_factor),
        ..Default::default()
    }
}
