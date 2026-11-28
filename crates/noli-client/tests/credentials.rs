#![allow(clippy::expect_used, clippy::unwrap_used)]

use noli_client::{CredentialProvider, Machine, NoCredentials, TransportSpec};
use noli_ui_api::AuthMethod;
use noli_wire::{AuthDescriptor, ServerDescriptor};

fn descriptor(methods: Vec<AuthMethod>) -> ServerDescriptor {
    ServerDescriptor {
        wire_versions: vec![noli_wire::WIRE_VERSION],
        server_version: "0.1.0".into(),
        server_id: "server".into(),
        label: "server".into(),
        hostname: "server".into(),
        os: "linux".into(),
        arch: "aarch64".into(),
        auth: AuthDescriptor { methods },
        ui_api_versions: vec![1],
        features: Vec::new(),
    }
}

#[tokio::test]
async fn local_and_mesh_authentication_are_not_interchangeable() {
    let local = Machine::this_device();
    let mesh = Machine {
        id: "mesh-a".into(),
        transport: TransportSpec::Mesh { instance_id: "a".repeat(64) },
        ..local.clone()
    };
    let peer_credentials = descriptor(vec![AuthMethod::PeerCredentials]);
    let paired_key = descriptor(vec![AuthMethod::PairedKey]);
    assert!(NoCredentials.credential(&local, &peer_credentials).await.unwrap().is_none());
    assert!(NoCredentials.credential(&mesh, &paired_key).await.unwrap().is_none());
    assert!(NoCredentials.credential(&mesh, &peer_credentials).await.is_err());
    assert!(NoCredentials.credential(&local, &paired_key).await.is_err());
}
