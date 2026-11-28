//! What a client presents in `hello`.
//!
//! Local sockets authenticate with peer credentials; mesh tunnels prove paired
//! keys in the helper before any protocol bytes flow. Neither sends a bearer
//! credential in `hello`, and neither may substitute the other's auth method.

use async_trait::async_trait;
use noli_ui_api::AuthMethod;
use noli_wire::{Credential, ServerDescriptor};

use crate::machine::{Machine, TransportSpec};

#[async_trait]
pub trait CredentialProvider: Send + Sync + std::fmt::Debug {
    /// The credential for `machine`, given what its server accepts. `None`
    /// sends no credential; the server then authenticates the connection
    /// itself or refuses it.
    async fn credential(
        &self,
        machine: &Machine,
        server: &ServerDescriptor,
    ) -> Result<Option<Credential>, String>;
}

/// Sends no bearer credential for local peer-credential or paired-key mesh
/// transports. The descriptor must advertise the matching authentication.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoCredentials;

#[async_trait]
impl CredentialProvider for NoCredentials {
    async fn credential(
        &self,
        machine: &Machine,
        server: &ServerDescriptor,
    ) -> Result<Option<Credential>, String> {
        let required = match machine.transport {
            TransportSpec::Local => AuthMethod::PeerCredentials,
            TransportSpec::Mesh { .. } => AuthMethod::PairedKey,
        };
        if server.auth.methods.contains(&required) {
            Ok(None)
        } else {
            Err(
                "This server does not support the authentication required by this transport."
                    .into(),
            )
        }
    }
}
