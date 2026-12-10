//! Deterministic cold picking. Only the first candidate consumes a scheduling turn.
use crate::{ids::AccountId, policy::ScheduleMode};
use std::collections::BTreeMap;

#[derive(Debug)]
pub(super) struct Choice {
    pub index: usize,
    pub account: AccountId,
    pub group: String,
    pub order: u32,
    pub weight: f64,
    pub headroom: f64,
    pub subscription: bool,
    /// Earliest fresh future reset of a subscription allowance with headroom.
    pub expires_ms: Option<i64>,
    pub over_pace: bool,
    pub price: Option<f64>,
    pub ttft: f64,
}
#[derive(Default, Clone)]
pub(super) struct Scheduler {
    scores: BTreeMap<String, BTreeMap<AccountId, f64>>,
    turns: BTreeMap<String, AccountId>,
    calls: BTreeMap<String, u64>,
    exploration: BTreeMap<String, usize>,
    seed: u64,
}
impl Scheduler {
    pub fn seeded(seed: u64) -> Self {
        Self {
            seed,
            ..Self::default()
        }
    }
    /// Subscriptions always lead: the metered tier (API keys) only orders the
    /// failover after every ready subscription, and leads only when none is
    /// ready. Within a tier the mode decides.
    fn tier(mode: ScheduleMode, choice: &Choice) -> (bool, u32) {
        let within = match mode {
            ScheduleMode::SaveForLater | ScheduleMode::LowestCost => {
                u32::from(choice.subscription && choice.over_pace)
            }
            ScheduleMode::OneAtATime | ScheduleMode::YourOrder => choice.order,
            _ => 0,
        };
        (!choice.subscription, within)
    }
    pub fn choose(&mut self, mode: ScheduleMode, pool: &str, choices: &mut [Choice]) -> usize {
        choices.sort_by(|a, b| {
            Self::tier(mode, a)
                .cmp(&Self::tier(mode, b))
                .then_with(|| {
                    if mode == ScheduleMode::ExpiringSoonest {
                        // Option's natural order puts unknown first; invert only
                        // presence, not timestamps, so every future date remains valid.
                        a.expires_ms.is_none().cmp(&b.expires_ms.is_none())
                            .then_with(|| a.expires_ms.cmp(&b.expires_ms))
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| {
                    if mode == ScheduleMode::LowestCost && !a.subscription && !b.subscription {
                        a.price
                            .unwrap_or(f64::INFINITY)
                            .total_cmp(&b.price.unwrap_or(f64::INFINITY))
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| a.account.cmp(&b.account))
        });
        let first_tier = Self::tier(mode, &choices[0]);
        let eligible = choices
            .iter()
            .take_while(|choice| Self::tier(mode, choice) == first_tier
                && (mode != ScheduleMode::ExpiringSoonest || choice.expires_ms == choices[0].expires_ms))
            .count();
        let eligible = &choices[..eligible];
        let selected = match mode {
            ScheduleMode::TakeTurns => {
                // Provider+upstream identity survives aliases and account removals.
                let group = &eligible[0].group;
                let last = self.turns.get(group);
                let choice = eligible
                    .iter()
                    .find(|choice| last.is_none_or(|last| choice.account > *last))
                    .unwrap_or(&eligible[0]);
                self.turns.insert(group.clone(), choice.account.clone());
                choice.index
            }
            ScheduleMode::OneAtATime => eligible[0].index,
            ScheduleMode::LowestCost if !eligible[0].subscription => eligible[0].index,
            ScheduleMode::Fastest => {
                let count = self.calls.entry(pool.into()).or_insert(self.seed % 10);
                *count = count.wrapping_add(1);
                if (*count).is_multiple_of(10) {
                    let cursor = self
                        .exploration
                        .entry(pool.into())
                        .or_insert((self.seed as usize) % eligible.len());
                    let result = eligible[*cursor % eligible.len()].index;
                    *cursor = cursor.wrapping_add(1);
                    result
                } else {
                    eligible
                        .iter()
                        .min_by(|a, b| {
                            a.ttft
                                .total_cmp(&b.ttft)
                                .then_with(|| a.account.cmp(&b.account))
                        })
                        .map_or(eligible[0].index, |choice| choice.index)
                }
            }
            _ => {
                let scores = self.scores.entry(pool.into()).or_default();
                let mut total = 0.0;
                let mut best = f64::NEG_INFINITY;
                let mut selected = &eligible[0];
                for choice in eligible {
                    let weight = choice.weight
                        * if mode == ScheduleMode::YourOrder {
                            1.0
                        } else {
                            choice.headroom
                        };
                    total += weight;
                    let score = scores.entry(choice.account.clone()).or_default();
                    *score += weight;
                    if *score > best {
                        best = *score;
                        selected = choice;
                    }
                }
                if let Some(score) = scores.get_mut(&selected.account) {
                    *score -= total;
                }
                selected.index
            }
        };
        // Preserve tier order for failover; picking doesn't spend turns on untried candidates.
        if let Some(at) = choices.iter().position(|choice| choice.index == selected) {
            choices[..=at].rotate_right(1);
        }
        selected
    }
}

#[derive(Debug, Clone)]
pub(super) struct Latency {
    pub value: f64,
    pub observed_ms: i64,
}
impl Latency {
    pub fn decayed(&self, now_ms: i64, mean: f64) -> f64 {
        let age = now_ms.saturating_sub(self.observed_ms).max(0) as f64;
        mean + (self.value - mean) * (-age / 1_800_000.0).exp()
    }
    pub fn observe(&mut self, ttft_ms: u64, now_ms: i64, mean: f64) {
        self.value = 0.8 * self.decayed(now_ms, mean) + 0.2 * ttft_ms as f64;
        self.observed_ms = now_ms;
    }
}
