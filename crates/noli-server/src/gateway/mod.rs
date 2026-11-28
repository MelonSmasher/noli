//! In-process gateway ownership, private listener and current-state publication.
pub(crate) mod anthropic_trust;
mod accounting;
#[cfg(test)]
mod accounting_tests;
pub mod auth;
mod auth_store;
#[cfg(test)]
mod custom_endpoint_tests;
mod executor;
#[cfg(test)]
mod fleet;
pub mod internal;
pub mod listener;
pub mod omp_projection;
#[cfg(test)]
mod policy_tests;
pub mod replica;
pub(crate) mod project_metadata;
mod request_registry;
mod routing;
pub mod rpc;
mod rpc_accounts;
mod rpc_catalog;
mod rpc_compatible;
mod rpc_comparison;
mod rpc_fleet;
mod rpc_keys;
mod rpc_login;
mod rpc_policy;
mod rpc_pricing;
mod rpc_usage;
mod secrets_sync;
pub mod tokens;
mod telemetry;
pub mod vault;
#[cfg(all(test, unix))]
mod native_cli_qualification_tests;

use crate::secrets::SecretStore;
use internal::{ExecutorSlot, GatewayClient};
use listener::{GatewayListener, ListenerConfig};
use noli_gateway::exec::Executor;
use noli_gateway::ids::MachineId;
use noli_gateway::ledger::{Ledger, store::GatewayStore};
use noli_gateway::store::StoreError;
use noli_ui_api::gateway::GatewayItem;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokens::CallerTokens;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Coalescing identity: login progress is independent for each login.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum StateKey {
    Accounts,
    Login(String),
    Live,
    Policy,
    Pricing,
    Fleet,
}

/// Current values, retained separately so rapid updates in different domains
/// cannot overwrite each other while a stream is waiting for credit.
pub type GatewaySnapshot = BTreeMap<StateKey, GatewayItem>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lifecycle {
    Created,
    Running,
    Stopped,
}

/// Runtime-owned lifecycle and latest-state channel. Domain services own
/// persistence and provider logic; this container owns their cancellation.
#[derive(Debug)]
pub struct GatewayService {
    lifecycle: Mutex<Lifecycle>,
    changed: watch::Sender<GatewaySnapshot>,
    cancel: CancellationToken,
    persistence: Result<Persistence, StoreError>,
    replica: replica::ReplicaSlot,
    auth: std::sync::OnceLock<Arc<auth::AuthService>>,
    tokens: Arc<CallerTokens>,
    executor: ExecutorSlot,
    listener: Mutex<Option<GatewayListener>>,
    machine: std::sync::OnceLock<noli_gateway::ids::MachineId>,
    runtime: std::sync::OnceLock<std::sync::Weak<crate::runtime::Runtime>>,
    router: Option<Arc<noli_gateway::router::PolicyRouter>>,
    routing_refresh: Arc<Mutex<Option<(u64, u64, bool)>>>,
    /// This machine's publisher into the fleet project catalog.
    pub(crate) projects: Arc<project_metadata::ProjectCatalog>,
}

#[derive(Debug)]
struct Persistence {
    store: Arc<GatewayStore>,
    vault: Arc<vault::SecretStoreVault>,
    feed: Arc<noli_gateway::pricing::feed::Feed>,
    benchmarks: Arc<noli_gateway::benchmarks::Feed>,
    catalog: Arc<noli_gateway::catalog::CatalogStore>,
    claude_models: Arc<crate::claude_models::ClaudeModelsFeed>,
}

impl GatewayService {
    pub(crate) fn attach_runtime(&self, runtime: std::sync::Weak<crate::runtime::Runtime>) {
        let _ = self.runtime.set(runtime);
    }
    pub(crate) fn runtime(&self) -> Option<Arc<crate::runtime::Runtime>> {
        self.runtime.get().and_then(std::sync::Weak::upgrade)
    }
    /// Opens, migrates and recovers before the service can admit any work.
    pub fn open(data_dir: &Path, secrets: Arc<dyn SecretStore>) -> Result<Self, StoreError> {
        Self::open_with_pricing_feed(
            data_dir,
            secrets,
            noli_gateway::pricing::feed::DEFAULT_URL.into(),
        )
    }

    /// Alternate catalog endpoint for managed deployments and loopback qualification.
    pub fn open_with_pricing_feed(
        data_dir: &Path,
        secrets: Arc<dyn SecretStore>,
        feed_url: String,
    ) -> Result<Self, StoreError> {
        let store = Arc::new(GatewayStore::open(data_dir)?);
        store.recover(crate::reactor::now_ms())?;
        let feed = Arc::new(noli_gateway::pricing::feed::Feed::new(
            store.clone(),
            feed_url,
            crate::reactor::now_ms(),
        )?);
        let benchmarks = Arc::new(noli_gateway::benchmarks::Feed::from_env(data_dir)?);
        // The built-in Claude catalog: the persisted published copy, when newer
        // than the embedded floor, is in effect before any account is listed.
        let claude_models = Arc::new(crate::claude_models::ClaudeModelsFeed::open(
            data_dir, crate::claude_models::URL, crate::release_http::Releases::default(),
            crate::claude_models::publisher(store.clone()),
        ).map_err(StoreError::Database)?);
        let router = Some(routing::open(store.clone())?);
        let catalog = Arc::new(noli_gateway::catalog::CatalogStore::new(store.clone()));
        catalog.set_pricing_feed(feed.clone());
        Ok(Self {
            lifecycle: Mutex::new(Lifecycle::Created),
            changed: watch::channel(BTreeMap::new()).0,
            cancel: CancellationToken::new(),
            replica: Arc::new(std::sync::OnceLock::new()),
            auth: std::sync::OnceLock::new(),
            tokens: Arc::new(CallerTokens::default()),
            executor: ExecutorSlot::default(),
            listener: Mutex::new(None),
            machine: std::sync::OnceLock::new(),
            runtime: std::sync::OnceLock::new(),
            router,
            routing_refresh: Arc::new(Mutex::new(None)),
            projects: Arc::default(),
            persistence: Ok(Persistence {
                catalog,
                store,
                vault: Arc::new(vault::SecretStoreVault::new(secrets)),
                feed,
                benchmarks,
                claude_models,
            }),
        })
    }

    /// Preserves ordinary Noli operation if gateway storage cannot be opened.
    /// No fallback database is created and Gateway RPCs remain unavailable.
    pub fn unavailable(error: StoreError) -> Self {
        let tokens = Arc::new(CallerTokens::default());
        tokens.shutdown();
        Self {
            lifecycle: Mutex::new(Lifecycle::Created),
            changed: watch::channel(BTreeMap::new()).0,
            cancel: CancellationToken::new(),
            auth: std::sync::OnceLock::new(),
            machine: std::sync::OnceLock::new(),
            runtime: std::sync::OnceLock::new(),
            persistence: Err(error),
            replica: Arc::new(std::sync::OnceLock::new()),
            tokens,
            executor: ExecutorSlot::default(),
            listener: Mutex::new(None),
            router: None,
            routing_refresh: Arc::new(Mutex::new(None)),
            projects: Arc::default(),
        }
    }

    pub fn available(&self) -> bool {
        self.persistence.is_ok()
    }

    pub fn store(&self) -> Result<&Arc<GatewayStore>, StoreError> {
        self.persistence
            .as_ref()
            .map(|p| &p.store)
            .map_err(Clone::clone)
    }

    pub fn vault(&self) -> Result<&Arc<vault::SecretStoreVault>, StoreError> {
        self.persistence
            .as_ref()
            .map(|p| &p.vault)
            .map_err(Clone::clone)
    }

    pub fn catalog(&self) -> crate::runtime::Result<&Arc<noli_gateway::catalog::CatalogStore>> {
        self.persistence
            .as_ref()
            .map(|p| &p.catalog)
            .map_err(|_| auth::unavailable())
    }

    /// Provider composition uses one adapter instance for login and discovery.
    pub fn register_adapter(
        &self,
        adapter: Arc<dyn noli_gateway::provider::ProviderAdapter>,
    ) -> crate::runtime::Result<()> {
        let auth = self.auth()?;
        self.catalog()?.register(adapter.clone()).map_err(|_| {
            crate::runtime::Failure::conflict(
                "gateway.provider_registered",
                "This provider is already connected.",
            )
        })?;
        auth.register_adapter(adapter);
        Ok(())
    }

    /// Attaches credential services using this machine's existing sync identity.
    /// Failure leaves ordinary Noli operation intact and auth RPCs unavailable.
    pub fn initialize_auth(
        &self,
        origin: noli_gateway::ids::MachineId,
    ) -> crate::runtime::Result<()> {
        // Independent gateway owners also initialize on their blocking startup
        // executor. Repeated initialization must not reread a live trust file.
        let transport = if self.auth.get().is_some() { Default::default() } else { anthropic_trust::from_env()? };
        let data = self.store().map_err(|_| auth::unavailable())?.path().parent().and_then(Path::parent).ok_or_else(auth::unavailable)?;
        self.initialize_auth_with_clients(origin, transport, Arc::new(crate::provider_cli_updates::ProviderClis::new(data)))
    }

    pub(crate) fn initialize_auth_with_clients(
        &self,
        origin: noli_gateway::ids::MachineId,
        transport: noli_gateway::provider::anthropic::transport::ClientOptions,
        clients: Arc<crate::provider_cli_updates::ProviderClis>,
    ) -> crate::runtime::Result<()> {
        if let Some(machine) = self.machine.get() {
            if machine != &origin {
                return Err(auth::unavailable());
            }
        } else {
            self.machine
                .set(origin.clone())
                .map_err(|_| auth::unavailable())?;
        }
        if self.auth.get().is_some() {
            return Ok(());
        }
        let store = self.store().map_err(|_| auth::unavailable())?.clone();
        let vault = self.vault().map_err(|_| auth::unavailable())?.clone();
        let native = Arc::new(noli_gateway::provider::native_cli::NativeClientHost::new(
            store.path().parent().ok_or_else(auth::unavailable)?.join("native-clients"), clients, vault.clone(),
        ));
        let changed = self.changed.clone();
        let cancel = self.cancel.clone();
        let publish = Arc::new(move |item: GatewayItem| {
            if cancel.is_cancelled() {
                return;
            }
            let key = match &item {
                GatewayItem::Login(login) => StateKey::Login(login.login_id.clone()),
                GatewayItem::Accounts(_) => StateKey::Accounts,
                _ => return,
            };
            changed.send_modify(|snapshot| {
                snapshot.insert(key, item);
            });
        });
        let changed = self.changed.clone();
        let forget = Arc::new(move |id: &str| {
            changed.send_if_modified(|snapshot| {
                snapshot.remove(&StateKey::Login(id.into())).is_some()
            });
        });
        let service = Arc::new(auth::AuthService::new(
            store.clone(),
            vault,
            Arc::new(auth_store::StoredAccountSettings {
                store,
                replica: self.replica.clone(),
                machine: origin.clone(),
            }),
            origin,
            publish,
            forget,
            self.cancellation(),
            transport,
            native,
        )?);
        let vertex = Arc::new(
            noli_gateway::provider::gemini::vertex::VertexAccess::new(self.cancellation())
                .map_err(|_| auth::unavailable())?,
        );
        service.accounts.access.set_service_account_access(vertex);
        service.register_adapter(Arc::new(
            noli_gateway::provider::gemini::GeminiAdapter::new(service.accounts.vault.clone())
                .map_err(|_| auth::unavailable())?
                .with_replay_store(self.store().map_err(|_| auth::unavailable())?.clone()),
        ));
        let compatible_config = self
            .store()
            .map_err(|_| auth::unavailable())?
            .path()
            .with_file_name("compatible-models.json");
        match noli_platform::fs::open(compatible_config) {
            Ok(file) => {
                use std::io::Read;
                let mut bytes = Vec::new();
                file.take(1024 * 1024 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| auth::unavailable())?;
                if bytes.len() > 1024 * 1024 {
                    return Err(auth::unavailable());
                }
                let adapter =
                    noli_gateway::provider::openai_compat::OpenAiCompatibleAdapter::from_config(
                        &bytes,
                    )
                    .map_err(|_| auth::unavailable())?
                    .with_replay_store(self.store().map_err(|_| auth::unavailable())?.clone());
                service.register_adapter(Arc::new(adapter));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(auth::unavailable()),
        }
        service.register_catalog_adapters(self.catalog()?)?;
        self.auth.set(service).map_err(|_| auth::unavailable())?;
        Ok(())
    }

    pub fn auth(&self) -> crate::runtime::Result<&Arc<auth::AuthService>> {
        self.auth.get().ok_or_else(auth::unavailable)
    }

    pub fn machine(&self) -> crate::runtime::Result<&noli_gateway::ids::MachineId> {
        self.machine.get().ok_or_else(auth::unavailable)
    }

    pub fn usage(&self) -> crate::runtime::Result<noli_gateway::ledger::aggregate::UsageReader> {
        Ok(usage_reader(
            self.store().map_err(|_| auth::unavailable())?.clone(),
            self.machine()?.clone(),
        ))
    }

    pub fn feed(&self) -> crate::runtime::Result<&Arc<noli_gateway::pricing::feed::Feed>> {
        self.persistence
            .as_ref()
            .map(|p| &p.feed)
            .map_err(|_| auth::unavailable())
    }

    pub(crate) fn benchmarks(&self) -> crate::runtime::Result<&Arc<noli_gateway::benchmarks::Feed>> {
        self.persistence.as_ref().map(|p| &p.benchmarks).map_err(|_| auth::unavailable())
    }

    /// Starts this runtime's gateway once. A shut-down service cannot restart.
    pub fn start(&self) {
        if !self.available() {
            return;
        }
        let mut state = self.lifecycle.lock();
        if *state == Lifecycle::Created {
            *state = Lifecycle::Running;
            if let Ok(feed) = self.benchmarks() {
                let feed = feed.clone();
                let cancel = self.cancellation();
                tokio::spawn(async move { feed.run(cancel).await; });
            }
            if let Ok(persistence) = self.persistence.as_ref() {
                let feed = persistence.claude_models.clone();
                let cancel = self.cancellation();
                tokio::spawn(async move { feed.run(cancel).await; });
            }
            if executor::install(self).is_err() {
                tracing::error!("Gateway executor unavailable; inference remains disabled");
            }
            if let Some(auth) = self.auth.get() {
                self.start_accounting(auth);
                if let Ok(catalog) = self.catalog() {
                    let worker = noli_gateway::catalog::DiscoveryWorker::new(
                        catalog.clone(),
                        auth.accounts.access.clone(),
                    );
                    let cancel = self.cancellation();
                    tokio::spawn(async move {
                        worker.run(cancel).await;
                    });
                }
            }
            match GatewayListener::start(
                ListenerConfig::default(),
                self.tokens.clone(),
                self.executor.clone(),
                self.cancel.child_token(),
            ) {
                Ok(listener) => *self.listener.lock() = Some(listener),
                Err(error) => tracing::error!(%error, "gateway listener unavailable"),
            }
        }
    }

    /// Cancels gateway work and wakes all subscribers during runtime shutdown.
    pub fn shutdown(&self) {
        let mut state = self.lifecycle.lock();
        *state = Lifecycle::Stopped;
        self.cancel.cancel();
        self.tokens.shutdown();
        self.executor.clear();
        self.listener.lock().take();
    }

    /// A child token for domain workers, linked to runtime shutdown.
    pub fn cancellation(&self) -> CancellationToken {
        self.cancel.child_token()
    }

    /// Private bridge capability issuer; never exposed through UI RPC.
    pub fn tokens(&self) -> &Arc<CallerTokens> {
        &self.tokens
    }


    /// Attach the real executor once its routing/accounting dependencies exist.
    pub fn install_executor(&self, executor: Arc<dyn Executor>) {
        let state = self.lifecycle.lock();
        if *state != Lifecycle::Stopped && self.available() {
            self.executor.install(executor);
        }
    }

    fn start_accounting(&self, auth: &Arc<auth::AuthService>) {
        if let (Ok(persistence), Some(machine)) = (&self.persistence, self.machine.get()) {
            accounting::start(
                persistence.store.clone(),
                machine.clone(),
                persistence.feed.clone(),
                auth.clone(),
                self.replica.clone(),
                self.router.clone(),
                self.changed.clone(),
                self.projects.subscribe_metadata(),
                self.cancellation(),
            );
        }
    }


    /// Private endpoint for the managed provider projection only.
    pub fn listener_addr(&self) -> Option<std::net::SocketAddr> {
        self.listener.lock().as_ref().map(GatewayListener::addr)
    }

    pub fn client(&self, machine: MachineId) -> GatewayClient {
        GatewayClient::new(
            machine,
            self.tokens.clone(),
            self.executor.clone(),
            self.cancel.child_token(),
            Duration::from_secs(300),
        )
    }

    /// Subscribe before reading the snapshot to avoid a read/subscribe race.
    pub fn subscribe(&self) -> watch::Receiver<GatewaySnapshot> {
        self.changed.subscribe()
    }

    #[cfg(test)]
    pub(crate) fn start_publications_for_test(&self) {
        *self.lifecycle.lock() = Lifecycle::Running;
    }

    /// Publishes a current domain value only while the runtime is running.
    /// Producers must remove completed login state after its retention period.
    pub fn publish(&self, item: GatewayItem) -> bool {
        let state = self.lifecycle.lock();
        if *state != Lifecycle::Running {
            return false;
        }
        let key = match &item {
            GatewayItem::Accounts(_) => StateKey::Accounts,
            GatewayItem::Login(login) => StateKey::Login(login.login_id.clone()),
            GatewayItem::Live(_) => StateKey::Live,
            GatewayItem::Policy(_) => StateKey::Policy,
            GatewayItem::Pricing(_) => StateKey::Pricing,
            GatewayItem::Fleet(_) => StateKey::Fleet,
        };
        self.changed.send_modify(|snapshot| {
            snapshot.insert(key, item);
        });
        true
    }

    /// Removes a retained login after the sign-in owner has finished retention.
    pub fn forget_login(&self, login_id: &str) {
        self.changed.send_if_modified(|snapshot| {
            snapshot.remove(&StateKey::Login(login_id.into())).is_some()
        });
    }
}

impl Drop for GatewayService {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.tokens.shutdown();
    }
}

/// Local ledger plus replicated fleet usage, as every usage view reads it.
pub(crate) fn usage_reader(
    store: Arc<GatewayStore>,
    machine: MachineId,
) -> noli_gateway::ledger::aggregate::UsageReader {
    let local = machine.to_string();
    noli_gateway::ledger::aggregate::UsageReader::new(store, machine).with_source(Arc::new(
        noli_gateway::replica::usage::FleetUsageSource::new(local),
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use noli_ui_api::gateway::{LiveUsage, PricingStatus};

    #[tokio::test]
    async fn gateway_lifecycle_retains_each_domain_and_cancels_workers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let service = GatewayService::open(
            dir.path(),
            Arc::new(crate::secrets::FileStore::new(
                dir.path().join("secrets.json"),
            )),
        )
        .expect("gateway");
        let child = service.cancellation();
        let mut updates = service.subscribe();
        assert!(!service.publish(GatewayItem::Accounts(vec![])));
        service.start();
        service.start();
        assert!(service.publish(GatewayItem::Accounts(vec![])));
        assert!(service.publish(GatewayItem::Live(LiveUsage {
            threads: vec![],
            updated_ms: 42
        })));
        assert!(service.publish(GatewayItem::Pricing(PricingStatus {
            updated_ms: None,
            refreshing: true,
            stale: true,
            models: 0,
            message: None
        })));
        assert_eq!(updates.borrow_and_update().len(), 3);
        service.shutdown();
        assert!(child.is_cancelled());
        service.start();
        assert!(!service.publish(GatewayItem::Accounts(vec![])));
    }

    #[test]
    fn opening_gateway_service_recovers_unfinished_requests_before_admission() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(crate::secrets::FileStore::new(
            dir.path().join("secrets.json"),
        ));
        let service = GatewayService::open(dir.path(), secrets.clone()).expect("gateway");
        service.store().expect("store").write_blocking(|conn| {
            conn.execute("INSERT INTO requests (id, origin_machine, caller_kind, client_protocol, requested_model, status, created_ms) VALUES ('in-flight', 'local', ?1, 'open_ai_chat', 'model', 'open', 1)", [serde_json::json!({"background":{"component":"thread_title","task_id":"title"}}).to_string()]).map_err(|e| StoreError::Database(e.to_string()))?;
            Ok(())
        }).expect("in-flight request");
        drop(service);
        let service = GatewayService::open(dir.path(), secrets).expect("reopened");
        let status = service
            .store()
            .expect("store")
            .write_blocking(|conn| {
                conn.query_row(
                    "SELECT status FROM requests WHERE id = 'in-flight'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .map_err(|e| StoreError::Database(e.to_string()))
            })
            .expect("recovered status");
        assert_eq!(status, "interrupted");
        assert!(service.available());
    }

    #[tokio::test]
    async fn gateway_initializes_explicit_compatible_profiles_and_rejects_invalid_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Arc::new(crate::secrets::FileStore::new(
            dir.path().join("secrets.json"),
        ));
        let service = GatewayService::open(dir.path(), secrets.clone()).expect("gateway");
        let path = service
            .store()
            .expect("store")
            .path()
            .with_file_name("compatible-models.json");
        let caps = noli_gateway::provider::ModelCapabilities {
            controls: Some(noli_gateway::provider::ModelControls::default()),
            ..Default::default()
        };
        let profile = serde_json::json!([{"base_url":"https://compat.example/v1/", "models":[{"id":"model", "protocol":"open_ai_chat", "capabilities":caps}]}]);
        std::fs::write(&path, profile.to_string()).expect("configuration");
        service
            .initialize_auth(noli_gateway::ids::MachineId::new("local"))
            .expect("configured auth");
        assert!(service.auth().is_ok());
        let providers = service.catalog().expect("catalog").providers();
        let adapter = providers
            .get(noli_gateway::provider::ProviderFamily::OpenAiCompatible)
            .expect("configured adapter shared with catalog");
        let account_id = noli_gateway::ids::AccountId::new("compatible");
        let account = noli_gateway::accounts::AccountRecord {
            id: account_id.clone(),
            family: noli_gateway::provider::ProviderFamily::OpenAiCompatible,
            channel: noli_gateway::provider::Channel::Custom {
                base_url: "https://compat.example/v1/".parse().expect("URL"),
            },
            label: "Compatible".into(),
            plan: None,
            secret: noli_gateway::auth::SecretRef::for_account(&account_id),
            state: noli_gateway::accounts::AccountState::Ready,
            origin: noli_gateway::ids::MachineId::new("local"),
            sync: noli_gateway::accounts::SecretSyncScope::ThisMachine,
            created_ms: 0,
            updated_ms: 0,
        };
        assert_eq!(adapter.capabilities(&account, "model"), Some(caps));
        drop(service);
        std::fs::write(&path, b"not JSON").expect("invalid configuration");
        let service =
            GatewayService::open(dir.path(), secrets).expect("gateway storage remains valid");
        assert!(
            service
                .initialize_auth(noli_gateway::ids::MachineId::new("local"))
                .is_err()
        );
        assert!(service.auth().is_err());
        assert!(service.available());
    }

    #[tokio::test]
    async fn corrupt_gateway_database_does_not_prevent_runtime_startup() {
        use crate::runtime::{Runtime, RuntimeConfig, ServerIdentity};
        let dir = tempfile::tempdir().expect("tempdir");
        let gateway_dir = dir.path().join("gateway");
        std::fs::create_dir(&gateway_dir).expect("gateway directory");
        let path = gateway_dir.join("gateway.db");
        std::fs::write(&path, b"corrupt gateway database").expect("corrupt fixture");
        let core = Arc::new(noli_core::Core::open(&dir.path().join("noli.db")).expect("core"));
        let runtime = Runtime::with_factory(
            core.clone(),
            RuntimeConfig {
                identity: ServerIdentity {
                    server_id: "gateway-test".into(),
                    server_version: "test".into(),
                    started_ms: 0,
                },
                data_dir: dir.path().to_owned(),
                host: noli_host::Host::local(),
                launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()),
                omp_path: None,
                secrets: Arc::new(crate::secrets::FileStore::new(
                    dir.path().join("secrets.json"),
                )),
                live: Arc::new(|_, _| {}),
            },
            Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new())),
        )
        .expect("ordinary Noli startup survives");
        assert!(!runtime.gateway.available());
        runtime.gateway.start();
        assert!(runtime.gateway.listener_addr().is_none());
        let failure = rpc::handle(
            &runtime.gateway,
            noli_ui_api::gateway::GatewayRequest::AccountsList,
        )
        .await
        .expect_err("gateway unavailable");
        assert_eq!(failure.to_ui("test").code, "gateway.unavailable");
        assert!(
            core.settings().is_ok(),
            "ordinary core operations remain available"
        );
        assert_eq!(
            std::fs::read(path).expect("original retained"),
            b"corrupt gateway database"
        );
    }
}
