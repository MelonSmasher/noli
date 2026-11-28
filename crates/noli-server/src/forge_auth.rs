//! Private acquisition output for atomic forge account installation.
//!
//! The account broker must verify identity and GitHub installation access before
//! publishing an account. Install these tokens, method and grant provenance in
//! one lifecycle-fenced operation; never connect a scoped token and patch it.
//! Token values and this type must not enter RPC DTOs, events or SQLite.

use std::fmt;
use noli_forge::transport::CaTrust;
use noli_ui_api::{ForgeAuthMethod, ForgeOrigin};
use zeroize::Zeroizing;

/// The grant controls whether secret-free renewal is supported. An auth method
/// alone does not prove that a GitHub token came from device authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AcquiredGrant {
    GitlabPkce,
    GithubDevice,
}

pub(crate) struct AcquiredForgeCredential {
    pub(crate) access: Zeroizing<String>,
    /// Exact validated deployment, CA policy and revision captured at start.
    pub(crate) origin: ForgeOrigin,
    pub(crate) trust: Option<CaTrust>,
    pub(crate) refresh: Option<Zeroizing<String>>,
    pub(crate) expires_ms: Option<i64>,
    /// When the provider issued `access`; renewal timing derives from its lifetime.
    pub(crate) issued_ms: Option<i64>,
    pub(crate) refresh_expires_ms: Option<i64>,
    pub(crate) public_client_id: Zeroizing<String>,
    /// Exact registered redirect used for authorization and exchange. GitHub
    /// device grants have no redirect URI.
    pub(crate) redirect_uri: Option<Zeroizing<String>>,
    pub(crate) method: ForgeAuthMethod,
    pub(crate) grant: AcquiredGrant,
    /// Verified installation IDs only, populated by the account ingress probe.
    pub(crate) installations: Vec<String>,
}

impl fmt::Debug for AcquiredForgeCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AcquiredForgeCredential([redacted])")
    }
}
