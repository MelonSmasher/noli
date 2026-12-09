//! Builds router/catalog generations from the same effective policy document.
use super::GatewayService;
use noli_gateway::{
    catalog::CatalogStore, ledger::store::GatewayStore, policy::project_router::RouterConfig,
    router::PolicyRouter, store::StoreError,
};
use parking_lot::Mutex;
use std::sync::Arc;

type Generation = Option<(u64, u64, bool)>;
fn compile(
    store: &GatewayStore,
    catalog_store: &CatalogStore,
    router: &PolicyRouter,
    published: &Mutex<Generation>,
    replica: Option<&super::replica::ReplicaService>,
) -> crate::runtime::Result<()> {
    let mut published = published.lock();
    let generation = (store.policy_revision(), store.catalog_generation());
    if published.is_some_and(|(policy, catalog, seeded)| (policy, catalog) == generation && (replica.is_none() || seeded)) {
        return Ok(());
    }
    let mut snapshot = store.policy().map_err(|_| super::auth::unavailable())?;
    let now = crate::reactor::now_ms();
    let mut catalog = catalog_store
        .snapshot_with_policy(&snapshot.policy, now)
        .map_err(|_| super::auth::unavailable())?;
    if snapshot.policy.roles.is_empty()
        && let Some(replica) = replica
        && let Some(model) = catalog.models().into_iter().find(|model| model.available
            && model.capabilities.metadata.as_ref().and_then(|metadata| metadata.visibility.as_deref()) != Some("shortcut"))
    {
        let seeded = replica
            .policy_transaction(move |db, authority, signer| {
                noli_gateway::policy::replicate::seed_default(
                    db,
                    authority,
                    signer,
                    noli_gateway::policy::ModelRef::new(model.id),
                    now,
                )
                .map_err(|_| StoreError::Closed)
            })
            .map_err(|_| super::auth::unavailable())?;
        if seeded {
            snapshot = store.policy().map_err(|_| super::auth::unavailable())?;
            catalog = catalog_store
                .snapshot_with_policy(&snapshot.policy, now)
                .map_err(|_| super::auth::unavailable())?;
        }
    }
    router.replace_config(RouterConfig::from_catalog(snapshot.policy, catalog, now));
    *published = Some((snapshot.revision, generation.1, replica.is_some()));
    Ok(())
}
impl GatewayService {
    /// Refreshes from committed catalog/account data. Call from spawn_blocking.
    pub fn router(&self) -> crate::runtime::Result<&Arc<PolicyRouter>> {
        let router = self.router.as_ref().ok_or_else(super::auth::unavailable)?;
        compile(
            self.store().map_err(|_| super::auth::unavailable())?,
            self.catalog()?,
            router,
            &self.routing_refresh,
            None,
        )?;
        Ok(router)
    }
    pub fn effective_policy(
        &self,
    ) -> Result<noli_gateway::ledger::store::PolicySnapshot, StoreError> {
        self.store()?.policy()
    }
}
pub(super) async fn refresh(service: &GatewayService) -> crate::runtime::Result<()> {
    let store = service
        .store()
        .map_err(|_| super::auth::unavailable())?
        .clone();
    let catalog = service.catalog()?.clone();
    let router = service
        .router
        .as_ref()
        .ok_or_else(super::auth::unavailable)?
        .clone();
    let published = service.routing_refresh.clone();
    let replica = service.replica.get().cloned();
    tokio::task::spawn_blocking(move || {
        compile(&store, &catalog, &router, &published, replica.as_deref())
    })
    .await
    .map_err(|_| super::auth::unavailable())?
}
pub(super) fn open(store: Arc<GatewayStore>) -> Result<Arc<PolicyRouter>, StoreError> {
    let policy = store.policy()?.policy;
    Ok(Arc::new(PolicyRouter::new(
        RouterConfig::compile(policy, []),
        Arc::new(noli_gateway::quota::QuotaReader::new(store.clone())),
        Arc::new(noli_gateway::pricing::card::Pricing::new(store.clone())),
        Arc::new(noli_gateway::router::cooldown::SqliteRoutingState(store)),
        Arc::new(noli_gateway::router::SystemClock),
        0,
    )?))
}

#[cfg(test)]
#[test]
#[allow(clippy::unwrap_used)]
fn unchanged_empty_roles_do_not_recompile_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let catalog = CatalogStore::new(store.clone());
    let router = open(store.clone()).unwrap();
    let settings = Arc::new(crate::native_settings::NativeSettingsStore::open(dir.path(), "routing-empty".into()).unwrap());
    let replica = super::replica::ReplicaService::new(store.clone(), settings, tokio_util::sync::CancellationToken::new(), std::sync::Weak::new());
    let published = Mutex::new(None);
    compile(&store, &catalog, &router, &published, None).unwrap();
    compile(&store, &catalog, &router, &published, Some(&replica)).unwrap();
    assert!(store.policy().unwrap().policy.roles.is_empty());
    let before = store.job_counts();
    for _ in 0..10 { compile(&store, &catalog, &router, &published, Some(&replica)).unwrap(); }
    assert_eq!(store.job_counts(), before);
    store.bump_catalog_generation();
    compile(&store, &catalog, &router, &published, Some(&replica)).unwrap();
    assert!(store.job_counts().1 > before.1, "changed catalog must still rebuild");
}
