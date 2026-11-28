//! Who may use a connection. Every connection is authenticated from its
//! `hello` before `welcome`, and its session is re-checked for as long as it
//! is open: revoking or expiring a session closes its connections.
//!
//! Local peer credentials grant the server's own OS user access. Mesh ingress
//! instead carries an application key already authenticated and authorized by
//! the private helper. Its lifetime is bounded by that helper's TLS tunnel;
//! revocation closes the tunnel. Bearer credentials never override a missing
//! mesh grant at the helper boundary.

use std::sync::Arc;

use noli_platform::user::UserId;
use noli_ui_api::{AuthMethod, Scope};
use noli_wire::{Credential, RefusedCode};

use crate::listener::{PeerIdentity, Transport};

/// What a verified token grants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenGrant {
    /// Stable id of the token, so revoking a session can revoke its token.
    pub token_id: String,
    pub scopes: Vec<Scope>,
    /// Milliseconds since the Unix epoch.
    pub expires_ms: Option<i64>,
}

/// Why a token was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenRejection {
    /// Not a token this store issued.
    Unknown,
    /// Issued, but revoked or expired.
    Ended,
}

/// Issued bearer tokens. Implementations must compare in constant time and
/// store only hashes.
pub trait TokenStore: Send + Sync + std::fmt::Debug {
    fn verify(&self, token: &str, now_ms: i64) -> Result<TokenGrant, TokenRejection>;
    /// Makes the token unusable; its sessions are closed by the caller.
    fn revoke(&self, token_id: &str);
    /// Whether any token can currently be presented, i.e. whether the
    /// descriptor advertises [`AuthMethod::Bearer`].
    fn issues_tokens(&self) -> bool;
}

/// The MVP store: no tokens exist, so every bearer credential is unknown.
#[derive(Debug, Default)]
pub struct NoTokens;

impl TokenStore for NoTokens {
    fn verify(&self, _token: &str, _now_ms: i64) -> Result<TokenGrant, TokenRejection> {
        Err(TokenRejection::Unknown)
    }
    fn revoke(&self, _token_id: &str) {}
    fn issues_tokens(&self) -> bool {
        false
    }
}

/// An authenticated identity, before it becomes a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub method: AuthMethod,
    pub scopes: Vec<Scope>,
    pub expires_ms: Option<i64>,
    /// The token behind a bearer grant.
    pub token_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: RefusedCode,
    pub message: String,
}

/// Decides whether a connection may proceed.
#[derive(Debug, Clone)]
pub struct Authenticator {
    own_user: UserId,
    tokens: Arc<dyn TokenStore>,
}

pub const ALL_SCOPES: [Scope; 3] = [Scope::Read, Scope::Operate, Scope::Admin];

impl Authenticator {
    pub fn new(own_user: UserId, tokens: Arc<dyn TokenStore>) -> Self {
        Self { own_user, tokens }
    }

    /// The server process's own user.
    pub fn for_current_user(tokens: Arc<dyn TokenStore>) -> std::io::Result<Self> {
        Ok(Self::new(UserId::current()?, tokens))
    }

    pub fn methods(&self) -> Vec<AuthMethod> {
        let mut methods = vec![AuthMethod::PeerCredentials, AuthMethod::PairedKey];
        if self.tokens.issues_tokens() {
            methods.push(AuthMethod::Bearer);
        }
        methods
    }

    pub fn tokens(&self) -> &Arc<dyn TokenStore> {
        &self.tokens
    }

    /// A presented credential always wins over peer credentials, so a
    /// client that sends a token gets exactly that token's scopes.
    pub fn authenticate(
        &self,
        peer: &PeerIdentity,
        credential: Option<&Credential>,
        now_ms: i64,
    ) -> Result<Grant, Refusal> {
        if let Some(Credential::Bearer { token }) = credential {
            return match self.tokens.verify(token, now_ms) {
                Ok(grant) => Ok(Grant {
                    method: AuthMethod::Bearer,
                    scopes: grant.scopes,
                    expires_ms: grant.expires_ms,
                    token_id: Some(grant.token_id),
                }),
                Err(TokenRejection::Unknown) => Err(Refusal {
                    code: RefusedCode::Unauthenticated,
                    message: "This server doesn't accept that token.".into(),
                }),
                Err(TokenRejection::Ended) => Err(Refusal {
                    code: RefusedCode::CredentialEnded,
                    message: "That token was revoked or has expired.".into(),
                }),
            };
        }
        match (&peer.transport, &peer.user) {
            (Transport::Mesh { .. }, None) => Ok(Grant {
                method: AuthMethod::PairedKey,
                scopes: ALL_SCOPES.to_vec(),
                expires_ms: None,
                token_id: None,
            }),
            (Transport::UnixSocket, Some(user)) if *user == self.own_user => Ok(Grant {
                method: AuthMethod::PeerCredentials,
                scopes: ALL_SCOPES.to_vec(),
                expires_ms: None,
                token_id: None,
            }),
            _ => Err(Refusal {
                code: RefusedCode::Unauthenticated,
                message: format!("Connections from {} need a credential.", peer.description),
            }),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn peer(user: Option<UserId>) -> PeerIdentity {
        PeerIdentity {
            transport: Transport::UnixSocket,
            user,
            description: "test".into(),
        }
    }

    fn another_user(own: &UserId) -> UserId {
        #[cfg(unix)]
        {
            UserId::from_uid(own.uid() + 1)
        }
        #[cfg(windows)]
        {
            let _ = own;
            UserId::from_sid("S-1-5-18")
        }
    }

    #[test]
    fn only_the_servers_own_user_gets_peer_credentials() {
        let own = UserId::current().expect("current user");
        let auth = Authenticator::new(own.clone(), Arc::new(NoTokens));
        let grant = auth
            .authenticate(&peer(Some(own.clone())), None, 0)
            .expect("own uid");
        assert_eq!(grant.method, AuthMethod::PeerCredentials);
        assert_eq!(grant.scopes, ALL_SCOPES);
        for other in [Some(another_user(&own)), None] {
            let refused = auth
                .authenticate(&peer(other), None, 0)
                .expect_err("refused");
            assert_eq!(refused.code, RefusedCode::Unauthenticated);
        }
        // A token that isn't known is refused even from the right user: a
        // credential is never ignored.
        let bearer = Credential::Bearer { token: "x".into() };
        assert_eq!(
            auth.authenticate(&peer(Some(own)), Some(&bearer), 0)
                .expect_err("unknown token")
                .code,
            RefusedCode::Unauthenticated
        );
    }
}
