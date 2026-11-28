//! Counts are independent of config generations: shrinking a cap never loses live permits.
use super::{Busy, ConcurrencyPermit};
use crate::ids::AccountId;
use parking_lot::Mutex;
use std::{collections::BTreeMap, sync::Arc};

type Key = (AccountId, String);
#[derive(Debug, Default)]
struct Counts {
    accounts: BTreeMap<AccountId, u32>,
    models: BTreeMap<AccountId, BTreeMap<String, u32>>,
}
#[derive(Debug, Clone, Default)]
pub(super) struct Concurrency(Arc<Mutex<Counts>>);
#[derive(Debug)]
pub(super) struct Lease {
    counts: Arc<Mutex<Counts>>,
    key: Key,
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut counts = self.counts.lock();
        if let Some(count) = counts.accounts.get_mut(&self.key.0) {
            *count -= 1;
            if *count == 0 {
                counts.accounts.remove(&self.key.0);
            }
        }
        if let Some(models) = counts.models.get_mut(&self.key.0) {
            if let Some(count) = models.get_mut(&self.key.1) {
                *count -= 1;
                if *count == 0 {
                    models.remove(&self.key.1);
                }
            }
            if models.is_empty() {
                counts.models.remove(&self.key.0);
            }
        }
    }
}
impl Counts {
    fn available(
        &self,
        account: &AccountId,
        model: &str,
        account_limit: Option<u32>,
        model_limit: Option<u32>,
    ) -> bool {
        account_limit.is_none_or(|limit| self.accounts.get(account).copied().unwrap_or(0) < limit)
            && model_limit.is_none_or(|limit| {
                self.models
                    .get(account)
                    .and_then(|models| models.get(model))
                    .copied()
                    .unwrap_or(0)
                    < limit
            })
    }
}
impl Concurrency {
    pub fn available(
        &self,
        account: &AccountId,
        model: &str,
        account_limit: Option<u32>,
        model_limit: Option<u32>,
    ) -> bool {
        self.0
            .lock()
            .available(account, model, account_limit, model_limit)
    }
    pub fn admit(
        &self,
        account: &AccountId,
        model: &str,
        account_limit: Option<u32>,
        model_limit: Option<u32>,
    ) -> Result<ConcurrencyPermit, Busy> {
        let key = (account.clone(), model.to_owned());
        let mut counts = self.0.lock();
        if !counts.available(account, model, account_limit, model_limit) {
            return Err(Busy);
        }
        *counts.accounts.entry(account.clone()).or_default() += 1;
        *counts
            .models
            .entry(account.clone())
            .or_default()
            .entry(model.into())
            .or_default() += 1;
        Ok(ConcurrencyPermit {
            account: account.clone(),
            slot: None,
            quota_recheck: false,
            tracked: Some(Lease {
                counts: self.0.clone(),
                key,
            }),
        })
    }
}
