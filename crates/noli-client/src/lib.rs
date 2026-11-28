//! Noli's client of boundary D: the machines this device knows and one
//! supervised [`ServerConnection`] to each local or explicitly paired server.
//!
//! No Tauri here: the app shell maps its commands and events onto
//! `Pool`.
//!
//! The transport-neutral core (connection, protocol, streams, delivery,
//! state, credentials and the [`Transport`]/[`ByteStream`] seam) builds for
//! every target, including iOS and Android. Feature `desktop` (on by default)
//! adds what only the desktop shell uses: the machine registry, the pool,
//! the owned local server (`LocalSocket`, bundles, AppImage and Flatpak),
//! the mesh helper client and its administration, editor SSH, and the native
//! forge sign-in callback. Mobile builds disable default features, so none of
//! these modules or their crates enter the mobile dependency graph.

#[cfg(feature = "desktop")]
pub mod appimage;
mod backoff;
#[cfg(feature = "desktop")]
pub mod bundle;
pub mod connection;
pub mod credentials;
pub mod delivery;
#[cfg(feature = "desktop")]
mod forge_callback;
#[cfg(feature = "desktop")]
pub mod flatpak;
pub mod machine;
#[cfg(feature = "desktop")]
pub mod pool;
mod protocol;
#[cfg(feature = "desktop")]
pub mod registry;
#[cfg(all(feature = "desktop", unix))]
pub mod ssh;
/// Editor SSH writes OpenSSH's Unix configuration and runs the mesh helper's
/// Unix SSH relay; on Windows [`Pool::prepare_editor_ssh`] reports it as
/// unsupported.
#[cfg(all(feature = "desktop", windows))]
pub mod ssh {
    /// A stable, pinned alias understood by the host user's OpenSSH client.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct SshTarget {
        pub host: String,
    }
}
pub mod state;
mod streams;
pub mod transport;

pub use backoff::Backoff;
#[cfg(feature = "desktop")]
pub use bundle::BundledServers;
pub use connection::{ConnectOptions, ServerConnection, StreamHandle};
pub use credentials::{CredentialProvider, NoCredentials};
pub use machine::{Machine, THIS_DEVICE, TransportSpec};
#[cfg(feature = "desktop")]
pub use noli_mesh::{
    Controller, MeshClient, MeshPeer, MeshRequest, MeshStatus, PairedServer, Pairing,
};
pub use noli_wire::{ClientInfo, ClientKind};
pub use delivery::{BATCH_BYTES, DeliveryStats, Outbox, PENDING_BYTES, StreamBatch};
#[cfg(feature = "desktop")]
pub use pool::{EventSink, MeshTick, Pool, PoolConfig, PoolEvent};
#[cfg(feature = "desktop")]
pub use registry::{Registry, RegistryError};
pub use state::{
    ClientCall, ConnectStage, ConnectionState, MachineView, Operation, OperationStatus,
    OperationTarget, StreamCheckpoint, StreamEnvelope, StreamEvent, Uncertainty,
};
#[cfg(feature = "desktop")]
pub use state::schema_json;
pub use transport::{ByteStream, ConnectError, ConnectRetry, Transport};
#[cfg(feature = "desktop")]
pub use transport::{LocalSocket, MeshTunnel};
