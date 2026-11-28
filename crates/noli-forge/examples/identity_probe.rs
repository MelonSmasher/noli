//! Explicit native identity probe. Never reads ambient or CLI credentials.
//! Usage: identity_probe github|gitlab https://deployment [repository/path]
//!        [--account-stdin account-id] [--ca-pem certificate.pem]

use std::io::Read;

use noli_forge::origins::{RepositorySelector, default_origin, probe_origin, resolve_repository};
use noli_forge::transport::{ActorContext, BearerCredential, CaTrust, NativeTransport, TransportConfig};
use noli_ui_api::{ForgeAccountId, ForgeKind};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let provider = match args.next().as_deref() {
        Some("github") => ForgeKind::Github,
        Some("gitlab") => ForgeKind::Gitlab,
        _ => return Err("Expected provider github or gitlab, then explicit web deployment URL.".into()),
    };
    let base = args.next().ok_or("Missing explicit web deployment URL.")?;
    let mut origin = default_origin(provider, &base)?;
    let mut actor = ActorContext::PublicMetadata;
    let mut trust = None;
    let mut selector = None;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--account-stdin" => {
                let id = args.next().filter(|id| !id.is_empty()).ok_or("Missing explicit account ID.")?;
                if !matches!(actor, ActorContext::PublicMetadata) { return Err("Account supplied more than once.".into()); }
                let mut token = String::new();
                std::io::stdin().take(16 * 1024 + 1).read_to_string(&mut token)?;
                actor = ActorContext::Account { id: ForgeAccountId(id), credential: BearerCredential::new(token.trim_end())? };
            }
            "--ca-pem" => {
                if trust.is_some() { return Err("CA policy supplied more than once.".into()); }
                let path = args.next().ok_or("Missing CA PEM file.")?;
                let mut pem = Vec::new();
                std::fs::File::open(path)?.take(1024 * 1024 + 1).read_to_end(&mut pem)?;
                if pem.len() > 1024 * 1024 { return Err("CA PEM exceeds one MiB.".into()); }
                let material = CaTrust::from_pem(&pem)?;
                origin.ca_policy = Some(material.policy_ref());
                trust = Some(material);
            }
            _ if !argument.starts_with('-') && selector.is_none() => selector = Some(RepositorySelector::Path(argument)),
            _ => return Err("Unknown or repeated argument.".into()),
        }
    }
    let transport = NativeTransport::new(TransportConfig::default())?;
    let client = transport.client(origin, trust, actor)?;
    let cancel = CancellationToken::new();
    let probe = probe_origin(&client, &cancel).await?;
    println!("{}", serde_json::to_string(&probe)?);
    if let Some(selector) = selector {
        let first = resolve_repository(&client, selector, &cancel).await?;
        println!("{}", serde_json::to_string(&first.repository)?);
        let stable = resolve_repository(&client, RepositorySelector::Stable(first.repository.repository.id.clone()), &cancel).await?;
        if stable.repository.repository != first.repository.repository {
            return Err("Stable identity changed during native lookup.".into());
        }
        println!("{}", serde_json::to_string(&stable.repository)?);
    }
    Ok(())
}
