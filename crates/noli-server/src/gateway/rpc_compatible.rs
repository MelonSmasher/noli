//! Machine-local model declarations; credentials remain in the account vault.
use super::GatewayService;
use crate::runtime::{Failure, Result};
use noli_gateway::provider::openai_compat::{CompatibleEndpoint, OpenAiCompatibleAdapter};
use std::sync::Arc;

fn invalid() -> Failure {
    Failure::input("gateway.compatible_invalid", "Provide valid compatible endpoint profiles (at most 1 MiB), with explicit model capabilities and Chat Completions or Responses protocol.")
}
fn path(service: &GatewayService) -> Result<std::path::PathBuf> {
    Ok(service.store().map_err(|_| super::auth::unavailable())?.path().with_file_name("compatible-models.json"))
}
pub(super) async fn get(service: &GatewayService) -> Result<String> {
    let path = path(service)?;
    tokio::task::spawn_blocking(move || match noli_platform::fs::read(path) {
        Ok(bytes) if bytes.len() <= 1024 * 1024 => String::from_utf8(bytes).map_err(|_| invalid()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok("[]".into()),
        _ => Err(super::auth::unavailable()),
    }).await.map_err(|_| super::auth::unavailable())?
}
pub(super) async fn set(service: &GatewayService, configuration: String) -> Result<()> {
    if configuration.len() > 1024 * 1024 { return Err(invalid()); }
    let endpoints: Vec<CompatibleEndpoint> = serde_json::from_str(&configuration).map_err(|_| invalid())?;
    let mut bases = std::collections::BTreeSet::new();
    for endpoint in &endpoints {
        let base = &endpoint.base_url;
        if !base.username().is_empty() || base.password().is_some() || base.query().is_some() || base.fragment().is_some()
            || !bases.insert(base.as_str().trim_end_matches('/')) {
            return Err(invalid());
        }
        let mut ids = std::collections::BTreeSet::new();
        if endpoint.models.iter().any(|model| !ids.insert(&model.id)) { return Err(invalid()); }
    }
    let bytes = serde_json::to_vec_pretty(&endpoints).map_err(|_| invalid())?;
    let adapter = Arc::new(OpenAiCompatibleAdapter::from_config(&bytes).map_err(|_| invalid())?);
    let path = path(service)?;
    let auth = service.auth()?;
    let catalog = service.catalog()?;
    // No await between durable publication and both live adapter registrations.
    crate::paths::write_atomic(&path, &bytes, 0o600).map_err(|_| super::auth::unavailable())?;
    auth.register_adapter(adapter.clone());
    catalog.replace(adapter);
    super::rpc_policy::refresh(service).await
}
