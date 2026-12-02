//! Ephemeral key entry: secrets never enter command receipts or UI results.
use super::{
    GatewayService,
    auth::{account_failure, family, key_label, key_view, refusal_message, scope, unavailable},
};
use crate::runtime::{Failure, Result};
use noli_gateway::{
    auth::{SecretMaterial, keycheck::{KeyOutcome, Refusal}},
    provider::{Channel, WorkspaceId},
};
use noli_ui_api::gateway::*;

/// An unparseable workspace is refused locally; the key is never sent with it.
fn workspace(raw: Option<String>) -> std::result::Result<Option<WorkspaceId>, Refusal> {
    raw.map(WorkspaceId::try_from).transpose().map_err(|_| Refusal::WorkspaceInvalid)
}

pub(super) async fn handle_check(
    service: &GatewayService,
    secret: KeySecret,
    provider: Option<ProviderKind>,
    base_url: Option<String>,
    workspace_id: Option<String>,
) -> Result<KeyCheck> {
    let auth = service.auth()?;
    if workspace_id.is_none() && vertex_input(secret.expose(), provider) {
        return Ok(check_vertex(secret.expose(), &auth.cancellation()).await);
    }
    let workspace = match workspace(workspace_id) {
        Ok(workspace) => workspace,
        Err(refusal) => return Ok(KeyCheck {
            provider: Some(ProviderKind::Anthropic),
            provider_label: Some("Anthropic".into()),
            detected: KeyDetection::AsGiven,
            result: KeyResult::Rejected { message: refusal_message(refusal).into() },
        }),
    };
    // Model-list reads only, never inference; keys.add verifies the same way again.
    let report = auth
        .keys
        .preview(
            secret.expose(),
            provider.map(family),
            base_url.as_deref(),
            workspace.as_ref(),
            &auth.cancellation(),
        )
        .await;
    Ok(key_view(&report))
}

pub(super) async fn handle_add(
    service: &GatewayService,
    secret: KeySecret,
    provider: ProviderKind,
    account_label: Option<String>,
    base_url: Option<String>,
    sync: SyncChoice,
    workspace_id: Option<String>,
) -> Result<AccountView> {
    let auth = service.auth()?;
    if workspace_id.is_none() && vertex_input(secret.expose(), Some(provider)) {
        if base_url.is_some() {
            return Err(Failure::input(
                "gateway.key_rejected",
                "Vertex credentials use Google's token service.",
            ));
        }
        let project = noli_gateway::provider::gemini::vertex::detect_project(secret.expose())
            .map_err(|_| {
                Failure::input(
                    "gateway.key_rejected",
                    "The Vertex credential or project is invalid.",
                )
            })?;
        let models =
            noli_gateway::provider::gemini::vertex::check(secret.expose(), &auth.cancellation())
                .await
                .map_err(|_| {
                    Failure::input(
                        "gateway.key_rejected",
                        "The Vertex credential could not be validated.",
                    )
                })?;
        let record = auth
            .accounts
            .save(
                noli_gateway::provider::ProviderFamily::Gemini,
                Channel::Vertex {
                    location: Default::default(),
                },
                account_label.unwrap_or_else(|| format!("Vertex AI · project {project}")),
                scope(sync),
                SecretMaterial::ServiceAccount(secret.expose().to_owned().into()),
                None,
            )
            .await
            .map_err(account_failure)?;
        let id = record.id.clone();
        let settings = auth.accounts.settings.clone();
        tokio::task::spawn_blocking(move || settings.put_models(&id, models))
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?;
        let view = auth.account_view(record).await?;
        auth.publish_accounts().await?;
        return Ok(view);
    }
    let workspace = workspace(workspace_id)
        .map_err(|refusal| Failure::input("gateway.key_rejected", refusal_message(refusal)))?;
    // Revalidate rather than trusting a stale client-side check: the same
    // model-list read as the preview, never paid inference.
    let report = auth
        .keys
        .check(
            secret.expose(),
            Some(family(provider)),
            base_url.as_deref(),
            workspace.as_ref(),
            &auth.cancellation(),
        )
        .await;
    let suggested_label = key_label(&report);
    let KeyOutcome::Works(models) = report.result else {
        return Err(Failure::input(
            "gateway.key_rejected",
            match report.result {
                KeyOutcome::NeedsKey => "This endpoint needs a key. Paste its API key to connect.",
                KeyOutcome::UseSignIn => "Use sign-in to connect this subscription account.",
                KeyOutcome::CouldNotReach | KeyOutcome::Cancelled
                    if report.provider == Some(noli_gateway::provider::ProviderFamily::Anthropic) => {
                    "The key could not be verified; please try again."
                }
                KeyOutcome::CouldNotReach | KeyOutcome::Cancelled => {
                    "The provider could not be reached; please try again."
                }
                KeyOutcome::NeedsProvider => "Choose a provider and its model-list endpoint.",
                KeyOutcome::Refused(refusal) => refusal_message(refusal),
                _ => "The key was not accepted; check the key and provider.",
            },
        ));
    };
    let family = report.provider.ok_or_else(unavailable)?;
    let channel = report.base_url.map_or(Channel::ApiKey { workspace_id: workspace }, |base_url| Channel::Custom { base_url });
    let record = auth
        .accounts
        .save(
            family,
            channel,
            account_label.unwrap_or(suggested_label),
            scope(sync),
            if secret.expose().is_empty() {
                SecretMaterial::NoKey
            } else {
                SecretMaterial::ApiKey(secret.expose().to_owned().into())
            },
            None,
        )
        .await
        .map_err(account_failure)?;
    let id = record.id.clone();
    let settings = auth.accounts.settings.clone();
    tokio::task::spawn_blocking(move || settings.put_models(&id, models))
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    let view = auth.account_view(record).await?;
    auth.publish_accounts().await?;
    Ok(view)
}

fn vertex_input(secret: &str, provider: Option<ProviderKind>) -> bool {
    provider.is_none_or(|p| p == ProviderKind::Gemini) && secret.trim_start().starts_with('{')
}
async fn check_vertex(secret: &str, cancel: &tokio_util::sync::CancellationToken) -> KeyCheck {
    let project = noli_gateway::provider::gemini::vertex::detect_project(secret);
    let label = project.as_ref().map(|p| format!("Vertex AI · project {p}"));
    let result = if project.is_ok() {
        match noli_gateway::provider::gemini::vertex::check(secret, cancel).await {
            Ok(models) => KeyResult::Works {
                models: models.len() as u32,
                examples: models
                    .into_iter()
                    .take(3)
                    .map(|m| m.display_name.unwrap_or(m.id))
                    .collect(),
                suggested_label: label.clone().unwrap_or_else(|_| "Vertex AI".into()),
            },
            Err(error) => vertex_failure(&error),
        }
    } else {
        KeyResult::Rejected {
            message: "The Vertex credential or project is invalid.".into(),
        }
    };
    KeyCheck {
        provider: Some(ProviderKind::Gemini),
        provider_label: Some(label.unwrap_or_else(|_| "Vertex AI".into())),
        detected: KeyDetection::FromKey,
        result,
    }
}

fn vertex_failure(error: &noli_gateway::provider::ProviderError) -> KeyResult {
    use noli_gateway::canonical::{UpstreamEvent, UpstreamPhase, UpstreamStatusSource};
    use noli_gateway::provider::ProviderError;
    let unreachable = match error {
        ProviderError::Transport(_) | ProviderError::Timeout { .. } | ProviderError::Cancelled => true,
        ProviderError::Upstream { diagnostic: Some(diagnostic), .. } => {
            diagnostic.status_source == UpstreamStatusSource::Inferred
                && (diagnostic.phase == UpstreamPhase::Transport
                    || diagnostic.transport_category.is_some()
                    || diagnostic.event == Some(UpstreamEvent::ConnectionClosed))
        }
        _ => false,
    };
    if unreachable {
        KeyResult::CouldNotReach { message: "Google could not be reached; please try again.".into() }
    } else {
        KeyResult::Rejected { message: "The Vertex credential could not be validated.".into() }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use noli_gateway::canonical::{ErrorClass, UpstreamDiagnostic, UpstreamEvent, UpstreamPhase, UpstreamStatusSource, UpstreamTransportCategory};
    use noli_gateway::provider::ProviderError;

    #[test]
    fn vertex_transport_evidence_is_unreachable_not_rejected_credentials() {
        for phase in [UpstreamPhase::Transport, UpstreamPhase::WebsocketStream] {
            let mut diagnostic = UpstreamDiagnostic::inferred(phase);
            diagnostic.event = Some(UpstreamEvent::ConnectionClosed);
            diagnostic.transport_category = Some(UpstreamTransportCategory::IoReset);
            let error = ProviderError::Upstream { class: ErrorClass::Transient, status: 502, retry_after_ms: None, diagnostic: Some(diagnostic) };
            assert!(matches!(vertex_failure(&error), KeyResult::CouldNotReach { .. }));
        }
        let legacy = ProviderError::Transport("Bearer private-secret https://private.invalid".into());
        let result = vertex_failure(&legacy);
        assert!(matches!(result, KeyResult::CouldNotReach { .. }));
        assert!(!serde_json::to_string(&result).unwrap().contains("private"));
    }

    #[test]
    fn vertex_reported_http_credential_failure_stays_rejected() {
        let mut diagnostic = UpstreamDiagnostic::inferred(UpstreamPhase::HttpResponse);
        diagnostic.status_source = UpstreamStatusSource::Http;
        diagnostic.reported_status = Some(401);
        let error = ProviderError::Upstream { class: ErrorClass::AuthRevoked, status: 401, retry_after_ms: None, diagnostic: Some(diagnostic) };
        assert!(matches!(vertex_failure(&error), KeyResult::Rejected { .. }));
    }
}
