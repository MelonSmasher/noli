//! Bounded native attestation retrieval and offline Sigstore verification.
//! Provider metadata never supplies trust roots or authorization policy.
use noli_ui_api::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, transport::{ApiRequest, ForgeRequester}};

pub const MAX_BUNDLE_BYTES: usize = 1024 * 1024;
pub const MAX_BUNDLES: usize = 16;
pub enum Attestations {
    Missing,
    Unsupported(String),
    Bundles(Vec<bytes::Bytes>),
}
impl std::fmt::Debug for Attestations {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => formatter.write_str("Missing"),
            Self::Unsupported(reason) => formatter.debug_tuple("Unsupported").field(reason).finish(),
            Self::Bundles(bundles) => formatter.debug_struct("Bundles").field("count", &bundles.len()).finish(),
        }
    }
}
fn malformed() -> ForgeError { ForgeError::Failed("The provider returned incomplete or malformed attestation data.".into()) }
fn digest(value: &str) -> bool { value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) }
async fn decode(response: crate::transport::ApiResponse) -> Result<Value, ForgeError> {
    tokio::task::spawn_blocking(move || response.json()).await.map_err(|_| malformed())?
}

async fn fetch_bundle_url(client: &(impl ForgeRequester + ?Sized), value: &str, cancel: &CancellationToken) -> Result<Value, ForgeError> {
    let url = url::Url::parse(value).map_err(|_| malformed())?;
    if value.len() > 16 * 1024 || url.scheme() != "https" || url.host_str().is_none() || !url.username().is_empty()
        || url.password().is_some() || url.fragment().is_some() { return Err(malformed()); }
    let response = client.request(ApiRequest::github_attestation_bundle(value.into()), cancel).await?;
    if response.status != 200 || response.truncation.is_some() { return Err(malformed()); }
    let crate::transport::ApiBody::Bytes(body) = response.body else { return Err(malformed()); };
    tokio::task::spawn_blocking(move || {
        if body.len() > MAX_BUNDLE_BYTES { return Err(malformed()); }
        if body.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'{') {
            return serde_json::from_slice(&body).map_err(|_| malformed());
        }
        let size = snap::raw::decompress_len(&body).map_err(|_| malformed())?;
        if size > MAX_BUNDLE_BYTES { return Err(malformed()); }
        let decoded = snap::raw::Decoder::new().decompress_vec(&body).map_err(|_| malformed())?;
        serde_json::from_slice(&decoded).map_err(|_| malformed())
    }).await.map_err(|_| malformed())?
}
pub fn validate_policy(policy: &ForgeAttestationPolicy) -> Result<(), ForgeError> {
    let values = [&policy.certificate_identity, &policy.oidc_issuer, &policy.source_repository, &policy.workflow_path,
        &policy.source_ref, &policy.source_sha, &policy.predicate_type];
    if values.iter().any(|v| v.is_empty() || v.len() > 2048 || v.chars().any(char::is_control))
        || !crate::releases::sha(&policy.source_sha) || !policy.source_ref.starts_with("refs/")
        || policy.workflow_path.starts_with('/') || policy.workflow_path.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return Err(ForgeError::Input("Specify an exact signer, issuer, repository URL, workflow path, ref, commit and predicate.".into()));
    }
    for value in [&policy.source_repository, &policy.oidc_issuer] {
        let url = url::Url::parse(value).map_err(|_| ForgeError::Input("Attestation repository and issuer must be HTTPS URLs.".into()))?;
        if url.scheme() != "https" || url.host_str().is_none() || !url.username().is_empty() || url.password().is_some()
            || url.query().is_some() || url.fragment().is_some() || value.ends_with('/') {
            return Err(ForgeError::Input("Attestation repository and issuer must be exact HTTPS URLs without credentials, query or trailing slash.".into()));
        }
    }
    let root_digest = match &policy.trust {
        ForgeAttestationTrust::Selected { root } => &root.sha256,
        ForgeAttestationTrust::PublicGood { sha256 } | ForgeAttestationTrust::Github { sha256 } => sha256,
    };
    if !digest(root_digest) { return Err(ForgeError::Input("Pin the SHA-256 of the selected trust root.".into())); }
    Ok(())
}

/// A 404 does not prove absence: deployments may hide an unsupported API behind it.
/// Only a successful, complete, empty collection is Missing.
pub async fn fetch(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, sha256: &str,
    cancel: &CancellationToken) -> Result<Attestations, ForgeError> {
    fetch_digest(client, context, sha256, false, cancel).await
}

pub async fn fetch_release(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, object_sha: &str,
    cancel: &CancellationToken) -> Result<Attestations, ForgeError> {
    if client.origin().provider != ForgeKind::Github { return Ok(Attestations::Unsupported("GitLab does not expose GitHub immutable release attestations.".into())); }
    fetch_digest(client, context, object_sha, true, cancel).await
}

async fn fetch_digest(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, sha256: &str, release: bool,
    cancel: &CancellationToken) -> Result<Attestations, ForgeError> {
    if !(if release { crate::releases::sha(sha256) } else { digest(sha256) }) { return Err(ForgeError::Input("Supply a lowercase artifact or Git object digest.".into())); }
    let origin = client.origin();
    if context.repository.origin != origin.id || context.origin_revision != origin.revision || context.ca_policy != origin.ca_policy
        || context.repository.id.provider() != origin.provider { return Err(ForgeError::Conflict("Attestation account or deployment changed.".into())); }
    let resolved = crate::origins::resolve_repository(client, crate::origins::RepositorySelector::Stable(context.repository.id.clone()), cancel).await?;
    if resolved.repository.repository != context.repository { return Err(ForgeError::Conflict("Attestation repository changed.".into())); }
    let github = origin.provider == ForgeKind::Github;
    let base = match &context.repository.id {
        StableRepositoryId::Github { .. } => {
            let (owner, name) = resolved.repository.path.split_once('/').filter(|(_, name)| !name.contains('/')).ok_or_else(malformed)?;
            let algorithm = if release && sha256.len() == 40 { "sha1" } else { "sha256" };
            format!("repos/{}/{}/attestations/{}", crate::releases::encode(owner), crate::releases::encode(name), crate::releases::encode(&format!("{algorithm}:{sha256}")))
        },
        StableRepositoryId::Gitlab { project_id } => format!("projects/{project_id}/attestations/{sha256}"),
    };
    let mut request = ApiRequest::get(base);
    request.max_bytes = MAX_BUNDLE_BYTES * MAX_BUNDLES;
    request.query.push(("per_page".into(), MAX_BUNDLES.to_string()));
    if release { request.query.push(("predicate_type".into(), "release".into())); }
    let response = match client.request(request, cancel).await {
        Ok(response) => response,
        Err(ForgeError::NotFound(_)) | Err(ForgeError::Unsupported(_)) => return Ok(Attestations::Unsupported("The deployment does not expose this attestation API, or hides this digest; absence cannot be established.".into())),
        Err(error) => return Err(error),
    };
    if response.status == 404 || response.status == 501 { return Ok(Attestations::Unsupported("Attestation API is unavailable on this deployment.".into())); }
    if response.status != 200 || response.truncation.is_some() { return Err(malformed()); }
    if response.headers.contains_key("link") || response.headers.get("x-next-page").is_some_and(|v| !v.as_bytes().is_empty()) {
        return Ok(Attestations::Unsupported("The attestation inventory exceeds the bounded page; verification is incomplete.".into()));
    }
    let mut value = decode(response).await?;
    let entries = if github { value.get_mut("attestations") } else { Some(&mut value) }.ok_or_else(malformed)?;
    let Value::Array(entries) = entries.take() else { return Err(malformed()); };
    // A full page without reliable pagination cannot prove complete absence of a matching signer.
    if entries.len() >= MAX_BUNDLES { return Ok(Attestations::Unsupported("Attestation inventory exceeds the bounded page; verification is incomplete.".into())); }
    if entries.is_empty() { return Ok(Attestations::Missing); }
    let mut bundles = Vec::with_capacity(entries.len());
    for mut entry in entries {
        if cancel.is_cancelled() { return Err(ForgeError::Cancelled("Attestation read cancelled.".into())); }
        if release {
            match entry["initiator"].as_str() { Some("github") => {}, Some(_) => continue, None => return Err(malformed()) }
        }
        let bundle = if github {
            if let Some(bundle) = entry.get_mut("bundle").filter(|bundle| bundle.is_object()) {
                bundle.take()
            } else {
                let value = entry["bundle_url"].as_str().ok_or_else(malformed)?;
                fetch_bundle_url(client, value, cancel).await?
            }
        } else {
            if entry["subject_digest"].as_str() != Some(sha256) { return Err(malformed()); }
            let iid = entry["iid"].as_u64().filter(|iid| *iid > 0).ok_or_else(malformed)?;
            let StableRepositoryId::Gitlab { project_id } = &context.repository.id else { return Err(malformed()); };
            let mut request = ApiRequest::get(format!("projects/{project_id}/attestations/{iid}/download"));
            request.max_bytes = MAX_BUNDLE_BYTES;
            let response = client.request(request, cancel).await?;
            if response.status != 200 || response.truncation.is_some() { return Err(malformed()); }
            decode(response).await?
        };
        let bytes = tokio::task::spawn_blocking(move || {
            let bytes = serde_json::to_vec(&bundle).map_err(|_| malformed())?;
            if bytes.len() > MAX_BUNDLE_BYTES { return Err(malformed()); }
            Ok(bytes::Bytes::from(bytes))
        }).await.map_err(|_| malformed())??;
        bundles.push(bytes);
    }
    if bundles.is_empty() { return Ok(Attestations::Missing); }
    Ok(Attestations::Bundles(bundles))
}

pub fn embedded_root(trust: &ForgeAttestationTrust) -> Option<&'static [u8]> {
    match trust {
        ForgeAttestationTrust::PublicGood { .. } => Some(sigstore_trust_root::SIGSTORE_PRODUCTION_TRUSTED_ROOT.as_bytes()),
        ForgeAttestationTrust::Github { .. } => Some(sigstore_trust_root::SIGSTORE_GITHUB_TRUSTED_ROOT.as_bytes()),
        ForgeAttestationTrust::Selected { .. } => None,
    }
}

/// CPU/JSON/crypto work: callers must run this on a blocking worker.
pub fn verify(sha256: &str, bundle: &[u8], root: &[u8], policy: &ForgeAttestationPolicy) -> ForgeAttestationResult {
    use ForgeAttestationFailure as Failure;
    let invalid = |reason| ForgeAttestationResult::Invalid { sha256: sha256.into(), reason };
    if validate_policy(policy).is_err() || !digest(sha256) { return invalid(Failure::MalformedBundle); }
    let expected_root = match &policy.trust {
        ForgeAttestationTrust::Selected { root } => &root.sha256,
        ForgeAttestationTrust::PublicGood { sha256 } | ForgeAttestationTrust::Github { sha256 } => sha256,
    };
    if bundle.len() > MAX_BUNDLE_BYTES || root.len() > MAX_BUNDLE_BYTES { return invalid(Failure::MalformedBundle); }
    if embedded_root(&policy.trust).is_some_and(|expected| expected != root) { return invalid(Failure::UntrustedCertificate); }
    let root_digest = format!("{:x}", Sha256::digest(root));
    if &root_digest != expected_root { return invalid(Failure::UntrustedCertificate); }
    let root = match std::str::from_utf8(root).ok().and_then(|root| sigstore_trust_root::TrustedRoot::from_json(root).ok()) {
        Some(root) => root, None => return invalid(Failure::UntrustedCertificate),
    };
    let bundle_digest = format!("{:x}", Sha256::digest(bundle));
    let bundle = match std::str::from_utf8(bundle).ok().and_then(|bundle| sigstore_verify::types::Bundle::from_json(bundle).ok()) {
        Some(bundle) => bundle, None => return invalid(Failure::MalformedBundle),
    };
    let sigstore_verify::types::SignatureContent::DsseEnvelope(envelope) = &bundle.content else {
        return ForgeAttestationResult::Unsupported { reason: "An attestation requires a DSSE in-toto statement, not a detached checksum signature.".into() };
    };
    if envelope.payload_type != "application/vnd.in-toto+json" { return invalid(Failure::MalformedBundle); }
    let statement: Value = match serde_json::from_slice(envelope.payload.as_bytes()) { Ok(value) => value, Err(_) => return invalid(Failure::MalformedBundle) };
    if statement["_type"].as_str() != Some("https://in-toto.io/Statement/v1") { return invalid(Failure::MalformedBundle); }
    if statement["predicateType"].as_str() != Some(&policy.predicate_type) { return invalid(Failure::PredicateMismatch); }
    if policy.require_transparency_log && bundle.verification_material.tlog_entries.is_empty() { return invalid(Failure::TransparencyLogMissing); }
    let mut verification_policy = sigstore_verify::VerificationPolicy::new(policy.certificate_identity.clone(), policy.oidc_issuer.clone());
    // GitHub's private Sigstore instance uses authenticated TSA timestamps, not public CT/Rekor.
    // The caller must explicitly choose that root and explicitly waive transparency inclusion.
    if !policy.require_transparency_log { verification_policy = verification_policy.skip_tlog_unsafe(); }
    if matches!(policy.trust, ForgeAttestationTrust::Github { .. }) { verification_policy = verification_policy.skip_sct(); }
    let artifact = match sigstore_verify::types::Sha256Hash::from_hex(sha256) { Ok(digest) => digest, Err(_) => return invalid(Failure::DigestMismatch) };
    let verifier = match sigstore_verify::Verifier::new(&root) { Ok(verifier) => verifier, Err(_) => return invalid(Failure::UntrustedCertificate) };
    let result = match verifier.verify(artifact, &bundle, &verification_policy) {
        Ok(result) => result,
        Err(error) => {
            use sigstore_verify::Error;
            let reason = match error {
                Error::IdentityMismatch { .. } => Failure::CertificateIdentityMismatch,
                Error::IssuerMismatch { .. } => Failure::IssuerMismatch,
                Error::ArtifactMismatch(_) => Failure::DigestMismatch,
                Error::SignatureInvalid(_) => Failure::InvalidSignature,
                Error::Certificate(_) | Error::Timestamp(_) | Error::InvalidTrustRoot(_) => Failure::UntrustedCertificate,
                Error::TransparencyLog(_) => Failure::TransparencyLogInvalid,
                Error::UnsupportedArtifact(_) | Error::UnsupportedBundle(_) => return ForgeAttestationResult::Unsupported { reason: "The Sigstore bundle uses an unsupported signature or log format.".into() },
                _ => Failure::MalformedBundle,
            };
            return invalid(reason);
        },
    };
    if !result.certificate_verified() || !result.identity_policy_checked() { return invalid(Failure::UntrustedCertificate); }
    let Some(certificate) = result.certificate() else { return invalid(Failure::UntrustedCertificate); };
    let claims = &certificate.ci_claims;
    if claims.source_repository_uri.as_deref() != Some(&policy.source_repository)
        || claims.source_repository_digest.as_deref() != Some(&policy.source_sha)
        || claims.source_repository_ref.as_deref() != Some(&policy.source_ref) { return invalid(Failure::SourceMismatch); }
    let workflow = format!("{}/{}@{}", policy.source_repository, policy.workflow_path, policy.source_ref);
    let gitlab_workflow = format!("{}//{}@{}", policy.source_repository, policy.workflow_path, policy.source_ref);
    if !claims.build_config_uri.as_deref().is_some_and(|value| value == workflow || value == gitlab_workflow) { return invalid(Failure::WorkflowMismatch); }
    ForgeAttestationResult::Verified { sha256: sha256.into(), bundle_sha256: bundle_digest,
        certificate_identity: policy.certificate_identity.clone(), oidc_issuer: policy.oidc_issuer.clone(),
        source_repository: policy.source_repository.clone(), workflow_path: policy.workflow_path.clone(),
        source_ref: policy.source_ref.clone(), source_sha: policy.source_sha.clone(), predicate_type: policy.predicate_type.clone(),
        trusted_root_sha256: root_digest, transparency_log_verified: result.tlog_verified(),
        integrated_time: result.integrated_time().map(|time| time.as_second()) }
}

#[cfg(test)]
#[path = "attestations_tests.rs"]
mod tests;
