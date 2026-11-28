//! GitHub immutable release manifests are registry claims, not CI provenance.
use std::{collections::HashSet, str::FromStr};
use noli_ui_api::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use crate::{ForgeError, attestations::{self, Attestations, MAX_BUNDLE_BYTES}};
use ForgeReleaseAttestationFailure as Failure;
use ForgeReleaseAttestationResult as Outcome;

pub fn validate_policy(policy: &ForgeReleaseAttestationPolicy) -> Result<(), ForgeError> {
    let valid_identity = url::Url::parse(&policy.certificate_identity).ok().is_some_and(|url| {
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none() && url.port().is_none()
            && url.path() == "/" && url.query().is_none() && url.fragment().is_none()
            && url.host_str().and_then(|host| host.strip_suffix(".releases.github.com"))
                .is_some_and(|domain| !domain.is_empty() && domain.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    });
    let issuer_valid = match &policy.issuer {
        ForgeReleaseAttestationIssuer::Absent => true,
        ForgeReleaseAttestationIssuer::Exact { value } => !value.is_empty() && value.len() <= 2048 && !value.chars().any(char::is_control),
    };
    if !valid_identity || !issuer_valid || matches!(policy.trust, ForgeAttestationTrust::PublicGood { .. }) {
        return Err(ForgeError::Input("Release verification requires an exact GitHub release-service SAN, explicit issuer policy and pinned GitHub or selected trust root.".into()));
    }
    Ok(())
}
fn invalid(reason: Failure) -> Outcome { Outcome::Invalid { reason } }
fn statement(bundle: &sigstore_verify::types::Bundle) -> Result<Value, Failure> {
    let sigstore_verify::types::SignatureContent::DsseEnvelope(envelope) = &bundle.content else { return Err(Failure::MalformedBundle); };
    if envelope.payload_type != "application/vnd.in-toto+json" { return Err(Failure::MalformedBundle); }
    serde_json::from_slice(envelope.payload.as_bytes()).map_err(|_| Failure::MalformedBundle)
}
fn parse_bundle(bytes: &[u8]) -> Result<sigstore_verify::types::Bundle, Failure> {
    if bytes.len() > MAX_BUNDLE_BYTES { return Err(Failure::MalformedBundle); }
    std::str::from_utf8(bytes).ok().and_then(|text| sigstore_verify::types::Bundle::from_json(text).ok()).ok_or(Failure::MalformedBundle)
}
fn matches_purl(value: &str, identity: &ForgeReleaseAttestationIdentity) -> bool {
    let Ok(purl) = packageurl::PackageUrl::from_str(value) else { return false; };
    let Some((owner, name)) = identity.repository.split_once('/') else { return false; };
    purl.ty() == "github" && purl.namespace().is_some_and(|namespace| namespace.eq_ignore_ascii_case(owner))
        && purl.name().eq_ignore_ascii_case(name) && purl.version() == Some(identity.tag.as_str())
        && purl.qualifiers().is_empty() && purl.subpath().is_none()
}
fn release_identity(statement: &Value, identity: &ForgeReleaseAttestationIdentity) -> Result<(), Failure> {
    let predicate = &statement["predicate"];
    if statement["_type"].as_str() != Some("https://in-toto.io/Statement/v1")
        || predicate["tag"].as_str() != Some(&identity.tag)
        || !predicate["repository"].as_str().is_some_and(|repo| repo.eq_ignore_ascii_case(&identity.repository))
        || predicate["repositoryId"].as_str() != Some(&identity.repository_id)
        || !predicate["purl"].as_str().is_some_and(|purl| matches_purl(purl, identity)) {
        return Err(Failure::ReleaseIdentityMismatch);
    }
    match statement["predicateType"].as_str() {
        Some("https://in-toto.io/attestation/release/v0.1") if predicate["releaseId"].as_str() == Some(&identity.release_id) => Ok(()),
        Some("https://in-toto.io/attestation/release/v0.2") if predicate["databaseId"].as_str() == Some(&identity.release_id)
            && predicate["packageId"].as_str() == Some(&identity.repository_id) => Ok(()),
        _ => Err(Failure::ReleaseIdentityMismatch),
    }
}
fn assets(statement: &Value, identity: &ForgeReleaseAttestationIdentity) -> Result<Vec<ForgeReleaseAttestedAsset>, Failure> {
    let subjects = statement["subject"].as_array().filter(|subjects| subjects.len() <= 1001).ok_or(Failure::MalformedBundle)?;
    let mut found_tag = false;
    let mut names = HashSet::new();
    let mut assets = Vec::with_capacity(subjects.len().saturating_sub(1));
    let algorithm = if identity.tag_object_sha.len() == 40 { "sha1" } else { "sha256" };
    for subject in subjects {
        if let Some(uri) = subject["uri"].as_str().or_else(|| subject["name"].as_str().filter(|name| name.starts_with("pkg:"))) {
            if found_tag || !matches_purl(uri, identity) || subject["digest"][algorithm].as_str() != Some(&identity.tag_object_sha) { return Err(Failure::TagDigestMismatch); }
            found_tag = true;
            continue;
        }
        let name = subject["name"].as_str().filter(|name| !name.is_empty() && name.len() <= 255 && !name.chars().any(char::is_control)
            && !name.contains(['/', '\\']) && !matches!(*name, "." | "..")).ok_or(Failure::MalformedBundle)?;
        if !names.insert(name) { return Err(Failure::DuplicateAsset); }
        let digest = subject["digest"]["sha256"].as_str().filter(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
            .ok_or(Failure::AssetDigestMismatch)?;
        assets.push(ForgeReleaseAttestedAsset { name: name.into(), sha256: digest.into() });
    }
    if !found_tag { return Err(Failure::TagDigestMismatch); }
    Ok(assets)
}

/// Blocking-worker only. SHA-1 Git object identity is checked in the signed statement;
/// a signed SHA-256 asset subject lets the vetted verifier authenticate the entire envelope.
pub fn verify(bytes: &[u8], root: &[u8], policy: &ForgeReleaseAttestationPolicy,
    identity: &ForgeReleaseAttestationIdentity, local: Option<&ForgeReleaseAttestedAsset>) -> Outcome {
    if validate_policy(policy).is_err() || !crate::releases::sha(&identity.tag_object_sha) || !crate::releases::sha(&identity.target_sha) { return invalid(Failure::MalformedBundle); }
    let expected_root = match &policy.trust {
        ForgeAttestationTrust::Selected { root } => &root.sha256,
        ForgeAttestationTrust::Github { sha256 } => sha256,
        ForgeAttestationTrust::PublicGood { .. } => return invalid(Failure::UntrustedCertificate),
    };
    let root_hash = format!("{:x}", Sha256::digest(root));
    if root.len() > MAX_BUNDLE_BYTES || &root_hash != expected_root || attestations::embedded_root(&policy.trust).is_some_and(|embedded| embedded != root) { return invalid(Failure::UntrustedCertificate); }
    let Some(root) = std::str::from_utf8(root).ok().and_then(|text| sigstore_trust_root::TrustedRoot::from_json(text).ok()) else { return invalid(Failure::UntrustedCertificate); };
    let bundle = match parse_bundle(bytes) { Ok(bundle) => bundle, Err(reason) => return invalid(reason) };
    let statement = match statement(&bundle) { Ok(statement) => statement, Err(reason) => return invalid(reason) };
    if let Err(reason) = release_identity(&statement, identity) { return invalid(reason); }
    let assets = match assets(&statement, identity) { Ok(assets) => assets, Err(reason) => return invalid(reason) };
    if local.is_some_and(|local| !assets.iter().any(|asset| asset == local)) { return invalid(Failure::AssetDigestMismatch); }
    let digest = assets.first().map(|asset| asset.sha256.as_str()).or_else(|| (identity.tag_object_sha.len() == 64).then_some(identity.tag_object_sha.as_str()));
    if policy.require_transparency_log && bundle.verification_material.tlog_entries.is_empty() { return invalid(Failure::TransparencyLogMissing); }
    let (issuer, transparency_log_verified) = if let Some(digest) = digest {
        let mut verification = sigstore_verify::VerificationPolicy::any_identity()
            .require_identity(sigstore_verify::SubjectAltName::Uri(policy.certificate_identity.clone())).skip_sct();
        if let ForgeReleaseAttestationIssuer::Exact { value } = &policy.issuer { verification = verification.require_issuer(value.clone()); }
        if !policy.require_transparency_log { verification = verification.skip_tlog_unsafe(); }
        let artifact = match sigstore_verify::types::Sha256Hash::from_hex(digest) { Ok(artifact) => artifact, Err(_) => return invalid(Failure::AssetDigestMismatch) };
        let verifier = match sigstore_verify::Verifier::new(&root) { Ok(verifier) => verifier, Err(_) => return invalid(Failure::UntrustedCertificate) };
        let verified = match verifier.verify(artifact, &bundle, &verification) {
            Ok(result) => result,
            Err(error) => return invalid(match error {
                sigstore_verify::Error::IdentityMismatch { .. } => Failure::CertificateIdentityMismatch,
                sigstore_verify::Error::IssuerMismatch { .. } => Failure::IssuerMismatch,
                sigstore_verify::Error::SignatureInvalid(_) => Failure::InvalidSignature,
                sigstore_verify::Error::Certificate(_) | sigstore_verify::Error::Timestamp(_) | sigstore_verify::Error::InvalidTrustRoot(_) => Failure::UntrustedCertificate,
                sigstore_verify::Error::TransparencyLog(_) => Failure::TransparencyLogInvalid,
                _ => Failure::MalformedBundle,
            }),
        };
        if !verified.certificate_verified() || !verified.identity_policy_checked() { return invalid(Failure::UntrustedCertificate); }
        if matches!(policy.issuer, ForgeReleaseAttestationIssuer::Absent) && verified.issuer().is_some() { return invalid(Failure::IssuerMismatch); }
        (verified.issuer().map(str::to_owned), verified.tlog_verified())
    } else {
        if policy.require_transparency_log { return Outcome::Unsupported { reason: "SHA-1-only release manifests with required Rekor inclusion are unsupported; GitHub's release service uses authenticated TSA timestamps instead.".into() }; }
        match authenticate_empty_release(&bundle, &root, policy) { Ok(issuer) => (issuer, false), Err(reason) => return invalid(reason) }
    };
    Outcome::Verified { identity: identity.clone(), predicate_type: statement["predicateType"].as_str().unwrap_or_default().into(),
        purl: statement["predicate"]["purl"].as_str().unwrap_or_default().into(), assets, local_asset: local.cloned(),
        bundle_sha256: format!("{:x}", Sha256::digest(bytes)), certificate_identity: policy.certificate_identity.clone(), issuer,
        trusted_root_sha256: root_hash, transparency_log_verified }
}

/// SHA-1 is a signed Git object identity, not the signature algorithm. Empty
/// releases authenticate their envelope with maintained DSSE/TSA/X.509 primitives.
fn authenticate_empty_release(bundle: &sigstore_verify::types::Bundle, root: &sigstore_trust_root::TrustedRoot,
    policy: &ForgeReleaseAttestationPolicy) -> Result<Option<String>, Failure> {
    use sigstore_verify::{crypto, tsa, types::{bundle::VerificationMaterialContent, SignatureContent}};
    use rustls_pki_types::{CertificateDer, UnixTime};
    let SignatureContent::DsseEnvelope(envelope) = &bundle.content else { return Err(Failure::MalformedBundle); };
    let leaf = bundle.signing_certificate().ok_or(Failure::UntrustedCertificate)?;
    let certificate = crypto::parse_certificate_info(leaf).map_err(|_| Failure::UntrustedCertificate)?;
    if !matches!(&certificate.identity, Some(crypto::SubjectAltName::Uri(identity)) if identity == &policy.certificate_identity) { return Err(Failure::CertificateIdentityMismatch); }
    match &policy.issuer {
        ForgeReleaseAttestationIssuer::Absent if certificate.issuer.is_some() => return Err(Failure::IssuerMismatch),
        ForgeReleaseAttestationIssuer::Exact { value } if certificate.issuer.as_ref() != Some(value) => return Err(Failure::IssuerMismatch),
        _ => {},
    }
    crypto::verify_signature(&certificate.public_key, &envelope.pae(), &envelope.signature.sig,
        certificate.key_algorithm.default_signing_scheme()).map_err(|_| Failure::InvalidSignature)?;
    let timestamps = &bundle.verification_material.timestamp_verification_data.rfc3161_timestamps;
    if timestamps.is_empty() || timestamps.len() > 8 { return Err(Failure::UntrustedCertificate); }
    let authorities = root.tsa_authorities();
    let intermediates = match &bundle.verification_material.content {
        VerificationMaterialContent::Certificate(_) => Vec::new(),
        VerificationMaterialContent::X509CertificateChain { certificates } => certificates.iter().skip(1)
            .map(|entry| CertificateDer::from(entry.raw_bytes.as_bytes())).collect(),
        _ => return Err(Failure::UntrustedCertificate),
    };
    let leaf_der = CertificateDer::from(leaf.as_bytes());
    let end_entity = webpki::EndEntityCert::try_from(&leaf_der).map_err(|_| Failure::UntrustedCertificate)?;
    // DER content octets of id-kp-codeSigning (1.3.6.1.5.5.7.3.3), RFC 5280.
    const CODE_SIGNING_EKU: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x03];
    for timestamp in timestamps {
        let time = authorities.iter().find_map(|authority| tsa::verify_timestamp_for_authority(&timestamp.signed_timestamp, &envelope.signature.sig, authority).ok())
            .ok_or(Failure::UntrustedCertificate)?;
        if time < certificate.not_before || time > certificate.not_after || time > jiff::Timestamp::now() { return Err(Failure::UntrustedCertificate); }
        let seconds = u64::try_from(time.as_second()).map_err(|_| Failure::UntrustedCertificate)?;
        let trusted = root.certificate_authorities.iter().filter(|authority| authority.valid_for.is_none_or(|window| window.contains(time)))
            .flat_map(|authority| &authority.cert_chain.certificates).any(|entry| {
                let authority_der = CertificateDer::from(entry.raw_bytes.as_bytes());
                let Ok(anchor) = webpki::anchor_from_trusted_cert(&authority_der) else { return false; };
                end_entity.verify_for_usage(crypto::WEBPKI_VERIFICATION_ALGS, std::slice::from_ref(&anchor), &intermediates,
                    UnixTime::since_unix_epoch(std::time::Duration::from_secs(seconds)), webpki::KeyUsage::required(CODE_SIGNING_EKU), None, None).is_ok()
            });
        if !trusted { return Err(Failure::UntrustedCertificate); }
    }
    Ok(certificate.issuer)
}

/// Filter only on untrusted tag metadata, then require exactly one authenticated manifest.
pub fn verify_inventory(bundles: Attestations, root: &[u8], policy: &ForgeReleaseAttestationPolicy,
    identity: &ForgeReleaseAttestationIdentity, local: Option<&ForgeReleaseAttestedAsset>) -> Outcome {
    let missing = || Outcome::Missing { tag: identity.tag.clone(), tag_object_sha: identity.tag_object_sha.clone() };
    match bundles {
        Attestations::Missing => missing(),
        Attestations::Unsupported(reason) => Outcome::Unsupported { reason },
        Attestations::Bundles(bundles) => {
            let mut matching = None;
            for bytes in &bundles {
                let parsed = match parse_bundle(bytes).and_then(|bundle| statement(&bundle)) { Ok(parsed) => parsed, Err(reason) => return invalid(reason) };
                if parsed["predicate"]["tag"].as_str() != Some(&identity.tag) { continue; }
                if matching.replace(bytes).is_some() { return invalid(Failure::AmbiguousManifest); }
            }
            matching.map_or_else(missing, |bundle| verify(bundle, root, policy, identity, local))
        },
    }
}

#[cfg(test)]
#[path = "release_attestations_tests.rs"]
mod tests;
