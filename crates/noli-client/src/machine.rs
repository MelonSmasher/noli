//! Machines the client knows and how to reach them. Client-side only: a
//! machine's id is this client's name for it, unrelated to the `server_id`
//! its server reports.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The id of this device. It always exists and can't be removed.
pub const THIS_DEVICE: &str = "local";

/// How the client reaches a machine's server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TransportSpec {
    /// This device: the server's Unix socket.
    Local,
    /// Another explicitly paired server, identified by its public-key fingerprint.
    Mesh { instance_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Machine {
    pub id: String,
    /// Resolved display name: explicit override, hostname, then instance id.
    pub label: String,
    pub name_override: Option<String>,
    pub hostname: Option<String>,
    pub transport: TransportSpec,
}

impl Machine {
    /// This desktop, named by its hostname. Mobile devices are controllers
    /// only and never appear as a machine.
    #[cfg(feature = "desktop")]
    pub fn this_device() -> Machine {
        let hostname = noli_platform::host::hostname()
            .ok()
            .and_then(|name| name.into_string().ok())
            .filter(|name| !name.is_empty());
        Machine {
            id: THIS_DEVICE.into(),
            label: hostname.clone().unwrap_or_else(|| "Computer".into()),
            name_override: None,
            hostname,
            transport: TransportSpec::Local,
        }
    }

    pub fn resolve_label(&mut self) {
        self.label = self
            .name_override
            .clone()
            .or_else(|| self.hostname.clone())
            .unwrap_or_else(|| match &self.transport {
                TransportSpec::Local => "Computer".into(),
                TransportSpec::Mesh { instance_id } => instance_id.clone(),
            });
    }
}
