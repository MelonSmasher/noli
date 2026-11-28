//! Noli Gateway library: the shared contracts of the LLM gateway (plan §4.1).
//!
//! The crate holds the canonical request model, provider adapter contract
//! and registry, credential and caller-token contracts, the router,
//! ledger and executor contracts, and the unified routing policy. It depends
//! on neither the server nor the UI API; the server wires implementations
//! together and the UI API defines its own DTOs.
//!
//! Module ownership follows plan §4: GW-00 owns the types here; each story
//! adds its implementation modules beside them (`protocol/`, `translate/`
//! #84; `provider/<family>/` #85/#86/#88/#98; `auth/*` #87; `catalog/` #89;
//! `router/*` and `policy/project_router.rs` #90; `exec/*` #91;
//! `ledger/{store,recovery}.rs` #82; `pricing/`, `quota/*`,
//! `ledger/{aggregate,retention}.rs` #92; `policy/project_omp.rs` #74a;
//! `replica/` GW-SYNC; `secrets_sync/` GW-CREDSYNC; `images/` #99).

pub mod accounts;
pub mod auth;
pub mod benchmarks;
pub mod caller;
pub mod canonical;
pub mod catalog;
pub mod exec;
pub mod ids;
pub mod images;
pub mod ledger;
pub mod policy;
pub mod pricing;
pub mod protocol;
pub mod provider;
pub mod quota;
mod redact;
pub mod replica;
pub mod router;
pub mod secrets_sync;
pub mod store;
pub mod translate;

pub use accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
pub use auth::{
    AccessGrant, AccessProvider, AuthError, AuthHeader, CredentialVault,
    OAuthTokenSet, RefreshGate, SecretMaterial, SecretRef, VaultError,
};
pub use caller::{CallerIdentity, CallerKind, CallerToken, Component, TokenRegistry, TokenScope};
pub use canonical::{
    CacheControl, CacheHints, CacheRetention, CacheTtl, CanonicalRequest, CapabilityNeeds,
    ContentPart, Count, Effort, EncryptedReasoning, ErrorClass, ExtensionBag, GatewayError,
    ImageDetail, MediaRef, MediaSource, Message, OutputConfig, PoolExhaustionReason, ProviderExtensions, QuotaScope,
    RawJson, ReasoningConfig, ReasoningOrigin, ReasoningSummary, ResponseFormat, Role, Signature,
    StopReason, StreamEvent, ToolChoice, ToolDef, UnknownEffort, UsageReport, WireProtocol,
};
pub use exec::{ClientChunk, ClientRequest, ClientStream, Executor};
pub use ids::{AccountId, AttemptId, LoginId, MachineId, PolicyId, RequestId, TokenId};
pub use ledger::{
    AttemptCost, AttemptOutcome, AttemptStatus, CostKind, Ledger, NewAttempt, NewRequest,
    RecoveryReport, RequestOutcome, RequestStatus,
};
pub use policy::{
    AccountRule, FallbackTriggers, ModelPattern, ModelRef, ModelRule, Patience, RoleName,
    RoleRoute, RoutingPolicy, ScheduleMode, SwitchBack,
};
pub use provider::{
    AccountCtx, AttemptCtx, Channel, DiscoveredModel, DuplicateProvider, KeyPrefix, KeyPrefixKind,
    ModelCapabilities, PassthroughRewrite, ProviderAdapter, ProviderError, ProviderFamily,
    ProviderRegistry, ProxySpec, UpstreamBody, UpstreamChunk, UpstreamResponse,
};
pub use quota::{QuotaObservation, QuotaSource, QuotaWindow};
pub use router::{
    AffinityKey, AttemptObservation, AttemptResult, Busy, ConcurrencyPermit, ReasonCode,
    RouteCandidate, RouteError, RouteRequest, Router,
};
pub use store::StoreError;
