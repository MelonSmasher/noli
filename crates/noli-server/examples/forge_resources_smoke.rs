//! Real Runtime/account/SecretStore/cache/reqwest-rustls reads against disposable TLS forges.
//! Pass --native-sdk with exact immutable SDK/bridge artifacts to qualify real owning-main RPC callbacks too.
//! All state and provider credentials belong to the disposable fixture. No model or external transport is used.
//! Native inputs: NOLI_TEST_BUN, NOLI_TEST_OMP_ARTIFACT and NOLI_TEST_FORGE_BRIDGE_ARTIFACT.
//! Artifact basenames bind the official executable SHA-256 and independent producer commit.
use std::{path::{Path, PathBuf}, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};
use noli_core::{Core, CommandId, DecidedEvent, ProjectId, ThreadId, ForgeRemoteBinding, ForgeRemoteDirection};
use noli_forge::{ForgeError, resources::require_feature, transport::CaTrust};
use noli_server::{runtime::{Runtime, RuntimeConfig, ServerIdentity}, secrets::FileStore};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
use tokio_rustls::{TlsAcceptor, rustls};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
const A: &str = "native-resource-private-canary-account-A-170";
const B: &str = "native-resource-private-canary-account-B-170";

struct ProofDirectory(Option<tempfile::TempDir>);
impl ProofDirectory {
    fn path(&self) -> &Path { self.0.as_ref().expect("live proof directory").path() }
    fn complete(mut self) { drop(self.0.take()); }
}
impl Drop for ProofDirectory {
    fn drop(&mut self) {
        if let Some(directory) = self.0.take() {
            eprintln!("FORGE_RESOURCES_FAILURE_ARTIFACTS {}", directory.keep().display());
        }
    }
}
struct Fixture {
    origin: ForgeOrigin,
    pem: String,
    seen: Arc<Mutex<Vec<(String, String, Option<String>)>>>,
    renamed: Arc<AtomicBool>,
    reject_a: Arc<AtomicBool>,
    pause_review: Arc<AtomicBool>,
    error_review: Arc<AtomicBool>,
    error_attempted: Arc<tokio::sync::Notify>,
    review_entered: Arc<tokio::sync::Notify>,
    review_release: Arc<tokio::sync::Semaphore>,
    stop: CancellationToken,
}
impl Drop for Fixture { fn drop(&mut self) { self.stop.cancel(); } }
impl Fixture {
    async fn start(provider: ForgeKind, artifacts: &Path) -> Result<Self> {
        let ca_key = rcgen::KeyPair::generate()?;
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new())?;
        // Its own name: Windows takes a leaf whose issuer equals its subject (rcgen's default for both) as self-signed.
        ca_params.distinguished_name.push(rcgen::DnType::CommonName, "Noli test CA");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::CrlSign];
        let ca = ca_params.self_signed(&ca_key)?;
        let pem = ca.pem();
        let trust = CaTrust::from_pem(pem.as_bytes())?;
        let key = rcgen::KeyPair::generate()?;
        let certificate = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])?.signed_by(&key, &rcgen::Issuer::from_params(&ca_params, &ca_key))?;
        let config = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![certificate.der().clone()], rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into())?;
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("https://{}", listener.local_addr()?);
        let origin = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(base.clone()), provider, web_base: base.clone(),
            rest_base: format!("{base}/api/{}", if provider == ForgeKind::Github { "v3" } else { "v4" }),
            graphql_base: None, ca_policy: Some(trust.policy_ref()), revision: 1 };
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = Arc::new(Mutex::new(noli_platform::fs::PrivateOpenOptions::new().create_new(true).write(true)
            .open(artifacts.join("tls-requests.jsonl"))?));
        let renamed = Arc::new(AtomicBool::new(false));
        let reject_a = Arc::new(AtomicBool::new(false));
        let pause_review = Arc::new(AtomicBool::new(false));
        let error_review = Arc::new(AtomicBool::new(false));
        let error_attempted = Arc::new(tokio::sync::Notify::new());
        let task_error = error_review.clone(); let task_error_attempted = error_attempted.clone();
        let review_entered = Arc::new(tokio::sync::Notify::new());
        let review_release = Arc::new(tokio::sync::Semaphore::new(0));
        let task_pause = pause_review.clone(); let task_entered = review_entered.clone(); let task_release = review_release.clone();
        let stop = CancellationToken::new();
        let task_stop = stop.clone(); let task_seen = seen.clone(); let task_renamed = renamed.clone(); let task_reject_a = reject_a.clone();
        tokio::spawn(async move {
            loop {
                let accepted = tokio::select! { _ = task_stop.cancelled() => return, value = listener.accept() => value };
                let Ok((socket, _)) = accepted else { return; };
                let acceptor = acceptor.clone(); let seen = task_seen.clone(); let renamed = task_renamed.clone(); let reject_a = task_reject_a.clone(); let base = base.clone();
                let requests = requests.clone();
                let pause = task_pause.clone(); let entered = task_entered.clone(); let release = task_release.clone();
                let error_review = task_error.clone(); let error_attempted = task_error_attempted.clone();
                tokio::spawn(async move {
                    let Ok(mut stream) = acceptor.accept(socket).await else { return; };
                    let mut bytes = Vec::new(); let mut buffer = [0u8; 4096];
                    loop {
                        let n = stream.read(&mut buffer).await.unwrap_or(0);
                        if n == 0 || bytes.len() > 16384 { return; }
                        bytes.extend_from_slice(&buffer[..n]);
                        if bytes.windows(4).any(|window| window == b"\r\n\r\n") { break; }
                    }
                    let header = String::from_utf8_lossy(&bytes);
                    let target = header.lines().next().and_then(|line| line.split_ascii_whitespace().nth(1)).unwrap_or("").to_owned();
                    let get = |name: &str| header.lines().filter_map(|line| line.split_once(':')).find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.trim().to_owned());
                    let bearer = get("authorization").and_then(|value| value.strip_prefix("Bearer ").map(str::to_owned)).unwrap_or_default();
                    let conditional = get("if-none-match");
                    seen.lock().push((target.clone(), bearer.clone(), conditional.clone()));
                    let observed_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("fixture clock after epoch").as_millis();
                    let method = header.lines().next().and_then(|line| line.split_ascii_whitespace().next()).unwrap_or("");
                    let record = json!({"observed_ms":observed_ms, "method":method, "target":target,
                        "actor":if bearer == A { "A" } else if bearer == B { "B" } else { "unrecognized" },
                        "conditional":conditional.is_some()});
                    let mut record = serde_json::to_vec(&record).expect("serialize TLS request observation"); record.push(b'\n');
                    std::io::Write::write_all(&mut *requests.lock(), &record).expect("persist private TLS request observation");
                    if (bearer != A && bearer != B) || (bearer == A && reject_a.load(Ordering::SeqCst)) { let _ = stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await; return; }
                    let actor = if bearer == A { "A" } else { "B" };
                    let name = if renamed.load(Ordering::SeqCst) { "renamed" } else { "repo" };
                    let etag = format!("\"{actor}-{name}\"");
                    let review = target.ends_with("/pulls/17") || target.ends_with("/merge_requests/17");
                    let fail = review && error_review.swap(false, Ordering::SeqCst);
                    if review && pause.swap(false, Ordering::SeqCst) {
                        entered.notify_one();
                        let Ok(permit) = release.acquire().await else { return; };
                        permit.forget();
                    }
                    if fail {
                        let body = b"{\"message\":\"private-error-provider-170\"}";
                        let _ = stream.write_all(format!("HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await;
                        let _ = stream.write_all(body).await;
                        error_attempted.notify_one();
                        return;
                    }
                    if review && conditional.as_deref() == Some(etag.as_str()) {
                        let _ = stream.write_all(format!("HTTP/1.1 304 Not Modified\r\nETag: {etag}\r\nConnection: close\r\n\r\n").as_bytes()).await; return;
                    }
                    let body = if target.ends_with("/user") {
                        if provider == ForgeKind::Github { json!({"id":if actor == "A" {101} else {202},"login":actor}) }
                        else { json!({"id":if actor == "A" {101} else {202},"username":actor}) }
                    } else if target.ends_with("/repositories/9007199254740993") {
                        json!({"id":9007199254740993u64,"node_id":"repository-node","full_name":format!("group/{name}"),"html_url":format!("{base}/group/{name}"),"default_branch":"main","fork":false})
                    } else if provider == ForgeKind::Gitlab && target.ends_with("/api/v4/projects/9007199254740993") {
                        json!({"id":9007199254740993u64,"path_with_namespace":format!("group/{name}"),"web_url":format!("{base}/group/{name}"),
                            "default_branch":"main","forked_from_project":null})
                    } else if review && provider == ForgeKind::Github {
                        json!({"id":9007199254740997u64,"node_id":"review-node","number":17,"html_url":format!("{base}/group/{name}/pull/17"),
                            "title":format!("Private review {actor}"),"body":format!("private-body-{actor}-170"),"user":null,"state":"open","draft":true,
                            "head":{"ref":"topic","sha":"native-head","repo":null},"base":{"ref":"main","sha":"native-base","repo":{"id":9007199254740993u64,"node_id":"repository-node"}},
                            "merged":false,"merge_commit_sha":null,"mergeable":null,"auto_merge":null,"created_at":"2026-10-11T10:00:00Z","updated_at":"2026-10-11T11:00:00Z","merged_at":null,"closed_at":null})
                    } else if review {
                        json!({"id":9007199254740997u64,"iid":17,"target_project_id":9007199254740993u64,"source_project_id":null,
                            "web_url":format!("{base}/group/{name}/-/merge_requests/17"),"title":format!("Private review {actor}"),"description":format!("private-body-{actor}-170"),
                            "author":{"id":if actor == "A" {101} else {202},"username":actor,"name":null},"source_branch":"topic","target_branch":"main","sha":null,"draft":true,
                            "state":"opened","detailed_merge_status":"checking","merge_commit_sha":null,"squash_commit_sha":null,"blocking_discussions_resolved":false,
                            "should_remove_source_branch":null,"merge_when_pipeline_succeeds":false,"created_at":"2026-10-11T10:00:00Z","updated_at":"2026-10-11T11:00:00Z","merged_at":null,"closed_at":null})
                    } else { let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await; return; };
                    let body = serde_json::to_vec(&body).unwrap();
                    let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: {etag}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Ok(Self { origin, pem, seen, renamed, reject_a, pause_review, error_review, error_attempted, review_entered, review_release, stop })
    }
}
fn make_runtime(path: &Path, core: Arc<Core>) -> Result<Arc<Runtime>> {
    Ok(Runtime::with_factory(core, RuntimeConfig { identity: ServerIdentity { server_id: "resource-runtime-smoke".into(), server_version: "isolated".into(), started_ms: 0 },
        data_dir: path.into(), host: noli_host::Host::local(), launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: None,
        secrets: Arc::new(FileStore::new(path.join("secrets.json"))), live: Arc::new(|_, _| {}) }, Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new())))?)
}
fn git(path: &Path, args: &[&str]) -> Result<()> {
    let output = std::process::Command::new("git").args(args).current_dir(path).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null").output()?;
    if !output.status.success() { return Err(format!("Fixture Git setup failed: {}", String::from_utf8_lossy(&output.stderr)).into()); }
    Ok(())
}
#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let native_sdk = std::env::args().any(|argument| argument == "--native-sdk");
    for provider in [ForgeKind::Github, ForgeKind::Gitlab] { qualify(provider, native_sdk).await?; }
    println!("FORGE_RESOURCES_RUNTIME_OK");
    Ok(())
}
async fn qualify(provider: ForgeKind, native_sdk: bool) -> Result<()> {
    let directory = ProofDirectory(Some(tempfile::tempdir()?));
    let fixture = Fixture::start(provider, directory.path()).await?;
    let core_path = directory.path().join("state.db");
    let core = Arc::new(Core::open(&core_path)?);
    core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().unwrap(), fixture.pem.as_bytes())?;
    core.put_forge_origin(&fixture.origin)?;
    let checkout = directory.path().join("checkout"); std::fs::create_dir(&checkout)?;
    git(&checkout, &["init", "--initial-branch=topic"])?;
    git(&checkout, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "--allow-empty", "-m", "Fixture"])?;
    let remote = format!("{}/group/repo.git", fixture.origin.web_base);
    git(&checkout, &["remote", "add", "origin", &remote])?;
    git(&checkout, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"])?;
    let project = ProjectId::generate(); let thread = ThreadId::generate();
    let repository = ForgeRepositoryRef { origin: fixture.origin.id.clone(), id: match provider { ForgeKind::Github => StableRepositoryId::Github { repository_id: "9007199254740993".into(), node_id: "repository-node".into() }, ForgeKind::Gitlab => StableRepositoryId::Gitlab { project_id: "9007199254740993".into() } } };
    core.put_forge_repository(&ForgeRepository { repository: repository.clone(), path: "group/repo".into(), web_url: format!("{}/group/repo", fixture.origin.web_base), default_branch: Some("main".into()), upstream: None, fetched_ms: 1000 }, None, 1)?;
    let mut identity = noli_forge::identity_from_url("origin", &remote, &[fixture.origin.clone()]).ok_or("fixture origin mapping failed")?;
    identity.stable = Some(repository.id.clone());
    core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded { project_id: project.clone(), name: "Fixture".into(), path: checkout.to_str().unwrap().into(), is_git: true, default_branch: Some("main".into()) }, DecidedEvent::ProjectRepositorySet { project_id: project.clone(), repository: Some(identity.clone()) }], vec![])?;
    for direction in [ForgeRemoteDirection::Fetch, ForgeRemoteDirection::Push] {
        core.bind_forge_remote(&ForgeRemoteBinding { project_id: project.clone(), remote: "origin".into(), direction, locator_key: identity.key.clone(), origin: fixture.origin.id.clone(), stable: Some(repository.id.clone()) })?;
    }
    core.apply(Some(&thread), &CommandId::generate(), vec![DecidedEvent::ThreadCreated { project_id: Some(project.clone()), title: "Resource draft".into(),
        workspace: Workspace { kind: WorkspaceKind::Checkout, path: checkout.to_str().unwrap().into(), branch: Some("topic".into()), base: Some("main".into()) },
        settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AlwaysAsk, model: None, thinking: None, profile: None } },
        DecidedEvent::ChangeLinked { forge: provider, host: identity.host.clone(), repository: identity.path.clone(), number: 17, link: ChangeLinkSource::Manual, url: Some(format!("{}/group/repo", fixture.origin.web_base)) }], vec![])?;
    core.bind_forge_review_context(&thread, &identity, &identity, "topic")?;
    let runtime = make_runtime(directory.path(), core.clone())?;
    let service = runtime.forge_accounts(); let cancel = CancellationToken::new();
    let a = service.connect_token(&fixture.origin.id, Zeroizing::new(A.into()), ForgeCredentialScope::ThisMachine, &cancel).await?;
    let b = service.connect_token(&fixture.origin.id, Zeroizing::new(B.into()), ForgeCredentialScope::ThisMachine, &cancel).await?;
    service.bind_repository(&repository, &a.id)?;
    let first = runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::ResolveReview { number: "17".into() }, &cancel).await?;
    assert!(matches!(first.snapshot.freshness, ForgeFreshness::Fresh { .. }));
    assert_eq!(first.snapshot.resource.handle.account, a.id);
    let handle = first.snapshot.resource.handle.clone();
    let requests = fixture.seen.lock().len();
    let offline = runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::Read { handle: handle.clone(), offline: true }, &cancel).await?;
    assert!(matches!(offline.snapshot.freshness, ForgeFreshness::Stale { reason: ForgeStaleReason::Offline, .. }));
    assert_eq!(offline.snapshot.fetched_ms, first.snapshot.fetched_ms); assert_eq!(fixture.seen.lock().len(), requests);
    let checked = runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::Read { handle: handle.clone(), offline: false }, &cancel).await?;
    assert_eq!(checked.snapshot.fetched_ms, first.snapshot.fetched_ms);
    assert!(matches!(checked.snapshot.freshness, ForgeFreshness::Fresh { .. }));
    assert!(fixture.seen.lock().iter().any(|(_, bearer, validator)| bearer == A && validator.as_deref() == Some("\"A-repo\"")));
    let mut different_endpoint = handle.clone();
    match &mut different_endpoint.resource {
        ForgeResourceId::Github { number, .. } | ForgeResourceId::Gitlab { number, .. } => *number = Some("18".into()),
        _ => return Err("numbered review identity required".into()),
    }
    different_endpoint.web_url = different_endpoint.web_url.replace("/17", "/18");
    assert!(runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::Read { handle: different_endpoint.clone(), offline: true }, &cancel).await.is_err());
    assert!(runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::Read { handle: different_endpoint, offline: false }, &cancel).await.is_err());
    let seen = fixture.seen.lock();
    assert!(seen.iter().any(|(target, bearer, validator)| target.ends_with("/18") && bearer == A && validator.is_none()));
    assert!(seen.iter().filter(|(target, _, _)| target.ends_with("/18")).all(|(_, _, validator)| validator.is_none()));
    drop(seen);
    fixture.renamed.store(true, Ordering::SeqCst);
    let renamed = runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::Read { handle: handle.clone(), offline: false }, &cancel).await?;
    assert!(handle.same_resource(&renamed.snapshot.resource.handle));
    assert!(renamed.snapshot.resource.handle.web_url.contains("/group/renamed/"));
    service.bind_repository(&repository, &b.id)?;
    assert!(runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::Read { handle: handle.clone(), offline: true }, &cancel).await.is_err());
    let second = runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::ResolveReview { number: "17".into() }, &cancel).await?;
    assert_eq!(second.snapshot.resource.handle.account, b.id);
    assert_ne!(first.snapshot.resource.data, second.snapshot.resource.data);
    runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::Read { handle: second.snapshot.resource.handle.clone(), offline: false }, &cancel).await?;
    assert!(fixture.seen.lock().iter().filter(|(_, bearer, _)| bearer == B).all(|(_, _, validator)| validator.as_ref().is_none_or(|value| !value.contains("A-"))));
    let mut forged = second.snapshot.resource.handle.clone(); forged.origin = ForgeOriginId("https://attacker.example".into());
    assert!(runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::Read { handle: forged, offline: true }, &cancel).await.is_err());
    service.logout(&b.id).await?;
    assert!(runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::Read { handle: second.snapshot.resource.handle.clone(), offline: true }, &cancel).await.is_err());
    let inspection = rusqlite::Connection::open(directory.path().join(noli_core::forge_cache::CACHE_FILE_NAME))?;
    let rows: i64 = inspection.query_row("SELECT count(*) FROM resources WHERE account=?1", [&b.id.0], |row| row.get(0))?;
    assert_eq!(rows, 0);
    let retained: i64 = inspection.query_row("SELECT count(*) FROM resources WHERE account=?1", [&a.id.0], |row| row.get(0))?;
    assert_eq!(retained, 1); drop(inspection);
    let cache_bytes = std::fs::read(directory.path().join(noli_core::forge_cache::CACHE_FILE_NAME))?;
    assert!(!cache_bytes.windows(b"private-body-B-170".len()).any(|window| window == b"private-body-B-170"));
    if provider == ForgeKind::Gitlab {
        assert!(matches!(require_feature(provider, &ForgeResourceAccess { feature: ForgeResourceFeature::GithubProjectFields, support: ForgeFeatureSupport::Supported, permission: ForgeAccountPermission::Allowed }), Err(ForgeError::Unsupported(_))));
    }
    service.bind_repository(&repository, &a.id)?;
    let active = runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::ResolveReview { number: "17".into() }, &cancel).await?;
    let current_handle = active.snapshot.resource.handle;
    runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::Read { handle: current_handle.clone(), offline: true }, &cancel).await?;
    fixture.reject_a.store(true, Ordering::SeqCst);
    assert!(runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::Read { handle: current_handle.clone(), offline: false }, &cancel).await.is_err());
    assert!(runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::Read { handle: current_handle, offline: true }, &cancel).await.is_err());
    assert_eq!(core.forge_account(&a.id)?.ok_or("revoked actor metadata missing")?.state, ForgeAccountState::NeedsSignIn);
    let inspection = rusqlite::Connection::open(directory.path().join(noli_core::forge_cache::CACHE_FILE_NAME))?;
    let rows: i64 = inspection.query_row("SELECT count(*) FROM resources WHERE account=?1", [&a.id.0], |row| row.get(0))?;
    assert_eq!(rows, 0); drop(inspection);
    let cache_bytes = std::fs::read(directory.path().join(noli_core::forge_cache::CACHE_FILE_NAME))?;
    assert!(!cache_bytes.windows(b"private-body-A-170".len()).any(|window| window == b"private-body-A-170"));
    fixture.reject_a.store(false, Ordering::SeqCst);
    let replacement = service.connect_token(&fixture.origin.id, Zeroizing::new(A.into()), ForgeCredentialScope::ThisMachine, &cancel).await?;
    service.bind_repository(&repository, &replacement.id)?;
    let handle = runtime.forge_resources_request(thread.as_str(), ForgeResourcesRequest::ResolveReview { number: "17".into() }, &cancel).await?.snapshot.resource.handle;
    let before_thread = core.thread(&thread)?; let before_links = core.change_links(&thread)?; let before_events = core.thread_events(&thread)?; let before_head = core.head()?;
    drop(service); drop(runtime); drop(core);
    std::fs::remove_file(directory.path().join(noli_core::forge_cache::CACHE_FILE_NAME))?;
    let core = Arc::new(Core::open(&core_path)?);
    assert_eq!(core.thread(&thread)?, before_thread); assert_eq!(core.change_links(&thread)?, before_links); assert_eq!(core.thread_events(&thread)?, before_events); assert_eq!(core.head()?, before_head);
    assert!(core.forge_review_context_matches(&thread, Some(&project), &identity, &identity, "topic")?);
    let rebuilt = if native_sdk { make_native_runtime(directory.path(), core).await? } else { make_runtime(directory.path(), core)? };
    assert!(rebuilt.forge_resources_request(thread.as_str(), ForgeResourcesRequest::Read { handle, offline: true }, &cancel).await.is_err());
    if native_sdk { qualify_native(&rebuilt, &thread, &project, &identity, &repository, &fixture, directory.path()).await?; }
    println!("PASS {provider:?}: real167service + private SecretStore + strict CA/hostname TLS + native200/304 + stale timestamps + actor/validator isolation + stable rename + physical actor purge/no fallback + cache rebuild retains actual draft/association/event history/journal");
    directory.complete();
    Ok(())
}

// This driver observes the official RPC mode's registration. It does not implement
// host frames or backend responses. Only real SDK tool.execute produces requests.
const SDK_DRIVER: &str = r###"
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { rename } from 'node:fs/promises';
import { appendFileSync, writeFileSync } from 'node:fs';
const root = process.env.NOLI_RESOURCE_CONTROL;
const sdkRoot = process.env.NOLI_RESOURCE_SDK;
const producer = process.env.NOLI_RESOURCE_PRODUCER;
assert(root && sdkRoot && producer);
const redact = value => String(value)
  .replace(/native-resource-private-canary-account-[AB]-170/g, '[redacted fixture credential]')
  .replace(/(Bearer\s+)[^\s"']+/gi, '$1[redacted]')
  .replace(/((?:token|secret|api[_-]?key)["']?\s*[:=]\s*["']?)[^\s"']+/gi, '$1[redacted]')
  .slice(0, 8192);
let stderrBytes = 0;
const stderrWrite = process.stderr.write.bind(process.stderr);
process.stderr.write = (chunk, ...args) => {
  if (stderrBytes < 8192) {
    const observed = redact(Buffer.isBuffer(chunk) ? chunk.toString('utf8') : chunk).slice(0, 8192 - stderrBytes);
    appendFileSync(join(root, 'driver-stderr.log'), observed, { mode: 0o600 });
    stderrBytes += observed.length;
  }
  return stderrWrite(chunk, ...args);
};
process.on('uncaughtExceptionMonitor', (error, origin) => {
  writeFileSync(join(root, 'startup-error.json'), JSON.stringify({ origin, error: redact(error.stack ?? error) }), { mode: 0o600 });
});
const load = async file => import(pathToFileURL(join(sdkRoot, 'src', file)).href);
const { setTransports } = await import(pathToFileURL(Bun.resolveSync('@oh-my-pi/pi-utils/logger', sdkRoot)).href);
setTransports({ file: join(root, 'sdk-logs'), console: false });
globalThis.fetch = Object.assign(() => { throw new Error('Resource SDK smoke forbids model/external transport'); }, { preconnect() {}, clearPreconnect() {} });
const sdk = await load('index.ts');
const { runRpcMode } = await load('modes/rpc/rpc-mode.ts');
const settings = sdk.Settings.isolated({ 'memory.backend': 'off', 'advisor.enabled': false, 'autolearn.enabled': false, 'providers.cacheWarming': 'off' });
const agentDir = process.env.PI_CODING_AGENT_DIR ?? process.env.OMP_CODING_AGENT_DIR;
assert(agentDir);
const { session, subagentEventBus, extensionsResult } = await sdk.createAgentSession({ cwd: process.cwd(), agentDir,
  sessionManager: sdk.SessionManager.create(process.cwd(), join(agentDir, 'sessions')),
  settings, toolNames: [], enableMCP: false, enableLsp: false, enableIrc: false,
  disableExtensionDiscovery: true, cacheWarming: false, preloadedExtensionPaths: [producer] });
assert(!session.hasRpcHostTool('noli_forge_resource'), 'No host tool exists before genuine registration');
await publish('startup.json', { sdk_version: sdk.VERSION, pid: process.pid, session_id: session.sessionId,
  sdk_path: sdkRoot, producer_path: producer, agent_dir: agentDir,
  cwd: process.cwd(), root_agent_id: sdk.MAIN_AGENT_ID,
  main_registered: sdk.AgentRegistry.global().get(sdk.MAIN_AGENT_ID)?.session === session,
  extensions: extensionsResult.extensions.map(extension => extension.resolvedPath),
  extension_errors: extensionsResult.errors.map(error => ({ path: error.path, error: redact(error.error) })) });
async function file(path) {
  const deadline = Date.now() + 60000;
  while (!await Bun.file(path).exists()) {
    if (Date.now() > deadline) throw new Error('Resource SDK control timed out: ' + path);
    await Bun.sleep(20);
  }
  return Bun.file(path).json();
}
async function publish(name, value) {
  const path = join(root, name);
  await Bun.write(path + '.tmp', JSON.stringify(value));
  await rename(path + '.tmp', path);
}
let registered = false;
const refresh = session.refreshRpcHostTools.bind(session);
session.refreshRpcHostTools = async tools => {
  await refresh(tools);
  await publish('host-tools.json', { tool_names: tools.map(tool => tool.name),
    forge_available: session.hasRpcHostTool('noli_forge_resource'), session_id: session.sessionId });
  if (!registered && session.hasRpcHostTool('noli_forge_resource')) {
    registered = true;
    await publish('registered.json', { sdk_version: sdk.VERSION,
      sdk_path: sdkRoot, producer_path: producer, pid: process.pid, session_id: session.sessionId });
    // Rust sends command1 only after Runtime.commands returned and persisted the
    // real Started binding. Registration's RPC acknowledgement precedes all reads.
    void consume().catch(async error => {
      await publish('driver-error.json', { error: redact(error.stack ?? error) });
    });
  }
};
async function consume() {
  for (let index = 1; ; index++) {
    const command = await file(join(root, `command${index}.json`));
    if (command.mode === 'finish') return;
    const tool = session.getToolByName('noli_forge_resource');
    assert(tool && session.hasRpcHostTool('noli_forge_resource'), 'Only a genuine registered SDK host tool can execute');
    const abort = new AbortController();
    const pending = tool.execute(`resource-native-${index}`, command.request, abort.signal)
      .then(value => ({ ok: true, value }), error => ({ ok: false, error: String(error), error_message: error instanceof Error ? error.message : null }));
    if (command.mode === 'cancel') {
      await file(join(root, `abort${index}.json`));
      abort.abort();
    }
    const outcome = await pending;
    await publish(`result${index}.json`, { ...outcome, observed_ms: Date.now(),
      sdk_version: sdk.VERSION, sdk_path: sdkRoot, producer_path: producer,
      pid: process.pid, session_id: session.sessionId, tool: tool.name });
  }
}
await runRpcMode(session, { subagentEventBus });
"###;

const SEED_DRIVER: &str = r###"
import assert from 'node:assert/strict';
import { cp, mkdir, readFile, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
const input = JSON.parse(process.env.NOLI_RESOURCE_SEED);
const binary = /^(\d+\.\d+\.\d+)-(omp-[a-z]+-[a-z0-9_]+)-([a-f0-9]{64})$/.exec(basename(input.sdk));
const bridge = /^(\d+\.\d+\.\d+)-([a-f0-9]{40})$/.exec(basename(input.bridge));
assert(binary && bridge, 'Exact immutable SDK and producer artifact directories required');
const manifest = JSON.parse(await readFile(join(input.sdk, 'sdk/node_modules/@oh-my-pi/pi-coding-agent/package.json'), 'utf8'));
assert.equal(manifest.name, '@oh-my-pi/pi-coding-agent'); assert.equal(manifest.version, binary[1]);
const managed = join(input.data, 'managed-omp');
const release = join(managed, 'releases', basename(input.sdk));
await mkdir(join(release, 'sdk'), { recursive: true, mode: 0o700 });
for (const file of ['omp', 'sdk-ready.json', 'sdk/package.json', 'sdk/bun.lock', 'sdk/official-package.tgz', 'sdk/node_modules']) {
  await cp(join(input.sdk, file), join(release, file), { recursive: true, preserveTimestamps: true, verbatimSymlinks: true });
}
await mkdir(join(input.data, 'bridge-releases'), { recursive: true, mode: 0o700 });
await cp(input.bridge, join(input.data, 'bridge-releases', basename(input.bridge)), { recursive: true, preserveTimestamps: true, verbatimSymlinks: true });
const id = crypto.randomUUID();
await mkdir(join(managed, 'generations', id, 'root'), { recursive: true, mode: 0o700 });
await writeFile(join(managed, 'active.json'), JSON.stringify({ format: 1, id,
  binary: { version: binary[1], asset: binary[2], sha256: binary[3] },
  bridge_version: bridge[1], bridge_commit: bridge[2], state_generation: id, previous: null }), { mode: 0o600 });
await writeFile(join(managed, 'activation.json'), 'null', { mode: 0o600 });
process.stdout.write(JSON.stringify({ sdk_version: binary[1], sdk_sha256: binary[3], bridge_version: bridge[1], bridge_commit: bridge[2],
  sdk_path: join(release, 'sdk/node_modules/@oh-my-pi/pi-coding-agent'),
  producer_path: join(input.data, 'bridge-releases', basename(input.bridge), 'src/index.ts') }));
"###;

#[derive(Debug)]
struct ResourceSdkLauncher { binary: PathBuf, driver: PathBuf, control: PathBuf, sdk: PathBuf, producer: PathBuf }
#[async_trait::async_trait]
impl noli_adapter_omp::Launcher for ResourceSdkLauncher {
    async fn launch(&self, launch: noli_adapter_omp::LaunchCommand) -> std::result::Result<tokio::process::Child, noli_protocol::AgentError> {
        let mut command = tokio::process::Command::new(&self.binary);
        command.env_clear().env("BUN_BE_BUN", "1").env("HOME", self.control.join("home"))
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin").current_dir(&launch.working_dir);
        for key in launch.env_remove { command.env_remove(key); }
        for (key, value) in launch.env { command.env(key, value); }
        if launch.args.iter().any(|arg| arg == "rpc-ui") {
            command.arg("--no-env-file").arg(&self.driver)
                .env("NOLI_RESOURCE_CONTROL", &self.control).env("NOLI_RESOURCE_SDK", &self.sdk)
                .env("NOLI_RESOURCE_PRODUCER", &self.producer);
        } else { command.args(launch.args); }
        command.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()).kill_on_drop(true).spawn()
            .map_err(|error| noli_protocol::AgentError::Internal { message: error.to_string() })
    }
}

async fn make_native_runtime(path: &Path, core: Arc<Core>) -> Result<Arc<Runtime>> {
    let required = |name| -> Result<PathBuf> {
        let value = PathBuf::from(std::env::var_os(name).ok_or_else(|| format!("Set {name} to the exact immutable qualification input"))?);
        if !value.is_absolute() { return Err(format!("{name} must be absolute").into()); }
        Ok(value)
    };
    let binary = required("NOLI_TEST_BUN")?;
    let sdk = required("NOLI_TEST_OMP_ARTIFACT")?;
    let bridge = required("NOLI_TEST_FORGE_BRIDGE_ARTIFACT")?;
    let control = path.join("native-resource-control");
    std::fs::create_dir_all(control.join("home"))?;
    let seeded = tokio::process::Command::new(&binary).args(["--no-env-file", "--eval", SEED_DRIVER])
        .env_clear().env("BUN_BE_BUN", "1").env("HOME", control.join("home"))
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("NOLI_RESOURCE_SEED", json!({"data":path,"sdk":sdk,"bridge":bridge}).to_string())
        .kill_on_drop(true).output().await?;
    if !seeded.status.success() { return Err(format!("Native fixture seed failed: {}", String::from_utf8_lossy(&seeded.stderr)).into()); }
    let provenance: Value = serde_json::from_slice(&seeded.stdout)?;
    std::fs::write(control.join("seed.json"), serde_json::to_vec(&provenance)?)?;
    let driver = control.join("official-sdk-driver.ts"); std::fs::write(&driver, SDK_DRIVER)?;
    let launcher: Arc<dyn noli_adapter_omp::Launcher> = Arc::new(ResourceSdkLauncher { binary, driver, control: control.clone(),
        sdk: PathBuf::from(provenance["sdk_path"].as_str().ok_or("seed SDK path missing")?),
        producer: PathBuf::from(provenance["producer_path"].as_str().ok_or("seed producer path missing")?) });
    let route = Mutex::new(std::collections::VecDeque::<Value>::new());
    let live = Arc::new(move |thread: &str, event: LiveEvent| {
        let event = match event {
            LiveEvent::Process { state, .. } => json!({"event":"process", "state":state}),
            LiveEvent::Session { session } => json!({"event":"session", "activity":session.activity}),
            LiveEvent::Capabilities { available } => json!({"event":"capabilities", "available":available}),
            LiveEvent::Status { key, .. } => json!({"event":"status", "key":key}),
            _ => return,
        };
        let mut route = route.lock();
        if route.len() == 32 { route.pop_front(); }
        let observed_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("proof clock after epoch").as_millis();
        route.push_back(json!({"thread":thread, "observed_ms":observed_ms, "state":event}));
        std::fs::write(control.join("runtime-route.json"), serde_json::to_vec(&*route).expect("serialize proof route"))
            .expect("persist private proof route");
    });
    Ok(Runtime::with_factory(core, RuntimeConfig {
        identity: ServerIdentity { server_id: "resource-runtime-smoke".into(), server_version: "isolated".into(), started_ms: 0 },
        data_dir: path.into(), host: noli_host::Host::local(), launcher,
        omp_path: None, secrets: Arc::new(FileStore::new(path.join("secrets.json"))), live },
        Arc::new(|launcher| Arc::new(noli_adapter_omp::OmpAdapter::with_launcher(launcher,
            noli_adapter_omp::OmpConfig { ready_timeout: Duration::from_secs(45), state_timeout: Duration::from_secs(45) }).with_registered_bridge())))?)
}

async fn native_result(control: &Path, index: usize) -> Result<Value> {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Ok(bytes) = std::fs::read(control.join("driver-error.json")) { return Err(format!("Official SDK driver failed: {}", String::from_utf8_lossy(&bytes)).into()); }
            match std::fs::read(control.join(format!("result{index}.json"))) {
                Ok(bytes) => return Ok(serde_json::from_slice(&bytes)?),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => tokio::time::sleep(Duration::from_millis(20)).await,
                Err(error) => return Err(error.into()),
            }
        }
    }).await.map_err(|_| format!("Actual owning-main SDK callback timed out: index={index}, startup={}, host_tools={}, registered={}, control={}",
        control.join("startup.json").is_file(), control.join("host-tools.json").is_file(),
        control.join("registered.json").is_file(), control.display()))?
}
fn native_command(control: &Path, index: usize, mode: &str, request: Value) -> Result<()> {
    let temporary = control.join(format!("command{index}.json.tmp"));
    let published_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("proof clock after epoch").as_millis();
    std::fs::write(&temporary, serde_json::to_vec(&json!({"mode":mode,"request":request,"published_ms":published_ms}))?)?;
    std::fs::rename(temporary, control.join(format!("command{index}.json")))?;
    Ok(())
}
fn native_payload(proof: &Value) -> Result<ForgeResourcesResponse> {
    if proof["ok"] != true || proof["tool"] != "noli_forge_resource" { return Err(format!("Native resource call denied: {proof}").into()); }
    let content = proof["value"]["content"].as_array().ok_or("native content missing")?;
    if content.len() != 1 || content[0]["type"] != "text" { return Err("native resource content must remain one untrusted text block".into()); }
    let payload: Value = serde_json::from_str(content[0]["text"].as_str().ok_or("native text missing")?)?;
    if payload["trust"] != "untrusted_provider_content" { return Err("native provider trust wrapper missing".into()); }
    Ok(serde_json::from_value(payload["result"].clone())?)
}

fn native_error(proof: &Value) -> Result<UiError> {
    // The official SDK rejects isError host results with Error(text). Capture its
    // unmodified message and decode the backend's existing typed error envelope.
    #[derive(serde::Deserialize)]
    struct HostFailure { error: UiError }
    if proof["ok"] != false || proof["tool"] != "noli_forge_resource" { return Err("Expected a genuine native resource rejection".into()); }
    let message = proof["error_message"].as_str().ok_or("Native SDK error message missing")?;
    Ok(serde_json::from_str::<HostFailure>(message)?.error)
}

async fn qualify_native(runtime: &Arc<Runtime>, thread: &ThreadId, project: &ProjectId, identity: &RepositoryIdentity, repository: &ForgeRepositoryRef, fixture: &Fixture, path: &Path) -> Result<()> {
    let control = path.join("native-resource-control");
    runtime.start();
    runtime.commands(thread.as_str()).await?;
    let binding = runtime.core().active_binding(thread)?.ok_or("real Runtime binding missing")?;
    native_command(&control, 1, "read", json!({"action":"resolve_review","number":"17"}))?;
    let proof = native_result(&control, 1).await?;
    let first = native_payload(&proof)?;
    assert_eq!(proof["session_id"], binding.session.as_str());
    assert_eq!(first.snapshot.resource.handle.repository_ref(), *repository);
    assert!(matches!(first.snapshot.freshness, ForgeFreshness::Fresh { .. }));
    let handle = first.snapshot.resource.handle;
    let seen = fixture.seen.lock().len();
    native_command(&control, 2, "read", json!({"action":"read","handle":handle,"offline":true}))?;
    let offline = native_payload(&native_result(&control, 2).await?)?;
    assert!(matches!(offline.snapshot.freshness, ForgeFreshness::Stale { reason: ForgeStaleReason::Offline, .. }));
    assert_eq!(offline.snapshot.fetched_ms, first.snapshot.fetched_ms);
    assert_eq!(fixture.seen.lock().len(), seen);
    let mut wrong = handle.clone(); wrong.origin = ForgeOriginId("https://attacker.example".into());
    native_command(&control, 3, "read", json!({"action":"read","handle":wrong,"offline":true}))?;
    let denied = native_result(&control, 3).await?; assert_eq!(denied["ok"], false);
    assert!(!denied.to_string().contains("private-body")); assert_eq!(fixture.seen.lock().len(), seen);
    fixture.pause_review.store(true, Ordering::SeqCst);
    native_command(&control, 4, "cancel", json!({"action":"read","handle":handle,"offline":false}))?;
    tokio::time::timeout(Duration::from_secs(30), fixture.review_entered.notified()).await?;
    std::fs::write(control.join("abort4.json.tmp"), b"{}")?;
    std::fs::rename(control.join("abort4.json.tmp"), control.join("abort4.json"))?;
    let cancelled = native_result(&control, 4).await?;
    assert_eq!(cancelled["ok"], false); assert!(!cancelled.to_string().contains("private-body"));
    fixture.review_release.add_permits(1);
    let service = runtime.forge_accounts();
    let cancel = CancellationToken::new();
    let second = service.connect_token(&fixture.origin.id, Zeroizing::new(B.into()), ForgeCredentialScope::ThisMachine, &cancel).await?;
    fixture.pause_review.store(true, Ordering::SeqCst);
    native_command(&control, 5, "read", json!({"action":"read","handle":handle,"offline":false}))?;
    tokio::time::timeout(Duration::from_secs(30), fixture.review_entered.notified()).await?;
    service.bind_repository(repository, &second.id)?;
    fixture.review_release.add_permits(1);
    let changed = native_result(&control, 5).await?;
    assert_eq!(changed["ok"], false); assert!(!changed.to_string().contains("private-body"));
    native_command(&control, 6, "read", json!({"action":"read","handle":handle,"offline":true}))?;
    let changed = native_result(&control, 6).await?;
    assert_eq!(changed["ok"], false); assert!(!changed.to_string().contains("private-body"));
    native_command(&control, 7, "read", json!({"action":"resolve_review","number":"17"}))?;
    let second_snapshot = native_payload(&native_result(&control, 7).await?)?.snapshot;
    let second_fetched_ms = second_snapshot.fetched_ms;
    let second_handle = second_snapshot.resource.handle;
    assert_eq!(second_handle.account, second.id);
    fixture.pause_review.store(true, Ordering::SeqCst);
    native_command(&control, 8, "read", json!({"action":"read","handle":second_handle,"offline":false}))?;
    tokio::time::timeout(Duration::from_secs(30), fixture.review_entered.notified()).await?;
    runtime.native_session(thread.as_str(), noli_protocol::NativeSessionAction::NewSession { parent_session: None }).await?;
    fixture.review_release.add_permits(1);
    let adopted = native_result(&control, 8).await?;
    assert!(!adopted.to_string().contains("private-body"));
    assert!(adopted["ok"] == false || adopted["value"]["isError"] == true);
    let client = service.client_for_repository(repository).await?;
    let context = client.cache_context(repository).await?;
    let unchanged = service.resource_cache().read(&context, &second_handle, false)?.ok_or("current actor cache missing after adoption")?;
    assert_eq!(unchanged.fetched_ms, second_fetched_ms, "Obsolete native read cannot replace or refresh the current actor's cache");
    let current = runtime.core().active_binding(thread)?.ok_or("adopted Runtime binding missing")?;
    assert_ne!(current.session, binding.session);
    native_command(&control, 9, "read", json!({"action":"resolve_review","number":"17"}))?;
    let current_proof = native_result(&control, 9).await?;
    assert_eq!(current_proof["session_id"], current.session.as_str());
    assert_eq!(native_payload(&current_proof)?.snapshot.resource.handle.account, second.id);
    let mut wrong_actor = second_handle.clone(); wrong_actor.account = ForgeAccountId(uuid::Uuid::new_v4().to_string());
    let mut wrong_repository = second_handle.clone();
    wrong_repository.repository = match &second_handle.repository {
        StableRepositoryId::Github { node_id, .. } => StableRepositoryId::Github { repository_id: "9007199254740888".into(), node_id: node_id.clone() },
        StableRepositoryId::Gitlab { .. } => StableRepositoryId::Gitlab { project_id: "9007199254740888".into() },
    };
    let seen = fixture.seen.lock().len();
    for (index, invalid, offline) in [(10, wrong_actor.clone(), true), (11, wrong_repository.clone(), true), (12, wrong_repository, false), (13, wrong_actor, false)] {
        native_command(&control, index, "read", json!({"action":"read","handle":invalid,"offline":offline}))?;
        let denied = native_result(&control, index).await?;
        assert_eq!(denied["ok"], false); assert!(!denied.to_string().contains("private-body"));
        assert_eq!(fixture.seen.lock().len(), seen, "Denied actor/repository never borrows validators or issues a provider read");
    }
    fixture.error_review.store(true, Ordering::SeqCst);
    native_command(&control, 14, "read", json!({"action":"read","handle":second_handle,"offline":false}))?;
    tokio::time::timeout(Duration::from_secs(30), fixture.error_attempted.notified()).await?;
    let positive_error = native_result(&control, 14).await?;
    assert!(positive_error["ok"] == false || positive_error["value"]["isError"] == true);
    assert_eq!(positive_error["session_id"], current.session.as_str());
    let positive_failure = native_error(&positive_error)?;
    assert_eq!(positive_failure.code, "forge_failed");
    assert_eq!(positive_failure.class, ErrorClass::Transport);
    assert!(!positive_failure.correlation_id.is_empty());
    assert!(!positive_error.to_string().contains("private-error"));
    println!("FORGE_RESOURCES_NATIVE_ERROR_CONTROL {}", json!({"provider":fixture.origin.provider,"selected_actor":second.id,"session":current.session,"result":positive_error,"tls_body_canary":"private-error-provider-170"}));
    // Replace the real checkout's target locator while the actual TLS response is
    // withheld. Restore only the fixture's previously observed durable bindings.
    let fetch_binding = runtime.core().forge_remote_binding(project, "origin", ForgeRemoteDirection::Fetch, &identity.key)?.ok_or("native fetch binding missing")?;
    let push_binding = runtime.core().forge_remote_binding(project, "origin", ForgeRemoteDirection::Push, &identity.key)?.ok_or("native push binding missing")?;
    let original_bindings = [fetch_binding, push_binding];
    let checkout = path.join("checkout");
    let original_remote = format!("{}/group/repo.git", fixture.origin.web_base);
    let replaced_remote = format!("{}/group/replaced.git", fixture.origin.web_base);
    for (index, fail, resolve) in [(15, false, false), (17, true, false), (19, false, true), (21, true, true)] {
        fixture.error_review.store(fail, Ordering::SeqCst);
        fixture.pause_review.store(true, Ordering::SeqCst);
        let request = if resolve { json!({"action":"resolve_review","number":"17"}) } else { json!({"action":"read","handle":second_handle,"offline":false}) };
        native_command(&control, index, "read", request)?;
        tokio::time::timeout(Duration::from_secs(30), fixture.review_entered.notified()).await?;
        git(&checkout, &["remote", "set-url", "origin", &replaced_remote])?;
        fixture.review_release.add_permits(1);
        if fail { tokio::time::timeout(Duration::from_secs(30), fixture.error_attempted.notified()).await?; }
        let denied = native_result(&control, index).await?;
        assert_eq!(denied["session_id"], current.session.as_str(), "The plugin session cannot substitute for the changed repository authority fence");
        assert!(denied["ok"] == false || denied["value"]["isError"] == true);
        let denial = denied.to_string();
        assert!(!denial.contains("private-body") && !denial.contains("private-error"));
        let failure = native_error(&denied)?;
        assert!(matches!(failure.code.as_str(), "forge_auth" | "forge_context_changed"), "A changed target must replace obsolete provider success/error with typed authority denial, not the positive control's forge_failed: {failure:?}");
        assert!(!failure.correlation_id.is_empty());
        git(&checkout, &["remote", "set-url", "origin", &original_remote])?;
        for binding in &original_bindings { runtime.core().bind_forge_remote(binding)?; }
        native_command(&control, index + 1, "read", json!({"action":"resolve_review","number":"17"}))?;
        let restored = native_result(&control, index + 1).await?;
        assert_eq!(restored["session_id"], current.session.as_str());
        assert_eq!(native_payload(&restored)?.snapshot.resource.handle.account, second.id);
    }
    fixture.error_review.store(true, Ordering::SeqCst);
    fixture.pause_review.store(true, Ordering::SeqCst);
    native_command(&control, 23, "read", json!({"action":"read","handle":second_handle,"offline":false}))?;
    tokio::time::timeout(Duration::from_secs(30), fixture.review_entered.notified()).await?;
    runtime.native_session(thread.as_str(), noli_protocol::NativeSessionAction::NewSession { parent_session: None }).await?;
    fixture.review_release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(30), fixture.error_attempted.notified()).await?;
    let obsolete_error = native_result(&control, 23).await?;
    assert!(obsolete_error["ok"] == false || obsolete_error["value"]["isError"] == true);
    assert!(!obsolete_error.to_string().contains("private-body") && !obsolete_error.to_string().contains("private-error"));
    let error_current = runtime.core().active_binding(thread)?.ok_or("error-adopted Runtime binding missing")?;
    assert_ne!(error_current.session, current.session);
    native_command(&control, 24, "read", json!({"action":"resolve_review","number":"17"}))?;
    let error_current_proof = native_result(&control, 24).await?;
    assert_eq!(error_current_proof["session_id"], error_current.session.as_str());
    assert_eq!(native_payload(&error_current_proof)?.snapshot.resource.handle.account, second.id);
    native_command(&control, 25, "finish", Value::Null)?;
    runtime.stop(thread.as_str()).await?;
    runtime.shutdown().await;
    println!("FORGE_RESOURCES_NATIVE_SDK_OK {}", json!({"provider":fixture.origin.provider,
        "seed":serde_json::from_slice::<Value>(&std::fs::read(control.join("seed.json"))?)?,
        "sdk_version":proof["sdk_version"],"owning_session":binding.session,"adopted_session":current.session,"error_adopted_session":error_current.session,
        "route":"official SDK runRpcMode/RpcHostToolBridge -> OmpAdapter -> Runtime.consume_forge_resource -> selected native account -> strict TLS",
        "proofs":["genuine registration","resolve/read","stale timestamp without fetch","origin denied without body","native abort","actor currentness","old actor denied","real Runtime session adoption","fresh adopted call","wrong actor/repository denied offline and online without fetch","positive native HTTP500 under unchanged selected authority","real Git target replacement suppresses obsolete success/error for read and resolve without session adoption","withheld TLS500 attempted after real session adoption","fresh call after error adoption"],"model_requests":0}));
    Ok(())
}
