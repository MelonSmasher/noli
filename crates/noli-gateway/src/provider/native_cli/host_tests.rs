#![allow(clippy::expect_used, clippy::unwrap_used)]
#![cfg(unix)]

use super::*;
use std::sync::atomic::AtomicBool;
use crate::{accounts::{AccountState, SecretSyncScope}, auth::{SecretRef, VaultError}, ids::MachineId, provider::{AttemptProgress, NativeAuthRejection}};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener, sync::Notify};

struct Vault(Mutex<(SecretMaterial, CredentialGeneration)>);
#[async_trait]
impl CredentialVault for Vault {
    async fn get(&self, _: &SecretRef) -> Result<Option<SecretMaterial>, VaultError> { Ok(Some(self.0.lock().0.clone())) }
    async fn snapshot(&self, _: &SecretRef) -> Result<Option<(SecretMaterial, Option<CredentialGeneration>)>, VaultError> {
        let value = self.0.lock(); Ok(Some((value.0.clone(), Some(value.1))))
    }
    fn cached_generation(&self, _: &SecretRef) -> Option<CredentialGeneration> { Some(self.0.lock().1) }
    async fn put(&self, _: &SecretRef, material: &SecretMaterial) -> Result<(), VaultError> {
        *self.0.lock() = (material.clone(), CredentialGeneration::default()); Ok(())
    }
    async fn put_if(&self, key: &SecretRef, material: &SecretMaterial, valid: auth::RejectionCheck) -> Result<bool, VaultError> {
        if !valid() { return Ok(false); } self.put(key, material).await?; Ok(true)
    }
    async fn delete(&self, _: &SecretRef) -> Result<(), VaultError> { Ok(()) }
}
struct Runtime {
    executable: PathBuf,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    expected: Vec<u8>,
    sdk: PathBuf,
    expected_sdk: Vec<u8>,
}
#[async_trait]
impl NativeRuntimeResolver for Runtime {
    async fn resolve(&self, _: ProviderFamily, cancel: &CancellationToken) -> Result<NativeRuntime, ProviderError> {
        if std::fs::read(&self.executable).ok().as_ref() != Some(&self.expected) {
            return Err(ProviderError::Unsupported("native runtime integrity".into()));
        }
        if std::fs::read(&self.sdk).ok().as_ref() != Some(&self.expected_sdk) {
            return Err(ProviderError::Unsupported("native SDK integrity".into()));
        }
        self.entered.notify_one();
        tokio::select! { biased; _ = cancel.cancelled() => return Err(ProviderError::Cancelled), _ = self.release.notified() => {} }
        Ok(NativeRuntime { runtime: self.executable.clone(), executable: self.executable.clone(), sdk_module: Some(self.sdk.clone()), retention: None })
    }
    async fn verify(&self, _: ProviderFamily, pinned: &NativeRuntime, cancel: &CancellationToken) -> Result<(), ProviderError> {
        if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
        if pinned.runtime != self.executable || pinned.executable != self.executable || pinned.sdk_module.as_ref() != Some(&self.sdk)
            || tokio::fs::read(&pinned.executable).await.ok().as_ref() != Some(&self.expected)
            || tokio::fs::read(&self.sdk).await.ok().as_ref() != Some(&self.expected_sdk) {
            return Err(ProviderError::Unsupported("native runtime integrity".into()));
        }
        Ok(())
    }
}
struct Fixture {
    _directory: tempfile::TempDir,
    host: NativeClientHost,
    account: AccountCtx,
    vault: Arc<Vault>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    gate: TcpListener,
    dispatched: PathBuf,
}
impl Fixture {
    async fn new() -> Self { Self::at(None).await }
    async fn at(root: Option<PathBuf>) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let directory = match root.as_ref().and_then(|path| path.parent()) {
            Some(parent) => tempfile::tempdir_in(parent).unwrap(),
            None => tempfile::tempdir().unwrap(),
        };
        let node = std::env::var_os("NOLI_NATIVE_TEST_NODE").map(PathBuf::from).or_else(||
            std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|entry| entry.join("node")).find(|path| path.is_file())))
            .expect("native dispatch tests require Node or NOLI_NATIVE_TEST_NODE");
        let node = std::fs::canonicalize(node).unwrap();
        let gate = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dispatched = directory.path().join("dispatches");
        let script = directory.path().join("fixture.mjs");
        let source = r#"
import readline from 'node:readline';
import net from 'node:net';
import fs from 'node:fs';
const pending = new Map();
let token;
const emit = value => process.stdout.write(JSON.stringify(value)+'\n');
readline.createInterface({input:process.stdin}).on('line', async line => {
 const {id,method,params} = JSON.parse(line);
 if(method==='ackDispatch') { pending.get(id)?.(); pending.delete(id); return; }
 if(method==='login') {
   const socket=net.connect(PORT,'127.0.0.1');
   await new Promise(resolve=>socket.once('connect',resolve)); socket.write('login');
   await new Promise(resolve=>socket.once('data',resolve)); socket.end();
   emit({id,result:null}); return;
 }
 if(method==='importCredentials') { token=params.data.claudeAiOauth?.accessToken??params.data.tokens?.access_token; emit({id,result:null}); return; }
 if(method==='refresh') {
   const fail=token==='rotate-then-fail'; token='renewed';
   if(fail) emit({id,error:{code:'native_client_failed',class:'transient',status:503},credentials:{format:'claude-code',data:{claudeAiOauth:{accessToken:token,refreshToken:'renewed-refresh',expiresAt:4102444800000}}}});
   else emit({id,result:null,credentials:{format:'claude-code',data:{claudeAiOauth:{accessToken:token,refreshToken:'renewed-refresh',expiresAt:4102444800000}}}});
   return;
 }
 if(method==='credentials') { emit({id,result:{format:'claude-code',data:{claudeAiOauth:{accessToken:token??'renewed',refreshToken:'renewed-refresh',expiresAt:4102444800000}}}}); return; }
 if(method!=='infer') { emit({id,result:null}); return; }
 if(params.mode==='preflight') { emit({id,error:{code:'refresh_required',class:'auth'}}); return; }
 if(params.mode==='invalid') { emit({id,error:{code:'native_client_failed',class:'invalid',status:400}}); return; }
 if(params.mode==='overflow') { emit({id,error:{code:'context_length_exceeded',class:'invalid',status:400}}); return; }
 const socket=net.connect(PORT,'127.0.0.1');
 await new Promise(resolve=>socket.once('connect',resolve)); socket.write('ready');
 await new Promise(resolve=>socket.once('data',resolve)); socket.end();
 const ack = new Promise(resolve=>pending.set(id,resolve));
 emit({id,event:{type:'input_status',status:'dispatched'}}); await ack;
 fs.appendFileSync(COUNT,'1');
 if(params.mode.startsWith('stream')) {
   emit({id,event:{type:'sse',data:'visible'}});
   const socket=net.connect(PORT,'127.0.0.1');
   await new Promise(resolve=>socket.once('connect',resolve)); socket.write('drain');
   await new Promise(resolve=>socket.once('data',resolve)); socket.end();
   if(params.mode==='stream-invalid') { emit({id,error:{code:'native_client_failed',class:'invalid',status:400}}); return; }
   if(params.mode==='stream-quota') { emit({id,error:{code:'native_quota',class:'quota',status:429}}); return; }
   emit({id,result:null}); return;
 }
 if(params.mode==='visible') emit({id,event:{type:'sse',data:'visible'}});
 if(params.mode==='rejected') emit({id,event:{type:'input_status',status:'rejected'}});
 if(params.mode!=='allowed') { emit({id,error:{code:'refresh_required',class:'auth',status:401}}); return; }
 emit({id,result:null});
});
"#.replace("PORT", &gate.local_addr().unwrap().port().to_string())
            .replace("COUNT", &serde_json::to_string(&dispatched).unwrap());
        std::fs::write(&script, source).unwrap();
        fn quote(path: &Path) -> String { format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''")) }
        let executable = directory.path().join("runtime");
        std::fs::write(&executable, format!("#!/bin/sh\nexec {} {}\n", quote(&node), quote(&script))).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let generation = CredentialGeneration::default();
        let tokens = OAuthTokenSet { access: "synthetic".to_owned().into(), refresh: Some("synthetic-refresh".to_owned().into()), id_token: None,
            expires_ms: i64::MAX, scopes: Default::default(), extra: Default::default() };
        let vault = Arc::new(Vault(Mutex::new((SecretMaterial::OAuth(tokens), generation))));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let expected = std::fs::read(&executable).unwrap();
        let sdk = directory.path().join("sdk.mjs");
        let expected_sdk = b"// immutable synthetic SDK\n".to_vec();
        std::fs::write(&sdk, &expected_sdk).unwrap();
        let host = NativeClientHost::new(root.unwrap_or_else(|| directory.path().join("profiles")), Arc::new(Runtime { executable, entered: entered.clone(), release: release.clone(), expected, sdk, expected_sdk }), vault.clone());
        let id = AccountId::new("synthetic");
        let access = AccessGrant { header: AuthHeader::Bearer("synthetic".to_owned().into()), expires_ms: Some(i64::MAX), generation, scopes: Default::default() };
        let account = AccountCtx { record: AccountRecord { secret: SecretRef::for_account(&id), id, family: ProviderFamily::Anthropic,
            channel: crate::provider::Channel::Subscription, label: "synthetic".into(), plan: None, state: AccountState::Ready,
            origin: MachineId::new("synthetic"), sync: SecretSyncScope::ThisMachine, created_ms: 0, updated_ms: 0 },
            access, proxy: None, headers: HeaderMap::new() };
        Self { _directory: directory, host, account, vault, entered, release, gate, dispatched }
    }
    async fn call(&self, mode: &str, allowed: Arc<AtomicBool>) -> (mpsc::Receiver<Result<Value, ProviderError>>, Arc<AtomicBool>, AttemptProgress) {
        let progress = AttemptProgress::default();
        progress.set_dispatch_check(Arc::new(move || allowed.load(Ordering::Acquire)));
        let accepted = Arc::new(AtomicBool::new(false));
        let context = RequestContext { omit_omp_session_metadata: false, session: "synthetic".into(), purpose: super::super::RequestPurpose::Main, omit_omp_cache_key: false };
        let receive = self.host.call(&self.account, &self.account.access, &context, None, "infer", json!({"mode":mode}),
            CancellationToken::new(), Some((accepted.clone(), progress.clone()))).await.unwrap();
        (receive, accepted, progress)
    }
    async fn release_dispatch(&self) {
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), self.gate.accept()).await.unwrap().unwrap();
        let mut bytes = [0; 5]; socket.read_exact(&mut bytes).await.unwrap();
        socket.write_all(b"go").await.unwrap();
    }
    async fn finish(&self, receive: &mut mpsc::Receiver<Result<Value, ProviderError>>) -> Result<(), ProviderError> {
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(value) = receive.recv().await {
                if value?.get("result").is_some() { return Ok(()); }
            }
            Err(unavailable())
        }).await.unwrap()
    }
    fn dispatch_count(&self) -> usize { std::fs::read(&self.dispatched).map_or(0, |bytes| bytes.len()) }
    async fn socket(&self, expected: &[u8]) -> tokio::net::TcpStream {
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), self.gate.accept()).await.unwrap().unwrap();
        let mut ready = vec![0; expected.len()];
        socket.read_exact(&mut ready).await.unwrap();
        assert_eq!(ready, expected);
        socket
    }
    async fn stream(&self) -> (mpsc::Receiver<Result<Value, ProviderError>>, tokio::net::TcpStream) {
        let (mut output, accepted, _) = self.call("stream", Arc::new(AtomicBool::new(true))).await;
        self.entered.notified().await;
        self.release.notify_one();
        self.release_dispatch().await;
        let event = tokio::time::timeout(Duration::from_secs(5), output.recv()).await.unwrap().unwrap().unwrap();
        assert_eq!(event["event"]["data"], "visible");
        assert!(accepted.load(Ordering::Acquire));
        let socket = self.socket(b"drain").await;
        (output, socket)
    }
    fn rotate(&mut self) {
        let mut stored = self.vault.0.lock();
        let SecretMaterial::OAuth(tokens) = &mut stored.0 else { unreachable!() };
        tokens.access = "renewed".to_owned().into();
        stored.1 = CredentialGeneration::default();
        self.account.access.header = AuthHeader::Bearer("renewed".to_owned().into());
        self.account.access.generation = stored.1;
    }
}

#[tokio::test]
async fn native_dispatch_rechecks_authority_after_startup_and_at_ack() {
    for revoke_during_startup in [true, false] {
        let fixture = Fixture::new().await;
        let allowed = Arc::new(AtomicBool::new(true));
        let (mut output, accepted, progress) = fixture.call("allowed", allowed.clone()).await;
        fixture.entered.notified().await;
        if revoke_during_startup { allowed.store(false, Ordering::Release); }
        fixture.release.notify_one();
        if !revoke_during_startup { allowed.store(false, Ordering::Release); }
        fixture.release_dispatch().await;
        assert!(fixture.finish(&mut output).await.is_err());
        assert_eq!(fixture.dispatch_count(), 0);
        assert_eq!(progress.dispatch_count(), 0);
        assert!(!accepted.load(Ordering::Acquire));
    }
}

#[tokio::test]
async fn native_dispatch_rechecks_vault_generation_immediately_before_ack() {
    let fixture = Fixture::new().await;
    let (mut output, accepted, progress) = fixture.call("allowed", Arc::new(AtomicBool::new(true))).await;
    fixture.entered.notified().await; fixture.release.notify_one();
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), fixture.gate.accept()).await.unwrap().unwrap();
    let mut ready = [0; 5]; socket.read_exact(&mut ready).await.unwrap();
    fixture.vault.0.lock().1 = CredentialGeneration::default();
    socket.write_all(b"go").await.unwrap();
    assert!(fixture.finish(&mut output).await.is_err());
    assert_eq!(fixture.dispatch_count(), 0);
    assert_eq!(progress.dispatch_count(), 0);
    assert!(!accepted.load(Ordering::Acquire));
}

#[tokio::test]
async fn native_dispatch_allows_one_model_call_and_rechecks_queued_call() {
    let fixture = Fixture::new().await;
    let (mut first, _, first_progress) = fixture.call("allowed", Arc::new(AtomicBool::new(true))).await;
    fixture.entered.notified().await; fixture.release.notify_one();
    let allowed = Arc::new(AtomicBool::new(true));
    let (mut second, accepted, progress) = fixture.call("allowed", allowed.clone()).await;
    allowed.store(false, Ordering::Release);
    fixture.release_dispatch().await;
    fixture.finish(&mut first).await.unwrap();
    fixture.release_dispatch().await;
    assert!(fixture.finish(&mut second).await.is_err());
    assert_eq!(fixture.dispatch_count(), 1);
    assert_eq!(first_progress.dispatch_count(), 1);
    assert_eq!(progress.dispatch_count(), 0);
    assert!(!accepted.load(Ordering::Acquire));
}

#[tokio::test]
async fn native_auth_evidence_requires_definitive_rejection_without_visible_output() {
    for (mode, definitive, dispatches) in [("preflight", false, 0), ("rejected", true, 1), ("ambiguous", false, 1), ("visible", false, 1)] {
        let fixture = Fixture::new().await;
        let (mut output, accepted, progress) = fixture.call(mode, Arc::new(AtomicBool::new(true))).await;
        fixture.entered.notified().await; fixture.release.notify_one();
        if mode != "preflight" { fixture.release_dispatch().await; }
        let error = fixture.finish(&mut output).await.unwrap_err();
        assert_eq!(progress.native_auth_rejection(), definitive.then_some(NativeAuthRejection::Expired));
        assert_eq!(accepted.load(Ordering::Acquire), dispatches > 0 && !definitive);
        assert_eq!(fixture.dispatch_count(), dispatches);
        match error {
            ProviderError::Upstream { diagnostic: Some(evidence), .. } => {
                assert_eq!(evidence.http_status(), None);
                assert_eq!(evidence.reported_status, (mode != "preflight").then_some(401));
                assert_eq!(evidence.status_source, if mode == "preflight" { crate::canonical::UpstreamStatusSource::Inferred } else { crate::canonical::UpstreamStatusSource::InBand });
            }
            other => panic!("unexpected native rejection: {other:?}"),
        }
    }
}

#[tokio::test]
async fn round2_queued_startup_failures_do_not_claim_credential_refresh() {
    for cancel_first in [false, true] {
        let fixture = Fixture::new().await;
        let cancel = CancellationToken::new();
        let context = RequestContext { omit_omp_session_metadata: false, session: "synthetic".into(), purpose: super::super::RequestPurpose::Main, omit_omp_cache_key: false };
        let mut first = fixture.host.call(&fixture.account, &fixture.account.access, &context, None, "infer", json!({"mode":"allowed"}), cancel.clone(), None).await.unwrap();
        fixture.entered.notified().await;
        let (mut queued, accepted, progress) = fixture.call("allowed", Arc::new(AtomicBool::new(true))).await;
        if cancel_first { cancel.cancel(); }
        else { std::fs::remove_file(fixture._directory.path().join("runtime")).unwrap(); fixture.release.notify_one(); }
        assert!(fixture.finish(&mut first).await.is_err());
        assert!(matches!(fixture.finish(&mut queued).await, Err(ProviderError::Transport(_))), "undispatched input inherited an unrelated credential-refresh diagnosis");
        assert!(!accepted.load(Ordering::Acquire));
        assert_eq!(progress.dispatch_count(), 0);
        assert_eq!(fixture.dispatch_count(), 0);
    }
}

#[tokio::test]
async fn round2_queued_call_failures_do_not_claim_credential_refresh() {
    for mode in ["stream-invalid", "stream-quota", "stream-cancel"] {
        let fixture = Fixture::new().await;
        let cancel = CancellationToken::new();
        let context = RequestContext { omit_omp_session_metadata: false, session: "synthetic".into(), purpose: super::super::RequestPurpose::Main, omit_omp_cache_key: false };
        let mut first = fixture.host.call(&fixture.account, &fixture.account.access, &context, None, "infer", json!({"mode":mode}), cancel.clone(), None).await.unwrap();
        fixture.entered.notified().await; fixture.release.notify_one();
        fixture.release_dispatch().await;
        assert_eq!(first.recv().await.unwrap().unwrap()["event"]["data"], "visible");
        let mut socket = fixture.socket(b"drain").await;
        let (mut queued, accepted, progress) = fixture.call("allowed", Arc::new(AtomicBool::new(true))).await;
        if mode == "stream-cancel" { cancel.cancel(); } else { socket.write_all(b"fail").await.unwrap(); }
        let error = fixture.finish(&mut first).await.unwrap_err();
        match mode {
            "stream-invalid" => assert!(matches!(error, ProviderError::Upstream { class: crate::canonical::ErrorClass::InvalidRequest, .. })),
            "stream-quota" => assert!(matches!(error, ProviderError::Upstream { class: crate::canonical::ErrorClass::QuotaExhausted { .. }, .. })),
            _ => assert!(matches!(error, ProviderError::Cancelled | ProviderError::Transport(_))),
        }
        assert!(matches!(fixture.finish(&mut queued).await, Err(ProviderError::Transport(_))), "undispatched input inherited an unrelated credential-refresh diagnosis");
        assert!(!accepted.load(Ordering::Acquire));
        assert_eq!(progress.dispatch_count(), 0);
        assert_eq!(fixture.dispatch_count(), 1);
    }
}

#[tokio::test]
async fn round2_reconnect_outcomes_preserve_existing_dispatched_streams() {
    for outcome in ["cancelled", "failed", "successful"] {
        let mut fixture = Fixture::new().await;
        let (mut output, mut stream) = fixture.stream().await;
        let cancel = CancellationToken::new();
        let login = fixture.host.login(ProviderFamily::Anthropic, &fixture.account.record.id,
            NativeLoginContext::default(), Arc::new(|_| {}), &cancel);
        let drive = async {
            fixture.entered.notified().await;
            if outcome == "failed" { std::fs::remove_file(fixture._directory.path().join("runtime")).unwrap(); }
            fixture.release.notify_one();
            if outcome != "failed" {
                let mut socket = fixture.socket(b"login").await;
                if outcome == "cancelled" { cancel.cancel(); }
                else { socket.write_all(b"finish").await.unwrap(); }
            }
        };
        let (result, ()) = tokio::join!(login, drive);
        match outcome {
            "cancelled" => assert!(matches!(result, Err(OAuthError::Cancelled))),
            "failed" => assert!(result.is_err()),
            _ => {
                assert_eq!(result.unwrap().access.as_str(), "renewed");
                fixture.rotate();
                let replacement = fixture.vault.0.lock().0.clone();
                fixture.host.replaced(&fixture.account.record.id, Some(&replacement));
            }
        }
        stream.write_all(b"finish").await.unwrap();
        assert!(fixture.finish(&mut output).await.is_ok(), "{outcome} reconnect truncated existing accepted output");
        assert_eq!(fixture.dispatch_count(), 1);
    }
}

#[tokio::test]
async fn adversarial_ordinary_replacement_drains_output_and_rejects_queued_old_generation() {
    let mut fixture = Fixture::new().await;
    let (mut stream, mut socket) = fixture.stream().await;
    let (mut queued, _, _) = fixture.call("allowed", Arc::new(AtomicBool::new(true))).await;
    fixture.rotate();
    let replacement = fixture.vault.0.lock().0.clone();
    fixture.host.replaced(&fixture.account.record.id, Some(&replacement));
    assert!(matches!(fixture.finish(&mut queued).await, Err(ProviderError::Auth(AuthError::AwaitingRefresh(_)))), "old queued input must fail as stale, not disappear or dispatch");
    socket.write_all(b"finish").await.unwrap();
    assert!(fixture.finish(&mut stream).await.is_ok(), "ordinary renewal truncated already-visible output");
    let (mut fresh, _, _) = fixture.call("allowed", Arc::new(AtomicBool::new(true))).await;
    fixture.entered.notified().await; fixture.release.notify_one();
    fixture.release_dispatch().await;
    fixture.finish(&mut fresh).await.unwrap();
    assert_eq!(fixture.dispatch_count(), 2);
}

#[tokio::test]
async fn adversarial_stale_admission_does_not_kill_current_generation_output() {
    let mut fixture = Fixture::new().await;
    let stale = fixture.account.clone();
    fixture.rotate();
    let (mut stream, mut socket) = fixture.stream().await;
    let context = RequestContext { omit_omp_session_metadata: false, session: "stale".into(), purpose: super::super::RequestPurpose::Main, omit_omp_cache_key: false };
    let result = fixture.host.call(&stale, &stale.access, &context, None, "infer", json!({}), CancellationToken::new(), None).await;
    assert!(matches!(result, Err(ProviderError::Auth(AuthError::AwaitingRefresh(_)))));
    socket.write_all(b"finish").await.unwrap();
    assert!(fixture.finish(&mut stream).await.is_ok(), "stale caller cancelled healthy current work");
    assert_eq!(fixture.dispatch_count(), 1);
}

#[tokio::test]
async fn adversarial_hard_removal_reaches_retired_and_current_workers() {
    let mut fixture = Fixture::new().await;
    let (mut old, mut old_socket) = fixture.stream().await;
    fixture.rotate();
    let replacement = fixture.vault.0.lock().0.clone();
    fixture.host.replaced(&fixture.account.record.id, Some(&replacement));
    let (mut current, mut current_socket) = fixture.stream().await;
    fixture.host.removed(&fixture.account.record.id);
    for socket in [&mut old_socket, &mut current_socket] {
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), socket.read(&mut [0])).await.unwrap().unwrap(), 0, "hard removal left an owned process alive");
    }
    assert!(fixture.finish(&mut old).await.is_err());
    assert!(fixture.finish(&mut current).await.is_err());
}

#[tokio::test]
async fn adversarial_dispatch_generation_race_reports_awaiting_refresh_not_cancellation() {
    let fixture = Fixture::new().await;
    let (mut output, accepted, progress) = fixture.call("allowed", Arc::new(AtomicBool::new(true))).await;
    fixture.entered.notified().await; fixture.release.notify_one();
    let mut socket = fixture.socket(b"ready").await;
    fixture.vault.0.lock().1 = CredentialGeneration::default();
    socket.write_all(b"go").await.unwrap();
    assert!(matches!(fixture.finish(&mut output).await, Err(ProviderError::Auth(AuthError::AwaitingRefresh(_)))));
    assert!(!accepted.load(Ordering::Acquire));
    assert_eq!(progress.dispatch_count(), 0);
    assert_eq!(fixture.dispatch_count(), 0);
}

#[tokio::test]
async fn adversarial_warm_runtime_integrity_mutation_is_rejected_before_dispatch() {
    for artifact in ["runtime", "sdk.mjs"] {
        let fixture = Fixture::new().await;
        let (mut first, _, _) = fixture.call("allowed", Arc::new(AtomicBool::new(true))).await;
        fixture.entered.notified().await; fixture.release.notify_one();
        fixture.release_dispatch().await; fixture.finish(&mut first).await.unwrap();
        use std::io::Write;
        std::fs::OpenOptions::new().append(true).open(fixture._directory.path().join(artifact)).unwrap().write_all(b"\n# altered pinned installation\n").unwrap();
        let (mut next, accepted, _) = fixture.call("preflight", Arc::new(AtomicBool::new(true))).await;
        assert!(matches!(fixture.finish(&mut next).await, Err(ProviderError::Unsupported(_))), "warm launch bypassed pinned {artifact} integrity verification");
        assert!(!accepted.load(Ordering::Acquire));
        assert_eq!(fixture.dispatch_count(), 1);
    }
}

#[tokio::test]
async fn adversarial_pending_interactive_logins_cannot_starve_renewal() {
    use crate::auth::native::NativeRefreshContext;
    let fixture = Arc::new(Fixture::new().await);
    let mut logins = Vec::new();
    let mut held = Vec::new();
    let limit = fixture.host.login_slots.available_permits();
    for index in 0..limit {
        let worker_fixture = fixture.clone();
        logins.push(tokio::spawn(async move {
            worker_fixture.host.login(ProviderFamily::Anthropic, &AccountId::new(format!("login-{index}")), NativeLoginContext::default(), Arc::new(|_| {}), &CancellationToken::new()).await
        }));
        fixture.entered.notified().await; fixture.release.notify_one();
        held.push(fixture.socket(b"login").await);
    }
    let overflow = fixture.host.login(ProviderFamily::Anthropic, &AccountId::new("login-overflow"),
        NativeLoginContext::default(), Arc::new(|_| {}), &CancellationToken::new()).await;
    assert!(matches!(overflow, Err(OAuthError::Provider)), "host exceeded its interactive-login worker bound");
    assert_eq!(held.len(), limit);
    let SecretMaterial::OAuth(tokens) = fixture.vault.0.lock().0.clone() else { unreachable!() };
    let refresh = {
        let fixture = fixture.clone();
        tokio::spawn(async move { fixture.host.refresh(&fixture.account.record, &tokens, false,
            NativeRefreshContext { proxy: None, valid: Arc::new(|| true) }, &CancellationToken::new()).await })
    };
    // The resolver gate makes actual admission observable without waiting on a
    // timer or allowing any interactive login to complete first.
    let admitted = tokio::select! {
        _ = fixture.entered.notified() => true,
        _ = tokio::time::sleep(Duration::from_secs(2)) => false,
    };
    if admitted { fixture.release.notify_one(); }
    let result = tokio::time::timeout(Duration::from_secs(5), refresh).await.unwrap().unwrap();
    for login in logins { login.abort(); }
    drop(held);
    assert!(admitted && result.is_ok(), "pending logins exhausted refresh capacity: {result:?}");
}

#[tokio::test]
async fn adversarial_completed_one_shot_helpers_release_owned_profiles_without_pressure() {
    for purpose in [super::super::RequestPurpose::Auxiliary, super::super::RequestPurpose::Compaction] {
        let fixture = Fixture::new().await;
        let context = RequestContext { omit_omp_session_metadata: false, session: "one-shot".into(), purpose, omit_omp_cache_key: false };
        let mut output = fixture.host.call(&fixture.account, &fixture.account.access, &context, None, "infer", json!({"mode":"allowed"}), CancellationToken::new(), None).await.unwrap();
        fixture.entered.notified().await; fixture.release.notify_one();
        fixture.release_dispatch().await; fixture.finish(&mut output).await.unwrap();
        let root = fixture._directory.path().join("profiles");
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let profiles = std::fs::read_dir(&root).unwrap().filter_map(Result::ok).filter(|entry| entry.path().join("home").is_dir()).count();
                if profiles == 0 { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("completed one-shot retained a credential-bearing process/profile until LRU pressure");
    }
}

#[tokio::test]
async fn adversarial_scratch_crash_child() {
    let Some(root) = std::env::var_os("NOLI_ADVERSARIAL_CRASH_ROOT") else { return; };
    let fixture = Fixture::at(Some(PathBuf::from(&root))).await;
    let executable = fixture._directory.path().join("runtime");
    let mut worker = Worker::start(PathBuf::from(root), NativeRuntime { runtime: executable.clone(), executable, sdk_module: None, retention: None }, ProviderFamily::Anthropic, json!({}), &CancellationToken::new()).await.unwrap();
    let directory = &worker.scratch.as_ref().unwrap().directory;
    std::fs::write(directory.join("home/crash-secret"), "synthetic-secret").unwrap();
    std::fs::write(directory.join("cwd/history"), "synthetic-history").unwrap();
    let child = worker.child.as_mut().unwrap();
    child.start_kill().unwrap(); child.wait().await.unwrap();
    std::mem::forget(worker);
    // No Rust/Tokio destructors: models a crashed server after its worker died.
    std::process::exit(0);
}

#[tokio::test]
async fn adversarial_scratch_restart_cleans_dead_owner_but_preserves_live_and_unowned_data() {
    use std::os::unix::fs::symlink;
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("profiles");
    let child_test = format!("{}::adversarial_scratch_crash_child", module_path!().split_once("::").unwrap().1);
    let status = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", child_test.as_str(), "--nocapture"])
        .env("NOLI_ADVERSARIAL_CRASH_ROOT", &root).status().await.unwrap();
    assert!(status.success());
    let abandoned = std::fs::read_dir(&root).unwrap().filter_map(Result::ok).find(|entry| entry.path().join("home/crash-secret").is_file()).expect("crash child left no credential profile").path();
    let outside = parent.path().join("outside"); std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("private"), "do-not-delete").unwrap();
    symlink(&outside, root.join("unowned-link")).unwrap();
    std::fs::create_dir(root.join("unowned-data")).unwrap();
    std::fs::write(root.join("unowned-data/private"), "do-not-delete").unwrap();
    let live = Fixture::at(Some(root.clone())).await;
    let (mut live_output, mut live_socket) = live.stream().await;
    let live_profiles: Vec<_> = std::fs::read_dir(&root).unwrap().filter_map(Result::ok).filter(|entry| entry.path().join("worker.mjs").is_file() && entry.path() != abandoned).map(|entry| entry.path()).collect();
    let restarted = Fixture::at(Some(root.clone())).await;
    let (mut output, _, _) = restarted.call("preflight", Arc::new(AtomicBool::new(true))).await;
    restarted.entered.notified().await; restarted.release.notify_one();
    assert!(restarted.finish(&mut output).await.is_err());
    assert!(!abandoned.exists(), "dead owner's plaintext credentials/history survived recovery");
    assert!(!live_profiles.is_empty());
    for path in live_profiles { assert!(path.join("worker.mjs").is_file(), "recovery deleted a live owner's profile"); }
    live_socket.write_all(b"finish").await.unwrap(); live.finish(&mut live_output).await.unwrap();
    assert_eq!(std::fs::read(outside.join("private")).unwrap(), b"do-not-delete");
    assert_eq!(std::fs::read(root.join("unowned-data/private")).unwrap(), b"do-not-delete");
    assert!(std::fs::symlink_metadata(root.join("unowned-link")).unwrap().file_type().is_symlink());
}

#[tokio::test]
async fn adversarial_renewal_operation_preserves_already_dispatched_output() {
    use crate::auth::native::NativeRefreshContext;
    let fixture = Fixture::new().await;
    let (mut output, mut socket) = fixture.stream().await;
    let SecretMaterial::OAuth(tokens) = fixture.vault.0.lock().0.clone() else { unreachable!() };
    let cancel = CancellationToken::new();
    let refresh = fixture.host.refresh(&fixture.account.record, &tokens, false,
        NativeRefreshContext { proxy: None, valid: Arc::new(|| true) }, &cancel);
    let drive = async { fixture.entered.notified().await; fixture.release.notify_one(); };
    let (fresh, ()) = tokio::join!(refresh, drive);
    assert_eq!(fresh.unwrap().access.as_str(), "renewed");
    socket.write_all(b"finish").await.unwrap();
    assert!(fixture.finish(&mut output).await.is_ok(), "starting native renewal truncated accepted output");
}

fn real_worker_host(fixture: &Fixture, provider: &str) -> NativeClientHost {
    use std::os::unix::fs::PermissionsExt;
    let node = std::env::var_os("NOLI_NATIVE_TEST_NODE").map(PathBuf::from).or_else(||
        std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|entry| entry.join("node")).find(|path| path.is_file()))).unwrap();
    let node = std::fs::canonicalize(node).unwrap();
    let bootstrap = fixture._directory.path().join("framing-bootstrap.mjs");
    std::fs::write(&bootstrap, format!("import fs from 'node:fs';import path from 'node:path';import {{pathToFileURL}} from 'node:url';const worker=process.argv[2];fs.writeFileSync(path.join(path.dirname(worker),'claude.mjs'),{});await import(pathToFileURL(worker).href);", serde_json::to_string(provider).unwrap())).unwrap();
    fn quote(path: &Path) -> String { format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''")) }
    let executable = fixture._directory.path().join("framing-runtime");
    std::fs::write(&executable, format!("#!/bin/sh\nexec {} {} \"$@\"\n", quote(&node), quote(&bootstrap))).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let expected = std::fs::read(&executable).unwrap();
    let sdk = fixture._directory.path().join("sdk.mjs");
    let expected_sdk = std::fs::read(&sdk).unwrap();
    NativeClientHost::new(fixture._directory.path().join("framing-profiles"), Arc::new(Runtime {
        executable, entered: fixture.entered.clone(), release: fixture.release.clone(), expected, sdk, expected_sdk,
    }), fixture.vault.clone())
}

#[tokio::test]
async fn adversarial_twenty_mebibyte_multimodal_history_crosses_real_host_worker_framing() {
    let fixture = Fixture::new().await;
    // Only the provider is synthetic. Both JSONL ends are production code.
    let provider = r#"export async function createProvider({emit}) {
      return {
        async importCredentials() {},
        async infer({id,body}) {
          const data=body.messages[0].content[0].source.data;
          await emit({type:'input_status',id,status:'dispatched'});
          await emit({type:'sse',id,data});
          return {received:data.length};
        }
      };
    }"#;
    let host = real_worker_host(&fixture, provider);
    let context = RequestContext { omit_omp_session_metadata: false, session: "large-history".into(), purpose: super::super::RequestPurpose::Main, omit_omp_cache_key: false };
    let length = 20 * 1024 * 1024;
    let params = json!({"id":"large-history","body":{"messages":[{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"A".repeat(length)}}]}]}});
    let accepted = Arc::new(AtomicBool::new(false));
    let progress = AttemptProgress::default();
    let mut output = host.call(&fixture.account, &fixture.account.access, &context, None, "infer", params,
        CancellationToken::new(), Some((accepted.clone(), progress.clone()))).await.unwrap();
    fixture.entered.notified().await; fixture.release.notify_one();
    let mut echoed = false;
    let mut completed = false;
    tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(event) = output.recv().await {
            let event = event.expect("supported ingress history rejected by native framing");
            if let Some(data) = event.pointer("/event/data").and_then(Value::as_str) {
                assert_eq!(data.len(), length); assert!(data.bytes().all(|byte| byte == b'A')); echoed = true;
            }
            if let Some(result) = event.get("result") { assert_eq!(result["received"], length); completed = true; break; }
        }
    }).await.unwrap();
    assert!(echoed && completed && accepted.load(Ordering::Acquire));
    assert_eq!(progress.dispatch_count(), 1);
}

#[tokio::test]
async fn adversarial_native_invalid_and_overflow_errors_keep_deterministic_classes() {
    for (mode, expected) in [("invalid", crate::canonical::ErrorClass::InvalidRequest), ("overflow", crate::canonical::ErrorClass::ContextTooLong)] {
        let fixture = Fixture::new().await;
        let (mut output, accepted, progress) = fixture.call(mode, Arc::new(AtomicBool::new(true))).await;
        fixture.entered.notified().await; fixture.release.notify_one();
        match fixture.finish(&mut output).await.unwrap_err() {
            ProviderError::Upstream { class, status, .. } => { assert_eq!(class, expected); assert_eq!(status, 400); }
            error => panic!("deterministic native rejection became {error:?}"),
        }
        assert!(!accepted.load(Ordering::Acquire));
        assert_eq!(progress.dispatch_count(), 0);
    }
}

/// #129: Claude reported a spent Fable weekly bucket (extra usage off), and the
/// failure cooled the whole account, so Opus found no account. Both JSONL ends
/// are production code; only the official client's rejection is synthetic.
#[tokio::test]
async fn native_usage_limit_scopes_to_the_bucket_the_client_reported() {
    use crate::canonical::{ErrorClass, QuotaScope};
    let fable = json!({"status":"rejected","rateLimitType":"seven_day_overage_included","resetsAt":1_794_563_940,"overageDisabledReason":"org_level_disabled"});
    let mut paused = fable.clone();
    paused["dailyCapPaused"] = json!(true);
    for (limit, expected) in [
        (fable, ErrorClass::QuotaExhausted { scope: QuotaScope::Model, resets_ms: Some(1_794_563_940_000) }),
        (paused, ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: None }),
        (json!({"status":"rejected","rateLimitType":"five_hour","resetsAt":1_794_563_940}), ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: None }),
    ] {
        let fixture = Fixture::new().await;
        let provider = format!(r#"export async function createProvider() {{
          return {{
            async importCredentials() {{}},
            async infer() {{
              throw Object.assign(new Error('limit'), {{code:'native_quota',class:'quota',status:429,nativeError:'rate_limit',rateLimit:{limit}}});
            }}
          }};
        }}"#);
        let host = real_worker_host(&fixture, &provider);
        let context = RequestContext { omit_omp_session_metadata: false, session: "limit".into(), purpose: super::super::RequestPurpose::Main, omit_omp_cache_key: false };
        let mut output = host.call(&fixture.account, &fixture.account.access, &context, None, "infer", json!({"id":"limit","body":{}}),
            CancellationToken::new(), Some((Arc::new(AtomicBool::new(false)), AttemptProgress::default()))).await.unwrap();
        fixture.entered.notified().await; fixture.release.notify_one();
        let error = tokio::time::timeout(Duration::from_secs(15), output.recv()).await.unwrap().unwrap().unwrap_err();
        let ProviderError::Upstream { class, status: 429, .. } = error else { panic!("{error:?}") };
        assert_eq!(class, expected, "{limit}");
    }
}

#[tokio::test]
async fn adversarial_rotated_export_survives_native_refresh_discovery_failure() {
    use crate::auth::native::NativeRefreshContext;
    let fixture = Fixture::new().await;
    let SecretMaterial::OAuth(mut tokens) = fixture.vault.0.lock().0.clone() else { unreachable!() };
    tokens.access = "rotate-then-fail".to_owned().into();
    let cancel = CancellationToken::new();
    let refresh = fixture.host.refresh(&fixture.account.record, &tokens, false,
        NativeRefreshContext { proxy: None, valid: Arc::new(|| true) }, &cancel);
    let drive = async { fixture.entered.notified().await; fixture.release.notify_one(); };
    let (fresh, ()) = tokio::join!(refresh, drive);
    let fresh = fresh.expect("native rotation was discarded because later discovery failed");
    assert_eq!(fresh.access.as_str(), "renewed");
    assert_eq!(fresh.refresh.as_deref().map(String::as_str), Some("renewed-refresh"));
}

#[test]
fn native_material_change_distinguishes_opaque_credentials_from_profile_metadata() {
    let export = json!({"format":"claude-code","data":{"claudeAiOauth":{
        "accessToken":"synthetic","refreshToken":"synthetic-refresh","expiresAt":4102444800000_i64
    },"opaque_native_state":{"credential":"old"}}});
    let tokens = auth::native::from_export(ProviderFamily::Anthropic, &export,
        Some(&json!({"email":"synthetic@example.invalid","plan":"synthetic"}))).unwrap();
    let unchanged = auth::native::from_export(ProviderFamily::Anthropic, &export, None).unwrap();
    assert!(!credential_material_changed(&tokens, &unchanged), "profile metadata omission is not native renewal");
    let mut rotated = export;
    rotated["data"]["opaque_native_state"]["credential"] = json!("new");
    let fresh = auth::native::from_export(ProviderFamily::Anthropic, &rotated, None).unwrap();
    assert!(credential_material_changed(&tokens, &fresh), "opaque native credential rotation must survive cancellation");
}

#[tokio::test]
async fn adversarial_cancelled_native_refresh_recovers_rotated_terminal_export() {
    for (changed, deadline) in [(true, false), (false, false), (true, true), (false, true)] {
        let fixture = Fixture::new().await;
        let provider = r#"export async function createProvider({emit}) {
          let credential;
          return {
            async importCredentials({format,data}) { credential={format,data}; },
            async refresh({signal}) {
              if(CHANGED) { credential.data.claudeAiOauth.accessToken='rotated-after-cancel'; credential.data.claudeAiOauth.refreshToken='rotated-refresh'; }
              await emit({type:'quota',data:{}});
              await new Promise((_,reject)=>signal.addEventListener('abort',()=>reject({code:'cancelled'}),{once:true}));
            },
            async credentials() { return credential; }
          };
        }"#.replace("CHANGED", if changed { "true" } else { "false" });
        let host = real_worker_host(&fixture, &provider);
        fixture.release.notify_one();
        let mut worker = host.auth_worker(ProviderFamily::Anthropic, None, &CancellationToken::new()).await.unwrap();
        worker.authority = Some(Arc::new(|| true));
        let SecretMaterial::OAuth(mut tokens) = fixture.vault.0.lock().0.clone() else { unreachable!() };
        // Real Claude expiry is finite Unix milliseconds, not the Rust-only
        // no-expiry sentinel that cannot roundtrip through a JavaScript Number.
        tokens.expires_ms = 4102444800000;
        let mut export = auth::native::export(ProviderFamily::Anthropic, &tokens).unwrap();
        export["data"]["opaque_native_state"] = json!({"preserved":["synthetic",17]});
        let tokens = auth::native::from_export(ProviderFamily::Anthropic, &export, None).unwrap();
        export["allowRefresh"] = json!(true);
        worker.invoke("importCredentials", export, &CancellationToken::new(), None, None).await.unwrap();
        let cancel = CancellationToken::new();
        let (output, mut receiver) = mpsc::channel(1);
        if deadline { worker.refresh_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(100)); }
        let invoke = worker.invoke("refresh", json!({}), &cancel, Some(&output), None);
        let cancellation = async {
            receiver.recv().await.unwrap().unwrap();
            if !deadline { cancel.cancel(); }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(6), async { tokio::join!(invoke, cancellation) }).await.unwrap();
        if deadline { assert!(matches!(result, Err(ProviderError::Timeout { .. }))); }
        else { assert!(matches!(result, Err(ProviderError::Cancelled))); }
        let fresh = parse_export(ProviderFamily::Anthropic, worker.refresh_export.take().expect("cancel dropped rotated native export"), None).await.unwrap();
        assert_eq!(credential_material_changed(&tokens, &fresh), changed);
        assert_eq!(fresh.access.as_str(), if changed { "rotated-after-cancel" } else { "synthetic" });
        assert_eq!(auth::native::export(ProviderFamily::Anthropic, &fresh).unwrap()["data"]["opaque_native_state"], json!({"preserved":["synthetic",17]}));
    }
}

#[tokio::test]
async fn adversarial_manual_login_input_keeps_url_and_scopes_opaque_code_to_worker() {
    let fixture = Fixture::new().await;
    let provider = r#"export async function createProvider({emit}) {
      let finish;
      return {
        async login() {
          await emit({type:'login',url:'https://example.invalid/authorize'});
          await emit({type:'login',acceptsInput:true});
          return await new Promise(resolve=>finish=resolve);
        },
        async loginInput({code}) {
          if(code!=='opaque-code#native-state') throw {code:'unsupported'};
          finish({account:{email:'synthetic@example.invalid'}});
        },
        async credentials() { return {format:'claude-code',data:{claudeAiOauth:{accessToken:'manual-login',refreshToken:'manual-refresh',expiresAt:4102444800000}}}; }
      };
    }"#;
    let host = real_worker_host(&fixture, provider);
    let (input, receiver) = mpsc::channel(1);
    let (progress, mut events) = mpsc::unbounded_channel();
    let publish: PublishLogin = Arc::new(move |event| { let _ = progress.send(event); });
    let cancel = CancellationToken::new();
    let login = host.login(ProviderFamily::Anthropic, &fixture.account.record.id,
        NativeLoginContext { proxy: None, input: receiver }, publish, &cancel);
    let drive = async {
        fixture.entered.notified().await; fixture.release.notify_one();
        loop {
            let event = events.recv().await.unwrap();
            if event.accepts_input {
                assert_eq!(event.url, "https://example.invalid/authorize");
                input.send(zeroize::Zeroizing::new("opaque-code#native-state".to_owned())).await.unwrap();
                break;
            }
        }
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(6), async { tokio::join!(login, drive) }).await.unwrap();
    assert_eq!(result.unwrap().access.as_str(), "manual-login");
    let acknowledged = events.recv().await.unwrap();
    assert!(!acknowledged.accepts_input);
    assert_eq!(acknowledged.url, "https://example.invalid/authorize");
}

#[tokio::test]
async fn round2_native_runtime_retention_outlives_worker_until_reap_and_cleanup() {
    struct Retention {
        directory: Arc<Mutex<Option<PathBuf>>>,
        dropped: Option<tokio::sync::oneshot::Sender<bool>>,
    }
    impl Drop for Retention {
        fn drop(&mut self) {
            let cleaned = self.directory.lock().as_ref().is_some_and(|path| !path.exists());
            let _ = self.dropped.take().unwrap().send(cleaned);
        }
    }
    let fixture = Fixture::new().await;
    let directory = Arc::new(Mutex::new(None));
    let (dropped, observed) = tokio::sync::oneshot::channel();
    let retention = Arc::new(Retention { directory: directory.clone(), dropped: Some(dropped) });
    let weak = Arc::downgrade(&retention);
    let executable = fixture._directory.path().join("runtime");
    let runtime = NativeRuntime { runtime: executable.clone(), executable, sdk_module: None, retention: Some(retention) };
    let cloned = runtime.clone();
    assert!(Arc::ptr_eq(runtime.retention.as_ref().unwrap(), cloned.retention.as_ref().unwrap()), "cloning a pinned runtime lost its release owner");
    assert!(!format!("{runtime:?}").contains("retention"), "opaque release guards are not diagnostics");
    drop(cloned);
    let worker = Worker::start(fixture._directory.path().join("retention-profiles"), runtime,
        ProviderFamily::Anthropic, json!({}), &CancellationToken::new()).await.unwrap();
    *directory.lock() = Some(worker.scratch.as_ref().unwrap().directory.clone());
    assert!(weak.upgrade().is_some(), "live process lost its immutable release lease");
    drop(worker);
    // On this current-thread runtime the reaper cannot run until we await. A
    // guard dropped with Worker instead of the reaper observes live scratch.
    assert!(tokio::time::timeout(Duration::from_secs(5), observed).await.unwrap().unwrap(),
        "immutable release lease ended before process reaping and owned scratch cleanup");
    assert!(weak.upgrade().is_none(), "completed worker leaked its release lease");
}

#[test]
fn native_renewal_transport_failure_is_retryable_not_missing_capability() {
    let transient = native_error(&json!({"code":"native_refresh_unavailable","class":"transient"}));
    assert!(matches!(&transient, ProviderError::Upstream { class: crate::canonical::ErrorClass::Transient, status: 503, .. }));
    assert!(matches!(oauth_error(transient), OAuthError::Provider));
    let unsupported = native_error(&json!({"code":"native_refresh_unavailable","class":"auth","status":401}));
    assert!(matches!(oauth_error(unsupported), OAuthError::Unsupported));
    let rejected = native_error(&json!({"code":"auth_required","class":"auth","status":401}));
    assert!(matches!(oauth_error(rejected), OAuthError::Rejected));
}

#[test]
fn native_rejection_records_the_official_error_enum() {
    use crate::canonical::{UpstreamErrorCode, UpstreamEvent, UpstreamStatusSource};
    let error = native_error(&json!({"code":"native_client_failed","class":"invalid","status":400,"nativeError":"invalid_request"}));
    let ProviderError::Upstream { class: crate::canonical::ErrorClass::InvalidRequest, status: 400, diagnostic: Some(diagnostic), .. } = error else { panic!("{error:?}") };
    assert_eq!((diagnostic.event, diagnostic.code), (Some(UpstreamEvent::Error), Some(UpstreamErrorCode::InvalidRequest)));
    assert_eq!((diagnostic.status_source, diagnostic.reported_status), (UpstreamStatusSource::InBand, Some(400)));
    // The caller sees what the official client rejected.
    let gateway = crate::canonical::GatewayError::Upstream { class: crate::canonical::ErrorClass::InvalidRequest, status: 400, retry_after_ms: None, diagnostic: Some(diagnostic) };
    let (_, body) = crate::protocol::encode_error(crate::canonical::WireProtocol::AnthropicMessages, &gateway);
    assert!(String::from_utf8(body.to_vec()).unwrap().contains("event=error; code: invalid_request"));
    let ProviderError::Upstream { diagnostic: Some(unknown), .. } = native_error(&json!({"code":"native_client_failed","class":"transient","nativeError":"overloaded"})) else { panic!("diagnostic lost") };
    assert_eq!(unknown.code, Some(UpstreamErrorCode::Unrecognized));
}

/// #148: the worker rewrote every specific native code to
/// `native_client_failed`, so the Gateway could not name a refusal and called
/// a broken stream contract a missing model capability. Both JSONL ends are
/// production code; only the provider is synthetic, raising errors shaped
/// exactly as claude.mjs raises them.
#[tokio::test]
async fn native_refusals_and_broken_streams_keep_their_code_across_the_real_worker() {
    let provider = r#"export async function createProvider({emit}) {
      return {
        async importCredentials() {},
        async infer({id,body}) {
          const fail = kind => Object.assign(new Error('synthetic-secret-do-not-expose'), {code: body.code, class: kind});
          if (!body.stream) throw fail('unsupported');
          await emit({type:'input_status',id,status:'dispatched'});
          await emit({type:'sse',id,data:'event: ping\ndata: {"type":"ping"}\n\n'});
          throw fail(body.kind);
        }
      };
    }"#;
    let context = RequestContext { omit_omp_session_metadata: false, session: "refusals".into(), purpose: super::super::RequestPurpose::Auxiliary, omit_omp_cache_key: false };
    let mut reasons = std::collections::BTreeSet::new();
    // (code, after output, class), each shaped exactly as claude.mjs raises it.
    for (code, stream, kind) in [("unsupported_metadata", false, "unsupported"), ("unsupported_system_prompt", false, "unsupported"),
        ("unsupported_beta", false, "unsupported"), ("unsupported_tool_name", false, "unsupported"),
        ("unsupported_request_option", false, "unsupported"), ("synthetic-secret-do-not-expose", false, "unsupported"),
        ("native_duplicate_response", true, "transient"), ("native_tool_identity_missing", true, "transient"),
        ("native_historical_tool_replay", true, "unsupported")]
    {
        let fixture = Fixture::new().await;
        let host = real_worker_host(&fixture, provider);
        let params = json!({"id":"refusal","body":{"code":code,"stream":stream,"kind":kind}});
        let mut output = host.call(&fixture.account, &fixture.account.access, &context, None, "infer", params,
            CancellationToken::new(), Some((Arc::new(AtomicBool::new(false)), AttemptProgress::default()))).await.unwrap();
        fixture.entered.notified().await; fixture.release.notify_one();
        let error = tokio::time::timeout(Duration::from_secs(15), async {
            loop { if let Err(error) = output.recv().await.expect("native call ended without a result") { break error; } }
        }).await.unwrap();
        match (code, error) {
            ("native_duplicate_response" | "native_tool_identity_missing", ProviderError::Upstream { class: class @ crate::canonical::ErrorClass::Transient, status, retry_after_ms, diagnostic }) => {
                assert_eq!(diagnostic.map(|diagnostic| diagnostic.event), Some(Some(crate::canonical::UpstreamEvent::InvalidFrame)), "no cooldown marker");
                // OMP retries a mid-stream overloaded/5xx error; it ends the turn on a 400.
                let gateway = crate::canonical::GatewayError::Upstream { class, status, retry_after_ms, diagnostic };
                let (_, body) = crate::protocol::encode_error(crate::canonical::WireProtocol::AnthropicMessages, &gateway);
                let body = String::from_utf8(body.to_vec()).unwrap();
                assert!(body.contains("overloaded_error") && body.contains("gateway status 503"), "{body}");
            }
            // Codex option refusals can depend on the selected account's model, and a replayed
            // imported tool recurs on the same transcript: both stay named capability failures.
            ("unsupported_request_option" | "native_historical_tool_replay", ProviderError::Unsupported(feature)) => assert_eq!(feature, format!("official client capability ({code})")),
            ("synthetic-secret-do-not-expose", ProviderError::Unsupported(feature)) => assert!(!feature.contains("secret"), "{feature}"),
            (code, ProviderError::NativeRefusal(reason)) => {
                assert!(reason.ends_with(&format!("({code})")), "{reason}");
                assert!(!reason.contains("synthetic-secret"));
                assert!(reasons.insert(reason), "distinct refusals collapse together");
            }
            (code, error) => panic!("{code} became {error:?}"),
        }
    }
}

#[test]
fn native_failure_warnings_are_bounded_per_code_and_hour() {
    let mut warned = HashMap::new();
    let start = std::time::Instant::now();
    assert!(first_this_hour(&mut warned, "native_invalid_stream", start));
    assert!(!first_this_hour(&mut warned, "native_invalid_stream", start + Duration::from_secs(3599)), "repeat within the hour");
    assert!(first_this_hour(&mut warned, "unsupported_metadata", start), "a different cause is named at once");
    assert!(first_this_hour(&mut warned, "native_invalid_stream", start + Duration::from_secs(3600)));
    assert_eq!(warned.len(), 2, "one entry per fixed code");
}
