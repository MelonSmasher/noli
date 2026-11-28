//! Admin price changes append immutable versions; refresh uses the shared feed.
use super::GatewayService;
use crate::runtime::{Failure, Result};
use noli_gateway::{
    pricing::{PriceSource, PriceVersion, Pricing, Rates, feed::FeedStatus},
    store::StoreError,
};
use noli_ui_api::gateway::*;
fn failure(error: StoreError) -> Failure {
    match error {
        StoreError::Corrupt(message) => Failure::input("gateway.pricing_invalid", message),
        _ => Failure::unavailable("gateway.pricing_unavailable"),
    }
}
pub(super) async fn handle_list(
    service: &GatewayService,
    model: Option<String>,
) -> Result<Vec<PriceView>> {
    let pricing = Pricing::new(service.store().map_err(failure)?.clone());
    tokio::task::spawn_blocking(move || {
        pricing
            .list(model, crate::reactor::now_ms())
            .map(|rows| rows.into_iter().map(view).collect())
    })
    .await
    .map_err(|_| Failure::unavailable("gateway.pricing_unavailable"))?
    .map_err(failure)
}
pub(super) async fn handle_set(
    service: &GatewayService,
    model: String,
    rates: RatesInput,
    effective_from_ms: i64,
) -> Result<PriceView> {
    let pricing = Pricing::new(service.store().map_err(failure)?.clone());
    let now = crate::reactor::now_ms();
    let version = tokio::task::spawn_blocking(move || {
        pricing.set(
            model,
            Rates {
                input: rates.input,
                output: rates.output,
                cache_read: rates.cache_read,
                cache_write: rates.cache_write,
                cache_write_5m: rates.cache_write_5m,
                cache_write_1h: rates.cache_write_1h,
                reasoning: rates.reasoning,
                image: rates.image,
                web_search: rates.web_search,
            },
            effective_from_ms,
            now,
        )
    })
    .await
    .map_err(|_| Failure::unavailable("gateway.pricing_unavailable"))?
    .map_err(failure)?;
    service.publish(GatewayItem::Pricing(status(service.feed()?.status(now))));
    Ok(view(version))
}
pub(super) async fn handle_refresh(service: &GatewayService) -> Result<PricingStatus> {
    Ok(status(
        service.feed()?.refresh(crate::reactor::now_ms()).await,
    ))
}
pub(super) fn status(s: FeedStatus) -> PricingStatus {
    PricingStatus {
        updated_ms: s.updated_ms,
        refreshing: s.refreshing,
        stale: s.stale,
        models: s.models,
        message: s.message,
    }
}
fn view(v: PriceVersion) -> PriceView {
    let r = v.card.rates;
    PriceView {
        model: v.card.model.clone(),
        model_label: v.card.model,
        rates: RatesInput {
            input: r.input,
            output: r.output,
            cache_read: r.cache_read,
            cache_write: r.cache_write,
            cache_write_5m: r.cache_write_5m,
            cache_write_1h: r.cache_write_1h,
            reasoning: r.reasoning,
            image: r.image,
            web_search: r.web_search,
        },
        effective_from_ms: v.effective_from_ms,
        source_label: match v.card.source {
            PriceSource::Feed => "Catalog",
            PriceSource::User => "Your price",
        }
        .into(),
        overridden: v.card.source == PriceSource::User,
    }
}
