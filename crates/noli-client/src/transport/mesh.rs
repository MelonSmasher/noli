//! Paired servers through the desktop's private mesh helper process.

use async_trait::async_trait;

use super::{ByteStream, ConnectError, ConnectRetry, StageFn, Transport};
use crate::state::ConnectStage;

/// A stream opened by the private mesh helper. The helper, not a hostname or
/// registry entry, proves the remote key and enforces the outgoing grant.
#[derive(Debug)]
pub struct MeshTunnel {
    client: noli_mesh::MeshClient,
    instance_id: String,
}

impl MeshTunnel {
    pub fn new(client: noli_mesh::MeshClient, instance_id: String) -> Self {
        Self {
            client,
            instance_id,
        }
    }
}

#[async_trait]
impl Transport for MeshTunnel {
    fn describe(&self) -> String {
        format!("paired mesh server {}", self.instance_id)
    }

    async fn prepare(&self, stage: StageFn<'_>) -> Result<(), ConnectError> {
        stage(ConnectStage::Mesh);
        Ok(())
    }

    async fn connect(&self) -> Result<Box<dyn ByteStream>, ConnectError> {
        let stream = self
            .client
            .dial(&self.instance_id)
            .await
            .map_err(|error| {
                let retry = if error.transient() { ConnectRetry::Backoff } else { ConnectRetry::Reconnect };
                ConnectError::with(error.code(), error.to_string(), retry)
            })?;
        Ok(Box::new(stream))
    }

    // ServerConnection owns and closes the returned streams. Shutting one
    // tunnel down must not stop the shared helper or the remote server.
    async fn shutdown(&self) {}
}
