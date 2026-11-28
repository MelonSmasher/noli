//! Credential-free native forge connection and acting-identity contracts.
use std::collections::BTreeMap;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeAccountId, ForgeCapabilityState, ForgeOrigin, ForgeOriginId, ForgeOriginProbe, ForgeRepositoryRef};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeCredentialScope {
    #[default]
    Fleet,
    ThisMachine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeAuthMethod { ScopedToken, OAuth, GithubApp }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeAccountState { Ready, NeedsSignIn, Revoked }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NativeForgeAccount {
    pub id: ForgeAccountId,
    pub origin: ForgeOriginId,
    pub user_id: String,
    pub login: String,
    pub method: ForgeAuthMethod,
    pub scopes: Vec<String>,
    pub installations: Vec<String>,
    /// Credential-free provider evidence captured with the installation IDs.
    /// Older accounts or installations beyond the metadata bound have no entry.
    #[serde(default)]
    pub installation_access: Vec<ForgeGithubInstallationAccess>,
    /// The GitHub App's public installation page (`<web>/apps/<slug>/installations/new`),
    /// captured at sign-in when Noli knows the App's slug: its bundled registration or
    /// a provider-reported installation. Absent for other methods and older accounts.
    #[serde(default)]
    pub app_install_url: Option<String>,
    pub verified_ms: i64,
    pub scope: ForgeCredentialScope,
    pub state: ForgeAccountState,
    /// Original credential-owning machine once shared; absent before first publication.
    #[serde(default)]
    pub source_machine: Option<String>,
    /// Revocation/reconnect fence. Token rotation does not change this value.
    pub authorization_generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForgeGithubInstallationAccess {
    pub installation_id: String,
    pub app_slug: Option<String>,
    /// Provider-supplied installation settings URL, validated against the web origin.
    pub configure_url: Option<String>,
    pub repository_selection: Option<String>,
    pub permissions: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForgeActorBinding {
    pub repository: ForgeRepositoryRef,
    pub account: ForgeAccountId,
    pub generation: u64,
}

/// Approval identity is captured with the authorization and binding fences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForgeActingIdentity {
    pub origin: ForgeOriginId,
    pub account: ForgeAccountId,
    pub user_id: String,
    pub login: String,
    pub authorization_generation: u64,
    pub binding_generation: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ForgeAccountCapabilityState {
    Supported,
    PermissionDenied { reason: String },
    Unsupported { reason: String },
    Unknown { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForgeAccountDiagnostics {
    pub actor: ForgeActingIdentity,
    pub repository: ForgeRepositoryRef,
    pub checked_ms: i64,
    pub permissions: BTreeMap<String, bool>,
    pub access_level: Option<u32>,
    pub projects: ForgeAccountCapabilityState,
    pub graphql: ForgeAccountCapabilityState,
    pub limitations: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForgeConnection {
    pub origin: ForgeOrigin,
    pub probe: Option<ForgeOriginProbe>,
    pub accounts: Vec<NativeForgeAccount>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForgeLogoutResult {
    pub account: ForgeAccountId,
    pub purged_rows: usize,
    pub remote_revocation: ForgeCapabilityState,
}

/// Transient user input. The forge command is ephemeral and never receipted.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ForgeTokenInput(pub String);
impl std::fmt::Debug for ForgeTokenInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("ForgeTokenInput([redacted])") }
}

/// How a project's primary Git remote maps to a native forge repository.
/// Noli connects projects automatically; this is its latest observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForgeProjectConnection {
    pub project_id: String,
    /// Host of the primary fetch remote, for example `gitlab.example.com`.
    pub host: Option<String>,
    pub origin: Option<ForgeOriginId>,
    /// Repository path on the forge, for example `group/project`.
    pub path: Option<String>,
    pub status: ForgeProjectConnectionStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ForgeProjectConnectionStatus {
    /// Not a Git checkout, or no remote names a repository host.
    NoRemote,
    /// The remote's host is not a configured GitHub or GitLab deployment.
    UnknownHost,
    /// The deployment is configured, but no account is ready on this machine.
    NeedsAccount,
    /// Ready accounts exist, but none could open the repository.
    Unavailable { message: String },
    Connected { repository: ForgeRepositoryRef, account: ForgeAccountId },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ForgeAccountsRequest {
    Connections,
    ConfigureOrigin { origin: ForgeOrigin, ca_pem: Option<String> },
    ConnectToken { origin: ForgeOriginId, token: ForgeTokenInput, #[serde(default)] scope: ForgeCredentialScope },
    ReconnectToken { account: ForgeAccountId, token: ForgeTokenInput },
    SetScope { account: ForgeAccountId, scope: ForgeCredentialScope },
    Logout { account: ForgeAccountId },
    BindRepository { repository: ForgeRepositoryRef, account: ForgeAccountId },
    /// Ephemeral human input, absent from the native agent write tool.
    SelectCiTrigger { repository: ForgeRepositoryRef, subject: crate::ForgeApprovalSubject, git_ref: String, sha: String, trigger_id: String, token: ForgeTokenInput },
    RevokeCiTrigger { selection_id: String },
    /// Connects every project whose remote matches a configured deployment, then reports each project.
    /// `refresh` retries projects that failed recently instead of waiting for the next automatic attempt.
    ProjectConnections { refresh: bool },
    Diagnostics { repository: ForgeRepositoryRef },
    /// Current local actor/cache namespace only; does not probe provider permissions or send HTTP.
    CacheContext { repository: ForgeRepositoryRef },
}
impl ForgeAccountsRequest {
    pub fn meta(&self) -> crate::CommandMeta {
        use crate::{CommandMeta, Effect, Scope, Target};
        let (name, effect) = match self {
            Self::Connections => ("forge.connections", Effect::Read),
            Self::ConfigureOrigin { .. } => ("forge.configure_origin", Effect::Mutate),
            Self::ConnectToken { .. } => ("forge.connect_token", Effect::Ephemeral),
            Self::ReconnectToken { .. } => ("forge.reconnect_token", Effect::Ephemeral),
            Self::SetScope { .. } => ("forge.set_scope", Effect::Mutate),
            Self::Logout { .. } => ("forge.logout", Effect::Mutate),
            Self::BindRepository { .. } => ("forge.bind_repository", Effect::Mutate),
            Self::SelectCiTrigger { .. } => ("forge.select_ci_trigger", Effect::Ephemeral),
            Self::RevokeCiTrigger { .. } => ("forge.revoke_ci_trigger", Effect::Ephemeral),
            Self::ProjectConnections { .. } => ("forge.project_connections", Effect::Refresh),
            Self::Diagnostics { .. } => ("forge.diagnostics", Effect::Read),
            Self::CacheContext { .. } => ("forge.cache_context", Effect::Read),
        };
        CommandMeta { name, effect, scope: if matches!(self, Self::CacheContext { .. }) { Scope::Read } else { Scope::Admin }, target: Target::Server }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", content = "result", rename_all = "snake_case")]
pub enum ForgeAccountsResponse {
    Connections(Vec<ForgeConnection>),
    ConfigureOrigin(ForgeConnection),
    ConnectToken(NativeForgeAccount),
    ReconnectToken(NativeForgeAccount),
    SetScope(NativeForgeAccount),
    Logout(ForgeLogoutResult),
    BindRepository(ForgeActorBinding),
    SelectCiTrigger { selection_id: String, expires_ms: i64 },
    RevokeCiTrigger,
    ProjectConnections(Vec<ForgeProjectConnection>),
    Diagnostics(ForgeAccountDiagnostics),
    CacheContext(crate::ForgeCacheContext),
}
