use super::*;
use serde_json::json;
use std::collections::VecDeque;
use parking_lot::Mutex;
use crate::transport::{ApiBody, ApiResponse, Validators};

// Unmodified public provenance from prefix-dev/sigstore-example, redistributed
// from sigstore/sigstore-rust (Apache-2.0). See docs/releases.md for pinned source.
const BUNDLE: &[u8] = include_bytes!("../tests/fixtures/attestations/conda.sigstore.json");
const ARTIFACT: &[u8] = include_bytes!("../tests/fixtures/attestations/signed-package.conda");
const SHA256: &str = "54303491a8418fbed24344b513546182c29b43bf282ceb433af65e2299f9271f";
fn policy() -> ForgeAttestationPolicy {
    ForgeAttestationPolicy {
        certificate_identity: "https://github.com/prefix-dev/sigstore-example/.github/workflows/action.yaml@refs/heads/main".into(),
        oidc_issuer: "https://token.actions.githubusercontent.com".into(),
        source_repository: "https://github.com/prefix-dev/sigstore-example".into(),
        workflow_path: ".github/workflows/action.yaml".into(), source_ref: "refs/heads/main".into(),
        source_sha: "193b5bd7d3985809503963ae400594ea16df31cf".into(),
        predicate_type: "https://schemas.conda.org/attestations-publish-1.schema.json".into(),
        trust: ForgeAttestationTrust::PublicGood { sha256: format!("{:x}", Sha256::digest(sigstore_trust_root::SIGSTORE_PRODUCTION_TRUSTED_ROOT.as_bytes())) },
        require_transparency_log: true,
    }
}
fn check(bundle: &[u8], policy: &ForgeAttestationPolicy) -> ForgeAttestationResult {
    verify(SHA256, bundle, sigstore_trust_root::SIGSTORE_PRODUCTION_TRUSTED_ROOT.as_bytes(), policy)
}
#[test]
fn real_bundle_and_artifact_verify_against_pinned_public_root() {
    assert_eq!(format!("{:x}", Sha256::digest(ARTIFACT)), SHA256);
    let result = check(BUNDLE, &policy());
    assert!(matches!(result, ForgeAttestationResult::Verified { transparency_log_verified: true, integrated_time: Some(_), .. }), "{result:?}");
}
#[test]
fn real_bundle_rejects_wrong_signer_issuer_workflow_ref_commit_and_trust() {
    use ForgeAttestationFailure::*;
    for (field, failure) in [("identity", CertificateIdentityMismatch), ("issuer", IssuerMismatch),
        ("workflow", WorkflowMismatch), ("ref", SourceMismatch), ("commit", SourceMismatch),
        ("repository", SourceMismatch), ("predicate", PredicateMismatch), ("root", UntrustedCertificate)] {
        let mut policy = policy();
        match field {
            "identity" => policy.certificate_identity = "https://github.com/attacker/repo/.github/workflows/action.yaml@refs/heads/main".into(),
            "issuer" => policy.oidc_issuer = "https://issuer.invalid".into(),
            "workflow" => policy.workflow_path = ".github/workflows/other.yaml".into(),
            "ref" => policy.source_ref = "refs/heads/other".into(),
            "commit" => policy.source_sha = "1".repeat(40),
            "repository" => policy.source_repository = "https://github.com/attacker/repo".into(),
            "predicate" => policy.predicate_type = "https://slsa.dev/provenance/v1".into(),
            "root" => policy.trust = ForgeAttestationTrust::PublicGood { sha256: "0".repeat(64) },
            _ => unreachable!(),
        }
        assert_eq!(check(BUNDLE, &policy), ForgeAttestationResult::Invalid { sha256: SHA256.into(), reason: failure }, "{field}");
    }
}
#[test]
fn tampered_signature_payload_log_checkpoint_and_artifact_are_invalid() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    for field in ["signature", "payload", "proof", "checkpoint", "time"] {
        let mut bundle: Value = serde_json::from_slice(BUNDLE).unwrap();
        match field {
            "signature" => {
                let signature = bundle["dsseEnvelope"]["signatures"][0]["sig"].as_str().unwrap();
                let mut signature = STANDARD.decode(signature).unwrap();
                *signature.last_mut().unwrap() ^= 1;
                bundle["dsseEnvelope"]["signatures"][0]["sig"] = json!(STANDARD.encode(signature));
            },
            "payload" => {
                let payload = bundle["dsseEnvelope"]["payload"].as_str().unwrap();
                let mut payload: Value = serde_json::from_slice(&STANDARD.decode(payload).unwrap()).unwrap();
                payload["predicate"]["targetChannel"] = json!("https://attacker.invalid");
                bundle["dsseEnvelope"]["payload"] = json!(STANDARD.encode(serde_json::to_vec(&payload).unwrap()));
            },
            "proof" => bundle["verificationMaterial"]["tlogEntries"][0]["inclusionProof"]["hashes"][0] = json!(STANDARD.encode([0; 32])),
            "checkpoint" => bundle["verificationMaterial"]["tlogEntries"][0]["inclusionProof"]["checkpoint"]["envelope"] = json!("forged checkpoint"),
            "time" => bundle["verificationMaterial"]["tlogEntries"][0]["integratedTime"] = json!("1"),
            _ => unreachable!(),
        }
        let result = check(&serde_json::to_vec(&bundle).unwrap(), &policy());
        assert!(matches!(result, ForgeAttestationResult::Invalid { .. }), "{field}: {result:?}");
    }
    assert_eq!(verify(&"0".repeat(64), BUNDLE, sigstore_trust_root::SIGSTORE_PRODUCTION_TRUSTED_ROOT.as_bytes(), &policy()),
        ForgeAttestationResult::Invalid { sha256: "0".repeat(64), reason: ForgeAttestationFailure::DigestMismatch });
}
#[test]
fn missing_log_and_malformed_bundle_do_not_verify() {
    let mut bundle: Value = serde_json::from_slice(BUNDLE).unwrap();
    bundle["verificationMaterial"]["tlogEntries"] = json!([]);
    assert_eq!(check(&serde_json::to_vec(&bundle).unwrap(), &policy()), ForgeAttestationResult::Invalid { sha256: SHA256.into(), reason: ForgeAttestationFailure::TransparencyLogMissing });
    assert!(matches!(check(b"{}", &policy()), ForgeAttestationResult::Invalid { reason: ForgeAttestationFailure::MalformedBundle, .. }));
}
struct Reads { origin: ForgeOrigin, values: Mutex<VecDeque<std::result::Result<Value, ForgeError>>>, raw: Mutex<Option<Vec<u8>>> }
impl ForgeRequester for Reads {
    fn origin(&self) -> &ForgeOrigin { &self.origin }
    async fn request(&self, request: ApiRequest, cancel: &CancellationToken) -> Result<ApiResponse, ForgeError> {
        assert!(!request.is_mutation());
        if cancel.is_cancelled() { return Err(ForgeError::Cancelled("cancelled fixture".into())); }
        if request.rest_read_cache_key().is_none() {
            return Ok(ApiResponse { status: 200, headers: Default::default(), body: ApiBody::Bytes(self.raw.lock().take().expect("unexpected bundle URL read")), validators: Validators::default(), truncation: None });
        }
        let value = self.values.lock().pop_front().expect("unexpected read")?;
        Ok(ApiResponse { status: 200, headers: Default::default(), body: ApiBody::Bytes(serde_json::to_vec(&value).unwrap()), validators: Validators::default(), truncation: None })
    }
}
fn fixture(provider: ForgeKind, result: std::result::Result<Value, ForgeError>, bundle: Option<Value>) -> (Reads, ForgeCacheContext) {
    let origin = crate::origins::default_origin(provider.clone(), "https://forge.fixture.invalid").unwrap();
    let (id, repository) = if provider == ForgeKind::Github {
        (StableRepositoryId::Github { repository_id: "17".into(), node_id: "R_17".into() }, json!({"id":17,"node_id":"R_17","full_name":"team/repo","html_url":"https://forge.fixture.invalid/team/repo"}))
    } else {
        (StableRepositoryId::Gitlab { project_id: "17".into() }, json!({"id":17,"path_with_namespace":"team/repo","web_url":"https://forge.fixture.invalid/team/repo"}))
    };
    let context = ForgeCacheContext { repository: ForgeRepositoryRef { origin: origin.id.clone(), id }, account: ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()), authorization_generation: 1, binding_generation: Some(1), origin_revision: origin.revision, ca_policy: None };
    let mut values = VecDeque::from([Ok(repository), result]);
    if let Some(bundle) = bundle { values.push_back(Ok(bundle)); }
    (Reads { origin, values: Mutex::new(values), raw: Mutex::new(None) }, context)
}
#[tokio::test]
async fn native_github_and_gitlab_fetch_real_bundles_and_distinguish_missing() {
    let bundle: Value = serde_json::from_slice(BUNDLE).unwrap();
    for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
        let github = provider == ForgeKind::Github;
        let listing = if github { json!({"attestations":[{"bundle":bundle}]}) }
            else { json!([{"iid":3,"subject_digest":SHA256,"download_url":"https://attacker.invalid/ignored"}]) };
        let (client, context) = fixture(provider.clone(), Ok(listing), (!github).then(|| bundle.clone()));
        let Attestations::Bundles(bundles) = fetch(&client, &context, SHA256, &CancellationToken::new()).await.unwrap() else { panic!("expected native bundles"); };
        assert_eq!(bundles.len(), 1);
        assert!(matches!(check(&bundles[0], &policy()), ForgeAttestationResult::Verified { .. }));
        assert!(client.values.lock().is_empty());
        let empty = if github { json!({"attestations":[]}) } else { json!([]) };
        let (client, context) = fixture(provider.clone(), Ok(empty), None);
        assert!(matches!(fetch(&client, &context, SHA256, &CancellationToken::new()).await.unwrap(), Attestations::Missing));
        let (client, context) = fixture(provider, Err(ForgeError::NotFound("API absent".into())), None);
        assert!(matches!(fetch(&client, &context, SHA256, &CancellationToken::new()).await.unwrap(), Attestations::Unsupported(_)));
    }
}
#[tokio::test]
async fn auth_denial_context_change_and_cancellation_never_become_missing() {
    let (client, context) = fixture(ForgeKind::Github, Err(ForgeError::PermissionDenied("denied".into())), None);
    assert!(matches!(fetch(&client, &context, SHA256, &CancellationToken::new()).await, Err(ForgeError::PermissionDenied(_))));
    let (client, mut context) = fixture(ForgeKind::Github, Ok(json!({"attestations":[]})), None);
    context.authorization_generation += 1;
    context.origin_revision += 1;
    assert!(matches!(fetch(&client, &context, SHA256, &CancellationToken::new()).await, Err(ForgeError::Conflict(_))));
    let cancel = CancellationToken::new(); cancel.cancel();
    let (client, context) = fixture(ForgeKind::Github, Ok(json!({"attestations":[]})), None);
    assert!(matches!(fetch(&client, &context, SHA256, &cancel).await, Err(ForgeError::Cancelled(_))));
}

#[test]
fn named_roots_cannot_be_replaced_even_with_a_matching_caller_digest() {
    let root = sigstore_trust_root::SIGSTORE_GITHUB_TRUSTED_ROOT.as_bytes();
    let mut policy = policy();
    policy.trust = ForgeAttestationTrust::PublicGood { sha256: format!("{:x}", Sha256::digest(root)) };
    assert_eq!(verify(SHA256, BUNDLE, root, &policy), ForgeAttestationResult::Invalid { sha256: SHA256.into(), reason: ForgeAttestationFailure::UntrustedCertificate });
}

#[tokio::test]
async fn bounded_or_malformed_inventories_are_never_reported_missing() {
    let bundle: Value = serde_json::from_slice(BUNDLE).unwrap();
    let listing = json!({"attestations":vec![json!({"bundle":bundle}); MAX_BUNDLES]});
    let (client, context) = fixture(ForgeKind::Github, Ok(listing), None);
    assert!(matches!(fetch(&client, &context, SHA256, &CancellationToken::new()).await.unwrap(), Attestations::Unsupported(_)));
    let (client, context) = fixture(ForgeKind::Github, Ok(json!({"attestations":[{"bundle_url":"https://user:secret@attacker.invalid"}]})), None);
    assert!(fetch(&client, &context, SHA256, &CancellationToken::new()).await.is_err());
    assert!(client.values.lock().is_empty(), "Never follow credential-bearing provider URLs");
    let (client, context) = fixture(ForgeKind::Gitlab, Ok(json!([{"iid":3,"subject_digest":"0".repeat(64)}])), None);
    assert!(fetch(&client, &context, SHA256, &CancellationToken::new()).await.is_err());
}

#[tokio::test]
async fn github_url_only_snappy_bundle_verifies_and_expansion_is_bounded() {
    let listing = json!({"attestations":[{"bundle_url":"https://storage.example.invalid/bundle?signature=private"}]});
    let (client, context) = fixture(ForgeKind::Github, Ok(listing.clone()), None);
    *client.raw.lock() = Some(snap::raw::Encoder::new().compress_vec(BUNDLE).unwrap());
    let Attestations::Bundles(bundles) = fetch(&client, &context, SHA256, &CancellationToken::new()).await.unwrap() else { panic!("expected downloaded bundle"); };
    assert!(matches!(check(&bundles[0], &policy()), ForgeAttestationResult::Verified { .. }));
    let (client, context) = fixture(ForgeKind::Github, Ok(listing), None);
    *client.raw.lock() = Some(snap::raw::Encoder::new().compress_vec(&vec![b' '; MAX_BUNDLE_BYTES + 1]).unwrap());
    assert!(fetch(&client, &context, SHA256, &CancellationToken::new()).await.is_err());
}

#[tokio::test]
async fn release_fetch_uses_sha1_object_and_version_independent_release_filter() {
    struct ReleaseReads(Reads);
    impl ForgeRequester for ReleaseReads {
        fn origin(&self)->&ForgeOrigin {self.0.origin()}
        async fn request(&self,request:ApiRequest,cancel:&CancellationToken)->Result<ApiResponse,ForgeError> {
            if request.rest_read_cache_key().is_some_and(|key|key.contains("/attestations/")) {
                assert!(request.rest_read_cache_key().unwrap().contains("sha1%3A"));
                assert!(request.query.iter().any(|(key,value)|key=="predicate_type"&&value=="release"));
            }
            self.0.request(request,cancel).await
        }
    }
    let bundle:Value=serde_json::from_slice(include_bytes!("../tests/fixtures/attestations/github-release-v02.sigstore.json")).unwrap();
    let (client,context)=fixture(ForgeKind::Github,Ok(json!({"attestations":[{"bundle":bundle,"initiator":"github"}]})),None);
    assert!(matches!(fetch_release(&ReleaseReads(client),&context,"fc4b137cdef0a6bd28fd461b7cf9c84a5812a8cd",&CancellationToken::new()).await.unwrap(),Attestations::Bundles(_)));
    let (client,context)=fixture(ForgeKind::Github,Ok(json!({"attestations":[{"bundle":bundle,"initiator":"actions"}]})),None);
    assert!(matches!(fetch_release(&client,&context,"fc4b137cdef0a6bd28fd461b7cf9c84a5812a8cd",&CancellationToken::new()).await.unwrap(),Attestations::Missing));
}
