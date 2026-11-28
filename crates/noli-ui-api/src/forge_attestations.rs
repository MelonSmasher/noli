//! Attestation verification is separate from checksums and tag signatures.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCacheContext, ForgeSelectedReleaseAsset};

/// Exact values only. The verifier must not accept an implicit identity or trust root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeAttestationPolicy {
    pub certificate_identity: String,
    pub oidc_issuer: String,
    pub source_repository: String,
    pub workflow_path: String,
    pub source_ref: String,
    pub source_sha: String,
    pub predicate_type: String,
    pub trust: ForgeAttestationTrust,
    pub require_transparency_log: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeAttestationTrust {
    /// A privately selected Sigstore trusted-root document. Its digest is consent-bound.
    Selected { root: ForgeSelectedReleaseAsset },
    /// A pinned public-good trust root, never a provider-selected download URL.
    PublicGood { sha256: String },
    /// GitHub's private Sigstore instance, pinned independently of public-good roots.
    Github { sha256: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeAttestationRead {
    Download { sha256: String },
    Verify { artifact: ForgeSelectedReleaseAsset, bundle: ForgeSelectedReleaseAsset, policy: ForgeAttestationPolicy },
    VerifyAssetProvenance { tag: String, asset_id: String, policy: ForgeAttestationPolicy },
    VerifyReleaseProvenance { tag: String, policy: ForgeAttestationPolicy },
    VerifyRelease { tag: String, policy: ForgeReleaseAttestationPolicy },
    VerifyAsset { tag: String, artifact: ForgeSelectedReleaseAsset, policy: ForgeReleaseAttestationPolicy },
}

/// GitHub's release service is not a CI workflow signer. No implicit issuer wildcard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleaseAttestationPolicy {
    pub certificate_identity: String,
    pub issuer: ForgeReleaseAttestationIssuer,
    pub trust: ForgeAttestationTrust,
    pub require_transparency_log: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReleaseAttestationIssuer { Absent, Exact { value: String } }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleaseAttestationIdentity {
    pub repository: String,
    pub repository_id: String,
    pub release_id: String,
    pub tag: String,
    pub tag_object_sha: String,
    pub target_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleaseAttestedAsset { pub name: String, pub sha256: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReleaseAttestationFailure {
    MalformedBundle, InvalidSignature, UntrustedCertificate, CertificateIdentityMismatch,
    IssuerMismatch, ReleaseIdentityMismatch, TagDigestMismatch, AssetDigestMismatch,
    DuplicateAsset, AmbiguousManifest, TransparencyLogMissing, TransparencyLogInvalid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReleaseAttestationResult {
    Missing { tag: String, tag_object_sha: String },
    Unsupported { reason: String },
    Invalid { reason: ForgeReleaseAttestationFailure },
    Verified {
        identity: ForgeReleaseAttestationIdentity,
        predicate_type: String,
        purl: String,
        assets: Vec<ForgeReleaseAttestedAsset>,
        /// Set only when a consent-bound local file matched a signed asset name and digest.
        local_asset: Option<ForgeReleaseAttestedAsset>,
        bundle_sha256: String,
        certificate_identity: String,
        issuer: Option<String>,
        trusted_root_sha256: String,
        transparency_log_verified: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeAttestationFailure {
    MalformedBundle, DigestMismatch, InvalidSignature, UntrustedCertificate,
    CertificateIdentityMismatch, IssuerMismatch, WorkflowMismatch, SourceMismatch,
    PredicateMismatch, TransparencyLogMissing, TransparencyLogInvalid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeAttestationResult {
    Missing { sha256: String },
    Unsupported { reason: String },
    Invalid { sha256: String, reason: ForgeAttestationFailure },
    Downloaded { sha256: String, ticket: String, bytes: u64, bundle_sha256: String, expires_ms: i64 },
    Verified {
        sha256: String,
        bundle_sha256: String,
        certificate_identity: String,
        oidc_issuer: String,
        source_repository: String,
        workflow_path: String,
        source_ref: String,
        source_sha: String,
        predicate_type: String,
        trusted_root_sha256: String,
        transparency_log_verified: bool,
        integrated_time: Option<i64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeAttestationAssetResult {
    pub asset_id: String,
    pub name: String,
    pub result: ForgeAttestationResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeAttestationResponse {
    pub context: ForgeCacheContext,
    pub checked_ms: i64,
    pub results: Vec<ForgeAttestationAssetResult>,
    /// False when pagination or any download prevented a complete release inventory.
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<ForgeReleaseAttestationResult>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verification_never_defaults_identity_workflow_or_trust() {
        let policy = json!({"certificate_identity":"identity","oidc_issuer":"issuer",
            "source_repository":"team/repo","workflow_path":".github/workflows/release.yml",
            "source_ref":"refs/tags/v1","source_sha":"1".repeat(40),"predicate_type":"https://slsa.dev/provenance/v1",
            "trust":{"kind":"public_good","sha256":"a".repeat(64)},"require_transparency_log":true});
        assert!(serde_json::from_value::<ForgeAttestationPolicy>(policy.clone()).is_ok());
        for key in ["certificate_identity", "oidc_issuer", "source_repository", "workflow_path", "source_ref", "source_sha", "predicate_type", "trust", "require_transparency_log"] {
            let mut missing = policy.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(serde_json::from_value::<ForgeAttestationPolicy>(missing).is_err(), "{key}");
        }
        let outcomes = [
            ForgeAttestationResult::Missing {sha256:"a".repeat(64)},
            ForgeAttestationResult::Invalid {sha256:"a".repeat(64), reason:ForgeAttestationFailure::InvalidSignature},
            ForgeAttestationResult::Unsupported {reason:"Provider has no attestation API.".into()},
        ];
        let states: Vec<_> = outcomes.iter().map(|value|serde_json::to_value(value).unwrap()["state"].clone()).collect();
        assert_eq!(states, vec![json!("missing"),json!("invalid"),json!("unsupported")]);
    }

    #[test]
    fn native_attestation_reads_reject_borrowed_authority_and_endpoints() {
        let request = json!({"action":"read","read":{"resource":"attestations","request":{"action":"download","sha256":"a".repeat(64)}}});
        assert!(serde_json::from_value::<crate::ForgeReadToolRequest>(request.clone()).is_ok());
        for field in ["url", "account", "repository", "owner", "session_id", "path", "token", "root"] {
            let mut forged = request.clone();
            forged["read"]["request"][field] = json!("untrusted-authority");
            assert!(serde_json::from_value::<crate::ForgeReadToolRequest>(forged).is_err(), "{field}");
        }
        let schema = crate::ForgeReadToolRequest::model_parameters().unwrap();
        assert!(schema["$defs"].get("ForgeAttestationRead").is_some());
        let github = json!({"kind":"github","sha256":"a".repeat(64)});
        assert!(matches!(serde_json::from_value::<ForgeAttestationTrust>(github).unwrap(), ForgeAttestationTrust::Github { .. }));
    }

    #[test]
    fn release_manifest_policy_never_inherits_workflow_or_issuer_defaults() {
        let policy=json!({"certificate_identity":"https://dotcom.releases.github.com","issuer":{"kind":"absent"},
            "trust":{"kind":"github","sha256":"a".repeat(64)},"require_transparency_log":false});
        let request=json!({"action":"verify_release","tag":"v1","policy":policy});
        assert!(matches!(serde_json::from_value::<ForgeAttestationRead>(request.clone()).unwrap(),ForgeAttestationRead::VerifyRelease {..}));
        for field in ["certificate_identity","issuer","trust","require_transparency_log"] {
            let mut missing=request.clone();missing["policy"].as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<ForgeAttestationRead>(missing).is_err(),"{field}");
        }
        let mut forged=request.clone();forged["asset_id"]=json!("provider-asset");
        assert!(serde_json::from_value::<ForgeAttestationRead>(forged).is_err());
        let mut local=request;local["action"]=json!("verify_asset");
        assert!(serde_json::from_value::<ForgeAttestationRead>(local).is_err(),"verify_asset requires an explicitly selected local artifact");
    }
}
