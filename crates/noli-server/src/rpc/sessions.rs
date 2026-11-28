//! Connected client sessions. One per connection; revoking one cancels it,
//! which closes its connection, and revokes the token behind it.

use std::collections::BTreeMap;
use std::sync::Arc;

use noli_ui_api::ClientSession;
use parking_lot::Mutex;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::auth::{Grant, TokenStore};

#[derive(Debug)]
pub struct Sessions {
    tokens: Arc<dyn TokenStore>,
    open: Mutex<BTreeMap<String, Entry>>,
    /// Bumped on every change, for the `access` stream.
    changed: watch::Sender<u64>,
}

#[derive(Debug)]
struct Entry {
    info: ClientSession,
    token_id: Option<String>,
    ended: CancellationToken,
}

/// A registered connection owner; dropping it cancels and removes the session.
#[derive(Debug)]
pub struct SessionHandle {
    sessions: Arc<Sessions>,
    pub id: String,
    /// Cancelled when revoked or when the actual connection owner is dropped.
    pub revoked: CancellationToken,
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        self.revoked.cancel();
        if self.sessions.open.lock().remove(&self.id).is_some() {
            self.sessions.changed.send_modify(|n| *n += 1);
        }
    }
}

/// Why `revoke` refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevokeError {
    Unknown,
    Own,
}

impl Sessions {
    pub fn new(tokens: Arc<dyn TokenStore>) -> Arc<Self> {
        Arc::new(Self {
            tokens,
            open: Mutex::new(BTreeMap::new()),
            changed: watch::channel(0).0,
        })
    }

    pub fn open(self: &Arc<Self>, grant: &Grant, client: String, now_ms: i64) -> SessionHandle {
        let id = uuid::Uuid::now_v7().to_string();
        let ended = CancellationToken::new();
        self.open.lock().insert(
            id.clone(),
            Entry {
                info: ClientSession {
                    session_id: id.clone(),
                    client,
                    method: grant.method,
                    scopes: grant.scopes.clone(),
                    connected_ms: now_ms,
                    current: false,
                },
                token_id: grant.token_id.clone(),
                ended: ended.clone(),
            },
        );
        self.changed.send_modify(|n| *n += 1);
        SessionHandle {
            sessions: self.clone(),
            id,
            revoked: ended,
        }
    }

    /// Ends `target` on behalf of `caller`: its connection closes and its
    /// token (if any) stops working, so every session using that token
    /// ends too.
    pub fn revoke(&self, caller: &str, target: &str) -> Result<(), RevokeError> {
        if caller == target {
            return Err(RevokeError::Own);
        }
        let token = {
            let open = self.open.lock();
            let entry = open.get(target).ok_or(RevokeError::Unknown)?;
            entry.ended.cancel();
            entry.token_id.clone()
        };
        if let Some(token) = token {
            self.tokens.revoke(&token);
            for entry in self.open.lock().values() {
                if entry.token_id.as_deref() == Some(token.as_str()) {
                    entry.ended.cancel();
                }
            }
        }
        Ok(())
    }

    /// Every open session, `current` set for `viewer`.
    pub fn list(&self, viewer: &str) -> Vec<ClientSession> {
        self.open
            .lock()
            .values()
            .map(|e| {
                let mut info = e.info.clone();
                info.current = info.session_id == viewer;
                info
            })
            .collect()
    }

    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
}
