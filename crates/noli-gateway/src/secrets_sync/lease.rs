//! Deterministic lease arbitration; reachability is local monotonic observation.
use super::{Result, SyncError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const TTL_MS: i64 = 15 * 60 * 1000;
pub const PULL_MS: i64 = 2 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Lease {
    pub account_id: String,
    pub holder: String,
    pub epoch: u64,
    pub granted_ms: i64,
    pub ttl_ms: i64,
}
impl Lease {
    pub fn initial(account_id: String, origin: String, now: i64) -> Self {
        Self {
            account_id,
            holder: origin,
            epoch: 1,
            granted_ms: now,
            ttl_ms: TTL_MS,
        }
    }
    pub fn validate(&self) -> Result<()> {
        if self.epoch == 0
            || self.epoch >= i64::MAX as u64
            || self.ttl_ms != TTL_MS
            || !crate::replica::ops::identifier(&self.holder)
            || !super::valid_account_id(&self.account_id)
        {
            return Err(SyncError::Invalid);
        }
        Ok(())
    }
    pub fn outranks(&self, other: &Self) -> bool {
        self.epoch > other.epoch
            || (self.epoch == other.epoch
                && (self.holder < other.holder
                    || (self.holder == other.holder && self.granted_ms > other.granted_ms)))
    }
}

#[derive(Debug, Default)]
pub struct LeaseBook {
    leases: BTreeMap<String, Lease>,
    // First failed attempt, reset only by an authenticated successful exchange.
    unreachable_since: BTreeMap<String, i64>,
}
impl LeaseBook {
    pub fn observe(&mut self, lease: Lease) -> Result<bool> {
        lease.validate()?;
        if self
            .leases
            .get(&lease.account_id)
            .is_some_and(|old| !lease.outranks(old))
        {
            return Ok(false);
        }
        self.leases.insert(lease.account_id.clone(), lease);
        Ok(true)
    }
    pub fn get(&self, account: &str) -> Option<&Lease> {
        self.leases.get(account)
    }
    pub fn reachable(&mut self, holder: &str) {
        self.unreachable_since.remove(holder);
    }
    pub fn unreachable(&mut self, holder: &str, now: i64) {
        self.unreachable_since.entry(holder.into()).or_insert(now);
    }
    pub fn takeover(
        &self,
        account: &str,
        local: &str,
        expires_ms: i64,
        now: i64,
        monotonic_ms: i64,
    ) -> Option<Lease> {
        let old = self.get(account)?;
        let since = *self.unreachable_since.get(&old.holder)?;
        if old.holder == local
            || monotonic_ms.saturating_sub(since) <= TTL_MS
            || expires_ms.saturating_sub(now) > PULL_MS
        {
            return None;
        }
        Some(Lease {
            holder: local.into(),
            epoch: old.epoch.checked_add(1)?,
            granted_ms: now,
            ..old.clone()
        })
    }
}
