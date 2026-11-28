//! Immutable effective-dated prices and usage valuation. The canonical models.dev
//! API retains durable last-good cards; catalog publication captures source and
//! freshness plus exact researched native defaults when a feed ID is missing.
//! Flat/unsupported evidence is never defaulted, resellers stay provider-isolated,
//! and corrected cards create new versions. An Anthropic observation whose feed
//! card lacked rates is valued from that card completed with the native rates,
//! without rewriting its signed evidence.
pub mod card;
pub mod compute;
pub mod feed;
pub(crate) mod native;
pub mod normalize;
pub(crate) mod reprice;

pub use card::{PriceCard, PriceSource, PriceVersion, Pricing, Rates, Tier};
