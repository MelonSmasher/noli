//! AuthService reads the same machine-effective policy as the router and quota worker.
use noli_gateway::{
    auth::lifecycle::{AccountSettings, now_ms},
    ids::{AccountId, MachineId},
    ledger::store::GatewayStore,
    policy::{AccountRule, replicate, settings},
    provider::DiscoveredModel,
    replica::DesiredValue,
    store::StoreError,
};
use std::sync::Arc;

pub(super) struct StoredAccountSettings {
    pub store: Arc<GatewayStore>,
    pub replica: super::replica::ReplicaSlot,
    pub machine: MachineId,
}
impl AccountSettings for StoredAccountSettings {
    fn rule(&self, id: &AccountId) -> Result<AccountRule, StoreError> {
        Ok(self
            .store
            .policy()?
            .policy
            .accounts
            .get(id)
            .cloned()
            .unwrap_or_default())
    }
    fn put_rule(&self, id: &AccountId, rule: AccountRule) -> Result<(), StoreError> {
        let fields = settings::account_fields(id, &rule)?;
        let replica = self.replica.get().ok_or(StoreError::Closed)?;
        let profile = format!("machine:{}", self.machine.as_str());
        replica.policy_transaction(move |db,authority,signer| {
            let current=serde_json::to_value(settings::snapshot(db,&authority.local_author)?.policy).map_err(|_|StoreError::Closed)?;
            let changes=fields.into_iter().filter(|(field,value)|current.pointer(field)!=Some(value)).map(|(field,value)| {
                let desired=DesiredValue::Set(value);
                settings::validate_edit(&profile,&field,&desired)?;
                Ok((field,desired))
            }).collect::<Result<Vec<_>,StoreError>>()?;
            for (field,desired) in changes {
                if settings::local_edit(db, &profile, &field, &desired)? {
                    db.execute("INSERT INTO routing_machine_fields(profile,field,desired_json) VALUES (?1,?2,?3) ON CONFLICT(profile,field) DO UPDATE SET desired_json=excluded.desired_json",rusqlite::params![profile,field,serde_json::to_string(&desired).map_err(|_|StoreError::Closed)?]).map_err(|error|StoreError::Database(error.to_string()))?;
                } else {
                    replicate::append(db,authority,signer,profile.clone(),field,desired,now_ms()).map_err(|_|StoreError::Closed)?;
                }
            }
            settings::materialize(db,&authority.local_author,false)?;
            Ok(())
        })
    }
    fn model_count(&self, id: &AccountId) -> Result<u32, StoreError> {
        Ok(self.store.catalog_snapshot(id)?.map_or(0, |snapshot| {
            snapshot.models.len().min(u32::MAX as usize) as u32
        }))
    }
    fn quota(
        &self,
        id: &AccountId,
        now_ms: i64,
    ) -> Result<Vec<noli_gateway::quota::ObservedWindow>, StoreError> {
        noli_gateway::quota::QuotaReader::new(self.store.clone()).display_windows(id, now_ms)
    }
    fn credits(
        &self,
        id: &AccountId,
        now_ms: i64,
    ) -> Result<Vec<noli_gateway::quota::ObservedCredit>, StoreError> {
        noli_gateway::quota::QuotaReader::new(self.store.clone()).credits(id, now_ms)
    }
    fn rate_limit(
        &self,
        id: &AccountId,
        now_ms: i64,
    ) -> Result<Option<noli_gateway::quota::ObservedUnified>, StoreError> {
        noli_gateway::quota::QuotaReader::new(self.store.clone()).unified(id, now_ms)
    }
    fn put_models(&self, id: &AccountId, models: Vec<DiscoveredModel>) -> Result<(), StoreError> {
        self.store.save_catalog_snapshot(id, now_ms(), Some(models))
    }
}
