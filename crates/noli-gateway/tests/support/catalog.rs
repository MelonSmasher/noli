#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use axum::http::HeaderMap;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use noli_gateway::*;

pub struct MockAdapter {
    pub family: ProviderFamily,
    pub protocol: WireProtocol,
    pub models: Mutex<Vec<DiscoveredModel>>,
    pub replies: Mutex<VecDeque<Result<Vec<DiscoveredModel>, ProviderError>>>,
    pub calls: AtomicUsize,
    pub hold: std::sync::atomic::AtomicBool,
    pub entered: tokio::sync::Notify,
}
impl MockAdapter {
    pub fn new(
        family: ProviderFamily,
        protocol: WireProtocol,
        models: Vec<DiscoveredModel>,
    ) -> Arc<Self> {
        Arc::new(Self {
            family,
            protocol,
            models: Mutex::new(models),
            replies: Mutex::new(VecDeque::new()),
            calls: AtomicUsize::new(0),
            hold: false.into(),
            entered: tokio::sync::Notify::new(),
        })
    }
}
#[async_trait]
impl ProviderAdapter for MockAdapter {
    fn family(&self) -> ProviderFamily {
        self.family
    }
    fn native_protocol(&self, channel: &Channel, _: &str) -> WireProtocol {
        if self.family == ProviderFamily::OpenAi && *channel == Channel::Subscription {
            WireProtocol::CodexResponses
        } else {
            self.protocol
        }
    }
    fn capabilities(&self, _: &AccountRecord, _: &str) -> Option<ModelCapabilities> {
        Some(caps())
    }
    async fn discover(
        &self,
        _: &AccountCtx,
        cancel: &CancellationToken,
    ) -> Result<Vec<DiscoveredModel>, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        if self.hold.load(Ordering::SeqCst) {
            cancel.cancelled().await;
            return Err(ProviderError::Cancelled);
        }
        self.replies
            .lock()
            .pop_front()
            .unwrap_or_else(|| Ok(self.models.lock().clone()))
    }
    async fn send(
        &self,
        _: AttemptCtx,
        _: UpstreamBody,
        _: CancellationToken,
    ) -> Result<UpstreamResponse, ProviderError> {
        Err(ProviderError::Unsupported("discovery-only test".into()))
    }
    fn classify(&self, _: u16, _: &HeaderMap, _: &[u8]) -> ErrorClass {
        ErrorClass::Transient
    }
    fn observe_quota(&self, _: &HeaderMap, _: i64) -> Option<QuotaObservation> {
        None
    }
    fn key_prefixes(&self) -> &'static [KeyPrefix] {
        &[]
    }
}
pub struct Access;
#[async_trait]
impl AccessProvider for Access {
    async fn access(&self, _: &AccountId) -> Result<AccessGrant, AuthError> {
        Ok(AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Bearer("test-only".to_owned().into()),
        expires_ms: None,  })
    }
    fn invalidate(&self, _: &AccountId) {}
}
pub fn caps() -> ModelCapabilities {
    ModelCapabilities {
        context_window: Some(200_000),
        max_output_tokens: Some(8192),
        tools: true,
        image_in: true,
        controls: Some(noli_gateway::provider::ModelControls {
            max_tokens: true,
            temperature: true,
            top_p: true,
            stop: true,
            service_tier: true,
        }),
        ..Default::default()
    }
}
pub fn model(id: &str) -> DiscoveredModel {
    DiscoveredModel {
        id: id.into(),
        display_name: Some(format!("Model {id}")),
        capabilities: Some(caps()),
    }
}
pub fn account(id: &str, family: ProviderFamily, channel: Channel) -> AccountRecord {
    AccountRecord {
        id: AccountId::new(id),
        family,
        channel,
        label: id.into(),
        plan: None,
        secret: SecretRef::for_account(&AccountId::new(id)),
        state: AccountState::Ready,
        origin: MachineId::new("test"),
        sync: SecretSyncScope::ThisMachine,
        created_ms: 0,
        updated_ms: 0,
    }
}
pub fn scope(models: Option<&[&str]>) -> TokenScope {
    TokenScope {
        models: models.map(|ids| ids.iter().map(|s| (*s).into()).collect()),
        expires_ms: i64::MAX,
        budget_usd_micros: None,
    }
}
