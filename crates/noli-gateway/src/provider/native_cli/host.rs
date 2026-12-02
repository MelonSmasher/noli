use std::{collections::HashMap, path::{Path, PathBuf}, process::Stdio, sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::Duration};
use async_trait::async_trait;
use http::HeaderMap;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, process::{Child, ChildStdin, ChildStdout, Command}, sync::{mpsc, Semaphore}};
use tokio_util::sync::CancellationToken;
use noli_platform::process::{ProcessGroup, Stop};
use crate::{accounts::AccountRecord, auth::{self, AccessGrant, AuthError, AuthHeader, CredentialVault, OAuthTokenSet, SecretMaterial, native::{NativeCredentialClient, NativeLoginContext, NativeRefreshContext, OAuthError, PublishLogin}, refresh::{CredentialGeneration, CredentialObserver}}, ids::AccountId, provider::{AccountCtx, ProviderError, ProviderFamily, ProxySpec}};
use super::RequestContext;
#[path = "scratch.rs"]
mod scratch;

const MAX_LINE: usize = 64 * 1024 * 1024;
const MAX_WORKERS: usize = 64;
const QUEUE: usize = 4;
const OUTPUT: usize = 8;
const AUTH_TIMEOUT: Duration = Duration::from_secs(600);
/// Shared interactive sign-in admission bound for the service and process host.
pub const MAX_NATIVE_LOGINS: usize = 8;

type Dispatch = (Arc<std::sync::atomic::AtomicBool>, crate::provider::AttemptProgress);

#[derive(Clone)]
pub struct NativeRuntime {
    pub runtime: PathBuf,
    pub executable: PathBuf,
    pub sdk_module: Option<PathBuf>,
    /// Keeps the selected immutable release alive until all owned processes reap.
    pub retention: Option<Arc<dyn std::any::Any + Send + Sync>>,
}
impl std::fmt::Debug for NativeRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("NativeRuntime")
            .field("runtime", &self.runtime)
            .field("executable", &self.executable)
            .field("sdk_module", &self.sdk_module)
            .finish()
    }
}
#[async_trait]
pub trait NativeRuntimeResolver: Send + Sync {
    async fn resolve(&self, family: ProviderFamily, cancel: &CancellationToken) -> Result<NativeRuntime, ProviderError>;
    async fn verify(&self, family: ProviderFamily, pinned: &NativeRuntime, cancel: &CancellationToken) -> Result<(), ProviderError>;
    /// Whether the official client for `family` may be usable here. Unknown
    /// counts as usable; the first resolve settles it.
    fn available(&self, _family: ProviderFamily) -> bool { true }
}

struct Slot {
    account: AccountId,
    generation: CredentialGeneration,
    secret: auth::SecretRef,
    tx: mpsc::Sender<Call>,
    stop: CancellationToken,
    retire: CancellationToken,
    done: CancellationToken,
    pending: Arc<AtomicUsize>,
    last_used: u64,
}
struct Call {
    method: &'static str,
    params: Value,
    cancel: CancellationToken,
    output: mpsc::Sender<Result<Value, ProviderError>>,
    dispatch: Option<Dispatch>,
    _reservation: Option<Reservation>,
}
struct Reservation(Arc<AtomicUsize>);
impl Drop for Reservation {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::Release); }
}
struct ActorLifetime(CancellationToken);
impl Drop for ActorLifetime {
    fn drop(&mut self) { self.0.cancel(); }
}

/// An actor owns each process and its pipes. The map lock protects admission only;
/// neither account queues nor subprocess/file/vault I/O run under that lock.
pub struct NativeClientHost {
    root: PathBuf,
    resolver: Arc<dyn NativeRuntimeResolver>,
    vault: Arc<dyn CredentialVault>,
    workers: Mutex<HashMap<String, Slot>>,
    login_slots: Arc<Semaphore>,
    refresh_slots: Arc<Semaphore>,
    scratch_ready: Arc<tokio::sync::OnceCell<()>>,
    worker_slots: Arc<Semaphore>,
    admission: std::sync::atomic::AtomicU64,
}
impl NativeClientHost {
    pub fn new(root: PathBuf, resolver: Arc<dyn NativeRuntimeResolver>, vault: Arc<dyn CredentialVault>) -> Self {
        Self { root, resolver, vault, workers: Mutex::new(HashMap::new()), login_slots: Arc::new(Semaphore::new(MAX_NATIVE_LOGINS)),
            refresh_slots: Arc::new(Semaphore::new(8)), scratch_ready: Arc::new(tokio::sync::OnceCell::new()),
            worker_slots: Arc::new(Semaphore::new(MAX_WORKERS)), admission: std::sync::atomic::AtomicU64::new(0) }
    }

    pub fn invalidate(&self, account: &AccountId) {
        self.workers.lock().retain(|_, slot| {
            if &slot.account == account { slot.stop.cancel(); false } else { true }
        });
    }

    fn retire(&self, account: &AccountId) {
        for slot in self.workers.lock().values() {
            if &slot.account == account && Some(slot.generation) != self.vault.cached_generation(&slot.secret) { slot.retire.cancel(); }
        }
    }

    async fn credentials(&self, account: &AccountRecord, access: &AccessGrant) -> Result<OAuthTokenSet, ProviderError> {
        let snapshot = self.vault.read_snapshot(&account.secret).await
            .map_err(|_| ProviderError::Transport("native credential store unavailable".into()))?;
        let Some((SecretMaterial::OAuth(tokens), generation)) = snapshot else {
            self.invalidate(&account.id);
            return Err(AuthError::MissingCredential(account.id.clone()).into());
        };
        if generation.is_none() {
            self.invalidate(&account.id);
            return Err(ProviderError::Unsupported("versioned native credential vault".into()));
        }
        let same_token = matches!(&access.header, AuthHeader::Bearer(token) if token.as_str() == tokens.access.as_str());
        if !same_token || generation != Some(access.generation) {
            return Err(AuthError::AwaitingRefresh(account.id.clone()).into());
        }
        Ok(tokens)
    }

    pub(crate) async fn call(&self, account: &AccountCtx, access: &AccessGrant, context: &RequestContext,
        proxy: Option<&ProxySpec>, method: &'static str, params: Value, cancel: CancellationToken, dispatch: Option<Dispatch>,
    ) -> Result<mpsc::Receiver<Result<Value, ProviderError>>, ProviderError> {
        if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
        if context.session.is_empty() || context.session.len() > 512 { return Err(ProviderError::Unsupported("authenticated native session".into())); }
        let tokens = self.credentials(&account.record, access).await?;
        let env = native_env(proxy)?;
        let one_shot = method == "infer" && matches!(context.purpose, super::RequestPurpose::Auxiliary | super::RequestPurpose::Compaction);
        let key = fingerprint(&json!([account.record.family, account.record.id, access.generation, context.session, context.purpose, env,
            one_shot.then(uuid::Uuid::new_v4)]));
        let (output, receive) = mpsc::channel(OUTPUT);
        let mut call = Call { method, params, cancel, output, dispatch, _reservation: None };
        let mut launch = None;
        {
            let mut workers = self.workers.lock();
            if self.vault.cached_generation(&account.record.secret).is_some_and(|generation| generation != access.generation) {
                return Err(AuthError::AwaitingRefresh(account.record.id.clone()).into());
            }
            workers.retain(|_, slot| !slot.done.is_cancelled());
            for slot in workers.values() {
                if slot.account == account.record.id && slot.generation != access.generation { slot.retire.cancel(); }
            }
            if !workers.contains_key(&key) {
                if workers.len() >= MAX_WORKERS {
                    let idle = workers.iter().filter(|(_, slot)| slot.pending.load(Ordering::Acquire) == 0)
                        .min_by_key(|(_, slot)| slot.last_used).map(|(key, _)| key.clone()).ok_or_else(capacity)?;
                    if let Some(slot) = workers.remove(&idle) { slot.stop.cancel(); }
                }
                let (tx, rx) = mpsc::channel(QUEUE);
                let stop = CancellationToken::new();
                let retire = CancellationToken::new();
                let done = CancellationToken::new();
                workers.insert(key.clone(), Slot { account: account.record.id.clone(), secret: account.record.secret.clone(), generation: access.generation, tx, stop: stop.clone(), retire: retire.clone(), done: done.clone(),
                    pending: Arc::new(AtomicUsize::new(0)), last_used: 0 });
                launch = Some((rx, stop, retire, done));
            }
            let slot = workers.get_mut(&key).ok_or_else(capacity)?;
            slot.last_used = self.admission.fetch_add(1, Ordering::Relaxed);
            slot.pending.fetch_add(1, Ordering::Relaxed);
            call._reservation = Some(Reservation(slot.pending.clone()));
            slot.tx.try_send(call).map_err(|_| capacity())?;
        }
        if let Some((rx, stop, retire, done)) = launch {
            let root = self.root.clone();
            let resolver = self.resolver.clone();
            let family = account.record.family;
            let vault = self.vault.clone();
            let record = account.record.clone();
            let access = access.clone();
            let worker_slots = self.worker_slots.clone();
            let scratch_ready = self.scratch_ready.clone();
            tokio::spawn(async move {
                run_actor(root, resolver, family, env, tokens, rx, stop, retire, vault, record, access, worker_slots, one_shot, scratch_ready, done).await;
            });
        }
        Ok(receive)
    }

    pub(crate) async fn discover(&self, account: &AccountCtx, cancel: &CancellationToken) -> Result<Value, ProviderError> {
        let context = RequestContext { omit_omp_session_metadata: false, session: "native-model-discovery".into(), purpose: super::RequestPurpose::Auxiliary, omit_omp_cache_key: false };
        let mut output = self.call(account, &account.access, &context, account.proxy.as_ref(), "discover", json!({}), cancel.clone(), None).await?;
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                event = output.recv() => match event {
                    Some(Ok(mut value)) if value.get("result").is_some() => return Ok(value["result"].take()),
                    Some(Ok(_)) => {},
                    Some(Err(error)) => return Err(error),
                    None => return Err(unavailable()),
                }
            }
        }
    }

    /// Passive official-client quota discovery; never inference or a fake zero.
    pub async fn quota(&self, account: &AccountCtx, cancel: &CancellationToken) -> Result<Value, ProviderError> {
        reject_headers(&account.headers)?;
        let mut discovery = self.discover(account, cancel).await?;
        match discovery.get_mut("quota").filter(|quota| !quota.is_null()) {
            Some(quota) => Ok(quota.take()),
            None => Err(ProviderError::Unsupported("official client quota discovery".into())),
        }
    }
    /// Whether this machine may have the official client for `family`.
    pub fn available(&self, family: ProviderFamily) -> bool { self.resolver.available(family) }

    async fn auth_worker(&self, family: ProviderFamily, proxy: Option<&ProxySpec>, cancel: &CancellationToken) -> Result<Worker, ProviderError> {
        ensure_scratch(&self.root, &self.scratch_ready).await?;
        let runtime = self.resolver.resolve(family, cancel).await?;
        Worker::start(self.root.clone(), runtime, family, native_env(proxy)?, cancel).await
    }
}
impl Drop for NativeClientHost {
    fn drop(&mut self) { for slot in self.workers.get_mut().values() { slot.stop.cancel(); } }
}
impl CredentialObserver for NativeClientHost {
    fn replaced(&self, account: &AccountId, _: Option<&SecretMaterial>) { self.retire(account); }
    fn removed(&self, account: &AccountId) { self.invalidate(account); }
}

#[async_trait]
impl NativeCredentialClient for NativeClientHost {
    async fn login(&self, family: ProviderFamily, _account: &AccountId, context: NativeLoginContext, progress: PublishLogin, cancel: &CancellationToken) -> Result<OAuthTokenSet, OAuthError> {
        let _permit = self.login_slots.clone().try_acquire_owned().map_err(|_| OAuthError::Provider)?;
        let work = async {
            let mut worker = self.auth_worker(family, context.proxy.as_ref(), cancel).await?;
            self.resolver.verify(family, &worker.runtime, cancel).await?;
            worker.login_input = Some(context.input);
            let login = worker.invoke("login", json!({}), cancel, None, Some(&progress)).await?;
            let export = worker.invoke("credentials", json!({}), cancel, None, None).await?;
            parse_export(family, export, login.get("account").cloned()).await
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(OAuthError::Cancelled),
            result = tokio::time::timeout(AUTH_TIMEOUT, work) => result.map_err(|_| OAuthError::TimedOut)?.map_err(oauth_error),
        }
    }
    async fn refresh(&self, account: &AccountRecord, tokens: &OAuthTokenSet, force: bool, context: NativeRefreshContext, cancel: &CancellationToken) -> Result<OAuthTokenSet, OAuthError> {
        let _permit = self.refresh_slots.clone().try_acquire_owned().map_err(|_| OAuthError::Provider)?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let setup = async {
            let mut worker = self.auth_worker(account.family, context.proxy.as_ref(), cancel).await?;
            worker.authority = Some(context.valid);
            let mut export = auth::native::export(account.family, tokens).map_err(|_| unavailable())?;
            export["allowRefresh"] = json!(true);
            worker.invoke("importCredentials", export, cancel, None, None).await?;
            self.resolver.verify(account.family, &worker.runtime, cancel).await?;
            Ok::<_, ProviderError>(worker)
        };
        let mut worker = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(OAuthError::Cancelled),
            result = tokio::time::timeout_at(deadline, setup) => result.map_err(|_| OAuthError::TimedOut)?.map_err(oauth_error)?,
        };
        worker.refresh_deadline = Some(deadline);
        // Once refresh may have reached the native client, cancellation and
        // deadline handling belong to invoke's bounded abort/export recovery.
        let outcome = worker.invoke("refresh", json!({"force": force}), cancel, None, None).await;
        if let Some(export) = worker.refresh_export.take() {
            match parse_export(account.family, export, None).await {
                Ok(fresh) if outcome.is_ok() || credential_material_changed(tokens, &fresh) => return Ok(fresh),
                Ok(_) => {},
                Err(error) if outcome.is_ok() => return Err(oauth_error(error)),
                Err(_) => {},
            }
        }
        match outcome { Err(error) => Err(oauth_error(error)), Ok(_) => Err(OAuthError::Provider) }
    }
}

async fn run_actor(root: PathBuf, resolver: Arc<dyn NativeRuntimeResolver>, family: ProviderFamily,
    env: Value, tokens: OAuthTokenSet, mut rx: mpsc::Receiver<Call>, stop: CancellationToken,
    retire: CancellationToken, vault: Arc<dyn CredentialVault>, record: AccountRecord, access: AccessGrant,
    worker_slots: Arc<Semaphore>, one_shot: bool, scratch_ready: Arc<tokio::sync::OnceCell<()>>, done: CancellationToken,
) {
    let _lifetime = ActorLifetime(done);
    let Some(first) = rx.recv().await else { return; };
    let init = async {
        let permit = worker_slots.acquire_owned().await.map_err(|_| unavailable())?;
        ensure_scratch(&root, &scratch_ready).await?;
        let runtime = resolver.resolve(family, &first.cancel).await?;
        let mut worker = Worker::start(root, runtime, family, env, &first.cancel).await?;
        worker._permit = Some(permit);
        let mut export = auth::native::export(family, &tokens).map_err(|_| unavailable())?;
        match family {
            ProviderFamily::Anthropic => { if let Some(data) = export.pointer_mut("/data/claudeAiOauth").and_then(Value::as_object_mut) { data.remove("refreshToken"); } },
            ProviderFamily::OpenAi => { if let Some(data) = export.pointer_mut("/data/tokens").and_then(Value::as_object_mut) { data.remove("refresh_token"); } },
            _ => return Err(ProviderError::Unsupported("native credential family".into())),
        }
        export["allowRefresh"] = json!(false);
        worker.invoke("importCredentials", export, &first.cancel, None, None).await?;
        Ok::<_, ProviderError>(worker)
    };
    let worker = tokio::select! {
        biased;
        _ = stop.cancelled() => Err(ProviderError::Cancelled),
        _ = retire.cancelled() => Err(AuthError::AwaitingRefresh(record.id.clone()).into()),
        _ = first.cancel.cancelled() => Err(ProviderError::Cancelled),
        _ = first.output.closed() => Err(ProviderError::Cancelled),
        result = init => result,
    };
    let mut worker = match worker {
        Ok(worker) => worker,
        Err(error) => {
            reject_queued(&mut rx, queued_failure(&error, &record.id, &stop, &retire));
            let _ = first.output.try_send(Err(error));
            return;
        }
    };
    worker.inference_credentials = Some(InferenceCredentials { vault: vault.clone(), secret: record.secret.clone(), access: access.clone(), account: record.id.clone(), retire: retire.clone() });
    drop(tokens);
    let mut next = Some(first);
    loop {
        if retire.is_cancelled() {
            if let Some(call) = next.take() { let _ = call.output.try_send(Err(AuthError::AwaitingRefresh(record.id.clone()).into())); }
            reject_queued(&mut rx, AuthError::AwaitingRefresh(record.id.clone()).into());
            break;
        }
        let call = match next.take() {
            Some(call) => call,
            None => tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                _ = retire.cancelled() => { reject_queued(&mut rx, AuthError::AwaitingRefresh(record.id.clone()).into()); break; },
                call = rx.recv() => match call { Some(call) => call, None => break },
            },
        };
        if call.cancel.is_cancelled() || call.output.is_closed() { continue; }
        let result = {
            let invoke = async {
                let snapshot = vault.read_snapshot(&record.secret).await.map_err(|_| unavailable())?;
                if retire.is_cancelled() || !matches!(&snapshot,
                    Some((SecretMaterial::OAuth(current), generation))
                    if matches!(&access.header, AuthHeader::Bearer(token) if token.as_str() == current.access.as_str())
                        && *generation == Some(access.generation)) {
                    return Err(AuthError::AwaitingRefresh(record.id.clone()).into());
                }
                resolver.verify(family, &worker.runtime, &call.cancel).await?;
                worker.dispatch = call.dispatch;
                worker.invoke(call.method, call.params, &call.cancel, Some(&call.output), None).await
            };
            tokio::pin!(invoke);
            let mut rejected_queue = false;
            // Close old admissions immediately, but retain both the in-flight
            // future and its hard-stop ownership while accepted output drains.
            loop {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => break Err(ProviderError::Cancelled),
                    _ = call.cancel.cancelled() => break Err(ProviderError::Cancelled),
                    _ = call.output.closed() => break Err(ProviderError::Cancelled),
                    _ = retire.cancelled(), if !rejected_queue => {
                        reject_queued(&mut rx, AuthError::AwaitingRefresh(record.id.clone()).into());
                        rejected_queue = true;
                    }
                    result = &mut invoke => break result,
                }
            }
        };
        match result {
            Ok(result) => {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => break,
                    _ = call.cancel.cancelled() => break,
                    sent = call.output.send(Ok(json!({"result":result}))) => if sent.is_err() { break; },
                }
                if one_shot { break; }
            }
            Err(error) => {
                drop(worker);
                reject_queued(&mut rx, queued_failure(&error, &record.id, &stop, &retire));
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => {},
                    _ = call.cancel.cancelled() => {},
                    _ = call.output.send(Err(error)) => {},
                }
                return;
            }
        }
    }
}

// Queued input has never reached the provider. An unrelated worker failure is
// local unavailability, not evidence against its credential or request body.
fn queued_failure(error: &ProviderError, account: &AccountId, stop: &CancellationToken, retire: &CancellationToken) -> ProviderError {
    if stop.is_cancelled() { ProviderError::Cancelled }
    else if retire.is_cancelled() || matches!(error, ProviderError::Auth(AuthError::AwaitingRefresh(_))) {
        AuthError::AwaitingRefresh(account.clone()).into()
    } else { unavailable() }
}

fn reject_queued(rx: &mut mpsc::Receiver<Call>, error: ProviderError) {
    rx.close();
    while let Ok(call) = rx.try_recv() {
        let _ = call.output.try_send(Err(error.clone()));
    }
}

struct InferenceCredentials {
    vault: Arc<dyn CredentialVault>,
    secret: auth::SecretRef,
    access: AccessGrant,
    account: AccountId,
    retire: CancellationToken,
}

struct Worker {
    child: Option<Child>,
    group: ProcessGroup,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    runtime: NativeRuntime,
    scratch: Option<scratch::Scratch>,
    login_input: Option<mpsc::Receiver<zeroize::Zeroizing<String>>>,
    refresh_export: Option<Value>,
    refresh_deadline: Option<tokio::time::Instant>,
    sequence: u64,
    dispatch: Option<Dispatch>,
    authority: Option<auth::RejectionCheck>,
    inference_credentials: Option<InferenceCredentials>,
    _permit: Option<tokio::sync::OwnedSemaphorePermit>,
}
impl Worker {
    async fn start(root: PathBuf, runtime: NativeRuntime, family: ProviderFamily, extra_env: Value, cancel: &CancellationToken) -> Result<Self, ProviderError> {
        if !root.is_absolute() || !runtime.runtime.is_absolute() || !runtime.executable.is_absolute()
            || runtime.sdk_module.as_ref().is_some_and(|path| !path.is_absolute()) {
            return Err(ProviderError::Unsupported("absolute installed native runtime paths".into()));
        }
        let family_name = match family { ProviderFamily::Anthropic => "claude", ProviderFamily::OpenAi => "codex", _ => return Err(ProviderError::Unsupported("native provider family".into())) };
        let directory = root.join(uuid::Uuid::new_v4().to_string());
        let prepared = directory.clone();
        let scratch = tokio::task::spawn_blocking(move || scratch::Scratch::prepare(&root, prepared)).await.map_err(|_| unavailable())?.map_err(|_| unavailable())?;
        let home = directory.join("home");
        let cwd = directory.join("cwd");
        let mut env = json!({"HOME":home,"USERPROFILE":home,"XDG_CONFIG_HOME":home.join(".config"),"XDG_DATA_HOME":home.join(".local/share"),"XDG_CACHE_HOME":home.join(".cache"),"TMPDIR":directory.join("tmp"),"PATH":std::env::join_paths([runtime.executable.parent().unwrap_or(Path::new("/")), runtime.runtime.parent().unwrap_or(Path::new("/")), Path::new("/usr/bin"),Path::new("/bin")]).map_err(|_| unavailable())?.to_string_lossy()});
        if let (Some(target), Some(extra)) = (env.as_object_mut(), extra_env.as_object()) { target.extend(extra.clone()); }
        let mut command = Command::new(&runtime.runtime);
        command.arg(directory.join("worker.mjs")).current_dir(&cwd).env_clear().env("BUN_BE_BUN", "1")
            .envs(env.as_object().ok_or_else(unavailable)?.iter().filter_map(|(key,value)| value.as_str().map(|value| (key,value))))
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        let owned_runtime = runtime.clone();
        let mut worker = tokio::task::spawn_blocking(move || {
            let (mut child, group) = ProcessGroup::spawn(&mut command).map_err(|_| unavailable())?;
            let registration = scratch.record(child.id());
            let stdin = child.stdin.take().ok_or_else(unavailable)?;
            let stdout = BufReader::new(child.stdout.take().ok_or_else(unavailable)?);
            let worker = Self { child: Some(child), group, stdin, stdout, runtime: owned_runtime, scratch: Some(scratch),
                login_input: None, refresh_export: None, refresh_deadline: None, sequence: 0, dispatch: None, authority: None, inference_credentials: None, _permit: None };
            registration.map_err(|_| unavailable())?;
            // If the awaiting task is cancelled, JoinHandle drops this Worker,
            // not a bare Child: descendants and scratch keep their owner.
            Ok::<_, ProviderError>(worker)
        }).await.map_err(|_| unavailable())??;
        // The private profile may select the user's existing macOS keychain,
        // but the official client never receives the host HOME as its own.
        #[cfg(target_os = "macos")]
        let keychain_home = if family == ProviderFamily::Anthropic {
            Some(std::env::var_os("HOME").map(PathBuf::from).filter(|path| path.is_absolute()).ok_or_else(unavailable)?)
        } else { None };
        #[cfg(not(target_os = "macos"))]
        let keychain_home: Option<PathBuf> = None;
        worker.invoke("initialize", json!({"family":family_name,"module":directory.join(format!("{family_name}.mjs")),"executable":runtime.executable,"sdkModule":runtime.sdk_module,"home":home,"cwd":cwd,"keychainHome":keychain_home,"env":env}), cancel, None, None).await?;
        Ok(worker)
    }

    async fn invoke(&mut self, method: &str, params: Value, cancel: &CancellationToken,
        output: Option<&mpsc::Sender<Result<Value, ProviderError>>>, progress: Option<&PublishLogin>,
    ) -> Result<Value, ProviderError> {
        self.sequence += 1;
        let id = self.sequence.to_string();
        let requires_authority = method == "refresh" || (method == "importCredentials" && params["allowRefresh"] == true);
        let attempt = if method == "infer" { params.get("id").and_then(Value::as_str).map(str::to_owned) } else { None };
        let message = json!({"id":id,"method":method,"params":params});
        let mut bytes = tokio::task::spawn_blocking(move || serde_json::to_vec(&message).map(zeroize::Zeroizing::new)).await.map_err(|_| unavailable())?.map_err(|_| unavailable())?;
        if bytes.len() >= MAX_LINE { return Err(ProviderError::Unsupported("native request size".into())); }
        bytes.push(b'\n');
        if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
        if requires_authority && !self.authority.as_ref().is_some_and(|valid| valid()) { return Err(ProviderError::Cancelled); }
        let mut aborted = None;
        let mut recovery_deadline = None;
        if method == "refresh" {
            match tokio::time::timeout_at(self.refresh_deadline.unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(60)), self.stdin.write_all(&bytes)).await {
                Ok(result) => result.map_err(|_| unavailable())?,
                Err(_) => {
                    aborted = Some(ProviderError::Timeout { phase: crate::canonical::TimeoutPhase::Total });
                    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
                    recovery_deadline = Some(deadline);
                    tokio::time::timeout_at(deadline, send_control(&mut self.stdin, &id, "abort", None)).await.map_err(|_| aborted.clone().unwrap_or_else(unavailable))??;
                }
            }
        } else {
            tokio::select! { biased; _ = cancel.cancelled() => return Err(ProviderError::Cancelled), result = self.stdin.write_all(&bytes) => result.map_err(|_| unavailable())? }
        }
        // Zero the transport copy promptly; credentials are never persisted in a transcript.
        use zeroize::Zeroize;
        bytes.zeroize();
        let mut dispatched = false;
        let mut rejected = false;
        let mut published = false;
        let mut last_url: Option<String> = None;
        let mut last_code = None;
        let mut accepts_input = false;
        loop {
            let mut line = Vec::new();
            loop {
                let deadline = if method == "refresh" { recovery_deadline.or(self.refresh_deadline) } else { None };
                let buffer = tokio::select! {
                    biased;
                    _ = wait_deadline(deadline) => {
                        if let Some(error) = aborted.take() { return Err(error); }
                        aborted = Some(ProviderError::Timeout { phase: crate::canonical::TimeoutPhase::Total });
                        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
                        recovery_deadline = Some(deadline);
                        tokio::time::timeout_at(deadline, send_control(&mut self.stdin, &id, "abort", None)).await.map_err(|_| aborted.clone().unwrap_or_else(unavailable))??;
                        continue;
                    }
                    _ = cancel.cancelled(), if aborted.is_none() => {
                        if method != "refresh" { return Err(ProviderError::Cancelled); }
                        aborted = Some(ProviderError::Cancelled);
                        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
                        recovery_deadline = Some(deadline);
                        tokio::time::timeout_at(deadline, send_control(&mut self.stdin, &id, "abort", None)).await.map_err(|_| ProviderError::Cancelled)??;
                        continue;
                    }
                    input = async { self.login_input.as_mut().unwrap().recv().await }, if method == "login" && accepts_input && self.login_input.is_some() => {
                        match input {
                            Some(code) => {
                                if code.is_empty() || code.len() > 4096 || code.contains(['\r', '\n', '\0']) {
                                    return Err(ProviderError::Unsupported("native login input".into()));
                                }
                                send_control(&mut self.stdin, &id, "loginInput", Some(code.as_str())).await?;
                                accepts_input = false;
                                if let (Some(progress), Some(url)) = (progress, &last_url) {
                                    progress(auth::native::LoginProgress { url: url.clone(), code: last_code.clone(), accepts_input: false });
                                }
                            }
                            None => self.login_input = None,
                        }
                        continue;
                    }
                    buffer = self.stdout.fill_buf() => buffer.map_err(|_| aborted.clone().unwrap_or_else(unavailable))?,
                };
                if buffer.is_empty() { return Err(aborted.unwrap_or_else(unavailable)); }
                let length = buffer.iter().position(|byte| *byte == b'\n').map_or(buffer.len(), |end| end + 1);
                if line.len() + length > MAX_LINE { return Err(capacity()); }
                line.extend_from_slice(&buffer[..length]);
                self.stdout.consume(length);
                if line.last() == Some(&b'\n') { break; }
            }
            let mut value: Value = tokio::task::spawn_blocking(move || serde_json::from_slice(&line)).await.map_err(|_| unavailable())?.map_err(|_| ProviderError::Decode("invalid native control frame".into()))?;
            if value.get("id").and_then(Value::as_str) != Some(&id) { return Err(ProviderError::Decode("native request scope mismatch".into())); }
            if method == "refresh" && let Some(export) = value.get_mut("credentials") {
                self.refresh_export = Some(export.take());
            }
            if let Some(error) = value.get("error") {
                if let Some(attempt) = &attempt { warn_native_failure(error, attempt, published, &self.runtime.executable); }
                let error = native_error(error);
                if !published && dispatched && rejected
                    && let Some((_, progress)) = &self.dispatch
                {
                    match &error {
                        ProviderError::Upstream { class: crate::canonical::ErrorClass::AuthExpired, .. } =>
                            progress.set_native_auth_rejection(crate::provider::NativeAuthRejection::Expired),
                        ProviderError::Upstream { class: crate::canonical::ErrorClass::AuthRevoked, .. } =>
                            progress.set_native_auth_rejection(crate::provider::NativeAuthRejection::Revoked),
                        _ => {},
                    }
                }
                return Err(aborted.unwrap_or(error));
            }
            if let Some(result) = value.get_mut("result") {
                return match aborted { Some(error) => Err(error), None => Ok(result.take()) };
            }
            let event = value.get("event").ok_or_else(unavailable)?;
            match event.get("type").and_then(Value::as_str) {
                Some("input_status") if method == "infer" => {
                    match event.get("status").and_then(Value::as_str) {
                        Some("dispatched") if !dispatched => {
                            // Runtime initialization and the session queue may
                            // wait arbitrarily long. Check the actual credential
                            // stamp, then live routing/fleet authorization after
                            // that I/O, immediately before releasing inference.
                            if let Some(credentials) = &self.inference_credentials {
                                let current = credentials.vault.read_snapshot(&credentials.secret).await.map_err(|_| unavailable())?;
                                let access = &credentials.access;
                                if credentials.retire.is_cancelled() || !matches!(&current, Some((SecretMaterial::OAuth(tokens), generation))
                                    if *generation == Some(access.generation)
                                        && matches!(&access.header, AuthHeader::Bearer(token) if token.as_str() == tokens.access.as_str()))
                                {
                                    return Err(AuthError::AwaitingRefresh(credentials.account.clone()).into());
                                }
                            }
                            if self.dispatch.as_ref().is_some_and(|(_, progress)| !progress.dispatch_allowed()) {
                                return Err(ProviderError::Cancelled);
                            }
                            dispatched = true;
                            if let Some((accepted, progress)) = &self.dispatch {
                                accepted.store(true, Ordering::Release);
                                progress.dispatched();
                            }
                            // The provider awaits this acknowledgement before
                            // sending anything downstream. Local IPC admission
                            // alone is not irreversible provider acceptance.
                            let ack = format!("{{\"id\":\"{id}\",\"method\":\"ackDispatch\"}}\n");
                            tokio::select! { biased; _ = cancel.cancelled() => return Err(ProviderError::Cancelled), result = self.stdin.write_all(ack.as_bytes()) => result.map_err(|_| unavailable())? }
                        }
                        Some("rejected") if dispatched && !published => {
                            rejected = true;
                            if let Some((accepted, _)) = &self.dispatch { accepted.store(false, Ordering::Release); }
                        }
                        _ => return Err(ProviderError::Decode("invalid native acceptance transition".into())),
                    }
                    continue;
                }
                Some("sse" | "complete") => {
                    published = true;
                    if let Some((accepted, _)) = &self.dispatch { accepted.store(true, Ordering::Release); }
                    if !dispatched { return Err(ProviderError::Decode("native output before dispatch acknowledgement".into())); }
                }
                _ => {},
            }
            if let (Some(progress), Some("login")) = (progress, event.get("type").and_then(Value::as_str)) {
                if let Some(url) = event.get("url").and_then(Value::as_str).filter(|url| url.len() <= 4096)
                    .and_then(|url| url::Url::parse(url).ok()).filter(|url| url.scheme() == "https" && url.username().is_empty() && url.password().is_none()) {
                    last_url = Some(url.into());
                }
                if let Some(code) = event.get("code").and_then(Value::as_str).filter(|code| code.len() <= 128 && !code.chars().any(char::is_control)) {
                    last_code = Some(code.to_owned());
                }
                if event.get("acceptsInput").and_then(Value::as_bool) == Some(true) { accepts_input = true; }
                if let Some(url) = &last_url {
                    progress(auth::native::LoginProgress { url: url.clone(), code: last_code.clone(), accepts_input });
                }
            }
            if let Some(output) = output {
                tokio::select! { biased; _ = cancel.cancelled() => return Err(ProviderError::Cancelled), result = output.send(Ok(value)) => result.map_err(|_| ProviderError::Cancelled)? }
            }
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.group.stop(Stop::Kill);
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            let scratch = self.scratch.take();
            let permit = self._permit.take();
            let retention = self.runtime.retention.take();
            tokio::spawn(async move {
                let _permit = permit;
                let _retention = retention;
                let _ = child.wait().await;
                if let Some(scratch) = scratch { scratch.cleanup().await; }
            });
        }
    }
}

async fn ensure_scratch(root: &Path, ready: &tokio::sync::OnceCell<()>) -> Result<(), ProviderError> {
    ready.get_or_try_init(|| async {
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || scratch::reconcile(&root)).await.map_err(|_| unavailable())?.map_err(|_| unavailable())
    }).await?;
    Ok(())
}

async fn parse_export(family: ProviderFamily, export: Value, account: Option<Value>) -> Result<OAuthTokenSet, ProviderError> {
    tokio::task::spawn_blocking(move || auth::native::from_export(family, &export, account.as_ref()))
        .await.map_err(|_| unavailable())?.map_err(|_| unavailable())
}

fn credential_material_changed(old: &OAuthTokenSet, fresh: &OAuthTokenSet) -> bool {
    old.access != fresh.access || old.refresh != fresh.refresh || old.id_token != fresh.id_token
        || old.expires_ms != fresh.expires_ms || old.scopes != fresh.scopes
        || old.extra.get("account_id") != fresh.extra.get("account_id")
        || old.extra.get("native_client_credentials").zip(fresh.extra.get("native_client_credentials"))
            .is_some_and(|(old, fresh)| old != fresh)
}

async fn wait_deadline(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

async fn send_control(stdin: &mut ChildStdin, id: &str, method: &str, code: Option<&str>) -> Result<(), ProviderError> {
    #[derive(serde::Serialize)]
    struct Input<'a> { code: &'a str }
    #[derive(serde::Serialize)]
    struct Control<'a> { id: &'a str, method: &'a str, params: Option<Input<'a>> }
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    serde_json::to_writer(&mut *bytes, &Control { id, method, params: code.map(|code| Input { code }) }).map_err(|_| unavailable())?;
    bytes.push(b'\n');
    stdin.write_all(&bytes).await.map_err(|_| unavailable())
}
fn fingerprint(value: &Value) -> String { format!("{:x}", Sha256::digest(value.to_string().as_bytes())) }
fn native_env(proxy: Option<&ProxySpec>) -> Result<Value, ProviderError> {
    let mut env = json!({});
    if let Some(ProxySpec::Url(url)) = proxy {
        if !matches!(url.scheme(), "http" | "https") { return Err(ProviderError::Unsupported("native SOCKS proxy".into())); }
        env["HTTP_PROXY"] = json!(url.as_str());
        env["HTTPS_PROXY"] = json!(url.as_str());
    }
    Ok(env)
}
pub(crate) fn reject_headers(headers: &HeaderMap) -> Result<(), ProviderError> {
    if headers.is_empty() { Ok(()) } else { Err(ProviderError::Unsupported("custom native client headers".into())) }
}
fn capacity() -> ProviderError { ProviderError::Transport("native client capacity exceeded".into()) }
fn unavailable() -> ProviderError { ProviderError::Transport("official client unavailable".into()) }
/// Refusals a native client derives from the request body alone, with the
/// Gateway's own wording. Every account served through that client refuses
/// the same body identically.
const BODY_REFUSALS: [(&str, &str); 4] = [
    ("unsupported_metadata", "caller request metadata"),
    ("unsupported_system_prompt", "system prompt blocks it cannot preserve"),
    ("unsupported_beta", "beta controls it cannot honor"),
    ("unsupported_tool_name", "tool names outside 1-64 letters, digits, '_' or '-'"),
];
/// The official client emitted frames outside Noli's stream contract.
const BROKEN_STREAM: [&str; 8] = [
    "native_subagent_forbidden", "native_generation_boundary_violation", "native_nonstreaming_fallback",
    "native_unrequested_generation", "native_duplicate_response", "native_invalid_stream",
    "native_tool_forbidden", "native_tool_identity_missing",
];
/// Resuming the retained transcript replayed an imported tool: the same body
/// replays it again, so this stays a permanent capability failure.
const HISTORICAL_REPLAY: &str = "native_historical_tool_replay";
/// The code never reaches the attempt record, whose closed failure schema is
/// replicated to older peers, so name each cause once, then at most hourly.
fn warn_native_failure(error: &Value, attempt: &str, after_output: bool, client: &Path) {
    static WARNED: std::sync::LazyLock<Mutex<HashMap<&'static str, std::time::Instant>>> = std::sync::LazyLock::new(Mutex::default);
    let Some(code) = error.get("code").and_then(Value::as_str) else { return };
    let Some(code) = BODY_REFUSALS.iter().map(|(code, _)| *code).chain(BROKEN_STREAM).chain([HISTORICAL_REPLAY])
        .find(|known| *known == code) else { return };
    if !first_this_hour(&mut WARNED.lock(), code, std::time::Instant::now()) { return; }
    tracing::warn!(attempt, code, after_output, client = %client.display(), "official client refused the request or broke its stream contract");
}
fn first_this_hour(warned: &mut HashMap<&'static str, std::time::Instant>, code: &'static str, now: std::time::Instant) -> bool {
    if warned.get(code).is_some_and(|at| now.saturating_duration_since(*at) < Duration::from_secs(3600)) { return false; }
    warned.insert(code, now);
    true
}
fn native_error(error: &Value) -> ProviderError {
    let code = error.get("code").and_then(Value::as_str);
    let class = error.get("class").and_then(Value::as_str);
    if class == Some("unsupported") || matches!(code, Some("unsupported" | "native_capability_unavailable"))
        || code == Some("native_refresh_unavailable") && class != Some("transient") {
        if let Some((code, refused)) = BODY_REFUSALS.iter().find(|(known, _)| Some(*known) == code) {
            return ProviderError::NativeRefusal(format!("{refused} ({code})"));
        }
        let feature = match code {
            Some(reason @ ("unsupported_request_option" | "unsupported_tool" | "unsupported_tool_result" | HISTORICAL_REPLAY
                | "native_refresh_unavailable" | "native_capability_unavailable")) => format!("official client capability ({reason})"),
            _ => "official client capability".to_owned(),
        };
        return ProviderError::Unsupported(feature);
    }
    if code == Some("cancelled") { return ProviderError::Cancelled; }
    let class = match (code, class) {
        (Some("context_length_exceeded"), _) => crate::canonical::ErrorClass::ContextTooLong,
        (Some("quota_exceeded" | "quota_exhausted" | "native_quota"), _) => {
            let (scope, resets_ms) = quota_scope(error.get("rateLimit"));
            crate::canonical::ErrorClass::QuotaExhausted { scope, resets_ms }
        }
        (Some("auth_required"), _) => crate::canonical::ErrorClass::AuthRevoked,
        (_, Some("auth")) | (Some("refresh_required"), _) => crate::canonical::ErrorClass::AuthExpired,
        (_, Some("quota")) => crate::canonical::ErrorClass::RateLimited,
        (_, Some("invalid")) => crate::canonical::ErrorClass::InvalidRequest,
        (_, Some("transient")) => crate::canonical::ErrorClass::Transient,
        _ => return unavailable(),
    };
    let default_status = match class {
        crate::canonical::ErrorClass::AuthExpired | crate::canonical::ErrorClass::AuthRevoked => 401,
        crate::canonical::ErrorClass::InvalidRequest | crate::canonical::ErrorClass::ContextTooLong => 400,
        crate::canonical::ErrorClass::Transient => 503,
        _ => 429,
    };
    // Native status is an in-band client report, not an observed HTTP
    // response. Missing native status remains inferred, never reported 401.
    let reported_status = error.get("status").and_then(Value::as_u64).and_then(|status| u16::try_from(status).ok());
    let mut diagnostic = crate::canonical::UpstreamDiagnostic::inferred(crate::canonical::UpstreamPhase::Transport);
    diagnostic.reported_status = reported_status;
    if reported_status.is_some() { diagnostic.status_source = crate::canonical::UpstreamStatusSource::InBand; }
    // A broken stream contract is the official client's frame, not the
    // account's health: the attempt records it without a cooldown.
    if class == crate::canonical::ErrorClass::Transient && code.is_some_and(|code| BROKEN_STREAM.contains(&code)) {
        diagnostic.phase = crate::canonical::UpstreamPhase::SseStream;
        diagnostic.event = Some(crate::canonical::UpstreamEvent::InvalidFrame);
        diagnostic.transport_category = Some(crate::canonical::UpstreamTransportCategory::Protocol);
    }
    // The official client's assistant-error enum names what it reported. The
    // worker forwards only that closed enum; unknown members stay unrecognized.
    if let Some(native) = error.get("nativeError").and_then(Value::as_str) {
        diagnostic.event = Some(crate::canonical::UpstreamEvent::Error);
        diagnostic.code = Some(crate::canonical::UpstreamErrorCode::from_token(native));
    }
    ProviderError::Upstream { class, status: reported_status.unwrap_or(default_status), retry_after_ms: error.get("retryAfterMs").and_then(Value::as_u64), diagnostic: Some(diagnostic) }
}
/// The official client's own rejection record names the spent bucket. A model
/// bucket (Claude's Fable, Opus or Sonnet weekly limit) closes only that
/// model; shared windows keep gating the others through their own readings.
/// An organization pause takes precedence, as it does in the client itself.
fn quota_scope(limit: Option<&Value>) -> (crate::canonical::QuotaScope, Option<i64>) {
    let field = |name: &str| limit.and_then(|limit| limit.get(name));
    let model = field("type").and_then(Value::as_str)
        .is_some_and(|bucket| matches!(bucket, "seven_day_overage_included" | "seven_day_opus" | "seven_day_sonnet"));
    if !model || field("paused").and_then(Value::as_bool) == Some(true) {
        return (crate::canonical::QuotaScope::Credential, None);
    }
    let resets_ms = field("resetsAt").and_then(Value::as_f64).map(|seconds| seconds * 1000.0)
        .filter(|ms| ms.is_finite() && *ms >= 0.0 && *ms < i64::MAX as f64).map(|ms| ms as i64);
    (crate::canonical::QuotaScope::Model, resets_ms)
}
fn oauth_error(error: ProviderError) -> OAuthError {
    match error {
        ProviderError::Unsupported(_) => OAuthError::Unsupported,
        ProviderError::Cancelled => OAuthError::Cancelled,
        ProviderError::Timeout { .. } => OAuthError::TimedOut,
        ProviderError::Upstream { class: crate::canonical::ErrorClass::AuthExpired | crate::canonical::ErrorClass::AuthRevoked, .. } => OAuthError::Rejected,
        _ => OAuthError::Provider,
    }
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
