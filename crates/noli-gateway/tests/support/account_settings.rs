//! Store-backed effective policy used by credential and loopback worker fixtures.
use std::{collections::BTreeMap, sync::Arc};

use ed25519_dalek::SigningKey;
use noli_gateway::{
    auth::lifecycle::AccountSettings,
    ids::AccountId,
    ledger::store::GatewayStore,
    policy::{AccountRule, replicate},
    provider::DiscoveredModel,
    quota::{ObservedWindow, QuotaReader},
    replica::{Authority, DesiredValue},
    store::StoreError,
};

pub struct Settings(pub Arc<GatewayStore>);
impl AccountSettings for Settings {
    fn rule(&self, id: &AccountId) -> Result<AccountRule, StoreError> {
        Ok(self.0.policy()?.policy.accounts.remove(id).unwrap_or_default())
    }
    fn put_rule(&self, id: &AccountId, rule: AccountRule) -> Result<(), StoreError> {
        let mut current = self.0.policy()?;
        current.policy.accounts.insert(id.clone(), rule);
        self.0.set_policy(current.revision, current.policy)?;
        Ok(())
    }
    fn model_count(&self, id: &AccountId) -> Result<u32, StoreError> {
        Ok(self.0.catalog_snapshot(id)?.map_or(0, |snapshot| snapshot.models.len() as u32))
    }
    fn quota(&self, id: &AccountId, at: i64) -> Result<Vec<ObservedWindow>, StoreError> {
        QuotaReader::new(self.0.clone()).display_windows(id, at)
    }
    fn put_models(&self, id: &AccountId, models: Vec<DiscoveredModel>) -> Result<(), StoreError> {
        self.0.save_catalog_snapshot(id, 0, Some(models))
    }
}

/// Real signed fleet/machine edits, materialized exactly as installed workers read them.
pub fn edit(store: &GatewayStore, profile: &str, id: &AccountId, desired: DesiredValue) {
    let signer = SigningKey::from_bytes(&[73; 32]);
    let authority = Authority {
        group: "background-fixture".into(),
        local_author: "worker".into(),
        local_key: signer.verifying_key(),
        members: BTreeMap::new(),
    };
    let profile = profile.to_owned();
    let field = format!("/accounts/{}/enabled", id.as_str());
    store.write_blocking(move |db| {
        replicate::append(db, &authority, &signer, profile, field, desired, 1)
            .map_err(|_| StoreError::Closed)?;
        Ok(())
    }).unwrap();
}
