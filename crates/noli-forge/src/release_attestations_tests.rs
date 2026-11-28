use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
const V02: &[u8] = include_bytes!("../tests/fixtures/attestations/github-release-v02.sigstore.json");
const EMPTY: &[u8] = include_bytes!("../tests/fixtures/attestations/github-release-empty.sigstore.json");
const V01: &[u8] = include_bytes!("../tests/fixtures/attestations/github-release-v01.sigstore.json");
fn root() -> &'static [u8] { sigstore_trust_root::SIGSTORE_GITHUB_TRUSTED_ROOT.as_bytes() }
fn policy() -> ForgeReleaseAttestationPolicy {
    ForgeReleaseAttestationPolicy { certificate_identity: "https://dotcom.releases.github.com".into(), issuer: ForgeReleaseAttestationIssuer::Absent,
        trust: ForgeAttestationTrust::Github { sha256: format!("{:x}", Sha256::digest(root())) }, require_transparency_log: false }
}
fn identity() -> ForgeReleaseAttestationIdentity {
    ForgeReleaseAttestationIdentity { repository: "cli/cli".into(), repository_id: "212613049".into(), release_id: "399674740".into(), tag: "v2.102.0".into(),
        tag_object_sha: "fc4b137cdef0a6bd28fd461b7cf9c84a5812a8cd".into(), target_sha: "fc4b137cdef0a6bd28fd461b7cf9c84a5812a8cd".into() }
}
fn empty_identity() -> ForgeReleaseAttestationIdentity {
    ForgeReleaseAttestationIdentity { repository: "cli/go-gh".into(), repository_id: "401809473".into(), release_id: "407804278".into(), tag: "v2.16.2".into(),
        tag_object_sha: "aadf36735579aa6ad2343b2e1b0f5387c22c71f0".into(), target_sha: "aadf36735579aa6ad2343b2e1b0f5387c22c71f0".into() }
}
#[test]
fn real_v02_manifest_binds_entire_release_and_local_asset() {
    let local = ForgeReleaseAttestedAsset { name: "gh_2.102.0_checksums.txt".into(), sha256: format!("{:x}", Sha256::digest(include_bytes!("../tests/fixtures/attestations/github-release-v02-checksums.txt"))) };
    let outcome = verify(V02, root(), &policy(), &identity(), Some(&local));
    let Outcome::Verified { assets, local_asset, transparency_log_verified, .. } = &outcome else { panic!("{outcome:?}"); };
    assert_eq!(assets.len(), 22);assert_eq!(local_asset.as_ref(), Some(&local));assert!(!transparency_log_verified);
    for local in [ForgeReleaseAttestedAsset { name: local.name.clone(), sha256: "0".repeat(64) }, ForgeReleaseAttestedAsset { name: "other.txt".into(), ..local }] {
        assert!(matches!(verify(V02, root(), &policy(), &identity(), Some(&local)), Outcome::Invalid { reason: Failure::AssetDigestMismatch }));
    }
}
#[test]
fn real_sha1_only_empty_release_authenticates_dsse_tsa_chain_and_identity() {
    let outcome = verify(EMPTY, root(), &policy(), &empty_identity(), None);
    assert!(matches!(&outcome, Outcome::Verified { assets, transparency_log_verified: false, .. } if assets.is_empty()), "{outcome:?}");
    let mut altered = policy();altered.certificate_identity = "https://attacker.releases.github.com".into();
    assert!(matches!(verify(EMPTY, root(), &altered, &empty_identity(), None), Outcome::Invalid { reason: Failure::CertificateIdentityMismatch }));
    let mut altered = policy();altered.issuer = ForgeReleaseAttestationIssuer::Exact { value: "https://issuer.invalid".into() };
    assert!(matches!(verify(EMPTY, root(), &altered, &empty_identity(), None), Outcome::Invalid { reason: Failure::IssuerMismatch }));
    for field in ["signature", "timestamp", "certificate", "missing_timestamp"] {
        let mut bundle: Value = serde_json::from_slice(EMPTY).unwrap();
        match field {
            "signature" => bundle["dsseEnvelope"]["signatures"][0]["sig"] = json!(STANDARD.encode([1;64])),
            "timestamp" => bundle["verificationMaterial"]["timestampVerificationData"]["rfc3161Timestamps"][0]["signedTimestamp"] = json!(STANDARD.encode([1;64])),
            "certificate" => bundle["verificationMaterial"]["certificate"]["rawBytes"] = json!(STANDARD.encode([1;64])),
            _ => bundle["verificationMaterial"]["timestampVerificationData"]["rfc3161Timestamps"] = json!([]),
        }
        let outcome = verify(&serde_json::to_vec(&bundle).unwrap(), root(), &policy(), &empty_identity(), None);
        assert!(matches!(outcome, Outcome::Invalid { .. }), "{field}: {outcome:?}");
    }
}
#[test]
fn real_v01_release_manifest_and_local_asset_verify() {
    let expected = ForgeReleaseAttestationIdentity { repository: "bdehamer/delme".into(), repository_id: "905988044".into(), release_id: "222158671".into(), tag: "v6".into(),
        tag_object_sha: "c5e17a62e06a1d201570249c61fae531e9244e1b".into(), target_sha: "c5e17a62e06a1d201570249c61fae531e9244e1b".into() };
    let mut policy = policy();policy.trust = ForgeAttestationTrust::Selected { root: ForgeSelectedReleaseAsset { selection_id: "fixture-root".into(), name: "root.json".into(), size: root().len() as u64,
        sha256: format!("{:x}", Sha256::digest(root())), content_type: "application/octet-stream".into() } };
    let local = ForgeReleaseAttestedAsset { name: "artifact.zip".into(), sha256: format!("{:x}", Sha256::digest(include_bytes!("../tests/fixtures/attestations/github-release-v01-artifact.zip"))) };
    let outcome = verify(V01, root(), &policy, &expected, Some(&local));
    assert!(matches!(outcome, Outcome::Verified { .. }), "{outcome:?}");
}
#[test]
fn exact_release_repository_tag_and_root_are_required() {
    for field in ["repository", "repository_id", "release_id", "tag", "object"] {
        let mut expected = identity();
        match field { "repository" => expected.repository = "attacker/repo".into(), "repository_id" => expected.repository_id = "1".into(), "release_id" => expected.release_id = "1".into(),
            "tag" => expected.tag = "other".into(), _ => expected.tag_object_sha = "1".repeat(40) }
        assert!(matches!(verify(V02, root(), &policy(), &expected, None), Outcome::Invalid { .. }), "{field}");
    }
    let mut altered = policy();altered.trust = ForgeAttestationTrust::Github { sha256: "0".repeat(64) };
    assert!(matches!(verify(V02, root(), &altered, &identity(), None), Outcome::Invalid { reason: Failure::UntrustedCertificate }));
    let mut altered = policy();altered.require_transparency_log = true;
    assert!(matches!(verify(V02, root(), &altered, &identity(), None), Outcome::Invalid { reason: Failure::TransparencyLogMissing }));
}
fn mutate_statement(bytes: &[u8], change: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut bundle: Value = serde_json::from_slice(bytes).unwrap();
    let mut statement: Value = serde_json::from_slice(&STANDARD.decode(bundle["dsseEnvelope"]["payload"].as_str().unwrap()).unwrap()).unwrap();
    change(&mut statement);bundle["dsseEnvelope"]["payload"] = json!(STANDARD.encode(serde_json::to_vec(&statement).unwrap()));serde_json::to_vec(&bundle).unwrap()
}
#[test]
fn signed_asset_list_cannot_be_tampered_or_made_ambiguous() {
    let tampered = mutate_statement(V02, |statement| statement["subject"][1]["digest"]["sha256"] = json!("0".repeat(64)));
    assert!(matches!(verify(&tampered, root(), &policy(), &identity(), None), Outcome::Invalid { .. }));
    let duplicate = mutate_statement(V02, |statement| { let subject = statement["subject"][1].clone();statement["subject"].as_array_mut().unwrap().push(subject); });
    assert!(matches!(verify(&duplicate, root(), &policy(), &identity(), None), Outcome::Invalid { reason: Failure::DuplicateAsset }));
    let duplicated = Attestations::Bundles(vec![bytes::Bytes::from_static(V02), bytes::Bytes::from_static(V02)]);
    assert!(matches!(verify_inventory(duplicated, root(), &policy(), &identity(), None), Outcome::Invalid { reason: Failure::AmbiguousManifest }));
}
#[test]
fn missing_and_unsupported_release_attestations_remain_distinct() {
    assert!(matches!(verify_inventory(Attestations::Missing, root(), &policy(), &identity(), None), Outcome::Missing { .. }));
    assert!(matches!(verify_inventory(Attestations::Unsupported("Unavailable API".into()), root(), &policy(), &identity(), None), Outcome::Unsupported { .. }));
    assert!(matches!(verify_inventory(Attestations::Bundles(vec![bytes::Bytes::from_static(EMPTY)]), root(), &policy(), &identity(), None), Outcome::Missing { .. }));
}
#[test]
fn package_urls_require_version_and_exact_repository_without_qualifiers_or_subpath() {
    assert!(matches_purl("pkg:github/cli/cli@v2.102.0", &identity()));
    for purl in ["pkg:github/cli/cli", "pkg:github/cli/cli@other", "pkg:github/attacker/cli@v2.102.0", "pkg:github/cli/cli@v2.102.0?x=y", "pkg:github/cli/cli@v2.102.0#other"] {
        assert!(!matches_purl(purl, &identity()), "{purl}");
    }
}
