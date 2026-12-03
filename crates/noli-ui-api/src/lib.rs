//! Noli RPC surface: what a client can ask of a `noli-server`, and what the
//! server streams back (ARCHITECTURE.md sections 8 and 15).
//!
//! `noli-wire` frames these over the connection (handshake, request ids,
//! stream chunks, credit, cancellation, close). This crate defines the
//! meaning: every [`UiCommand`] with its result, effect, required scope and
//! precondition target, and every stream with its items and resume rules.
//! The committed JSON Schema (`protocol/noli-ui.schema.json`) is the
//! contract; TypeScript types are generated from it.
//!
//! # Commands
//! A call is one [`UiCommand`] answered by one [`UiCommandResult`] or one
//! [`UiError`]. [`UiCommand::meta`] classifies every command, exhaustively:
//! - [`Effect::Read`] commands change nothing. Cancelling one abandons it.
//! - [`Effect::Mutate`] commands carry a client-generated [`CommandId`]. The
//!   server records a receipt bound to the command's canonical JSON; sending
//!   the same id with the same command returns the original outcome, and
//!   with a different command fails with `conflict/command.id_reused`. Once
//!   accepted, a mutation finishes even if the call is cancelled or the
//!   connection drops; `commands.status` reports what became of it.
//! - [`Effect::Ephemeral`] commands change runtime-only state without a
//!   command id or durable receipt. Transport loss makes the outcome
//!   uncertain; the client must consult the terminal's input sequence before
//!   explicitly retrying a retained numbered frame. Never replay blindly.
//! - A mutation whose [`Target`] is an aggregate (a thread, a project, the
//!   settings) may carry an expected [`Cursor`] revision. If the aggregate
//!   changed since, it fails with `conflict/revision.stale` and nothing
//!   happens.
//!
//! # Streams
//! A client opens a [`StreamRequest`] and receives [`StreamItem`]s until it
//! cancels or the stream ends. There are two durability classes:
//! - **Durable** (`shell`, `thread`, `terminal`): items carry a position in a
//!   log. Reopening with the last applied position replays exactly what was
//!   missed, across reconnects (and, for the journal streams, server
//!   restarts). When that's impossible (position pruned, or ahead of the
//!   log), the stream starts with a fresh snapshot whose [`SnapshotReason`]
//!   says why; nothing else changes. A terminal's log is its bounded output
//!   ring and its positions are byte offsets.
//! - **Latest state** (`server`, `settings`, `workspace`, `access`): the
//!   first item is the current state, then every change. Reopening always
//!   starts from current state.
//!
//! Every stream subscribes to changes before reading its snapshot, so
//! nothing between the two is lost; a client may see an item it already has
//! in a snapshot and applies it idempotently (items are upserts).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

mod forge;
pub use forge::*;
pub mod forge_resources;
pub use forge_resources::*;
pub mod forge_ci;
pub use forge_ci::*;
pub mod forge_reads;
pub use forge_reads::*;
pub mod forge_issues;
pub use forge_issues::*;

pub mod forge_issue_writes;
pub use forge_issue_writes::*;
pub mod github_issue_fields;
pub use github_issue_fields::*;
pub mod forge_issue_lifecycle;
pub use forge_issue_lifecycle::*;
pub mod forge_work_items;
pub use forge_work_items::*;
pub mod forge_gitlab_issues;
pub use forge_gitlab_issues::*;
pub mod forge_boards;
pub use forge_boards::*;
pub mod forge_ci_actions;
pub use forge_ci_actions::*;
pub mod forge_ci_caches;
pub use forge_ci_caches::*;
pub mod forge_reviews;
pub use forge_reviews::*;
pub mod forge_review_lifecycle;
pub use forge_review_lifecycle::*;
pub mod forge_review_comments;
pub use forge_review_comments::*;
pub mod forge_review_discovery;
pub use forge_review_discovery::*;
pub mod forge_accounts;
pub use forge_accounts::*;
pub mod forge_login;
pub use forge_login::*;
pub mod forge_mutations;
pub use forge_mutations::*;
pub mod forge_read_grants;
pub use forge_read_grants::*;
pub mod forge_read_tools;
pub use forge_read_tools::*;
pub mod forge_approvals;
pub use forge_approvals::*;
pub mod forge_write_tools;
pub use forge_write_tools::*;
pub mod forge_watch_tools;
pub use forge_watch_tools::*;
pub mod forge_proxy;
pub use forge_proxy::*;
pub mod forge_status;
pub use forge_status::*;
pub mod forge_merge;
pub use forge_merge::*;
pub mod forge_ci_data;
pub use forge_ci_data::*;
pub mod forge_releases;
pub use forge_releases::*;
pub mod forge_metadata;
pub use forge_metadata::*;
pub mod forge_projects;
pub use forge_projects::*;
pub mod forge_variables;
pub use forge_variables::*;
pub mod forge_repository_content;
pub use forge_repository_content::*;
pub mod forge_repository_discovery;
pub use forge_repository_discovery::*;
pub mod forge_repository_admin;
pub use forge_repository_admin::*;
pub mod forge_distribution;
pub use forge_distribution::*;
pub mod forge_attestations;
pub use forge_attestations::*;
pub mod task_saga;
pub use task_saga::*;
pub mod task_snapshots;
pub use task_snapshots::*;
pub mod task_admission;
pub use task_admission::*;
pub mod task_watchers;
pub use task_watchers::*;
pub mod task_progress;
pub use task_progress::*;
pub mod task_dispatcher;
pub use task_dispatcher::*;
pub mod task_coordination;
pub use task_coordination::*;
pub mod task_schedules;
pub use task_schedules::*;
pub mod review_watch;
pub use review_watch::*;

mod native;
pub use native::*;
mod diagnostics;
pub use diagnostics::*;

pub mod gateway;
pub use gateway::{GatewayItem, GatewayRequest, GatewayResponse, GatewaySyncPayload};

mod preferences;
pub use preferences::*;

mod mesh;
pub use mesh::*;

pub use noli_protocol::{ImageAttachment, TodoItem, TodoPhase, TodoStatus};

/// UI API version: the newest this build speaks. Stays at 1 until the MVP is
/// committed: pre-MVP changes are not version bumps. After that, increment
/// only for breaking changes; additive command families are announced as
/// negotiated wire features (`noli_wire::FEATURES`), never by a bump.
pub const UI_API_VERSION: u32 = 1;

/// The oldest UI API version this build still speaks. Servers list theirs in
/// the descriptor (`ui_api_versions`); a client with no version in common
/// reports which side needs an update instead of connecting.
pub const MIN_UI_API_VERSION: u32 = 1;

/// Most timeline items `threads.history` returns per page, and the default
/// window of a thread snapshot.
pub const MAX_HISTORY_PAGE: u32 = 500;

/// Most user prompts a thread snapshot marks before its `items` (the newest
/// of them), so turn navigation spans history that is not loaded yet.
pub const MAX_TURN_MARKS: u32 = 1000;

/// Characters of a prompt's text a [`TurnMark`] previews.
pub const TURN_MARK_PREVIEW_CHARS: u32 = 240;

/// How far ahead of the admitted input sequence a `terminal.write` may be:
/// the server's reorder window for pipelined writes.
pub const TERMINAL_INPUT_WINDOW: u64 = 16;

// ---------------------------------------------------------------------------
// Identity and positions
// ---------------------------------------------------------------------------

/// Position in a server's journal: every committed change gets the next one.
/// Positions are per server (`server_id`), persist across restarts and are
/// never reused. An aggregate's revision is the position of the last change
/// to it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(transparent)]
pub struct Cursor(pub u64);

/// Client-generated identity of one mutation (a UUID v7 is recommended).
/// Distinct from the connection's request id: it survives reconnects.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct CommandId(pub String);

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Every error a client can receive (ARCHITECTURE.md section 9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiError {
    pub class: ErrorClass,
    /// Stable, machine-readable code within the class, e.g. `revision.stale`.
    pub code: String,
    /// Human-readable text for display only.
    pub message: String,
    /// The request's trace id when the client sent one, otherwise one the
    /// server generated; it appears in the server's logs.
    pub correlation_id: String,
    pub retry: Retry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    /// The request is malformed or names something that doesn't exist.
    Input,
    /// Not authenticated, or the session lacks the required scope.
    Auth,
    /// The agent or server can't do this (missing tool, unsupported).
    Capability,
    /// Conflicts with current state: stale revision, reused command id,
    /// already answered.
    Conflict,
    Agent,
    Transport,
    Workspace,
    Storage,
    /// The server is shutting down or over a limit; try again later.
    Unavailable,
    /// The caller cancelled it.
    Cancelled,
    Internal,
}

/// What a client may do about an error. Retrying a mutation means resending
/// it with the same [`CommandId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Retry {
    /// Retrying the same request fails the same way.
    Never,
    /// Safe to retry now.
    Now,
    /// Retry no sooner than this.
    After { ms: u64 },
    /// Retry on a new connection.
    Reconnect,
}

/// Scopes a session can hold. A command or stream needs exactly one.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// See projects, threads, settings and machine facts.
    Read,
    /// Do work: prompts, threads, projects, clones.
    Operate,
    /// Change settings and credentials, see and disconnect other sessions.
    Admin,
}

// ---------------------------------------------------------------------------
// Server facts
// ---------------------------------------------------------------------------

/// Every server frame remains complete. Only approval publications preserve source authority.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServerInfoPublication {
    #[default]
    Full,
    ForgeApprovals,
}

/// Result of `server.info` and the `server` stream: the machine the server
/// runs on and what it can do. Tools are found through the login shell, so
/// what Homebrew or mise installed is seen as in a terminal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ServerInfo {
    pub server_id: String,
    /// Opaque identity of the last full source publication; empty never grants continuity.
    #[serde(default)]
    pub source_revision: String,
    #[serde(default)]
    pub publication: ServerInfoPublication,
    /// Persistent Mesh application identity, absent until the helper is available.
    #[serde(default)]
    pub mesh_machine_id: Option<String>,
    #[serde(default)]
    pub context_reference_api: u32,
    pub server_version: String,
    pub wire_version: u32,
    pub ui_api_version: u32,
    pub agent_protocol_version: u32,
    pub hostname: String,
    /// `macos`, `linux`, ...
    pub os: String,
    pub arch: String,
    pub home: String,
    /// Milliseconds since the Unix epoch.
    pub started_ms: i64,
    pub database: DatabaseStatus,
    pub agents: Vec<ProviderStatus>,
    pub git_version: Option<String>,
    pub forges: Vec<ForgeConnection>,
    #[serde(default)]
    pub forge_approval_inputs: Vec<ForgeApprovalInput>,
    #[serde(default)]
    pub forge_approval_revision: u64,
    /// Installed terminal editor commands (`vim` and `nvim`) on the server's login PATH.
    #[serde(default)]
    pub terminal_editors: Vec<String>,
    /// When tools were last detected. Milliseconds since the Unix epoch.
    pub checked_ms: i64,
    /// Models and roles keyed by internal environment identity. Includes the active
    /// environment and historical metadata needed by existing thread controls.
    pub model_catalogs: BTreeMap<String, ModelCatalog>,
    /// Installing OMP and signing in to model providers on this machine.
    pub omp_setup: OmpSetup,
}

/// OMP setup work on the server's machine. Latest state: each change is a
/// new [`ServerInfo`] on the `server` stream.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OmpSetup {
    /// The running or last failed first-time runtime preparation. `None` once
    /// one succeeds, before any ran, and during routine updates of an already
    /// prepared runtime (reported in `update`).
    pub install: Option<OmpInstallProgress>,
    /// Latest machine-local update check and authorized update progress.
    #[serde(default)]
    pub update: OmpUpdate,
    /// GitHub release check and explicitly authorized bridge installation.
    #[serde(default)]
    pub bridge_update: OmpUpdate,
    /// Upstream Codex release check and explicitly authorized private installation.
    #[serde(default)]
    pub codex_update: OmpUpdate,
    /// Upstream Claude Code release check and explicitly authorized private installation.
    #[serde(default)]
    pub claude_code_update: OmpUpdate,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OmpUpdate {
    pub checking: bool,
    pub updating: bool,
    /// Observed update work; absent after completion or failure. Downloading is
    /// reported only when the updater announces a download, not from a timer.
    #[serde(default)]
    pub phase: Option<OmpUpdatePhase>,
    pub current_version: Option<String>,
    pub available_version: Option<String>,
    pub checked_ms: Option<i64>,
    /// Custom executables are checked but never overwritten by Noli.
    pub can_update: bool,
    pub error: Option<String>,
    /// Distinguishes metadata lookup failure from failed authorized installation.
    #[serde(default)]
    pub error_kind: Option<OmpUpdateErrorKind>,
    /// The exact provider release a click would install. Present with `available_version` for providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<ProviderUpdateOffer>,
    /// The latest admitted explicit provider update, kept until replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<ProviderUpdateOperation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProviderUpdateOffer {
    /// Lowercase 128-bit fingerprint of the exact platform-specific candidate.
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub sdk_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProviderUpdateOperation {
    pub id: String,
    pub offer: String,
    pub state: ProviderUpdateOperationState,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub sdk_version: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    pub started_ms: i64,
    #[serde(default)]
    pub finished_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderUpdateOperationState {
    Running,
    Succeeded,
    Failed,
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OmpUpdateErrorKind {
    Check,
    Update,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OmpUpdatePhase {
    Preparing,
    Downloading,
    Installing,
    Verifying,
    PendingActivation,
}

/// How far `omp.install` got.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OmpInstallProgress {
    pub step: OmpInstallStep,
    /// The last line the current step printed.
    pub detail: Option<String>,
    /// Why it failed; `None` while it runs.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OmpInstallStep {
    Preparing,
    Downloading,
    Verifying,
    Ready,
}

/// Noli Gateway's managed OMP catalog and resolved policy roles for one profile.
/// Cached on disk and refreshed in the background. Unavailable Gateway storage
/// clears the lists and supplies a human-readable reason in `error`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelCatalog {
    /// Chat models from the Gateway's native OMP projection.
    pub models: Vec<ModelOption>,
    /// Unified policy roles that resolve to a listed model.
    pub roles: Vec<ModelRole>,
    /// Favorited concrete picker IDs that are currently listed in `models`.
    #[serde(default)]
    pub favorites: Vec<String>,
    /// Fleet/device routing default; `auto` is a composer mode, not a provider effort.
    #[serde(default = "default_effort")]
    pub default_effort: String,
    /// Whether joint first-submit Auto selection is enabled by effective policy.
    #[serde(default = "auto_model_enabled_default")]
    pub auto_model_enabled: bool,
    /// Whether new threads select Auto Inference by default when it is enabled.
    #[serde(default = "auto_model_enabled_default")]
    pub auto_model_default_for_new_threads: bool,
    #[serde(default)]
    pub prewalk: gateway::policy::PrewalkPolicyDto,
    /// When the projection was last read; `None` before the first read.
    /// Milliseconds since the Unix epoch.
    pub fetched_ms: Option<i64>,
    /// A refresh is running.
    pub refreshing: bool,
    /// Why the last refresh failed.
    pub error: Option<String>,
}

fn default_effort() -> String {
    "auto".into()
}
fn auto_model_enabled_default() -> bool { true }
fn shell_integration_default() -> bool { true }


impl Default for ModelCatalog {
    fn default() -> Self {
        Self {
            models: Vec::new(),
            roles: Vec::new(),
            favorites: Vec::new(),
            default_effort: default_effort(),
            auto_model_enabled: true,
            auto_model_default_for_new_threads: true,
            prewalk: gateway::policy::PrewalkPolicyDto::default(),
            fetched_ms: None,
            refreshing: false,
            error: None,
        }
    }
}

/// One OMP model role (`modelRoles.<name>`), selectable instead of a model
/// as `@<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelRole {
    /// The role name without `@`.
    pub name: String,
    /// The configured selector, for example `@smol` or `openai/gpt-5:high`.
    pub selector: String,
    /// The `provider/model` the role resolves to now.
    pub model: String,
    /// The role's thinking suffix, if any.
    pub thinking: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DatabaseStatus {
    pub schema_version: u32,
    /// The journal's latest position.
    pub head: Cursor,
}

/// One agent harness on the server's machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProviderStatus {
    pub id: String,
    pub name: String,
    pub state: ProviderState,
    pub version: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderState {
    Available,
    NotInstalled,
    Error,
}

// ---------------------------------------------------------------------------
// Source control providers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeKind {
    Github,
    Gitlab,
}


/// Where a new project comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProjectSource {
    /// A folder on the server's machine. With `create`, the folder must not
    /// exist yet: it is created and `git init` is run in it.
    LocalFolder { path: String, create: bool },
    /// Clone `url` into `destination` (which must not exist or be empty).
    GitUrl { url: String, destination: String },
    /// Clone a repository found with [`UiCommand::SourcesLookup`].
    Forge {
        repository: ForgeRepositoryRef,
        account: ForgeAccountId,
        protocol: CloneProtocol,
        destination: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloneProtocol {
    Ssh,
    Https,
}

/// A repository a provider found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepositoryInfo {
    pub forge: ForgeKind,
    pub host: String,
    /// Full path as the provider names it.
    pub name_with_owner: String,
    pub web_url: String,
    pub https_url: Option<String>,
    pub ssh_url: Option<String>,
    pub default_branch: Option<String>,
    pub repository: ForgeRepositoryRef,
    pub actor: ForgeActingIdentity,
}

/// One folder in a folder listing on the server's machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FolderEntry {
    pub name: String,
    /// Absolute path.
    pub path: String,
    pub is_git: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FolderListing {
    /// Absolute path that was listed, with `~` expanded.
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<FolderEntry>,
}

/// A local or remote-tracking branch of a project's repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitBranch {
    /// Full ref (`refs/heads/main`, `refs/remotes/origin/main`): the
    /// identity. Short names can collide: a local branch may be named
    /// `origin/main`.
    pub reference: String,
    /// Short name for display: `main`, `origin/main`.
    pub name: String,
    pub remote: bool,
    /// Committer time of the branch tip, milliseconds since the Unix epoch.
    pub committed_ms: i64,
}

/// Branches a new worktree can start from: local, then remote-tracking,
/// each most recently committed first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectBranches {
    pub project_id: String,
    /// Full ref of the branch checked out in the project folder; `None`
    /// when detached or unborn.
    pub current: Option<String>,
    pub branches: Vec<GitBranch>,
}

// ---------------------------------------------------------------------------
// Projects and threads
// ---------------------------------------------------------------------------

/// A project on the server's machine. Its identity is `(server_id, id)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Project {
    pub id: String,
    /// Position of the last change to this project; a mutation's
    /// `expected` revision is compared with it.
    pub revision: Cursor,
    pub name: String,
    /// Absolute path of the repository (or folder) root.
    pub path: String,
    pub is_git: bool,
    pub default_branch: Option<String>,
    /// The repository's identity from its remote, when it has one.
    pub repository: Option<RepositoryIdentity>,
    /// A clone that is still running or failed; `None` once the folder is
    /// usable.
    pub clone: Option<CloneProgress>,
}

/// A discovered project image, read on the machine that owns the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectIconAsset {
    /// Checkout-relative image path, or an opaque `forge/` cache identifier.
    pub path: String,
    /// Default 32px PNG thumbnail encoded as a base64 data URL.
    pub data_url: String,
    /// SHA256 of the original source bytes (64 lowercase hexadecimal digits).
    pub source_hash: String,
    /// Square transparent PNG thumbnails for badge sizes and display densities.
    pub variants: Vec<ProjectIconVariant>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectIconVariant {
    pub size: u32,
    pub data_url: String,
    /// SHA256 of the encoded PNG bytes.
    pub hash: String,
}

/// Which hosted repository a checkout belongs to, derived from its remote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepositoryIdentity {
    /// `None` when the host isn't recognised as a supported provider.
    pub forge: Option<ForgeKind>,
    pub host: String,
    /// Path below the host, e.g. `ExampleOrg/project`.
    pub path: String,
    pub remote: String,
    /// Normalised `host/path`, lowercased, without scheme or `.git`.
    pub key: String,
    /// Canonical web repository endpoint, separate from SSH transport ports.
    #[serde(default)]
    pub web_url: Option<String>,
    /// Native deployment identity, independent of this historical locator.
    #[serde(default)]
    pub origin: Option<ForgeOriginId>,
    /// Stable provider identity after explicit native resolution.
    #[serde(default)]
    pub stable: Option<StableRepositoryId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CloneProgress {
    Running {
        /// Last progress line from `git clone --progress`.
        detail: Option<String>,
        percent: Option<u8>,
    },
    Failed {
        error: String,
    },
}

/// Whether a thread is in the inbox at all. Archived threads leave the
/// sidebar and are read from the archive page; settling is separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadState {
    Draft,
    Active,
    Archived,
}

/// Where an inbox thread sits. Independent of archiving: archiving a settled
/// thread and restoring it brings it back settled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Settlement {
    pub settled: bool,
    /// Milliseconds since the Unix epoch.
    pub settled_ms: Option<i64>,
    pub reason: Option<SettleReason>,
    /// The user unsettled it: automatic settling waits for new activity.
    pub kept_active: bool,
    /// The user turned automatic settling off for this thread.
    pub auto_settle_disabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SettleReason {
    Manual,
    ChangeMerged,
    ChangeClosed,
    Inactive,
}

/// An agent requested closure; the server has not yet applied it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PendingThreadFinish {
    pub request_id: String,
    pub action: noli_protocol::ThreadFinishAction,
    pub binding_id: String,
    pub session_id: String,
    pub generation: i64,
    pub requested_ms: i64,
}

/// A pull request or merge request linked to a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeRequest {
    pub forge: ForgeKind,
    pub host: String,
    /// Provider path of the repository the change targets.
    pub repository: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    pub state: ChangeRequestState,
    pub draft: bool,
    pub head_branch: String,
    pub base_branch: String,
    /// Combined CI result for the head commit, when the provider reports one.
    pub checks: Option<ChecksState>,
    pub link: ChangeLinkSource,
    pub merged_ms: Option<i64>,
    pub closed_ms: Option<i64>,
    /// When the provider was last asked.
    pub synced_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeRequestState {
    Open,
    Merged,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChecksState {
    Pending,
    Passing,
    Failing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeLinkSource {
    /// Found by the thread's branch.
    Branch,
    /// The user linked it by URL or number.
    Manual,
}

/// The thread branch against its upstream, from the last fetch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitRemoteStatus {
    pub branch: Option<String>,
    /// `origin/feature`, when the branch tracks one.
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// Commits not on the default branch: what a change request would hold.
    pub ahead_of_default: u32,
    pub dirty: bool,
    /// Last successful fetch; `None` if never fetched.
    pub fetched_ms: Option<i64>,
    /// Why the last fetch failed, if it did.
    pub fetch_error: Option<String>,
}

/// Live local Git facts. Reading this state never fetches, pulls or writes Git.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceGitState {
    pub is_git: bool,
    pub has_commits: bool,
    /// Observed HEAD object ID; absent for unborn repositories and older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    pub branch: Option<String>,
    pub default_branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub dirty: bool,
    pub remotes: Vec<GitRemote>,
    pub target: Option<RepositoryIdentity>,
    pub error: Option<String>,
    pub checked_ms: i64,
}

impl WorkspaceGitState {
    /// Observation times never change branch, action or repository context.
    pub fn same_observation(&self, other: &Self) -> bool {
        self.is_git == other.is_git && self.has_commits == other.has_commits
            && self.head == other.head && self.branch == other.branch
            && self.default_branch == other.default_branch && self.upstream == other.upstream
            && self.ahead == other.ahead && self.behind == other.behind && self.dirty == other.dirty
            && self.remotes == other.remotes && self.target == other.target && self.error == other.error
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitRemote {
    pub name: String,
    /// Credential-free transport locators, never embedded passwords/tokens.
    pub fetch_url: String,
    pub push_url: String,
    pub identity: Option<RepositoryIdentity>,
    pub web_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitAction {
    Init,
    Push,
    Fetch,
    Pull,
    CreateChange,
}

/// Explicit intent. Review creation never implicitly commits or pushes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitActionRequest {
    pub action: GitAction,
    pub remote: Option<String>,
    pub target: Option<RepositoryIdentity>,
    pub base: Option<String>,
    pub title: Option<String>,
    pub body: Option<String>,
    #[serde(default)]
    pub draft: bool,
    /// Explicitly permits publishing this branch before creating a review.
    #[serde(default)]
    pub publish: bool,
    pub expected_branch: Option<String>,
    /// Credential-free destination shown in confirmation, checked before mutation.
    #[serde(default)]
    pub expected_remote_url: Option<String>,
    /// Upstream shown in the Pull confirmation; reject external tracking changes.
    #[serde(default)]
    pub expected_upstream: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitActionResult {
    pub state: WorkspaceGitState,
    /// Review intent awaiting the user's bounded native approval, not a created review.
    #[serde(default)]
    pub approval: Option<ForgeApprovalView>,
    /// Failure after local Git publication or approval preparation; retain observed state.
    #[serde(default)]
    pub error: Option<String>,
}

/// What a thread is doing right now, for the inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadActivity {
    /// Nothing running; ready for a prompt.
    Idle,
    /// The agent process is starting or resuming.
    Starting,
    /// A turn is running.
    Running,
    /// A turn is only waiting for explicit tool completion.
    Waiting,
    /// The turn finished, but the agent reports unsettled work (queued input
    /// or background jobs) that can still start another turn.
    Settling,
    /// The agent is waiting for the user to answer a request.
    NeedsInput,
    /// The last turn failed, or the agent process failed.
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceKind {
    /// The project's own checkout.
    Checkout,
    /// A Git worktree owned by this thread.
    Worktree,
    /// An isolated system temporary directory, without a project or Git setup.
    Temporary,
}

/// The workspace used for new Git-project threads unless explicitly chosen.
pub fn default_workspace() -> WorkspaceKind {
    WorkspaceKind::Worktree
}

/// Submodule population when Noli creates or recreates a worktree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubmodulePolicy {
    /// Leave submodules unpopulated.
    Skip,
    /// Populate only the worktree's immediate submodules.
    TopLevel,
    /// Populate submodules at every nesting level.
    #[default]
    Recursive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Workspace {
    pub kind: WorkspaceKind,
    /// Absolute path the agent works in.
    pub path: String,
    pub branch: Option<String>,
    /// Full ref the worktree started from, such as `refs/remotes/origin/main`.
    /// Older persisted workspaces may retain a display name; absent for a checkout.
    #[serde(default)]
    pub base: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// Whatever the user's own OMP configuration says.
    AgentDefault,
    /// Ask before file writes and commands.
    AlwaysAsk,
    /// Ask before commands only.
    WritesOnly,
    /// Never ask (OMP `--auto-approve`).
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadSettings {
    pub approval: ApprovalMode,
    /// `provider/model` or `@role`; `None` resolves the Gateway Main role on launch.
    pub model: Option<String>,
    /// Native thinking level; `None` inherits the global routing effort, with Auto fallback.
    pub thinking: Option<String>,
    /// Native OMP auto-compaction override. None inherits the effective fleet/machine policy.
    #[serde(default)]
    pub auto_compaction: Option<bool>,
    /// Native OMP Extended Context override. None inherits the effective fleet/machine policy.
    #[serde(default)]
    pub extended_context: Option<bool>,
    /// One-shot native handoff overrides; fields inherit independently.
    #[serde(default)]
    pub prewalk: Option<gateway::policy::PrewalkOverride>,
    /// Internal native storage identity, never a selectable environment. `None`
    /// preserves legacy [`DEFAULT_OMP_PROFILE`] sessions. New threads always use
    /// [`OmpSettings::default_profile`]; the identity cannot be changed.
    #[serde(default)]
    pub profile: Option<String>,
}

/// One task's identity in a displayed task list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskListItem {
    pub phase: String,
    pub text: String,
}

/// A dismissed list belongs to one conversation binding, not its status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskListDismissal {
    pub binding_id: String,
    pub tasks: Vec<TaskListItem>,
}

/// Server-owned, durable display state shared by every client, not device preferences.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadPresentationState {
    #[serde(default)]
    pub dismissed_task_lists: Vec<TaskListDismissal>,
    /// Original one-time Auto choice, retained across restarts and manual changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_model: Option<AutoModelDecision>,
}

/// Saved before the first primary model request; not a live routing decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AutoModelDecision {
    pub model: String,
    pub thinking: String,
    pub reason: String,
    pub snapshot_id: Option<String>,
    pub policy_revision: u64,
    pub selected_ms: i64,
    pub benchmark_backed: bool,
    /// Exact benchmark pair and original data evidence, never replaced on refresh.
    #[serde(default)]
    pub record_id: Option<String>,
    #[serde(default)]
    pub data: Option<gateway::BenchmarkDataStatus>,
    /// Empty on legacy decisions; new decisions distinguish selected and fallback.
    #[serde(default)]
    pub selection_status: String,
    #[serde(default)]
    pub frontier: Option<gateway::FrontierRepresentation>,
}

/// A main agent's durable proposal; it creates nothing until approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PendingThreadOpen {
    pub request_id: String,
    pub title: String,
    pub problem: String,
    pub binding_id: String,
    pub session_id: String,
    pub generation: i64,
    pub source_turn_id: Option<String>,
    /// Server-validated explicit directive, not merely the tool's requested mode.
    #[serde(default)]
    pub authorized_request: bool,
    pub requested_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadOpenApproved {
    pub source: ThreadSummary,
    pub created: ThreadSummary,
}

/// Inbox row (ARCHITECTURE.md section 3, inbox stream).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadSummary {
    pub id: String,
    /// Position of the last change to this thread; a mutation's `expected`
    /// revision is compared with it.
    pub revision: Cursor,
    /// `None` for a standalone agent thread in a temporary workspace.
    pub project_id: Option<String>,
    pub title: String,
    pub state: ThreadState,
    pub activity: ThreadActivity,
    /// Active child agents in the current live root process; excludes the main agent.
    #[serde(default)]
    pub active_agent_count: u32,
    /// Active child agents waiting on an explicit user-question tool.
    #[serde(default)]
    pub waiting_agent_count: u32,
    pub unread: bool,
    pub needs_attention: bool,
    /// Why the thread needs attention, for display.
    pub attention_reason: Option<String>,
    /// Milliseconds since the Unix epoch.
    // Inbox recency: thread creation or last submitted user message, never model output.
    pub last_activity_ms: i64,
    pub created_ms: i64,
    pub workspace: Workspace,
    pub settings: ThreadSettings,
    /// The start of the latest assistant text, for the inbox row.
    pub preview: Option<String>,
    pub settlement: Settlement,
    /// Visibility overlay until this Unix timestamp in milliseconds. Native
    /// work continues; expiration is derived by clients, not a new event.
    #[serde(default)]
    pub snoozed_until_ms: Option<i64>,
    #[serde(default)]
    pub pending_finish: Option<PendingThreadFinish>,
    #[serde(default)]
    pub pending_thread_open: Option<PendingThreadOpen>,
    /// Linked pull/merge requests, newest first.
    pub changes: Vec<ChangeRequest>,
    /// `None` until a status has been read (and for non-Git projects).
    pub git: Option<GitRemoteStatus>,
    /// Milliseconds since the Unix epoch; `None` unless archived.
    pub archived_ms: Option<i64>,
    /// The session binding whose conversation is the transcript; `None`
    /// before the agent first started. Changes when the thread branches.
    pub binding_id: Option<String>,
    #[serde(default)]
    pub presentation: ThreadPresentationState,
}

// ---------------------------------------------------------------------------
// Timeline (durable)
// ---------------------------------------------------------------------------

/// One displayable record in a thread. Items are upserted by `id`: the same
/// item can be sent again with new content (for example when a tool result
/// arrives for a tool call, or a prompt is confirmed) or a new place.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TimelineItem {
    pub id: String,
    /// Milliseconds since the Unix epoch.
    pub created_ms: i64,
    /// The Noli turn this item belongs to, when known.
    pub turn_id: Option<String>,
    /// The session binding the item belongs to.
    pub binding_id: String,
    /// The agent's history entry the item shows, once known. A user entry
    /// of the current binding is a branch point for `threads.branch`.
    pub entry_id: Option<String>,
    /// On its binding's active branch. The transcript shows the items of
    /// [`ThreadSummary::binding_id`] that are on it.
    pub on_path: bool,
    /// The thinking effort in effect at an assistant entry: the level of the
    /// nearest thinking change on its path, even when that change is on an
    /// older history page. Absent on other items and when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub body: TimelineBody,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimelineBody {
    /// Text and pictures the user sent from Noli.
    Prompt {
        text: String,
        #[serde(default)]
        images: Vec<ImageAttachment>,
        delivery: PromptDelivery,
        state: PromptState,
        error: Option<String>,
        /// Set when Noli, not the human, started this turn. Such a prompt is
        /// never human input, recall material or user authorization.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<TurnOrigin>,
    },
    /// A user message the agent recorded that Noli didn't send itself.
    UserMessage {
        text: String,
    },
    Assistant {
        blocks: Vec<AssistantBlock>,
        model: Option<String>,
        /// Upstream response identity used by Gateway usage.messages for this thread.
        #[serde(default)]
        response_id: Option<String>,
        error: Option<String>,
        aborted: bool,
    },
    /// A tool result whose call isn't in the timeline.
    ToolResult {
        call_id: String,
        tool: String,
        text: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interruption: Option<ToolInterruption>,
    },
    /// An owned downloadable file. Metadata never exposes its source path.
    Attachment {
        attachment_id: String,
        name: String,
        size: u64,
        caption: Option<String>,
    },
    Bash {
        command: String,
        output: String,
        exit_code: Option<i64>,
    },
    Compaction {
        summary: String,
        tokens_before: Option<u64>,
    },
    /// An escaped human-only provider diff. Agent notices contain IDs only.
    TaskSnapshot { change: TaskSnapshotChange },
    /// A small inline note: model or thinking change, branch summary,
    /// extension message.
    Marker {
        text: String,
    },
    Input {
        request_id: String,
        title: String,
        prompt: InputPrompt,
        state: InputState,
        /// What the user answered, for display.
        answer: Option<String>,
    },
    /// Shown when a turn ends other than normally.
    TurnEnded {
        end: TurnOutcome,
        error: Option<String>,
        retryable: bool,
    },
    Unrecognized {
        native_kind: String,
    },
}

/// Who started a turn that the human did not send.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnOrigin {
    /// A forge watch woke the agent with the events of one claimed wake.
    /// The agent received only local identifiers; these rows are for people.
    ForgeWatch {
        wake_id: String,
        events: Vec<WatchWakeEvent>,
    },
}

impl TurnOrigin {
    /// Events a wake row names; a coalesced wake counts the rest. The app
    /// row (`watch-wake.ts`) uses the same bound.
    const SHOWN_EVENTS: usize = 3;

    /// The prompt row's readable text, in place of what the agent received.
    pub fn status(&self) -> String {
        match self {
            Self::ForgeWatch { events, .. } => {
                let mut parts = events.iter().take(Self::SHOWN_EVENTS).map(|event| event.summary.clone().unwrap_or_else(|| {
                    serde_json::to_value(event.class).ok().and_then(|class| class.as_str().map(|class| class.replace('_', " "))).unwrap_or_default()
                })).collect::<Vec<_>>();
                if events.len() > Self::SHOWN_EVENTS { parts.push(format!("{} more", events.len() - Self::SHOWN_EVENTS)); }
                if parts.is_empty() { "Forge watch: update".into() } else { format!("Forge watch: {}", parts.join("; ")) }
            }
        }
    }
}

/// One journal event a watch wake delivered, as shown in the timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WatchWakeEvent {
    pub watch_id: String,
    pub event_id: i64,
    pub class: EventClass,
    pub count: u32,
    /// The watch's bounded status line, when the event came from a native read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The web page of the observed run or review, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PromptDelivery {
    /// A new turn.
    Prompt,
    /// Injected into the running turn.
    Steer,
    /// Queued until the running turn finishes.
    FollowUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PromptState {
    /// Saved, not yet accepted by the agent.
    Pending,
    /// Transferred atomically to the native outbox; cancellation is unavailable.
    Delivering,
    /// The agent accepted it.
    Sent,
    /// Noli stopped while sending; it may or may not have reached the agent.
    Unknown,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AssistantBlock {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolCall {
        call_id: String,
        name: String,
        /// Tool arguments are arbitrary JSON by nature.
        arguments: serde_json::Value,
        intent: Option<String>,
        /// Filled in when the tool's result is recorded.
        result: Option<ToolResultInfo>,
    },
    Image {
        mime_type: String,
        /// Base64 image bytes retained for display and history replay.
        data: String,
    },
    Other {
        native_kind: String,
    },
}

/// Queued activity interrupted a tool; its output is not completion evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolInterruption {
    NotStarted,
    Started,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ToolResultInfo {
    pub text: String,
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interruption: Option<ToolInterruption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputPrompt {
    ForgeApproval { approval: ForgeApprovalView },
    ForgeReadConsent { selection: ForgeCiDataSelection, class: ForgeReadContentClass },
    /// Permission to run a tool call.
    Approval {
        tool: Option<String>,
        detail: String,
    },
    Select {
        options: Vec<InputOption>,
        /// The user may answer with free text instead of an option.
        #[serde(default)]
        custom: bool,
    },
    Ask { questions: Vec<AskQuestion> },
    Confirm {
        message: String,
    },
    Text {
        placeholder: Option<String>,
    },
    Editor {
        prefill: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InputOption {
    pub label: String,
    pub description: Option<String>,
    #[serde(default)]
    pub preview: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AskQuestion {
    pub id: String,
    pub question: String,
    pub header: Option<String>,
    pub options: Vec<InputOption>,
    #[serde(default)]
    pub multi: bool,
    pub recommended: Option<usize>,
    /// Native form metadata; absent for legacy ask dialogs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<AskFormField>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AskFormField {
    pub required: bool,
    pub custom: bool,
    /// Literal custom-choice draft when a form is recreated after validation.
    #[serde(default)]
    pub custom_value: String,
    /// Initially selected option labels, not provider option values.
    pub initial: Vec<String>,
    pub text: Option<AskFormText>,
    pub context: Option<String>,
    pub error: Option<String>,
    /// Full inactivity interval for an adapted native form (first question only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactivity_timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AskFormText {
    /// Literal initial or retry draft, including whitespace.
    pub value: String,
    pub placeholder: String,
    pub multiline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AskAnswer {
    pub id: String,
    pub selected_options: Vec<String>,
    pub custom_input: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InputState {
    /// Waiting for the user; can be answered.
    Live,
    Answered,
    /// The agent withdrew it.
    Cancelled,
    /// The process that asked has ended; it can no longer be answered.
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputAnswer {
    ForgeApproval { answer: ForgeApprovalAnswer },
    Approve,
    Deny,
    Value { value: String },
    Confirmed { confirmed: bool },
    Ask { answers: Vec<AskAnswer> },
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Completed,
    Interrupted,
    Failed,
}

// ---------------------------------------------------------------------------
// Live state (ephemeral)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionActivity {
    Starting,
    Idle,
    Running,
    Compacting,
    Retrying,
    Stopped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionInfo {
    pub activity: SessionActivity,
    pub model: Option<ModelLabel>,
    pub thinking: Option<String>,
    pub context: Option<ContextInfo>,
    /// OMP's native session name, distinct from Noli's durable thread title.
    pub session_name: Option<String>,
    pub tokens_per_second: Option<f64>,
    /// The agent's settlement inputs, when it reports them.
    #[serde(default)]
    pub native_settlement: Option<NativeSettlement>,
    /// Authoritative native todo phases, even when the native HUD is dismissed.
    #[serde(default)]
    pub todo_phases: Vec<TodoPhase>,
    /// Native per-session goal progress, never a global settings value.
    #[serde(default)]
    pub goal: Option<Box<noli_protocol::NativeGoalState>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelLabel {
    /// `provider/model`.
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContextInfo {
    pub tokens: u64,
    pub window: u64,
    pub percent: f64,
}

/// Controls the UI can enable for a thread right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadCapability {
    Interrupt,
    Steer,
    FollowUp,
    AnswerInput,
    ModelSwitch,
    ThinkingLevels,
    Compact,
    Handoff,
    SlashCommands,
    Subagents,
    /// Branch from one of the conversation's own messages.
    Branch,
    NativeControl,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueueView {
    pub steering: Vec<String>,
    pub follow_up: Vec<String>,
}

/// A user message saved by the thread's server. It starts as its own turn
/// after the active run, in queue order, unless the queue is held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueuedMessage {
    pub id: String,
    pub text: String,
    /// The original user-authored prefix before the readable context appendix.
    #[serde(default)]
    pub context_source: Option<String>,
    #[serde(default)]
    pub images: Vec<ImageAttachment>,
    /// Milliseconds since the Unix epoch.
    pub created_ms: i64,
    /// Milliseconds since the Unix epoch; the last edit, else `created_ms`.
    pub updated_ms: i64,
}

/// Why a non-empty queue waits for `queued.resume` instead of starting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueueHold {
    /// The server restarted while messages were queued.
    Restarted,
    /// The user stopped the agent.
    Stopped,
    /// The previous turn failed or was interrupted.
    Failed,
}

/// The thread's server-owned message queue. Durable; every client sees the
/// same order and hold state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageQueue {
    /// Monotonic server revision, including consumption and hold transitions.
    #[serde(default)]
    #[schemars(!default)]
    pub revision: u64,
    /// Start order: the first item starts next.
    pub items: Vec<QueuedMessage>,
    /// Present only while `items` is non-empty and waiting for `queued.resume`.
    #[serde(default)]
    pub held: Option<QueueHold>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueuedMessageAccepted {
    pub id: String,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StatusChip {
    pub key: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Widget {
    pub key: String,
    pub lines: Vec<String>,
}

pub use noli_protocol::{
    AgentKillResult, AgentOutput, AgentQueued, AgentTurnResult, AgentsListResult, BackgroundJob,
    ChildKind, ChildState, JobKind, NativeSettlement, SubagentInfo as Subagent, WorkState,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProcessState {
    /// No agent process; one starts on the next action that needs it.
    NotRunning,
    Starting,
    Live,
    Exited,
    Failed,
}

/// A tool call that is running now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunningTool {
    pub call_id: String,
    pub name: String,
    pub arguments: serde_json::Value,
    pub intent: Option<String>,
    pub output: String,
}

/// Everything live about a thread, for a snapshot. Never saved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LiveState {
    pub process: ProcessState,
    pub process_detail: Option<String>,
    pub session: Option<SessionInfo>,
    pub capabilities: Vec<ThreadCapability>,
    pub queue: QueueView,
    pub statuses: Vec<StatusChip>,
    pub widgets: Vec<Widget>,
    pub subagents: Vec<Subagent>,
    #[serde(default)]
    pub agent_controls: Option<AgentsListResult>,
    pub running_tools: Vec<RunningTool>,
    /// What keeps the session unsettled, from the child bridge. `None` when
    /// unavailable or not yet read.
    #[serde(default)]
    pub work: Option<WorkState>,
    /// When the session last showed progress (stream, tool or history), in
    /// server-clock ms since the epoch. `None` before the first observation.
    #[serde(default)]
    pub progress_ms: Option<i64>,
    /// Server-clock time when this snapshot was published. Subtract
    /// `progress_ms` here, not from a client's potentially skewed clock.
    #[serde(default)]
    pub progress_observed_ms: Option<i64>,
}

impl LiveState {
    /// Applies a [`LiveEvent::SubagentsChanged`] to `subagents` and, when
    /// present, `agent_controls.agents`: `removed` ids leave first, then each
    /// row replaces the row with its id or is appended. The server applies the
    /// same rule to its own state, so a client following the deltas holds the
    /// roster the server would send whole.
    pub fn apply_subagents_changed(&mut self, agents: &[Subagent], removed: &[String]) {
        apply_roster_changes(&mut self.subagents, agents, removed);
        if let Some(controls) = &mut self.agent_controls {
            apply_roster_changes(&mut controls.agents, agents, removed);
        }
    }
}

fn apply_roster_changes(roster: &mut Vec<Subagent>, agents: &[Subagent], removed: &[String]) {
    if !removed.is_empty() {
        roster.retain(|row| !removed.contains(&row.id));
    }
    // A delta names a few rows of a roster that can hold thousands: index the
    // roster only when a scan per row would cost more than building the index.
    if agents.len() <= 16 {
        for agent in agents {
            match roster.iter_mut().find(|row| row.id == agent.id) {
                Some(row) => row.clone_from(agent),
                None => roster.push(agent.clone()),
            }
        }
        return;
    }
    // Ids are unique within one event, so targets can be resolved up front.
    let targets: Vec<Option<usize>> = {
        let index: std::collections::HashMap<&str, usize> =
            roster.iter().enumerate().map(|(at, row)| (row.id.as_str(), at)).collect();
        agents.iter().map(|agent| index.get(agent.id.as_str()).copied()).collect()
    };
    for (agent, target) in agents.iter().zip(targets) {
        match target {
            Some(at) => roster[at].clone_from(agent),
            None => roster.push(agent.clone()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    Text,
    Thinking,
    ToolArguments,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StreamRole {
    User,
    Assistant,
    ToolResult,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    Info,
    Warning,
    Error,
}

/// Ephemeral per-thread events. A UI that misses some just waits for the
/// durable timeline item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum LiveEvent {
    TaskWatches { watches: Vec<WatchSummary> },
    /// A server-owned child transcript snapshot was committed. Readers fetch
    /// bounded pages; missed notifications recover from stored output.
    ChildHistoryChanged {
        binding_id: String,
        agent_id: String,
    },
    AgentControls {
        controls: AgentsListResult,
    },
    Work {
        work: Option<WorkState>,
        progress_ms: Option<i64>,
        /// Server-clock time of this publication, paired with `progress_ms`.
        #[serde(default)]
        progress_observed_ms: Option<i64>,
    },
    Process {
        state: ProcessState,
        detail: Option<String>,
    },
    Session {
        session: SessionInfo,
    },
    Capabilities {
        available: Vec<ThreadCapability>,
    },
    Queue {
        queue: QueueView,
    },
    /// A message started streaming. Drafts are keyed by `message_id` and
    /// dropped once the durable timeline item for the message arrives.
    StreamStarted {
        message_id: String,
        role: StreamRole,
    },
    StreamDelta {
        message_id: String,
        block: u32,
        kind: StreamKind,
        text: String,
    },
    StreamEnded {
        message_id: String,
    },
    ToolStarted {
        tool: RunningTool,
    },
    /// The tool's output so far (replaces the previous output).
    ToolOutput {
        call_id: String,
        output: String,
    },
    ToolEnded {
        call_id: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interruption: Option<ToolInterruption>,
    },
    Status {
        key: String,
        text: Option<String>,
    },
    Widget {
        key: String,
        lines: Option<Vec<String>>,
    },
    Subagents {
        agents: Vec<Subagent>,
    },
    /// The roster rows that changed since the previous roster event, for a
    /// client that negotiated `roster.deltas@1` (others get [`Self::Subagents`]
    /// with the whole roster). Apply with [`LiveState::apply_subagents_changed`]:
    /// `removed` ids leave the roster first, then each row replaces the row
    /// with its id or, when new, is appended.
    SubagentsChanged {
        agents: Vec<Subagent>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removed: Vec<String>,
    },
    Notice {
        level: NoticeLevel,
        message: String,
        /// Replaces the notice with this exact source; an empty message clears it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    OpenUrl {
        url: String,
        launch_url: Option<String>,
        instructions: Option<String>,
    },
    /// Replace this thread's composer text without submitting a prompt.
    EditorText {
        text: String,
    },
    /// Invalidate the cached native slash-command inventory.
    CommandsChanged,
    Compaction {
        active: bool,
        error: Option<String>,
    },
    Retry {
        attempt: u32,
        max_attempts: u32,
        error: String,
    },
}

/// How far back cumulative tool updates and edit-interleaved deltas may
/// look for an unsent event, so coalescing stays linear in pending events.
const COALESCE_SCAN: usize = 256;

/// What [`LiveEvent::fold_into`] did with an event.
#[derive(Debug, PartialEq)]
pub enum Fold {
    /// It can't be merged; keep it as a new event after the pending ones.
    Kept(LiveEvent),
    /// It was merged into the pending event `back` places before the newest
    /// (0: the newest), whose JSON encoding lost `removed` bytes and gained
    /// `added`, string escaping included.
    Merged {
        back: usize,
        removed: usize,
        added: usize,
    },
}

/// Bytes `text` takes inside a JSON string, escapes included (as encoded by
/// `serde_json`), without the quotes.
pub fn json_text_len(text: &str) -> usize {
    text.bytes()
        .map(|b| match b {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 2,
            0x00..=0x1f => 6,
            _ => 1,
        })
        .sum()
}

fn is_edit_tool(name: &str) -> bool {
    matches!(name.rsplit(['.', ':', '/']).next(), Some("edit" | "apply_patch"))
}

/// Counts a value's complete JSON encoding without allocating a copy.
/// Running-tool arguments may contain nested previews and roster rows carry
/// arbitrary text, so string-length estimates are not sufficient for the
/// delivery buffers' exact byte accounting.
fn json_len<T: Serialize + ?Sized>(value: &T) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

impl LiveEvent {
    /// Folds `self` into events that are still waiting to be delivered,
    /// oldest first. `None` entries are barriers (snapshots, live-state
    /// resets, positioned changes): nothing merges across them. Applying
    /// the pending events after a merge gives exactly the state applying
    /// them and `self` would:
    ///
    /// - `stream_delta` appends to the newest pending delta of the same
    ///   message, block and kind, crossing only edit/apply_patch starts.
    ///   The first delta is never moved ahead of its original position.
    /// - edit/apply_patch `tool_started` replaces the newest pending start
    ///   of the same call and name, unless output or an end for that call,
    ///   a different name for that call, or a process change intervenes.
    /// - `tool_output` is cumulative: it replaces the newest pending output
    ///   of the same call, unless that call started or ended, or the agent
    ///   process changed, after it.
    /// - `subagents_changed` merges into the newest pending one, unless a
    ///   whole roster (`subagents`, `agent_controls`) intervenes: rows replace
    ///   rows by id or are appended, and removals drop pending rows.
    pub fn fold_into<'a, I>(self, pending: I) -> Fold
    where
        I: IntoIterator<Item = Option<&'a mut LiveEvent>>,
        I::IntoIter: DoubleEndedIterator,
    {
        let newest_first = pending.into_iter().rev();
        match self {
            LiveEvent::StreamDelta {
                message_id,
                block,
                kind,
                text,
            } => {
                for (back, event) in newest_first.take(COALESCE_SCAN).enumerate() {
                    match event {
                        Some(LiveEvent::StreamDelta {
                            message_id: m,
                            block: b,
                            kind: k,
                            text: pending,
                        }) if *m == message_id && *b == block && *k == kind => {
                            pending.push_str(&text);
                            // Appending to a JSON string adds exactly the
                            // escaped bytes of the appended text.
                            return Fold::Merged {
                                back,
                                removed: 0,
                                added: json_text_len(&text),
                            };
                        }
                        Some(LiveEvent::ToolStarted { tool })
                            if is_edit_tool(&tool.name) => {}
                        _ => break,
                    }
                }
                Fold::Kept(LiveEvent::StreamDelta {
                    message_id,
                    block,
                    kind,
                    text,
                })
            }
            LiveEvent::ToolStarted { tool } if is_edit_tool(&tool.name) => {
                for (back, event) in newest_first.take(COALESCE_SCAN).enumerate() {
                    let Some(event) = event else { break };
                    match event {
                        LiveEvent::ToolStarted { tool: pending }
                            if pending.call_id == tool.call_id =>
                        {
                            if pending.name != tool.name {
                                break;
                            }
                            let removed = json_len(pending);
                            let added = json_len(&tool);
                            *pending = tool;
                            return Fold::Merged { back, removed, added };
                        }
                        LiveEvent::Process { .. } => break,
                        LiveEvent::ToolOutput { call_id, .. }
                        | LiveEvent::ToolEnded { call_id, .. }
                            if *call_id == tool.call_id => break,
                        _ => {}
                    }
                }
                Fold::Kept(LiveEvent::ToolStarted { tool })
            }
            LiveEvent::ToolOutput { call_id, output } => {
                for (back, event) in newest_first.take(COALESCE_SCAN).enumerate() {
                    let Some(event) = event else { break };
                    match event {
                        LiveEvent::ToolOutput {
                            call_id: id,
                            output: pending,
                        } if *id == call_id => {
                            let removed = json_text_len(pending);
                            let added = json_text_len(&output);
                            *pending = output;
                            return Fold::Merged {
                                back,
                                removed,
                                added,
                            };
                        }
                        LiveEvent::Process { .. } => break,
                        LiveEvent::ToolStarted { tool } if tool.call_id == call_id => break,
                        LiveEvent::ToolEnded { call_id: id, .. } if *id == call_id => break,
                        _ => {}
                    }
                }
                Fold::Kept(LiveEvent::ToolOutput { call_id, output })
            }
            LiveEvent::SubagentsChanged { agents, removed } => {
                for (back, event) in newest_first.take(COALESCE_SCAN).enumerate() {
                    let Some(event) = event else { break };
                    match event {
                        LiveEvent::SubagentsChanged { agents: rows, removed: gone } => {
                            // Only these two fields change; `removed` is omitted when empty.
                            let len = |rows: &[Subagent], gone: &[String]| {
                                json_len(rows) + if gone.is_empty() { 0 } else { r#","removed":"#.len() + json_len(gone) }
                            };
                            let before = len(rows, gone);
                            // Removals apply before rows, in the pending event as in this one.
                            for id in removed {
                                rows.retain(|row| row.id != id);
                                if !gone.contains(&id) {
                                    gone.push(id);
                                }
                            }
                            for agent in agents {
                                match rows.iter_mut().find(|row| row.id == agent.id) {
                                    Some(row) => *row = agent,
                                    None => rows.push(agent),
                                }
                            }
                            return Fold::Merged { back, removed: before, added: len(rows, gone) };
                        }
                        LiveEvent::Subagents { .. } | LiveEvent::AgentControls { .. } => break,
                        _ => {}
                    }
                }
                Fold::Kept(LiveEvent::SubagentsChanged { agents, removed })
            }
            other => Fold::Kept(other),
        }
    }
}

impl StreamItem {
    /// The live event this item carries; `None` for every other item,
    /// which makes it a barrier for [`LiveEvent::fold_into`].
    pub fn live_mut(&mut self) -> Option<&mut LiveEvent> {
        match self {
            StreamItem::Thread(ThreadItem::Live { event }) => Some(event),
            _ => None,
        }
    }

    /// Appends `item` to undelivered `items`, folding a live text delta,
    /// cumulative edit start or tool output (see [`LiveEvent::fold_into`]).
    /// Returns the encoded bytes removed and added when it was folded,
    /// `None` when it was appended.
    pub fn push_folded(items: &mut Vec<StreamItem>, item: StreamItem) -> Option<(usize, usize)> {
        let StreamItem::Thread(ThreadItem::Live { event }) = item else {
            items.push(item);
            return None;
        };
        match event.fold_into(items.iter_mut().map(StreamItem::live_mut)) {
            Fold::Merged { removed, added, .. } => Some((removed, added)),
            Fold::Kept(event) => {
                items.push(StreamItem::Thread(ThreadItem::Live { event }));
                None
            }
        }
    }
}

/// Everything a client needs to show one thread: its summary, the newest
/// window of its timeline and its live state, all as of `position`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadSnapshot {
    pub thread: ThreadSummary,
    /// The newest items, oldest first, at most [`MAX_HISTORY_PAGE`].
    pub items: Vec<TimelineItem>,
    /// Pass to `threads.history` for the items before these; `None` when
    /// `items` starts at the beginning of the thread.
    pub before: Option<String>,
    pub position: Cursor,
    pub live: LiveState,
    /// The server-owned message queue as of `position`.
    #[serde(default)]
    pub queued: MessageQueue,
    /// The user prompts before `items`, oldest first: the newest
    /// [`MAX_TURN_MARKS`] of them. Empty when `before` is `None`. Earlier
    /// pages bring the prompts themselves; a client matches them by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turns: Vec<TurnMark>,
}

/// A user prompt in history not loaded yet: its timeline item and the start
/// of its text (at most [`TURN_MARK_PREVIEW_CHARS`] characters).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnMark {
    pub item_id: String,
    pub preview: String,
}

/// One page of older timeline items.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryPage {
    /// Oldest first.
    pub items: Vec<TimelineItem>,
    /// The next older page; `None` at the beginning of the thread.
    pub before: Option<String>,
}

/// One session binding of a thread: the native session behind one
/// conversation. A branch adds a binding; only the active one continues.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BindingInfo {
    pub binding_id: String,
    pub state: BindingStatus,
    /// The binding it was branched from, at that binding's history entry
    /// `branched_from_entry`.
    pub parent_binding_id: Option<String>,
    pub branched_from_entry: Option<String>,
    /// Milliseconds since the Unix epoch.
    pub created_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BindingStatus {
    /// The conversation that continues.
    Active,
    /// Replaced by a branch; readable, not usable.
    Superseded,
    /// Could not be resumed.
    Lost,
}

/// A history entry of a binding, for choosing where to branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntryInfo {
    pub entry_id: String,
    pub parent_id: Option<String>,
    /// `user_message`, `assistant_message`, `tool_result`, ...
    pub kind: String,
    /// A user message's text.
    pub text: Option<String>,
    /// On the binding's active branch.
    pub on_path: bool,
}

/// A thread's bindings and the entries of one of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BindingTree {
    /// Oldest first.
    pub bindings: Vec<BindingInfo>,
    pub binding_id: String,
    /// In append order.
    pub entries: Vec<EntryInfo>,
}

/// What `threads.branch` made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BranchResult {
    /// The new active binding.
    pub binding_id: String,
    /// The selected message's text, to edit and send again, when the agent
    /// returned it.
    pub editor_text: Option<String>,
}

// ---------------------------------------------------------------------------
// Streams
// ---------------------------------------------------------------------------

/// Why a durable stream started with a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotReason {
    /// The client didn't ask to resume.
    Initial,
    /// The journal no longer holds the changes after the requested position.
    Pruned,
    /// The requested position is ahead of this server's journal: the client
    /// remembers a different server, or the server's data was reset.
    Ahead,
    /// More changes than the server replays at once (see the connection's
    /// limits); a snapshot is cheaper.
    TooMany,
}

/// A stream to open. Every stream needs [`Scope::Read`], except `access`,
/// which needs [`Scope::Admin`], and `terminal`, which needs
/// [`Scope::Operate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "stream", rename_all = "snake_case")]
pub enum StreamRequest {
    /// Projects and inbox threads. Durable.
    Shell { after: Option<Cursor> },
    /// One thread, archived ones included. Durable.
    Thread {
        thread_id: String,
        after: Option<Cursor>,
    },
    /// [`ServerInfo`]. Latest state.
    Server,
    /// Gateway account, login, policy and usage status. Latest state.
    Gateway {},
    /// [`Settings`]. Latest state.
    Settings,
    /// Durable desired preferences, conflicts and projection status. Latest state.
    Preferences,
    /// A thread's uncommitted changes. Latest state.
    Workspace { thread_id: String },
    /// Connected client sessions. Latest state.
    Access,
    /// One PTY's output, input acknowledgement and line-discipline state.
    /// Durable: `after` is a byte offset into the decoded UTF-8 output (the
    /// same offsets as [`TerminalOutput`]). Needs the negotiated
    /// `terminal.stream` wire feature.
    Terminal {
        terminal_id: String,
        after: Option<Cursor>,
    },
}

impl StreamRequest {
    /// The `stream` tag this request serializes with (what the capability
    /// declarations name).
    pub fn name(&self) -> &'static str {
        match self {
            StreamRequest::Shell { .. } => "shell",
            StreamRequest::Thread { .. } => "thread",
            StreamRequest::Server => "server",
            StreamRequest::Gateway { .. } => "gateway",
            StreamRequest::Settings => "settings",
            StreamRequest::Preferences => "preferences",
            StreamRequest::Workspace { .. } => "workspace",
            StreamRequest::Access => "access",
            StreamRequest::Terminal { .. } => "terminal",
        }
    }

    pub fn scope(&self) -> Scope {
        match self {
            StreamRequest::Access => Scope::Admin,
            // As `terminal.read`: the stream observes and acknowledges input.
            StreamRequest::Terminal { .. } => Scope::Operate,
            StreamRequest::Shell { .. }
            | StreamRequest::Thread { .. }
            | StreamRequest::Server
            | StreamRequest::Gateway { .. }
            | StreamRequest::Settings
            | StreamRequest::Preferences
            | StreamRequest::Workspace { .. } => Scope::Read,
        }
    }
}

/// One item of an open stream. The variant always matches the request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "stream", content = "item", rename_all = "snake_case")]
// Keep boundary payloads inline rather than allocating a box for each snapshot.
#[allow(clippy::large_enum_variant)]
pub enum StreamItem {
    Shell(ShellItem),
    Thread(ThreadItem),
    Server(ServerInfo),
    Gateway(GatewayItem),
    Settings(Settings),
    Preferences(PreferencesSnapshot),
    Workspace(WorkspaceState),
    Access(Vec<ClientSession>),
    Terminal(TerminalItem),
}

/// The shell stream. It starts with a `snapshot` (fresh or resumed
/// streams that can't be replayed) or with the replayed changes, then a
/// `synced` marker, then live changes. Each change carries its journal
/// position; positions only grow, with gaps where the change concerned
/// something else.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
// Keep boundary payloads inline, as in `UiCommandResult`.
#[allow(clippy::large_enum_variant)]
pub enum ShellItem {
    Snapshot {
        reason: SnapshotReason,
        position: Cursor,
        projects: Vec<Project>,
        /// Inbox threads; archived threads aren't part of the shell.
        threads: Vec<ThreadSummary>,
    },
    /// A project was added or changed.
    Project { position: Cursor, project: Project },
    /// A project was removed: a cancelled clone, or a project whose folder
    /// is gone from this machine (its threads are deleted first).
    ProjectRemoved {
        position: Cursor,
        project_id: String,
    },
    /// An inbox thread was created or changed, or came back from the archive.
    Thread {
        position: Cursor,
        thread: ThreadSummary,
    },
    /// A thread left the inbox (archived).
    ThreadRemoved { position: Cursor, thread_id: String },
    /// Permanently removed from Noli; retained data cannot be restored.
    ThreadDeleted { position: Cursor, thread_id: String },
    /// A clone `projects.add` started has finished and its first thread
    /// exists: open it.
    CloneFinished {
        position: Cursor,
        project_id: String,
        thread_id: String,
    },
    /// Everything up to `position` has been delivered; what follows is live.
    Synced { position: Cursor },
}

/// The thread stream. It starts with a `snapshot`, or with the current
/// `live` state followed by the replayed changes; then `synced`, then live
/// changes. `live` items are ephemeral and have no position: a client that
/// misses some still gets the durable timeline item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
// Keep boundary payloads inline rather than allocating a box for each snapshot.
#[allow(clippy::large_enum_variant)]
pub enum ThreadItem {
    Snapshot {
        reason: SnapshotReason,
        snapshot: ThreadSnapshot,
    },
    /// The thread's summary changed.
    Summary {
        position: Cursor,
        thread: ThreadSummary,
    },
    /// The thread's server-owned message queue changed; replaces it.
    Queued {
        position: Cursor,
        queue: MessageQueue,
    },
    /// The thread was permanently deleted. When `reason` is present this is
    /// authoritative current state, replacing prior state and resetting the
    /// resume cursor to `position`, just like a snapshot.
    Deleted {
        position: Cursor,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<SnapshotReason>,
    },
    /// A timeline item was added or changed (upsert by `item.id`).
    Timeline {
        position: Cursor,
        item: TimelineItem,
    },
    /// The whole live state, sent when a resumed stream starts.
    LiveState {
        live: LiveState,
    },
    Live {
        event: LiveEvent,
    },
    Synced {
        position: Cursor,
    },
}

/// The terminal stream. A resumed stream continues with `output` starting
/// exactly at `after`; it starts with `reset` when there is no `after`, when
/// the ring no longer holds it (`pruned`) or when it is ahead (`ahead`).
/// Each `output` carries its end offset as its position; `reset` sets it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalItem {
    /// Replace everything rendered with `data`, the retained output ending
    /// at `offset`.
    Reset {
        reason: SnapshotReason,
        offset: Cursor,
        data: String,
    },
    /// Output ending at `offset`; it starts at `offset - data.len()`.
    /// `echo_fence`: every input sequence up to it was completely written to
    /// the PTY before the read that produced the end of `data`, so output
    /// it caused (an echo) may be in `data` or earlier output. A lower
    /// bound: echo of a later sequence may be present too.
    /// `discipline`: the PTY's line discipline read when this item was
    /// built, so a prompt arrives together with the mode it set (a
    /// `stty -echo` password prompt, a line editor switching to raw).
    Output {
        offset: Cursor,
        data: String,
        echo_fence: u64,
        discipline: TerminalDiscipline,
    },
    /// Latest input and line-discipline state; unpositioned, newest wins.
    Input(TerminalInputState),
    /// The shell exited and all output through `offset` was delivered. The
    /// stream then ends `completed`.
    Exited { offset: Cursor },
}

/// Input progress of one PTY lifetime. Sequences are those of
/// `terminal.write` / `terminal.interrupt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalInputState {
    /// Highest input sequence admitted in order (as
    /// [`TerminalOutput::input_sequence`]).
    pub accepted: u64,
    /// Highest sequence whose bytes were all written to the PTY.
    pub delivered: u64,
    /// Highest delivered sequence whose response is complete: output has been
    /// quiet for the adaptive window since delivery, or 64 ms passed. Output
    /// through the `offset` sent before this item reflects it. An interrupt
    /// settles every sequence it fenced.
    pub settled: u64,
    /// Highest sequence delivered while nothing would echo it: canonical
    /// mode with ECHO off (a password prompt). Raw-mode programs that draw
    /// their own echo (line editors) don't count.
    pub muted: u64,
    /// The PTY's current line discipline, read with tcgetattr.
    pub discipline: TerminalDiscipline,
}

/// What the kernel line discipline does with typed input right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalDiscipline {
    /// ICANON: the kernel edits the line (raw-mode editors clear it).
    pub canonical: bool,
    /// ECHO: the kernel echoes input. Off at password prompts and in raw-mode
    /// programs that draw their own echo.
    pub echo: bool,
    /// ECHOE: the kernel erases the previous character on VERASE.
    pub echo_erase: bool,
    /// VERASE, normally 0x7f; `None` when disabled.
    pub erase: Option<u8>,
}

/// A thread's uncommitted changes, re-read whenever its workspace changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceState {
    pub thread_id: String,
    pub changes: Vec<FileChange>,
    /// Digest of observed diff contents, including full untracked files. Not a timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_id: Option<String>,
    /// Local Git facts observed with this changes list; older peers omit this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<WorkspaceGitState>,
    /// Milliseconds since the Unix epoch.
    pub checked_ms: i64,
}

impl WorkspaceState {
    /// Includes contents even when filenames and line counts stayed the same.
    pub fn same_observation(&self, other: &Self) -> bool {
        self.thread_id == other.thread_id && self.changes == other.changes
            && self.content_id == other.content_id
            && match (&self.git, &other.git) {
                (Some(left), Some(right)) => left.same_observation(right),
                (None, None) => true,
                _ => false,
            }
    }
}

// ---------------------------------------------------------------------------
// Access
// ---------------------------------------------------------------------------

/// How a session proved who it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    /// Connected through the local server socket as its own OS user.
    PeerCredentials,
    /// A directionally approved application key, authenticated by mesh TLS.
    PairedKey,
    /// Presented a bearer token from the server's token store.
    Bearer,
}

/// One connected client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClientSession {
    pub session_id: String,
    /// What the client said it is, e.g. `Noli 0.1.0 on workstation`.
    pub client: String,
    pub method: AuthMethod,
    pub scopes: Vec<Scope>,
    /// Milliseconds since the Unix epoch.
    pub connected_ms: i64,
    /// The session asking.
    pub current: bool,
}

// ---------------------------------------------------------------------------
// Workspace inspection
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Untracked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileChange {
    /// Relative to the workspace root.
    pub path: String,
    pub kind: FileChangeKind,
    pub additions: u32,
    pub deletions: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileDiff {
    pub path: String,
    /// Unified diff text against `HEAD`; empty for a binary file.
    pub diff: String,
    pub binary: bool,
}

/// Bounded, ranked path discovery in the thread's actual workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceFileSearch {
    /// UTF-8 workspace-relative regular-file paths, at most 80.
    pub paths: Vec<String>,
    /// More matches exist, or a traversal budget/inaccessible subtree prevented
    /// a complete search. Intentionally excluded directories are not truncation.
    pub truncated: bool,
}

/// Read-only context inspection in the authenticated thread's workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkspaceContextRequest {
    File { path: String, line_start: Option<u32>, line_end: Option<u32> },
}

/// At most 128 KiB of UTF-8 context; truncation is explicit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceContext {
    pub kind: String,
    pub path: Option<String>,
    pub text: String,
    pub truncated: bool,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelOption {
    /// `provider/model`.
    pub id: String,
    pub name: String,
    pub provider: String,
    pub reasoning: bool,
    pub thinking_levels: Vec<String>,
    pub context_window: Option<u64>,
    #[serde(default)]
    pub context_pricing: Option<gateway::catalog::ContextPricing>,
    #[serde(default)]
    pub metadata: Option<gateway::catalog::ModelMetadata>,
    #[serde(default)]
    pub controls: Option<gateway::catalog::ModelControls>,
    #[serde(default)]
    pub strict_tools: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CommandOption {
    pub name: String,
    pub description: Option<String>,
    pub hint: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnAccepted {
    pub turn_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnCancelStatus {
    Cancelled,
    Delivered,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnCancelResult {
    pub status: TurnCancelStatus,
}

// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// Automatic storage retention. All rules are opt-in; branches and thread
/// history are retained when a worktree is removed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StorageCleanup {
    pub worktree_on_delete: bool,
    pub worktree_after_days: Option<u32>,
    pub worktree_on_merge: bool,
    pub worktree_unchanged: bool,
    pub browser_artifacts_after_days: Option<u32>,
    pub logs_after_days: Option<u32>,
}

/// Effective remote branch for one normalized historical repository key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteBranchPreference {
    /// Full remote-tracking ref, such as `refs/remotes/origin/main`.
    pub reference: String,
}

/// Effective task-card timing; seconds zero means Never.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskDismissalPreference {
    pub seconds: u32,
}

/// Width of the conversation transcript on this execution machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChatWidth {
    #[default]
    Comfortable,
    Wide,
    Full,
}

/// The server's settings. Secrets are never sent: only which kind is saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Settings {
    /// Position of the last settings change; `settings.patch` compares its
    /// `expected` revision with it.
    pub revision: Cursor,
    /// Transcript width; older settings use the comfortable layout.
    #[serde(default)]
    pub chat_width: ChatWidth,
    #[serde(default)]
    pub storage_cleanup: StorageCleanup,
    /// Selections shared across machines, keyed by normalized repository identity.
    #[serde(default)]
    pub remote_branch_preferences: BTreeMap<String, RemoteBranchPreference>,
    #[serde(default)]
    pub task_dismissal: Option<TaskDismissalPreference>,
    /// Default for new Git-project threads; older settings use worktrees.
    #[serde(default = "default_workspace")]
    pub default_workspace: WorkspaceKind,
    /// Populate submodules only in newly created/recreated worktrees.
    #[serde(default)]
    pub submodule_policy: SubmodulePolicy,
    /// Review new advisor feedback automatically on this execution machine.
    /// Disabled by default; does not enable or configure OMP's advisor.
    #[serde(default)]
    pub auto_respond_to_advisor: bool,
    /// Settle a thread when its pull/merge request merges. Default on.
    pub auto_settle_on_merge: bool,
    /// Settle a thread when its pull/merge request is closed unmerged.
    /// Default on.
    pub auto_settle_on_close: bool,
    /// Settle a thread after this many days without activity; `None` (the
    /// default) never does.
    pub auto_settle_after_days: Option<u32>,
    /// How often to fetch and re-check change requests, in seconds; 0 turns
    /// background refresh off. Default 60.
    pub refresh_interval_secs: u32,
    /// Default parent folder for new projects; `~` is expanded. `None` uses
    /// the home folder.
    pub project_base_dir: Option<String>,
    /// How Noli runs OMP.
    #[serde(default)]
    pub omp: OmpSettings,
    /// Where this server keeps secrets.
    pub secret_store: SecretStoreInfo,
}


#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SecretStoreInfo {
    pub kind: SecretStoreKind,
    /// For display, e.g. `macOS Keychain (service codes.noli)` or
    /// `/home/u/.noli/server/secrets.json (0600)`.
    pub location: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecretStoreKind {
    /// The OS keychain: macOS Keychain or the Secret Service.
    Keychain,
    /// A file only the server's user can read, chosen explicitly for
    /// machines without a keychain.
    File,
}

/// Stable logical ID of the default Noli-owned OMP profile.
pub const DEFAULT_OMP_PROFILE: &str = "default";
/// OMP's session-only effort selector: it picks a level per request.
pub const AUTO_THINKING: &str = "auto";

/// One active Oh My Pi environment and Noli-only model effort preferences.
/// Persistent model, effort and approval defaults belong to native OMP settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OmpSettings {
    /// Internal storage descriptors. Public settings exposes only the active descriptor;
    /// persisted historical descriptors exist solely to resume original native sessions.
    #[serde(default = "default_omp_profiles")]
    pub profiles: Vec<OmpProfile>,
    /// Internal identity of the sole active environment. Not user-selectable or patchable.
    #[serde(default = "default_omp_profile")]
    pub default_profile: String,
    /// Noli-only per-model effort preference used when a thread has not chosen one.
    #[serde(default)]
    pub model_thinking: BTreeMap<String, String>,
}

fn default_omp_profiles() -> Vec<OmpProfile> {
    vec![OmpProfile {
        id: DEFAULT_OMP_PROFILE.into(),
        name: "Oh My Pi".into(),
        source: OmpProfileSource::Managed,
        config_files: Vec::new(),
        enabled: true,
    }]
}

fn default_omp_profile() -> String {
    DEFAULT_OMP_PROFILE.into()
}


fn yes() -> bool {
    true
}

impl Default for OmpSettings {
    fn default() -> Self {
        Self {
            profiles: default_omp_profiles(),
            default_profile: default_omp_profile(),
            model_thinking: BTreeMap::new(),
        }
    }
}

impl OmpSettings {
    /// The profile `id` names; `None` is [`DEFAULT_OMP_PROFILE`].
    pub fn profile(&self, id: Option<&str>) -> Option<&OmpProfile> {
        let id = id.unwrap_or(DEFAULT_OMP_PROFILE);
        self.profiles.iter().find(|p| p.id == id)
    }

    /// The thinking level for a thread on `model` (`provider/model`) that
    /// has not chosen one; `None` lets OMP decide.
    pub fn thinking_for(&self, model: Option<&str>) -> Option<String> {
        model
            .and_then(|m| self.model_thinking.get(m))
            .cloned()
    }
}

/// Internal native storage descriptor, retained in the legacy-compatible serialized shape.
/// This is not a product-level profile or a selectable subscription environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OmpProfile {
    /// Stable id: lowercase letters, digits, `-` and `_`, starting with a
    /// letter or digit; at most 64 characters.
    pub id: String,
    /// Environment display name; not a picker choice.
    pub name: String,
    pub source: OmpProfileSource,
    /// Internal immutable native overlays (`PI_CONFIG_FILES`); import owns their paths.
    #[serde(default)]
    pub config_files: Vec<String>,
    /// Legacy persistence flag. The active environment must be enabled; historical
    /// native sessions remain resumable regardless of this old selection flag.
    #[serde(default = "yes")]
    pub enabled: bool,
}

/// Where a profile's OMP state lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OmpProfileSource {
    /// Private Noli-managed state, resolved from the stable profile ID.
    Managed,
    /// Legacy system default state, retained only for explicit import preview.
    Default,
    /// Legacy named profile, retained only for explicit import preview.
    Named { name: String },
    /// Legacy external directory, retained only for explicit import preview.
    AgentDir { path: String },
}

/// A change to a value that can also be removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Change<T> {
    Set(T),
    Clear,
}


/// Machine-only artifact and log retention, separate from durable worktree policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LocalStorageCleanup {
    pub browser_artifacts_after_days: Option<u32>,
    pub logs_after_days: Option<u32>,
}

/// Fields to change; absent fields keep their value. The server validates
/// the patch and the resulting settings before saving either.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_width: Option<ChatWidth>,
    /// Replaces machine-only artifact/log retention; absent keeps existing rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_cleanup: Option<LocalStorageCleanup>,
    /// Applies immediately to existing threads; does not change OMP settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_respond_to_advisor: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_base_dir: Option<Change<String>>,
    /// Replaces the OMP settings as a whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omp: Option<OmpSettings>,
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// Result of `projects.add`. `thread` is `None` only while a clone runs; the
/// shell stream sends `clone_finished` once the first thread exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectAdded {
    pub project: Project,
    /// The project's new thread; open it.
    pub thread: Option<ThreadSummary>,
}

/// One page of archived threads, most recently archived first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArchivedPage {
    pub threads: Vec<ThreadSummary>,
    /// The next page; `None` after the last.
    pub before: Option<String>,
}

/// What became of a mutation, by its [`CommandId`].
///
/// A server keeps every accepted command's identity (its id and
/// fingerprint) for as long as its journal exists, so a command id is never
/// run twice, however late the retry. Only the stored result expires, after
/// [`RECEIPT_RESULT_RETENTION_HOURS`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
// Keep boundary payloads inline rather than allocating a box for each snapshot.
#[allow(clippy::large_enum_variant)]
pub enum CommandStatus {
    /// The server never accepted a command with this id. Resending it is
    /// safe: it runs once.
    NotReceived,
    /// Accepted and still running.
    Running,
    Succeeded {
        result: UiCommandResult,
    },
    Failed {
        error: UiError,
    },
    /// Accepted and finished, but its result is no longer kept. Resending
    /// fails with `conflict/command.result_expired` and runs nothing; read
    /// the current state instead.
    Finished {
        succeeded: bool,
    },
}

/// How long the server keeps a finished mutation's result. Its identity is
/// kept forever.
pub const RECEIPT_RESULT_RETENTION_HOURS: u64 = 7 * 24;

/// One call: a command with what the server needs to run it exactly once.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommandRequest {
    /// Required for [`Effect::Mutate`] commands, refused on others.
    pub command_id: Option<CommandId>,
    /// The revision the client last saw of the command's [`Target`]; only
    /// for mutations of a project, a thread or the settings.
    /// Kill, interrupt and stop check this at dispatch without waiting for an
    /// in-flight mutation's aggregate lease, so emergency controls remain
    /// responsive. They do not hold an exclusive compare-and-swap lease.
    pub expected: Option<Cursor>,
    pub command: UiCommand,
}

impl CommandRequest {
    /// Checks the envelope against the command's [`CommandMeta`].
    pub fn validate(&self) -> Result<CommandMeta, EnvelopeError> {
        let meta = self.command.meta();
        match (meta.effect, &self.command_id) {
            (Effect::Mutate, None) => return Err(EnvelopeError::MissingCommandId),
            (Effect::Read | Effect::Refresh | Effect::Ephemeral, Some(_)) => {
                return Err(EnvelopeError::UnexpectedCommandId);
            }
            _ => {}
        }
        if self.expected.is_some()
            && (meta.effect != Effect::Mutate || meta.target.aggregate().is_none())
        {
            return Err(EnvelopeError::UnexpectedRevision);
        }
        Ok(meta)
    }

    /// The canonical JSON a receipt is bound to: the command and the
    /// expected revision, with object keys sorted. The same command id with
    /// a different fingerprint is a conflict, not a retry.
    pub fn fingerprint(&self) -> String {
        let mut value = serde_json::json!({
            "expected": self.expected,
            "command": self.command,
        });
        // `serde_json` keeps insertion order in this build (schemars enables
        // `preserve_order`), so sort explicitly.
        sort_keys(&mut value);
        value.to_string()
    }
}

fn sort_keys(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.sort_keys();
            map.values_mut().for_each(sort_keys);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(sort_keys),
        _ => {}
    }
}

/// Why a [`CommandRequest`] was refused before running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvelopeError {
    MissingCommandId,
    UnexpectedCommandId,
    UnexpectedRevision,
}

impl EnvelopeError {
    pub fn code(self) -> &'static str {
        match self {
            EnvelopeError::MissingCommandId => "command.id_required",
            EnvelopeError::UnexpectedCommandId => "command.id_unexpected",
            EnvelopeError::UnexpectedRevision => "command.revision_unexpected",
        }
    }
}

/// What a command does to server state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Changes nothing. Cancelling abandons it; retrying is always safe.
    Read,
    /// Re-reads outside state (tools, remotes) and updates what the server
    /// shows. Idempotent: no command id, safe to retry, finishes even if
    /// cancelled.
    Refresh,
    /// Changes state. Needs a command id; once accepted it finishes even if
    /// the call is cancelled or the connection drops.
    Mutate,
    /// Runtime-only state, with command-specific sequence acknowledgements.
    /// No durable receipt and no automatic replay after transport loss.
    Ephemeral,
}

/// What a command reads or changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The server as a whole: no single aggregate.
    Server,
    Settings,
    Project(String),
    Thread(String),
}

/// An aggregate whose revision a mutation can be checked against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aggregate<'a> {
    Settings,
    Project(&'a str),
    Thread(&'a str),
}

impl Target {
    pub fn aggregate(&self) -> Option<Aggregate<'_>> {
        match self {
            Target::Server => None,
            Target::Settings => Some(Aggregate::Settings),
            Target::Project(id) => Some(Aggregate::Project(id)),
            Target::Thread(id) => Some(Aggregate::Thread(id)),
        }
    }
}

/// How the server treats a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandMeta {
    pub name: &'static str,
    pub effect: Effect,
    pub scope: Scope,
    pub target: Target,
}

/// A server-owned interactive shell in a thread's workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalOpened {
    pub terminal_id: String,
    /// The secret every shell-integration mark of this terminal carries
    /// (`OSC 133 ; B|C ; noli=<mark> BEL`): the shell's own line editor is
    /// reading input (`B`) or a command line was accepted (`C`). Absent when
    /// the shell was started without integration (an unsupported shell, it
    /// was not requested, or an older server); clients then never predict
    /// echo outside the kernel's own echo. Marks without it are ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_mark: Option<String>,
}

/// Output offsets count bytes of decoded UTF-8, not raw PTY bytes.
/// A cursor older than the bounded buffer receives all retained output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalOutput {
    pub data: String,
    pub offset: u64,
    /// Last input sequence accepted in this PTY lifetime.
    pub input_sequence: u64,
    pub exited: bool,
}

/// `Ok` means admitted, either applied or held in the reorder window.
/// `sequence` is the highest sequence admitted in order, which may be lower
/// than the request's while it is held. Admission is not physical delivery
/// to the PTY.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalWritten {
    pub sequence: u64,
}

/// Public identities for one owning conversation; never a dial address or secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReferenceDestination {
    pub server_id: String,
    pub machine_id: String,
    pub thread_id: String,
    pub binding_id: String,
}

/// Target-issued read-only authority, bound to both machines and conversations.
/// The opaque identifier is public: possession alone never authorizes a read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadReferenceGrant {
    pub reference_id: String,
    pub source: ReferenceDestination,
    pub destination: ReferenceDestination,
    pub controller_id: String,
    pub controller_generation: String,
    pub expires_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceState { Pending, Active, Revoked, Expired, Unavailable }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReferenceStatus { pub state: ReferenceState }

/// Every command a client can call. One variant per command keeps the schema
/// closed: an unknown command name fails validation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "command")]
pub enum UiCommand {
    #[serde(rename = "diagnostics.get")]
    DiagnosticsGet { filter: DiagnosticsFilter },
    #[serde(rename = "diagnostics.export")]
    DiagnosticsExport { filter: DiagnosticsFilter },
    #[serde(rename = "diagnostics.capture")]
    DiagnosticsCapture { duration_minutes: u32 },
    /// Gateway administration; effect and scope depend on the operation.
    #[serde(rename = "gateway")]
    Gateway { request: GatewayRequest },
    #[serde(rename = "forge")]
    Forge { request: ForgeAccountsRequest },
    /// Native authorization is targeted to its authenticated connection owner.
    #[serde(rename = "forge.login")]
    ForgeLogin { request: ForgeLoginRequest },
    #[serde(rename = "tasks.coordination")]
    TaskCoordination { request: TaskCoordinationRequest },
    /// Reserved for authenticated Mesh replication, never ordinary UI dispatch.
    #[serde(rename = "gateway.sync")]
    GatewaySync { payload: GatewaySyncPayload },
    #[serde(rename = "context.reference_prepare")]
    ContextReferencePrepare { thread_id: String },
    #[serde(rename = "context.reference_delegate")]
    ContextReferenceDelegate { thread_id: String, destination: ReferenceDestination },
    #[serde(rename = "context.reference_activate")]
    ContextReferenceActivate { thread_id: String, source_machine_id: String, reference_id: String },
    #[serde(rename = "context.reference_revoke")]
    ContextReferenceRevoke { thread_id: String, reference_id: String },
    #[serde(rename = "context.reference_status")]
    ContextReferenceStatus { thread_id: String, reference_id: String },
    /// Reads at most 256 KiB of a retained file belonging to this thread.
    #[serde(rename = "attachments.read")]
    AttachmentsRead { thread_id: String, attachment_id: String, offset: u64 },
    /// Manages persistent native OMP configuration and private resources.
    #[serde(rename = "omp.control")]
    OmpControl { profile: String, request: NativeControlRequest },
    #[serde(rename = "session.native")]
    SessionNative { thread_id: String, action: noli_protocol::NativeSessionAction },
    #[serde(rename = "omp.sync_identity")]
    OmpSyncIdentity,
    #[serde(rename = "omp.sync_exchange")]
    OmpSyncExchange { payload: serde_json::Value },
    #[serde(rename = "terminal.open")]
    TerminalOpen {
        thread_id: String,
        cols: u16,
        rows: u16,
        /// Start zsh, bash or fish with Noli's shell integration, which marks
        /// when the shell's line editor reads input (see
        /// [`TerminalOpened::shell_mark`]). The user's startup files still load
        /// once each. Older servers ignore this and never integrate.
        #[serde(default = "shell_integration_default")]
        shell_integration: bool,
    },
    #[serde(rename = "terminal.write")]
    /// Raw bytes: UTF-8 for text, low-byte code units for xterm binary input.
    /// Sequences start at one; admission is bounded and duplicate delivery
    /// is prevented by the PTY's in-memory sequence state. Writes may arrive
    /// up to [`TERMINAL_INPUT_WINDOW`] sequences ahead of the admitted one;
    /// they are held and applied strictly in order.
    TerminalWrite {
        terminal_id: String,
        sequence: u64,
        data: Vec<u8>,
    },
    #[serde(rename = "terminal.interrupt")]
    /// Interrupts outside the paste queue and fences outstanding input.
    /// May skip up to [`TERMINAL_INPUT_WINDOW`] not-yet-admitted in-flight
    /// writes; held ones are discarded.
    TerminalInterrupt { terminal_id: String, sequence: u64 },
    #[serde(rename = "terminal.resize")]
    TerminalResize {
        terminal_id: String,
        cols: u16,
        rows: u16,
    },
    #[serde(rename = "terminal.close")]
    TerminalClose { terminal_id: String },
    #[serde(rename = "terminal.read")]
    TerminalRead { terminal_id: String, after: u64 },
    #[serde(rename = "agents.list")]
    AgentsList {
        thread_id: String,
        persisted: Option<bool>,
    },
    #[serde(rename = "agents.output")]
    AgentsOutput {
        thread_id: String,
        agent_id: String,
        /// Exclusive upper line bound; omitted means the newest page.
        offset: Option<u64>,
        /// Defaults to 200 lines, maximum 500. Text is also bounded to 64 KiB.
        limit: Option<u32>,
    },
    #[serde(rename = "agents.steer")]
    AgentsSteer {
        thread_id: String,
        agent_id: String,
        text: String,
    },
    #[serde(rename = "agents.follow_up")]
    AgentsFollowUp {
        thread_id: String,
        agent_id: String,
        text: String,
    },
    #[serde(rename = "agents.turn")]
    AgentsTurn {
        thread_id: String,
        agent_id: String,
        text: String,
        agent: Option<String>,
    },
    #[serde(rename = "agents.kill")]
    AgentsKill { thread_id: String, agent_id: String },
    /// Cancels one running background job of the thread's agent.
    #[serde(rename = "jobs.cancel")]
    JobsCancel { thread_id: String, job_id: String },
    /// What this server's machine is and has.
    #[serde(rename = "server.info")]
    ServerInfo,
    /// Detects `omp`, `git` and the provider tools again.
    #[serde(rename = "server.rescan")]
    ServerRescan,

    /// Explicitly prepares Noli's private OMP runtime and bridge. Returns at
    /// once; progress is published through `ServerInfo.omp_setup.install`.
    #[serde(rename = "omp.install")]
    OmpInstall,
    /// Read-only upstream stable-release check for this machine's OMP.
    #[serde(rename = "omp.update_check")]
    OmpUpdateCheck,
    /// Explicitly authorizes updating this machine's OMP. Progress is streamed;
    /// custom executables are rejected and existing sessions are not restarted.
    #[serde(rename = "omp.update")]
    OmpUpdate,
    /// Explicitly prepares and atomically activates compatible OMP and bridge releases.
    #[serde(rename = "omp.update_pair")]
    OmpUpdatePair,
    /// Read-only GitHub stable release check for this machine's Noli bridge.
    #[serde(rename = "bridge.update_check")]
    BridgeUpdateCheck,
    /// Explicitly installs a compatible stable bridge release for new sessions.
    #[serde(rename = "bridge.update")]
    BridgeUpdate,
    /// Read-only upstream stable-release check for the private Codex CLI.
    #[serde(rename = "codex.update_check")]
    CodexUpdateCheck,
    /// Explicitly installs the current stable Codex CLI without restarting sessions.
    #[serde(rename = "codex.update")]
    CodexUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation_id: Option<String>,
    },
    /// Read-only upstream stable-release check for the private Claude Code CLI.
    #[serde(rename = "claude_code.update_check")]
    ClaudeCodeUpdateCheck,
    /// Explicitly installs the current stable Claude Code CLI without restarting sessions.
    #[serde(rename = "claude_code.update")]
    ClaudeCodeUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation_id: Option<String>,
    },

    #[serde(rename = "settings.get")]
    SettingsGet,
    #[serde(rename = "settings.patch")]
    SettingsPatch { patch: SettingsPatch },
    #[serde(rename = "preferences.get")]
    PreferencesGet,
    #[serde(rename = "preferences.apply")]
    PreferencesApply { request: PreferencesApply },
    #[serde(rename = "tasks.dispatcher")]
    TaskDispatcher { project_id: String },
    #[serde(rename = "tasks.dispatcher_stop")]
    TaskDispatcherStop { project_id: String },
    #[serde(rename = "tasks.dispatcher_resume")]
    TaskDispatcherResume { project_id: String, expected_epoch: u64 },

    /// What became of a mutation. Ask after a call's connection dropped
    /// before its result arrived.
    #[serde(rename = "commands.status")]
    CommandsStatus { command_id: CommandId },

    /// Ends another client's session: its connection closes and its
    /// credential stops working. The calling session can't revoke itself.
    #[serde(rename = "access.revoke")]
    AccessRevoke { session_id: String },

    /// This machine's Mesh controllers with each one's observed role, kind
    /// and presence. Host-local: refused for Mesh callers.
    #[serde(rename = "mesh.controllers")]
    MeshControllers,

    /// Lists folders on the server's machine. `path` may start with `~`.
    #[serde(rename = "fs.list_folders")]
    FsListFolders { path: String },

    /// Creates a project and its first thread, and returns both; the UI opens
    /// the thread. For a clone, the project is returned at once with
    /// `clone: Running`; the thread starts when the clone finishes. Adding a
    /// folder that is already a project returns that project with a new
    /// thread in it. There are no threads outside a project.
    #[serde(rename = "projects.add")]
    ProjectsAdd {
        source: ProjectSource,
        settings: ThreadSettings,
    },
    /// Retries a failed clone.
    #[serde(rename = "projects.retry_clone")]
    ProjectsRetryClone { project_id: String },
    /// Stops a running clone and removes the project and its partial folder.
    #[serde(rename = "projects.cancel_clone")]
    ProjectsCancelClone { project_id: String },
    /// Local and remote-tracking branches of a Git project.
    #[serde(rename = "projects.branches")]
    ProjectsBranches { project_id: String },
    /// Discovers a local project icon without changing project state.
    #[serde(rename = "projects.icon")]
    ProjectsIcon { project_id: String },
    /// Imports validated thumbnails into the repository fallback cache only.
    #[serde(rename = "projects.icon_cache")]
    ProjectsIconCache {
        project_id: String,
        /// Validated generated PNGs only; original source bytes are never sent.
        asset: ProjectIconAsset,
        #[serde(default)]
        /// Previous shared source hash, guarding against delayed replacement.
        replaces_source_hash: Option<String>,
        #[serde(default)]
        /// Removes only the matching shared record, never checkout/forge sources.
        removed: Option<bool>,
    },

    /// Looks up a repository using an explicitly selected native account.
    #[serde(rename = "sources.lookup")]
    SourcesLookup {
        origin: ForgeOriginId,
        account: ForgeAccountId,
        repository: String,
    },

    /// Archived threads, most recently archived first. `limit` defaults to
    /// and is capped at [`MAX_HISTORY_PAGE`].
    #[serde(rename = "threads.list_archived")]
    ThreadsListArchived {
        before: Option<String>,
        limit: Option<u32>,
    },
    #[serde(rename = "tasks.start")]
    TasksStart { request: TaskStartRequest },
    #[serde(rename = "tasks.resume")]
    TasksResume { project_id: String, attempt_id: TaskAttemptId },
    #[serde(rename = "tasks.compensate")]
    TasksCompensate { project_id: String, attempt_id: TaskAttemptId },
    #[serde(rename = "tasks.list")]
    TasksList { project_id: String, issue: ForgeResourceHandle },
    #[serde(rename = "tasks.attempt_status")]
    TaskAttemptStatus { attempt_id: TaskAttemptId },
    #[serde(rename = "tasks.attempt_history")]
    TaskAttemptHistory { request: TaskAttemptListRequest },
    #[serde(rename = "tasks.attempt_stop")]
    TaskAttemptStop { request: TaskAttemptStopRequest },
    #[serde(rename = "tasks.handoff")]
    TaskHandoff { request: TaskHandoffRequest },
    #[serde(rename = "tasks.handoff_record")]
    TaskHandoffRecord { handoff: TaskHandoff, destination_machine_id: String },
    #[serde(rename = "tasks.continue")]
    TaskContinue { request: TaskContinueRequest },
    #[serde(rename = "tasks.acceptance_observe")]
    TaskAcceptanceObserve { request: TaskAcceptanceRequest },
    /// Starts a thread in a project, or a standalone temporary workspace.
    #[serde(rename = "threads.create")]
    ThreadsCreate {
        /// `None` starts without a project; worktree/base must be unset.
        project_id: Option<String>,
        title: Option<String>,
        /// Work in a new Git worktree instead of the project checkout.
        worktree: bool,
        /// Full ref of the branch the worktree starts from, as listed by
        /// `projects.branches` (`refs/remotes/origin/main`); `None` uses the
        /// project checkout's `HEAD`. Ignored without `worktree`.
        #[serde(default)]
        base: Option<String>,
        settings: ThreadSettings,
    },
    /// Timeline items older than a snapshot or an earlier page. `limit`
    /// defaults to and is capped at [`MAX_HISTORY_PAGE`].
    #[serde(rename = "threads.history")]
    ThreadsHistory {
        thread_id: String,
        before: String,
        limit: Option<u32>,
    },
    /// The thread's bindings (oldest first) and the history entries of
    /// `binding_id` (default: the current binding), to choose a branch point
    /// or a superseded conversation to read.
    #[serde(rename = "threads.bindings")]
    ThreadsBindings {
        thread_id: String,
        binding_id: Option<String>,
    },
    /// One binding's conversation, read-only: the newest page when `before`
    /// is `None`. `limit` as for `threads.history`.
    #[serde(rename = "threads.binding_history")]
    ThreadsBindingHistory {
        thread_id: String,
        binding_id: String,
        before: Option<String>,
        limit: Option<u32>,
    },
    /// Starts a new native session from the conversation up to the parent
    /// of `entry_id`, a user message of the current binding, and makes it
    /// the thread's conversation. The old one stays readable. Fails with
    /// `conflict/turn_running` while work runs and
    /// `conflict/branch_cancelled` when the agent refused; neither changes
    /// anything.
    #[serde(rename = "threads.branch")]
    ThreadsBranch { thread_id: String, entry_id: String },
    #[serde(rename = "threads.rename")]
    ThreadsRename { thread_id: String, title: String },
    /// Dismisses this exact list on the active conversation, regardless of status.
    #[serde(rename = "threads.dismiss_tasks")]
    ThreadsDismissTasks {
        thread_id: String,
        binding_id: String,
        tasks: Vec<TaskListItem>,
    },
    /// Removes the thread from the inbox and stops its agent. Its history is
    /// kept and readable from the archive page.
    #[serde(rename = "threads.archive")]
    ThreadsArchive { thread_id: String },
    /// Deletes the thread logically, retaining its workspace and event log.
    #[serde(rename = "threads.delete")]
    ThreadsDelete { thread_id: String },
    /// Returns an archived thread to the inbox, settled or not as it was.
    #[serde(rename = "threads.unarchive")]
    ThreadsUnarchive { thread_id: String },
    #[serde(rename = "threads.settle")]
    ThreadsSettle { thread_id: String },
    /// Cancels one pending request without interrupting the agent. A stale ID cannot cancel a replacement.
    #[serde(rename = "threads.cancel_finish")]
    ThreadsCancelFinish { thread_id: String, request_id: String },
    #[serde(rename = "threads.approve_open")]
    ThreadsApproveOpen { thread_id: String, request_id: String },
    #[serde(rename = "threads.dismiss_open")]
    ThreadsDismissOpen { thread_id: String, request_id: String },
    /// Moves a settled thread back to the active list. Automatic settling
    /// then waits until the thread has new activity.
    #[serde(rename = "threads.unsettle")]
    ThreadsUnsettle { thread_id: String },
    /// Hides the thread without stopping native work until `until_ms`.
    #[serde(rename = "threads.snooze")]
    ThreadsSnooze { thread_id: String, until_ms: i64 },
    /// Clears the visibility overlay without restarting native work.
    #[serde(rename = "threads.unsnooze")]
    ThreadsUnsnooze { thread_id: String },
    #[serde(rename = "threads.set_auto_settle")]
    ThreadsSetAutoSettle { thread_id: String, enabled: bool },
    /// Links a pull/merge request by URL, or by number in the thread's own
    /// repository.
    #[serde(rename = "threads.link_change")]
    ThreadsLinkChange {
        thread_id: String,
        reference: String,
    },
    #[serde(rename = "threads.unlink_change")]
    ThreadsUnlinkChange {
        thread_id: String,
        forge: ForgeKind,
        host: String,
        repository: String,
        number: u64,
    },
    /// Fetches now and re-reads the thread's change requests.
    #[serde(rename = "threads.refresh_remote")]
    ThreadsRefreshRemote { thread_id: String },
    #[serde(rename = "threads.mark_read")]
    ThreadsMarkRead { thread_id: String },
    #[serde(rename = "threads.resolve_attention")]
    ThreadsResolveAttention { thread_id: String },

    /// Sends text and pictures to the agent, starting or resuming it if needed.
    /// While a turn runs, `steer` and `follow_up` queue them instead.
    #[serde(rename = "turns.send")]
    TurnsSend {
        thread_id: String,
        turn_id: String,
        text: String,
        /// The original user-authored prefix before the readable context appendix.
        #[serde(default)]
        context_source: Option<String>,
        #[serde(default)]
        images: Vec<ImageAttachment>,
        delivery: PromptDelivery,
    },
    /// Cancels a saved send before its atomic transfer to the native outbox.
    /// Native delivery without identity-addressed cancellation returns unknown.
    #[serde(rename = "turns.cancel")]
    TurnsCancel { thread_id: String, turn_id: String },
    /// Stops the running turn. Unlike cancelling a call, this stops the
    /// agent's work. A non-empty message queue is held until `queued.resume`.
    #[serde(rename = "turns.interrupt")]
    TurnsInterrupt { thread_id: String },
    /// Appends a message to the server-owned queue. It starts as a new turn
    /// after the active run; when nothing runs and the queue is not held it
    /// starts at once.
    #[serde(rename = "queued.add")]
    QueuedAdd {
        thread_id: String,
        id: String,
        text: String,
        /// The original user-authored prefix before the readable context appendix.
        #[serde(default)]
        context_source: Option<String>,
        #[serde(default)]
        images: Vec<ImageAttachment>,
    },
    /// Replaces a queued message's content in place. A message that already
    /// started or was removed fails with `conflict/queued.gone`.
    #[serde(rename = "queued.edit")]
    QueuedEdit {
        thread_id: String,
        id: String,
        expected_revision: u64,
        text: String,
        #[serde(default)]
        context_source: Option<String>,
        #[serde(default)]
        images: Vec<ImageAttachment>,
    },
    /// Moves a queued message before `before_id`, or to the end when `None`.
    #[serde(rename = "queued.move")]
    QueuedMove {
        thread_id: String,
        id: String,
        expected_revision: u64,
        #[serde(default)]
        before_id: Option<String>,
    },
    #[serde(rename = "queued.remove")]
    QueuedRemove { thread_id: String, id: String, expected_revision: u64 },
    /// Takes a queued message out of the queue and steers the running turn
    /// with it. Fails with `conflict/turn_not_running` when nothing runs.
    #[serde(rename = "queued.steer")]
    QueuedSteer { thread_id: String, id: String, expected_revision: u64, turn_id: String },
    /// Clears the queue's hold and starts the first message when idle.
    #[serde(rename = "queued.resume")]
    QueuedResume { thread_id: String },
    /// Answering a request that is no longer live fails with
    /// `conflict/input.not_live`.
    #[serde(rename = "inputs.answer")]
    InputsAnswer {
        thread_id: String,
        request_id: String,
        answer: InputAnswer,
    },
    /// Transient partial draft for a live timed form; never resolves the input.
    #[serde(rename = "inputs.activity")]
    InputsActivity {
        thread_id: String,
        request_id: String,
        answers: Vec<AskAnswer>,
    },

    #[serde(rename = "session.commands")]
    SessionCommands { thread_id: String },
    #[serde(rename = "session.set_model")]
    /// Switches the model. `profile` (an [`OmpProfile`] id) also moves the
    /// thread to that profile, which fails with
    /// `conflict/thread.profile_locked` once the agent has started.
    SessionSetModel {
        thread_id: String,
        /// `None` clears the selection and resolves the Gateway Main role on launch.
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
    },
    #[serde(rename = "session.set_thinking")]
    SessionSetThinking { thread_id: String, level: String },
    #[serde(rename = "session.set_auto_compaction")]
    SessionSetAutoCompaction { thread_id: String, enabled: Option<bool> },
    #[serde(rename = "session.set_extended_context")]
    SessionSetExtendedContext { thread_id: String, enabled: Option<bool> },
    #[serde(rename = "session.set_prewalk")]
    SessionSetPrewalk { thread_id: String, prewalk: Option<gateway::policy::PrewalkOverride> },
    /// Changing the approval mode restarts the agent process.
    #[serde(rename = "session.set_approval")]
    SessionSetApproval {
        thread_id: String,
        approval: ApprovalMode,
    },
    #[serde(rename = "session.compact")]
    SessionCompact { thread_id: String },
    #[serde(rename = "session.handoff")]
    SessionHandoff { thread_id: String },
    #[serde(rename = "session.stop")]
    SessionStop { thread_id: String },

    /// Literal case-insensitive substring/fuzzy path search; no agent startup
    /// or file-body reads. The query is at most 256 UTF-8 bytes, without NUL.
    #[serde(rename = "workspace.search_files")]
    WorkspaceSearchFiles { thread_id: String, query: String },
    #[serde(rename = "workspace.context")]
    WorkspaceContext { thread_id: String, request: WorkspaceContextRequest },
    #[serde(rename = "forge.resources")]
    ForgeResources { thread_id: String, request: ForgeResourcesRequest },
    #[serde(rename = "forge.issues")]
    ForgeIssues { owner: ForgeReadOwner, request: ForgeIssuesRequest },
    #[serde(rename = "forge.releases")]
    ForgeReleases { owner: ForgeReadOwner, request: ForgeReleasesRequest },
    #[serde(rename = "forge.release_assets")]
    ForgeReleaseAssets { owner: ForgeReadOwner, request: ForgeReleaseAssetRequest },
    #[serde(rename = "forge.issue_drafts")]
    ForgeIssueDrafts { owner: ForgeReadOwner, request: ForgeIssueDraftRequest },
    #[serde(rename = "forge.issue_write_read")]
    ForgeIssueWriteRead { owner: ForgeReadOwner, target: ForgeResourceHandle, comments: bool },
    #[serde(rename = "forge.ci")]
    ForgeCi { owner: ForgeReadOwner, request: ForgeCiRequest },
    #[serde(rename = "forge.boards")]
    ForgeBoards { owner: ForgeReadOwner, request: ForgeBoardsRequest },
    #[serde(rename = "forge.ci_data")]
    ForgeCiData { owner: ForgeReadOwner, request: ForgeCiDataRequest },
    #[serde(rename = "forge.ci_actions")]
    ForgeCiActions { owner: ForgeReadOwner, request: ForgeCiActionsRequest },
    #[serde(rename = "forge.reviews")]
    ForgeReviews { owner: ForgeReadOwner, request: ForgeReviewsRequest },
    #[serde(rename = "forge.merge_preview")]
    ForgeMergePreview { owner: ForgeReadOwner, request: ForgeMergePreviewRequest },
    #[serde(rename = "forge.mutations")]
    ForgeMutations { thread_id: String, request: ForgeMutationsRequest },
    #[serde(rename = "forge.approvals")]
    ForgeApprovals { subject: ForgeApprovalSubject, request: ForgeApprovalsRequest },
    #[serde(rename = "forge.proxy")]
    ForgeProxy { request: ForgeProxyRequest },
    #[serde(rename = "tasks.watches")]
    TaskWatches { thread_id: String },
    #[serde(rename = "tasks.watch_install")]
    TaskWatchInstall { thread_id: String, target: WatchTarget },
    #[serde(rename = "tasks.watch_control")]
    TaskWatchControl { thread_id: String, watch_id: String, action: WatchAction },
    #[serde(rename = "tasks.watch_allowlist")]
    TaskWatchAllowlist { project_id: String, users: Option<Vec<String>> },
    #[serde(rename = "task.progress")]
    TaskProgress { thread_id: String, request: TaskProgressRequest },
    #[serde(rename = "tasks.schedules")]
    TaskSchedules { request: ScheduleRequest },
    /// One file's diff in a thread's workspace. The list of changed files
    /// comes from the `workspace` stream.
    #[serde(rename = "workspace.diff")]
    WorkspaceDiff { thread_id: String, path: String },
    /// Generate and create a local commit from the workspace changes. Never pushes.
    #[serde(rename = "workspace.commit")]
    WorkspaceCommit { thread_id: String },
    /// Local-only Git discovery, including folders initialized externally.
    #[serde(rename = "workspace.git")]
    WorkspaceGit { thread_id: String },
    #[serde(rename = "workspace.refresh_git")]
    WorkspaceRefreshGit { thread_id: String },
    #[serde(rename = "workspace.git_action")]
    WorkspaceGitAction { thread_id: String, request: GitActionRequest },
    /// Bind an SSH alias/unknown remote to its actual forge and web repository.
    /// Stored only in this checkout's Git configuration; never credentials.
    #[serde(rename = "workspace.configure_forge")]
    WorkspaceConfigureForge {
        thread_id: String,
        remote: String,
        forge: ForgeKind,
        web_url: String,
    },
}

impl UiCommand {
    /// How the server treats this command. Exhaustive: a new command doesn't
    /// compile until it is classified.
    pub fn meta(&self) -> CommandMeta {
        use Effect::{Ephemeral, Mutate, Read, Refresh};
        use Scope::{Admin, Operate};
        let thread = |id: &String| Target::Thread(id.clone());
        let project = |id: &String| Target::Project(id.clone());
        let (name, effect, scope, target) = match self {
            UiCommand::DiagnosticsGet { .. } => ("diagnostics.get", Read, Admin, Target::Server),
            UiCommand::DiagnosticsExport { .. } => ("diagnostics.export", Read, Admin, Target::Server),
            UiCommand::DiagnosticsCapture { .. } => ("diagnostics.capture", Ephemeral, Admin, Target::Server),
            UiCommand::Gateway { request } => return request.meta(),
            UiCommand::Forge { request } => return request.meta(),
            UiCommand::ForgeLogin { request } => return request.meta(),
            UiCommand::TaskCoordination { request } => return request.meta(),
            UiCommand::GatewaySync { .. } => ("gateway.sync", Ephemeral, Admin, Target::Server),
            UiCommand::AttachmentsRead { thread_id, .. } =>
                ("attachments.read", Read, Scope::Read, thread(thread_id)),
            UiCommand::OmpSyncIdentity => ("omp.sync_identity", Read, Admin, Target::Server),
            UiCommand::OmpSyncExchange { .. } => ("omp.sync_exchange", Ephemeral, Admin, Target::Server),
            UiCommand::SessionNative { thread_id, .. } =>
                ("session.native", Ephemeral, Operate, thread(thread_id)),
            UiCommand::OmpControl { request, .. } => {
                let effect = match request {
                    NativeControlRequest::Settings
                    | NativeControlRequest::RuntimePaths
                    | NativeControlRequest::ContentStatus
                    | NativeControlRequest::Resources { .. }
                    | NativeControlRequest::ReadResource { .. }
                    | NativeControlRequest::SyncStatus => Read,
                    NativeControlRequest::Apply { .. }
                    | NativeControlRequest::WriteResource { .. }
                    | NativeControlRequest::Workflow { .. }
                    | NativeControlRequest::SyncResolve { .. } => Ephemeral,
                    _ => Mutate,
                };
                ("omp.control", effect, Admin, Target::Server)
            }
            UiCommand::TerminalOpen { thread_id, .. } => {
                ("terminal.open", Mutate, Operate, thread(thread_id))
            }
            UiCommand::TerminalWrite { .. } => {
                ("terminal.write", Ephemeral, Operate, Target::Server)
            }
            UiCommand::TerminalInterrupt { .. } => {
                ("terminal.interrupt", Ephemeral, Operate, Target::Server)
            }
            UiCommand::TerminalResize { .. } => {
                ("terminal.resize", Mutate, Operate, Target::Server)
            }
            UiCommand::TerminalClose { .. } => ("terminal.close", Mutate, Operate, Target::Server),
            UiCommand::TerminalRead { .. } => ("terminal.read", Read, Operate, Target::Server),
            UiCommand::AgentsList { thread_id, .. } => {
                ("agents.list", Read, Scope::Read, thread(thread_id))
            }
            UiCommand::AgentsOutput { thread_id, .. } => {
                ("agents.output", Read, Scope::Read, thread(thread_id))
            }
            UiCommand::AgentsSteer { thread_id, .. } => {
                ("agents.steer", Mutate, Operate, thread(thread_id))
            }
            UiCommand::AgentsFollowUp { thread_id, .. } => {
                ("agents.follow_up", Mutate, Operate, thread(thread_id))
            }
            UiCommand::AgentsTurn { thread_id, .. } => {
                ("agents.turn", Mutate, Operate, thread(thread_id))
            }
            UiCommand::AgentsKill { thread_id, .. } => {
                ("agents.kill", Mutate, Operate, thread(thread_id))
            }
            UiCommand::JobsCancel { thread_id, .. } => {
                ("jobs.cancel", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ServerInfo => ("server.info", Read, Scope::Read, Target::Server),
            UiCommand::ServerRescan => ("server.rescan", Refresh, Scope::Read, Target::Server),
            UiCommand::OmpInstall => ("omp.install", Mutate, Admin, Target::Server),
            UiCommand::OmpUpdateCheck => ("omp.update_check", Refresh, Scope::Read, Target::Server),
            UiCommand::OmpUpdate => ("omp.update", Mutate, Admin, Target::Server),
            UiCommand::OmpUpdatePair => ("omp.update_pair", Mutate, Admin, Target::Server),
            UiCommand::BridgeUpdateCheck => ("bridge.update_check", Refresh, Scope::Read, Target::Server),
            UiCommand::BridgeUpdate => ("bridge.update", Mutate, Admin, Target::Server),
            UiCommand::CodexUpdateCheck => ("codex.update_check", Refresh, Scope::Read, Target::Server),
            UiCommand::CodexUpdate { .. } => ("codex.update", Mutate, Admin, Target::Server),
            UiCommand::ClaudeCodeUpdateCheck => ("claude_code.update_check", Refresh, Scope::Read, Target::Server),
            UiCommand::ClaudeCodeUpdate { .. } => ("claude_code.update", Mutate, Admin, Target::Server),
            UiCommand::SettingsGet => ("settings.get", Read, Scope::Read, Target::Settings),
            UiCommand::SettingsPatch { .. } => ("settings.patch", Mutate, Admin, Target::Settings),
            UiCommand::PreferencesGet => ("preferences.get", Read, Scope::Read, Target::Settings),
            UiCommand::PreferencesApply { .. } => ("preferences.apply", Mutate, Admin, Target::Settings),
            UiCommand::TaskDispatcher { project_id } => ("tasks.dispatcher", Read, Scope::Read, project(project_id)),
            UiCommand::TaskDispatcherStop { project_id } => ("tasks.dispatcher_stop", Mutate, Operate, project(project_id)),
            UiCommand::TaskDispatcherResume { project_id, .. } => ("tasks.dispatcher_resume", Mutate, Operate, project(project_id)),
            UiCommand::CommandsStatus { .. } => {
                ("commands.status", Read, Scope::Read, Target::Server)
            }
            UiCommand::AccessRevoke { .. } => ("access.revoke", Mutate, Admin, Target::Server),
            UiCommand::MeshControllers => ("mesh.controllers", Read, Admin, Target::Server),
            UiCommand::FsListFolders { .. } => {
                ("fs.list_folders", Read, Scope::Read, Target::Server)
            }
            UiCommand::ProjectsAdd { .. } => ("projects.add", Mutate, Operate, Target::Server),
            UiCommand::ProjectsRetryClone { project_id } => {
                ("projects.retry_clone", Mutate, Operate, project(project_id))
            }
            UiCommand::ProjectsCancelClone { project_id } => (
                "projects.cancel_clone",
                Mutate,
                Operate,
                project(project_id),
            ),
            UiCommand::ProjectsBranches { project_id } => {
                ("projects.branches", Read, Scope::Read, project(project_id))
            }
            UiCommand::ProjectsIcon { project_id } => {
                ("projects.icon", Read, Scope::Read, project(project_id))
            }
            UiCommand::ProjectsIconCache { project_id, .. } => {
                ("projects.icon_cache", Refresh, Scope::Read, project(project_id))
            }
            UiCommand::SourcesLookup { .. } => {
                ("sources.lookup", Read, Scope::Read, Target::Server)
            }
            UiCommand::ThreadsListArchived { .. } => {
                ("threads.list_archived", Read, Scope::Read, Target::Server)
            }
            UiCommand::TasksStart { request } => ("tasks.start", Mutate, Operate, project(&request.project_id)),
            UiCommand::TasksResume { project_id, .. } => ("tasks.resume", Mutate, Operate, project(project_id)),
            UiCommand::TasksCompensate { project_id, .. } => ("tasks.compensate", Mutate, Operate, project(project_id)),
            UiCommand::TasksList { project_id, .. } => ("tasks.list", Read, Scope::Read, project(project_id)),
            UiCommand::TaskAttemptStatus { .. } => ("tasks.attempt_status", Read, Scope::Read, Target::Server),
            UiCommand::TaskAttemptHistory { .. } => ("tasks.attempt_history", Read, Scope::Read, Target::Server),
            UiCommand::TaskAttemptStop { .. } => ("tasks.attempt_stop", Mutate, Operate, Target::Server),
            UiCommand::TaskHandoff { .. } => ("tasks.handoff", Mutate, Operate, Target::Server),
            UiCommand::TaskHandoffRecord { .. } => ("tasks.handoff_record", Mutate, Operate, Target::Server),
            UiCommand::TaskContinue { request } => ("tasks.continue", Mutate, Operate, project(&request.start.project_id)),
            UiCommand::TaskAcceptanceObserve { .. } => ("tasks.acceptance_observe", Mutate, Operate, Target::Server),
            UiCommand::ThreadsCreate { project_id, .. } => {
                ("threads.create", Mutate, Operate, project_id.as_ref().map_or(Target::Server, project))
            }
            UiCommand::ThreadsHistory { thread_id, .. } => {
                ("threads.history", Read, Scope::Read, thread(thread_id))
            }
            UiCommand::ThreadsBindings { thread_id, .. } => {
                ("threads.bindings", Read, Scope::Read, thread(thread_id))
            }
            UiCommand::ThreadsBindingHistory { thread_id, .. } => (
                "threads.binding_history",
                Read,
                Scope::Read,
                thread(thread_id),
            ),
            UiCommand::ThreadsBranch { thread_id, .. } => {
                ("threads.branch", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsRename { thread_id, .. } => {
                ("threads.rename", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsArchive { thread_id } => {
                ("threads.archive", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsDelete { thread_id } => {
                ("threads.delete", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsUnarchive { thread_id } => {
                ("threads.unarchive", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsSettle { thread_id } => {
                ("threads.settle", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsCancelFinish { thread_id, .. } => {
                ("threads.cancel_finish", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsApproveOpen { thread_id, .. } => {
                ("threads.approve_open", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsDismissOpen { thread_id, .. } => {
                ("threads.dismiss_open", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsDismissTasks { thread_id, .. } => {
                ("threads.dismiss_tasks", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsUnsettle { thread_id } => {
                ("threads.unsettle", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsSnooze { thread_id, .. } => {
                ("threads.snooze", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsUnsnooze { thread_id } => {
                ("threads.unsnooze", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsSetAutoSettle { thread_id, .. } => (
                "threads.set_auto_settle",
                Mutate,
                Operate,
                thread(thread_id),
            ),
            UiCommand::ThreadsLinkChange { thread_id, .. } => {
                ("threads.link_change", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsUnlinkChange { thread_id, .. } => {
                ("threads.unlink_change", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsRefreshRemote { thread_id } => (
                "threads.refresh_remote",
                Refresh,
                Scope::Read,
                thread(thread_id),
            ),
            UiCommand::ThreadsMarkRead { thread_id } => {
                ("threads.mark_read", Mutate, Operate, thread(thread_id))
            }
            UiCommand::ThreadsResolveAttention { thread_id } => (
                "threads.resolve_attention",
                Mutate,
                Operate,
                thread(thread_id),
            ),
            UiCommand::TurnsSend { thread_id, .. } => {
                ("turns.send", Mutate, Operate, thread(thread_id))
            }
            UiCommand::TurnsCancel { thread_id, .. } => {
                ("turns.cancel", Mutate, Operate, thread(thread_id))
            }
            UiCommand::TurnsInterrupt { thread_id } => {
                ("turns.interrupt", Mutate, Operate, thread(thread_id))
            }
            UiCommand::QueuedAdd { thread_id, .. } => {
                ("queued.add", Mutate, Operate, thread(thread_id))
            }
            UiCommand::QueuedEdit { thread_id, .. } => {
                ("queued.edit", Mutate, Operate, thread(thread_id))
            }
            UiCommand::QueuedMove { thread_id, .. } => {
                ("queued.move", Mutate, Operate, thread(thread_id))
            }
            UiCommand::QueuedRemove { thread_id, .. } => {
                ("queued.remove", Mutate, Operate, thread(thread_id))
            }
            UiCommand::QueuedSteer { thread_id, .. } => {
                ("queued.steer", Mutate, Operate, thread(thread_id))
            }
            UiCommand::QueuedResume { thread_id } => {
                ("queued.resume", Mutate, Operate, thread(thread_id))
            }
            UiCommand::InputsAnswer { thread_id, .. } => {
                ("inputs.answer", Mutate, Operate, thread(thread_id))
            }
            UiCommand::InputsActivity { thread_id, .. } => {
                ("inputs.activity", Ephemeral, Operate, thread(thread_id))
            }
            UiCommand::SessionCommands { thread_id } => {
                ("session.commands", Read, Scope::Read, thread(thread_id))
            }
            UiCommand::SessionSetModel { thread_id, .. } => {
                ("session.set_model", Mutate, Operate, thread(thread_id))
            }
            UiCommand::SessionSetThinking { thread_id, .. } => {
                ("session.set_thinking", Mutate, Operate, thread(thread_id))
            }
            UiCommand::SessionSetAutoCompaction { thread_id, .. } => {
                ("session.set_auto_compaction", Mutate, Operate, thread(thread_id))
            }
            UiCommand::SessionSetExtendedContext { thread_id, .. } => {
                ("session.set_extended_context", Mutate, Operate, thread(thread_id))
            }
            UiCommand::SessionSetPrewalk { thread_id, .. } => {
                ("session.set_prewalk", Mutate, Operate, thread(thread_id))
            }
            UiCommand::SessionSetApproval { thread_id, .. } => {
                ("session.set_approval", Mutate, Operate, thread(thread_id))
            }
            UiCommand::SessionCompact { thread_id } => {
                ("session.compact", Mutate, Operate, thread(thread_id))
            }
            UiCommand::SessionHandoff { thread_id } => {
                ("session.handoff", Mutate, Operate, thread(thread_id))
            }
            UiCommand::SessionStop { thread_id } => {
                ("session.stop", Mutate, Operate, thread(thread_id))
            }
            UiCommand::WorkspaceSearchFiles { thread_id, .. } => {
                ("workspace.search_files", Read, Scope::Read, thread(thread_id))
            }
            UiCommand::ContextReferencePrepare { thread_id } => ("context.reference_prepare", Mutate, Operate, thread(thread_id)),
            UiCommand::ContextReferenceDelegate { thread_id, .. } => ("context.reference_delegate", Mutate, Operate, thread(thread_id)),
            UiCommand::ContextReferenceActivate { thread_id, .. } => ("context.reference_activate", Mutate, Operate, thread(thread_id)),
            UiCommand::ContextReferenceRevoke { thread_id, .. } => ("context.reference_revoke", Mutate, Operate, thread(thread_id)),
            UiCommand::ContextReferenceStatus { thread_id, .. } => ("context.reference_status", Read, Scope::Read, thread(thread_id)),
            UiCommand::WorkspaceContext { thread_id, .. } => {
                ("workspace.context", Read, Scope::Read, thread(thread_id))
            }
            UiCommand::ForgeResources { thread_id, .. } =>
                ("forge.resources", Read, Scope::Read, thread(thread_id)),
            UiCommand::ForgeIssues { owner, .. } =>
                ("forge.issues", Read, Scope::Read, match owner { ForgeReadOwner::Thread { thread_id } => thread(thread_id), ForgeReadOwner::Repository { .. } => Target::Server }),
            UiCommand::ForgeIssueDrafts { owner, request } => (
                "forge.issue_drafts",
                if matches!(request, ForgeIssueDraftRequest::Save { .. } | ForgeIssueDraftRequest::Delete { .. }) { Mutate } else { Read },
                if matches!(request, ForgeIssueDraftRequest::Save { .. } | ForgeIssueDraftRequest::Delete { .. }) { Admin } else { Scope::Read },
                match owner { ForgeReadOwner::Thread { thread_id } => thread(thread_id), ForgeReadOwner::Repository { .. } => Target::Server },
            ),
            UiCommand::ForgeIssueWriteRead { owner, .. } => (
                "forge.issue_write_read", Read, Scope::Read,
                match owner { ForgeReadOwner::Thread { thread_id } => thread(thread_id), ForgeReadOwner::Repository { .. } => Target::Server },
            ),
            UiCommand::ForgeCi { owner, .. } => ("forge.ci", Read, Scope::Read, match owner {
                ForgeReadOwner::Thread { thread_id } => thread(thread_id),
                ForgeReadOwner::Repository { .. } => Target::Server,
            }),
            UiCommand::ForgeBoards { owner, .. } =>
                ("forge.boards", Read, Scope::Read, match owner { ForgeReadOwner::Thread { thread_id } => thread(thread_id), ForgeReadOwner::Repository { .. } => Target::Server }),
            UiCommand::ForgeCiData { owner, .. } => ("forge.ci_data", Read, Scope::Read, match owner {
                ForgeReadOwner::Thread { thread_id } => thread(thread_id),
                ForgeReadOwner::Repository { .. } => Target::Server,
            }),
            UiCommand::ForgeCiActions { owner, .. } =>
                ("forge.ci_actions", Read, Scope::Read, match owner { ForgeReadOwner::Thread { thread_id } => thread(thread_id), ForgeReadOwner::Repository { .. } => Target::Server }),
            UiCommand::ForgeReviews { owner, .. } =>
                ("forge.reviews", Read, Scope::Read, match owner { ForgeReadOwner::Thread { thread_id } => thread(thread_id), ForgeReadOwner::Repository { .. } => Target::Server }),
            UiCommand::ForgeMergePreview { owner, .. } =>
                ("forge.merge_preview", Read, Scope::Read, match owner { ForgeReadOwner::Thread { thread_id } => thread(thread_id), ForgeReadOwner::Repository { .. } => Target::Server }),
            UiCommand::ForgeReleases { owner, .. } =>
                ("forge.releases", Read, Scope::Read, match owner { ForgeReadOwner::Thread { thread_id } => thread(thread_id), ForgeReadOwner::Repository { .. } => Target::Server }),
            UiCommand::ForgeReleaseAssets { owner, .. } =>
                ("forge.release_assets", Read, Scope::Operate, match owner { ForgeReadOwner::Thread { thread_id } => thread(thread_id), ForgeReadOwner::Repository { .. } => Target::Server }),
            UiCommand::TaskWatches { thread_id } => ("tasks.watches", Read, Scope::Read, thread(thread_id)),
            UiCommand::TaskWatchInstall { thread_id, .. } => ("tasks.watch_install", Mutate, Operate, thread(thread_id)),
            UiCommand::TaskWatchControl { thread_id, .. } => ("tasks.watch_control", Mutate, Operate, thread(thread_id)),
            UiCommand::TaskWatchAllowlist { users, .. } => ("tasks.watch_allowlist", if users.is_some() {Mutate} else {Read}, Admin, Target::Server),
            UiCommand::TaskSchedules { request } => {
                let (effect, scope) = if matches!(request, ScheduleRequest::List | ScheduleRequest::Preview { .. } | ScheduleRequest::History { .. }) {
                    (Read, Scope::Read)
                } else { (Mutate, Admin) };
                ("tasks.schedules", effect, scope, Target::Server)
            }
            UiCommand::ForgeMutations { thread_id, request } => {
                let (effect, scope) = if matches!(request, ForgeMutationsRequest::List { .. }) {
                    (Read, Scope::Read)
                } else {
                    (Mutate, Admin)
                };
                ("forge.mutations", effect, scope, thread(thread_id))
            }
            UiCommand::ForgeApprovals { subject, request } => {
                let (effect, scope) = match request {
                    ForgeApprovalsRequest::Read { .. } | ForgeApprovalsRequest::History { .. } | ForgeApprovalsRequest::ListGrants { .. } => (Read, Scope::Read),
                    ForgeApprovalsRequest::IssueGrant { .. } => (Mutate, Admin),
                    _ => (Mutate, Operate),
                };
                let target = match subject { ForgeApprovalSubject::Thread { thread_id } => thread(thread_id), ForgeApprovalSubject::RepositoryHuman { .. } | ForgeApprovalSubject::Remote { .. } => Target::Server };
                ("forge.approvals", effect, scope, target)
            }
            UiCommand::ForgeProxy { request } => {
                let scope = match request {
                    ForgeProxyRequest::Grant { .. } | ForgeProxyRequest::Revoke { .. } | ForgeProxyRequest::Grants { .. }
                        | ForgeProxyRequest::SetRoute { .. } => Admin,
                    ForgeProxyRequest::Route { .. } | ForgeProxyRequest::InspectGrant { .. } => Scope::Read,
                    ForgeProxyRequest::Call { call: ForgeProxyCall { request, .. } } | ForgeProxyRequest::Invoke { request, .. } => match request {
                        ForgeProxyAction::ReadIssues { .. } | ForgeProxyAction::Operation { .. } | ForgeProxyAction::Approval { .. } | ForgeProxyAction::WriteStatus { .. } => Scope::Read,
                        ForgeProxyAction::Propose { .. } | ForgeProxyAction::ProposeTool { .. } | ForgeProxyAction::Decide { .. }
                            | ForgeProxyAction::Dispatch { .. } | ForgeProxyAction::Reconcile { .. } => Operate,
                    },
                };
                // The proxy owns durable preparation, not generic RPC replay or reconnect.
                ("forge.proxy", Ephemeral, scope, Target::Server)
            }
            UiCommand::TaskProgress { thread_id, request } => {
                let (effect, scope) = if matches!(request, TaskProgressRequest::Status { .. }) { (Read, Scope::Read) } else { (Mutate, Operate) };
                ("task.progress", effect, scope, thread(thread_id))
            }
            UiCommand::WorkspaceDiff { thread_id, .. } => {
                ("workspace.diff", Read, Scope::Read, thread(thread_id))
            }
            UiCommand::WorkspaceCommit { thread_id } => {
                ("workspace.commit", Mutate, Operate, thread(thread_id))
            }
            UiCommand::WorkspaceGit { thread_id } => {
                ("workspace.git", Read, Scope::Read, thread(thread_id))
            }
            UiCommand::WorkspaceRefreshGit { thread_id } => {
                ("workspace.refresh_git", Refresh, Scope::Read, thread(thread_id))
            }
            UiCommand::WorkspaceGitAction { thread_id, .. } => {
                ("workspace.git_action", Mutate, Operate, thread(thread_id))
            }
            UiCommand::WorkspaceConfigureForge { thread_id, .. } => {
                ("workspace.configure_forge", Mutate, Operate, thread(thread_id))
            }
        };
        CommandMeta {
            name,
            effect,
            scope,
            target,
        }
    }

    /// The `command` tag this command serializes with (what a client sends
    /// and the capability declarations name). Exhaustive like [`Self::meta`];
    /// unlike its `name`, nested requests (`gateway`, `forge`, ...) report
    /// their outer tag.
    pub fn name(&self) -> &'static str {
        match self {
            UiCommand::DiagnosticsGet { .. } => "diagnostics.get",
            UiCommand::DiagnosticsExport { .. } => "diagnostics.export",
            UiCommand::DiagnosticsCapture { .. } => "diagnostics.capture",
            UiCommand::Gateway { .. } => "gateway",
            UiCommand::Forge { .. } => "forge",
            UiCommand::ForgeLogin { .. } => "forge.login",
            UiCommand::TaskCoordination { .. } => "tasks.coordination",
            UiCommand::GatewaySync { .. } => "gateway.sync",
            UiCommand::ContextReferencePrepare { .. } => "context.reference_prepare",
            UiCommand::ContextReferenceDelegate { .. } => "context.reference_delegate",
            UiCommand::ContextReferenceActivate { .. } => "context.reference_activate",
            UiCommand::ContextReferenceRevoke { .. } => "context.reference_revoke",
            UiCommand::ContextReferenceStatus { .. } => "context.reference_status",
            UiCommand::AttachmentsRead { .. } => "attachments.read",
            UiCommand::OmpControl { .. } => "omp.control",
            UiCommand::SessionNative { .. } => "session.native",
            UiCommand::OmpSyncIdentity { .. } => "omp.sync_identity",
            UiCommand::OmpSyncExchange { .. } => "omp.sync_exchange",
            UiCommand::TerminalOpen { .. } => "terminal.open",
            UiCommand::TerminalWrite { .. } => "terminal.write",
            UiCommand::TerminalInterrupt { .. } => "terminal.interrupt",
            UiCommand::TerminalResize { .. } => "terminal.resize",
            UiCommand::TerminalClose { .. } => "terminal.close",
            UiCommand::TerminalRead { .. } => "terminal.read",
            UiCommand::AgentsList { .. } => "agents.list",
            UiCommand::AgentsOutput { .. } => "agents.output",
            UiCommand::AgentsSteer { .. } => "agents.steer",
            UiCommand::AgentsFollowUp { .. } => "agents.follow_up",
            UiCommand::AgentsTurn { .. } => "agents.turn",
            UiCommand::AgentsKill { .. } => "agents.kill",
            UiCommand::JobsCancel { .. } => "jobs.cancel",
            UiCommand::ServerInfo { .. } => "server.info",
            UiCommand::ServerRescan { .. } => "server.rescan",
            UiCommand::OmpInstall { .. } => "omp.install",
            UiCommand::OmpUpdateCheck { .. } => "omp.update_check",
            UiCommand::OmpUpdate { .. } => "omp.update",
            UiCommand::OmpUpdatePair => "omp.update_pair",
            UiCommand::BridgeUpdateCheck { .. } => "bridge.update_check",
            UiCommand::BridgeUpdate { .. } => "bridge.update",
            UiCommand::CodexUpdateCheck { .. } => "codex.update_check",
            UiCommand::CodexUpdate { .. } => "codex.update",
            UiCommand::ClaudeCodeUpdateCheck { .. } => "claude_code.update_check",
            UiCommand::ClaudeCodeUpdate { .. } => "claude_code.update",
            UiCommand::SettingsGet { .. } => "settings.get",
            UiCommand::SettingsPatch { .. } => "settings.patch",
            UiCommand::PreferencesGet { .. } => "preferences.get",
            UiCommand::PreferencesApply { .. } => "preferences.apply",
            UiCommand::TaskDispatcher { .. } => "tasks.dispatcher",
            UiCommand::TaskDispatcherStop { .. } => "tasks.dispatcher_stop",
            UiCommand::TaskDispatcherResume { .. } => "tasks.dispatcher_resume",
            UiCommand::CommandsStatus { .. } => "commands.status",
            UiCommand::AccessRevoke { .. } => "access.revoke",
            UiCommand::MeshControllers => "mesh.controllers",
            UiCommand::FsListFolders { .. } => "fs.list_folders",
            UiCommand::ProjectsAdd { .. } => "projects.add",
            UiCommand::ProjectsRetryClone { .. } => "projects.retry_clone",
            UiCommand::ProjectsCancelClone { .. } => "projects.cancel_clone",
            UiCommand::ProjectsBranches { .. } => "projects.branches",
            UiCommand::ProjectsIcon { .. } => "projects.icon",
            UiCommand::ProjectsIconCache { .. } => "projects.icon_cache",
            UiCommand::SourcesLookup { .. } => "sources.lookup",
            UiCommand::ThreadsListArchived { .. } => "threads.list_archived",
            UiCommand::TasksStart { .. } => "tasks.start",
            UiCommand::TasksResume { .. } => "tasks.resume",
            UiCommand::TasksCompensate { .. } => "tasks.compensate",
            UiCommand::TasksList { .. } => "tasks.list",
            UiCommand::TaskAttemptStatus { .. } => "tasks.attempt_status",
            UiCommand::TaskAttemptHistory { .. } => "tasks.attempt_history",
            UiCommand::TaskAttemptStop { .. } => "tasks.attempt_stop",
            UiCommand::TaskHandoff { .. } => "tasks.handoff",
            UiCommand::TaskHandoffRecord { .. } => "tasks.handoff_record",
            UiCommand::TaskContinue { .. } => "tasks.continue",
            UiCommand::TaskAcceptanceObserve { .. } => "tasks.acceptance_observe",
            UiCommand::ThreadsCreate { .. } => "threads.create",
            UiCommand::ThreadsHistory { .. } => "threads.history",
            UiCommand::ThreadsBindings { .. } => "threads.bindings",
            UiCommand::ThreadsBindingHistory { .. } => "threads.binding_history",
            UiCommand::ThreadsBranch { .. } => "threads.branch",
            UiCommand::ThreadsRename { .. } => "threads.rename",
            UiCommand::ThreadsDismissTasks { .. } => "threads.dismiss_tasks",
            UiCommand::ThreadsArchive { .. } => "threads.archive",
            UiCommand::ThreadsDelete { .. } => "threads.delete",
            UiCommand::ThreadsUnarchive { .. } => "threads.unarchive",
            UiCommand::ThreadsSettle { .. } => "threads.settle",
            UiCommand::ThreadsCancelFinish { .. } => "threads.cancel_finish",
            UiCommand::ThreadsApproveOpen { .. } => "threads.approve_open",
            UiCommand::ThreadsDismissOpen { .. } => "threads.dismiss_open",
            UiCommand::ThreadsUnsettle { .. } => "threads.unsettle",
            UiCommand::ThreadsSnooze { .. } => "threads.snooze",
            UiCommand::ThreadsUnsnooze { .. } => "threads.unsnooze",
            UiCommand::ThreadsSetAutoSettle { .. } => "threads.set_auto_settle",
            UiCommand::ThreadsLinkChange { .. } => "threads.link_change",
            UiCommand::ThreadsUnlinkChange { .. } => "threads.unlink_change",
            UiCommand::ThreadsRefreshRemote { .. } => "threads.refresh_remote",
            UiCommand::ThreadsMarkRead { .. } => "threads.mark_read",
            UiCommand::ThreadsResolveAttention { .. } => "threads.resolve_attention",
            UiCommand::TurnsSend { .. } => "turns.send",
            UiCommand::TurnsCancel { .. } => "turns.cancel",
            UiCommand::TurnsInterrupt { .. } => "turns.interrupt",
            UiCommand::QueuedAdd { .. } => "queued.add",
            UiCommand::QueuedEdit { .. } => "queued.edit",
            UiCommand::QueuedMove { .. } => "queued.move",
            UiCommand::QueuedRemove { .. } => "queued.remove",
            UiCommand::QueuedSteer { .. } => "queued.steer",
            UiCommand::QueuedResume { .. } => "queued.resume",
            UiCommand::InputsAnswer { .. } => "inputs.answer",
            UiCommand::InputsActivity { .. } => "inputs.activity",
            UiCommand::SessionCommands { .. } => "session.commands",
            UiCommand::SessionSetModel { .. } => "session.set_model",
            UiCommand::SessionSetThinking { .. } => "session.set_thinking",
            UiCommand::SessionSetAutoCompaction { .. } => "session.set_auto_compaction",
            UiCommand::SessionSetExtendedContext { .. } => "session.set_extended_context",
            UiCommand::SessionSetPrewalk { .. } => "session.set_prewalk",
            UiCommand::SessionSetApproval { .. } => "session.set_approval",
            UiCommand::SessionCompact { .. } => "session.compact",
            UiCommand::SessionHandoff { .. } => "session.handoff",
            UiCommand::SessionStop { .. } => "session.stop",
            UiCommand::WorkspaceSearchFiles { .. } => "workspace.search_files",
            UiCommand::WorkspaceContext { .. } => "workspace.context",
            UiCommand::ForgeResources { .. } => "forge.resources",
            UiCommand::ForgeIssues { .. } => "forge.issues",
            UiCommand::ForgeReleases { .. } => "forge.releases",
            UiCommand::ForgeReleaseAssets { .. } => "forge.release_assets",
            UiCommand::ForgeIssueDrafts { .. } => "forge.issue_drafts",
            UiCommand::ForgeIssueWriteRead { .. } => "forge.issue_write_read",
            UiCommand::ForgeCi { .. } => "forge.ci",
            UiCommand::ForgeBoards { .. } => "forge.boards",
            UiCommand::ForgeCiData { .. } => "forge.ci_data",
            UiCommand::ForgeCiActions { .. } => "forge.ci_actions",
            UiCommand::ForgeReviews { .. } => "forge.reviews",
            UiCommand::ForgeMergePreview { .. } => "forge.merge_preview",
            UiCommand::ForgeMutations { .. } => "forge.mutations",
            UiCommand::ForgeApprovals { .. } => "forge.approvals",
            UiCommand::ForgeProxy { .. } => "forge.proxy",
            UiCommand::TaskWatches { .. } => "tasks.watches",
            UiCommand::TaskWatchInstall { .. } => "tasks.watch_install",
            UiCommand::TaskWatchControl { .. } => "tasks.watch_control",
            UiCommand::TaskWatchAllowlist { .. } => "tasks.watch_allowlist",
            UiCommand::TaskProgress { .. } => "task.progress",
            UiCommand::TaskSchedules { .. } => "tasks.schedules",
            UiCommand::WorkspaceDiff { .. } => "workspace.diff",
            UiCommand::WorkspaceCommit { .. } => "workspace.commit",
            UiCommand::WorkspaceGit { .. } => "workspace.git",
            UiCommand::WorkspaceRefreshGit { .. } => "workspace.refresh_git",
            UiCommand::WorkspaceGitAction { .. } => "workspace.git_action",
            UiCommand::WorkspaceConfigureForge { .. } => "workspace.configure_forge",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct JobCancelled {
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentChunk {
    /// Standard base64 encoding of the exact retained bytes.
    pub data: String,
    pub offset: u64,
    pub total: u64,
}

/// Command results, tagged by command name. Commands with nothing to return
/// reply `{"command": "<name>"}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "command", content = "result")]
// Keep boundary payloads inline rather than allocating a box for each snapshot.
#[allow(clippy::large_enum_variant)]
pub enum UiCommandResult {
    #[serde(rename = "diagnostics.get")]
    DiagnosticsGet(DiagnosticsReport),
    #[serde(rename = "diagnostics.export")]
    DiagnosticsExport(DiagnosticsReport),
    #[serde(rename = "diagnostics.capture")]
    DiagnosticsCapture(DiagnosticsReport),
    #[serde(rename = "gateway")]
    Gateway(GatewayResponse),
    #[serde(rename = "forge")]
    Forge(ForgeAccountsResponse),
    #[serde(rename = "forge.login")]
    ForgeLogin(ForgeLoginResponse),
    #[serde(rename = "tasks.coordination")]
    TaskCoordination(TaskCoordinationResponse),
    #[serde(rename = "gateway.sync")]
    GatewaySync(GatewaySyncPayload),
    #[serde(rename = "context.reference_prepare")]
    ContextReferencePrepare(ReferenceDestination),
    #[serde(rename = "context.reference_delegate")]
    ContextReferenceDelegate(ThreadReferenceGrant),
    #[serde(rename = "context.reference_activate")]
    ContextReferenceActivate(ThreadReferenceGrant),
    #[serde(rename = "context.reference_revoke")]
    ContextReferenceRevoke,
    #[serde(rename = "context.reference_status")]
    ContextReferenceStatus(ReferenceStatus),
    #[serde(rename = "attachments.read")]
    AttachmentsRead(AttachmentChunk),
    #[serde(rename = "omp.control")]
    OmpControl(NativeControlResponse),
    #[serde(rename = "session.native")]
    SessionNative(serde_json::Value),
    #[serde(rename = "omp.sync_identity")]
    OmpSyncIdentity(serde_json::Value),
    #[serde(rename = "omp.sync_exchange")]
    OmpSyncExchange(serde_json::Value),
    #[serde(rename = "omp.install")]
    OmpInstall,
    #[serde(rename = "omp.update_check")]
    OmpUpdateCheck,
    #[serde(rename = "omp.update")]
    OmpUpdate,
    #[serde(rename = "omp.update_pair")]
    OmpUpdatePair,
    #[serde(rename = "bridge.update_check")]
    BridgeUpdateCheck,
    #[serde(rename = "bridge.update")]
    BridgeUpdate,
    #[serde(rename = "codex.update_check")]
    CodexUpdateCheck,
    #[serde(rename = "codex.update")]
    CodexUpdate,
    #[serde(rename = "claude_code.update_check")]
    ClaudeCodeUpdateCheck,
    #[serde(rename = "claude_code.update")]
    ClaudeCodeUpdate,
    #[serde(rename = "terminal.open")]
    TerminalOpen(TerminalOpened),
    #[serde(rename = "terminal.write")]
    TerminalWrite(TerminalWritten),
    #[serde(rename = "terminal.interrupt")]
    TerminalInterrupt(TerminalWritten),
    #[serde(rename = "terminal.resize")]
    TerminalResize,
    #[serde(rename = "terminal.close")]
    TerminalClose,
    #[serde(rename = "terminal.read")]
    TerminalRead(TerminalOutput),
    #[serde(rename = "agents.list")]
    AgentsList(AgentsListResult),
    #[serde(rename = "agents.output")]
    AgentsOutput(AgentOutput),
    #[serde(rename = "agents.steer")]
    AgentsSteer(AgentQueued),
    #[serde(rename = "agents.follow_up")]
    AgentsFollowUp(AgentQueued),
    #[serde(rename = "agents.turn")]
    AgentsTurn(AgentTurnResult),
    #[serde(rename = "agents.kill")]
    AgentsKill(AgentKillResult),
    /// Whether a running job was cancelled; `false` when it had already finished.
    #[serde(rename = "jobs.cancel")]
    JobsCancel(JobCancelled),
    #[serde(rename = "server.info")]
    ServerInfo(ServerInfo),
    #[serde(rename = "server.rescan")]
    ServerRescan(ServerInfo),
    #[serde(rename = "settings.get")]
    SettingsGet(Settings),
    #[serde(rename = "settings.patch")]
    SettingsPatch(Settings),
    #[serde(rename = "preferences.get")]
    PreferencesGet(PreferencesSnapshot),
    #[serde(rename = "preferences.apply")]
    PreferencesApply(PreferencesSnapshot),
    #[serde(rename = "tasks.dispatcher")]
    TaskDispatcher(TaskDispatcherSnapshot),
    #[serde(rename = "tasks.dispatcher_stop")]
    TaskDispatcherStop(TaskDispatcherSnapshot),
    #[serde(rename = "tasks.dispatcher_resume")]
    TaskDispatcherResume(TaskDispatcherSnapshot),
    #[serde(rename = "commands.status")]
    CommandsStatus(Box<CommandStatus>),
    #[serde(rename = "access.revoke")]
    AccessRevoke,
    #[serde(rename = "mesh.controllers")]
    MeshControllers(Vec<MeshControllerView>),
    #[serde(rename = "fs.list_folders")]
    FsListFolders(FolderListing),
    #[serde(rename = "projects.add")]
    ProjectsAdd(ProjectAdded),
    #[serde(rename = "projects.retry_clone")]
    ProjectsRetryClone(Project),
    #[serde(rename = "projects.cancel_clone")]
    ProjectsCancelClone,
    #[serde(rename = "projects.branches")]
    ProjectsBranches(ProjectBranches),
    #[serde(rename = "projects.icon")]
    ProjectsIcon(Option<ProjectIconAsset>),
    #[serde(rename = "projects.icon_cache")]
    ProjectsIconCache(bool),
    #[serde(rename = "sources.lookup")]
    SourcesLookup(RepositoryInfo),
    #[serde(rename = "threads.list_archived")]
    ThreadsListArchived(ArchivedPage),
    #[serde(rename = "tasks.start")]
    TasksStart(TaskAttempt),
    #[serde(rename = "tasks.resume")]
    TasksResume(TaskAttempt),
    #[serde(rename = "tasks.compensate")]
    TasksCompensate(TaskAttempt),
    #[serde(rename = "tasks.list")]
    TasksList(Vec<TaskAttempt>),
    #[serde(rename = "tasks.attempt_status")]
    TaskAttemptStatus(TaskAttemptStatus),
    #[serde(rename = "tasks.attempt_history")]
    TaskAttemptHistory(TaskAttemptPage),
    #[serde(rename = "tasks.attempt_stop")]
    TaskAttemptStop(TaskAdmission),
    #[serde(rename = "tasks.handoff")]
    TaskHandoff(TaskHandoffDelivery),
    #[serde(rename = "tasks.handoff_record")]
    TaskHandoffRecord,
    #[serde(rename = "tasks.continue")]
    TaskContinue(TaskContinueResult),
    #[serde(rename = "tasks.acceptance_observe")]
    TaskAcceptanceObserve(TaskAcceptanceProvenance),
    #[serde(rename = "threads.create")]
    ThreadsCreate(ThreadSummary),
    #[serde(rename = "threads.history")]
    ThreadsHistory(HistoryPage),
    #[serde(rename = "threads.bindings")]
    ThreadsBindings(BindingTree),
    #[serde(rename = "threads.binding_history")]
    ThreadsBindingHistory(HistoryPage),
    #[serde(rename = "threads.branch")]
    ThreadsBranch(BranchResult),
    #[serde(rename = "threads.rename")]
    ThreadsRename(ThreadSummary),
    #[serde(rename = "threads.dismiss_tasks")]
    ThreadsDismissTasks(ThreadSummary),
    #[serde(rename = "threads.archive")]
    ThreadsArchive(ThreadSummary),
    #[serde(rename = "threads.delete")]
    ThreadsDelete,
    #[serde(rename = "threads.unarchive")]
    ThreadsUnarchive(ThreadSummary),
    #[serde(rename = "threads.settle")]
    ThreadsSettle(ThreadSummary),
    #[serde(rename = "threads.cancel_finish")]
    ThreadsCancelFinish(ThreadSummary),
    #[serde(rename = "threads.approve_open")]
    ThreadsApproveOpen(ThreadOpenApproved),
    #[serde(rename = "threads.dismiss_open")]
    ThreadsDismissOpen(ThreadSummary),
    #[serde(rename = "threads.unsettle")]
    ThreadsUnsettle(ThreadSummary),
    #[serde(rename = "threads.snooze")]
    ThreadsSnooze(ThreadSummary),
    #[serde(rename = "threads.unsnooze")]
    ThreadsUnsnooze(ThreadSummary),
    #[serde(rename = "threads.set_auto_settle")]
    ThreadsSetAutoSettle(ThreadSummary),
    #[serde(rename = "threads.link_change")]
    ThreadsLinkChange(ThreadSummary),
    #[serde(rename = "threads.unlink_change")]
    ThreadsUnlinkChange(ThreadSummary),
    #[serde(rename = "threads.refresh_remote")]
    ThreadsRefreshRemote(ThreadSummary),
    #[serde(rename = "threads.mark_read")]
    ThreadsMarkRead(ThreadSummary),
    #[serde(rename = "threads.resolve_attention")]
    ThreadsResolveAttention(ThreadSummary),
    #[serde(rename = "turns.send")]
    TurnsSend(TurnAccepted),
    #[serde(rename = "turns.cancel")]
    TurnsCancel(TurnCancelResult),
    #[serde(rename = "turns.interrupt")]
    TurnsInterrupt,
    #[serde(rename = "queued.add")]
    QueuedAdd(QueuedMessageAccepted),
    #[serde(rename = "queued.edit")]
    QueuedEdit,
    #[serde(rename = "queued.move")]
    QueuedMove,
    #[serde(rename = "queued.remove")]
    QueuedRemove,
    #[serde(rename = "queued.steer")]
    QueuedSteer(TurnAccepted),
    #[serde(rename = "queued.resume")]
    QueuedResume,
    #[serde(rename = "inputs.answer")]
    InputsAnswer,
    #[serde(rename = "inputs.activity")]
    InputsActivity,
    #[serde(rename = "session.commands")]
    SessionCommands(Vec<CommandOption>),
    #[serde(rename = "session.set_model")]
    SessionSetModel,
    #[serde(rename = "session.set_thinking")]
    SessionSetThinking,
    #[serde(rename = "session.set_auto_compaction")]
    SessionSetAutoCompaction,
    #[serde(rename = "session.set_extended_context")]
    SessionSetExtendedContext,
    #[serde(rename = "session.set_prewalk")]
    SessionSetPrewalk,
    #[serde(rename = "session.set_approval")]
    SessionSetApproval,
    #[serde(rename = "session.compact")]
    SessionCompact,
    #[serde(rename = "session.handoff")]
    SessionHandoff,
    #[serde(rename = "session.stop")]
    SessionStop,
    #[serde(rename = "workspace.search_files")]
    WorkspaceSearchFiles(WorkspaceFileSearch),
    #[serde(rename = "workspace.context")]
    WorkspaceContext(WorkspaceContext),
    #[serde(rename = "forge.resources")]
    ForgeResources(ForgeResourcesResponse),
    #[serde(rename = "forge.issues")]
    ForgeIssues(ForgeIssuesResponse),
    #[serde(rename = "forge.releases")]
    ForgeReleases(ForgeReleasesResponse),
    #[serde(rename = "forge.release_assets")]
    ForgeReleaseAssets(ForgeReleaseAssetResponse),
    #[serde(rename = "forge.issue_drafts")]
    ForgeIssueDrafts(ForgeIssueDraftResponse),
    #[serde(rename = "forge.issue_write_read")]
    ForgeIssueWriteRead(ForgeIssueWriteReadResponse),
    #[serde(rename = "forge.ci")]
    ForgeCi(ForgeCiResponse),
    #[serde(rename = "forge.boards")]
    ForgeBoards(ForgeBoardsResponse),
    #[serde(rename = "forge.ci_data")]
    ForgeCiData(ForgeCiDataResponse),
    #[serde(rename = "forge.ci_actions")]
    ForgeCiActions(ForgeCiActionsResponse),
    #[serde(rename = "forge.reviews")]
    ForgeReviews(ForgeReviewsResponse),
    #[serde(rename = "forge.merge_preview")]
    ForgeMergePreview(ForgeMergePreview),
    #[serde(rename = "forge.mutations")]
    ForgeMutations(ForgeMutationsResponse),
    #[serde(rename = "forge.approvals")]
    ForgeApprovals(ForgeApprovalsResponse),
    #[serde(rename = "forge.proxy")]
    ForgeProxy(ForgeProxyResponse),
    #[serde(rename = "tasks.watches")]
    TaskWatches(Vec<WatchSummary>),
    #[serde(rename = "tasks.watch_install")]
    TaskWatchInstall(WatchSummary),
    #[serde(rename = "tasks.watch_control")]
    TaskWatchControl(WatchSummary),
    #[serde(rename = "tasks.watch_allowlist")]
    TaskWatchAllowlist(Vec<String>),
    #[serde(rename = "task.progress")]
    TaskProgress(TaskProgressResponse),
    #[serde(rename = "tasks.schedules")]
    TaskSchedules(ScheduleResponse),
    #[serde(rename = "workspace.diff")]
    WorkspaceDiff(FileDiff),
    #[serde(rename = "workspace.commit")]
    WorkspaceCommit,
    #[serde(rename = "workspace.git")]
    WorkspaceGit(WorkspaceGitState),
    #[serde(rename = "workspace.refresh_git")]
    WorkspaceRefreshGit(WorkspaceGitState),
    #[serde(rename = "workspace.git_action")]
    WorkspaceGitAction(GitActionResult),
    #[serde(rename = "workspace.configure_forge")]
    WorkspaceConfigureForge(WorkspaceGitState),
}

/// Everything in this contract, as one schema root.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct UiSchemaRoot {
    pub request: CommandRequest,
    pub result: UiCommandResult,
    pub error: UiError,
    pub stream: StreamRequest,
    pub item: StreamItem,
    pub forge_login_view: ForgeLoginView,
    pub forge_work_items_read: ForgeWorkItemsRead,
    pub forge_work_items_data: ForgeWorkItemsData,
}

/// The UI API's JSON Schema, pretty-printed, with a trailing newline.
pub fn schema_json() -> String {
    let schema = schemars::schema_for!(UiSchemaRoot);
    let mut text = serde_json::to_string_pretty(&schema).unwrap_or_default();
    text.push('\n');
    text
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod workspace_search_tests {
    use super::*;

    #[test]
    fn workspace_search_is_thread_scoped_read_with_literal_query_and_plain_paths() {
        let value = serde_json::json!({
            "command": "workspace.search_files", "thread_id": "thread", "query": "My notes [draft]",
        });
        let command: UiCommand = serde_json::from_value(value.clone()).expect("command");
        assert_eq!(serde_json::to_value(&command).expect("encode"), value);
        assert_eq!(command.meta(), CommandMeta {
            name: "workspace.search_files", effect: Effect::Read,
            scope: Scope::Read, target: Target::Thread("thread".into()),
        });
        let result = UiCommandResult::WorkspaceSearchFiles(WorkspaceFileSearch {
            paths: vec!["docs/My notes [draft].md".into(), ".env".into()], truncated: true,
        });
        let value = serde_json::json!({
            "command": "workspace.search_files",
            "result": {"paths": ["docs/My notes [draft].md", ".env"], "truncated": true},
        });
        assert_eq!(serde_json::to_value(&result).expect("encode"), value);
        assert_eq!(serde_json::from_value::<UiCommandResult>(value).expect("result"), result);
    }
}

#[cfg(test)]
mod turn_origin_tests {
    use super::*;

    /// A wake coalesces up to 128 events; its row stays one short line.
    #[test]
    fn watch_status_names_three_events_and_counts_the_rest() {
        let event = |id: i64, summary: Option<&str>| WatchWakeEvent {
            watch_id: "w".into(), event_id: id, class: EventClass::CiState, count: 1, summary: summary.map(Into::into), link: None,
        };
        let origin = |events| TurnOrigin::ForgeWatch { wake_id: "wake".into(), events };
        assert_eq!(origin(vec![]).status(), "Forge watch: update");
        assert_eq!(origin(vec![event(1, Some("Run 1: queued")), event(2, None)]).status(), "Forge watch: Run 1: queued; ci state");
        let many = origin((0..128).map(|id| event(id, Some("Run: queued"))).collect());
        assert_eq!(many.status(), "Forge watch: Run: queued; Run: queued; Run: queued; 125 more");
    }
}
