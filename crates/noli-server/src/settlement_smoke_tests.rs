#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// Real Git, HostRunner, native HTTPS, persistent Core and Runtime. The adapter
// supplies deterministic events; live forge and official OMP qualification are
// separate. Each test re-execs itself with no forge CLI on PATH and disposable
// HOME/database/workspace state.
use super::*;
use noli_adapter_fake::FakeAgent;
use noli_ui_api::ChangeLinkSource;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const ROOT: &str = "NOLI_SETTLEMENT_SMOKE_ROOT";
/// The real Git, resolved by the parent: the child's `PATH` leads with the
/// logging wrapper, and hooks must mutate the repository without being logged.
const GIT: &str = "NOLI_SETTLEMENT_SMOKE_GIT";

pub(crate) struct NativeProvider {
    pub(crate) origin: ui::ForgeOrigin,
    pub(crate) pem: String,
    stop: tokio_util::sync::CancellationToken,
}
impl Drop for NativeProvider { fn drop(&mut self) { self.stop.cancel(); } }
impl NativeProvider {
    pub(crate) fn host(&self) -> String {
        self.origin.web_base.trim_start_matches("https://").split('/').next().unwrap().into()
    }
    pub(crate) async fn start(root: PathBuf, provider: ui::ForgeKind) -> Self {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_rustls::{TlsAcceptor, rustls};
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        // Its own name: Windows takes a leaf whose issuer equals its subject (rcgen's default for both) as self-signed.
        ca_params.distinguished_name.push(rcgen::DnType::CommonName, "Noli test CA");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::CrlSign];
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let pem = ca.pem();
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap()
            .signed_by(&key, &rcgen::Issuer::from_params(&ca_params, &ca_key)).unwrap();
        let config = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("https://{}/forge", listener.local_addr().unwrap());
        let trust = noli_forge::transport::CaTrust::from_pem(pem.as_bytes()).unwrap();
        let origin = ui::ForgeOrigin { id: ui::ForgeOriginId(base.clone()), provider, web_base: base.clone(),
            artifact_registry_base: None,
            rest_base: format!("{base}/api/{}", if provider == ui::ForgeKind::Github { "v3" } else { "v4" }),
            graphql_base: None, ca_policy: Some(trust.policy_ref()), revision: 1 };
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let stop = tokio_util::sync::CancellationToken::new();
        let cancelled = stop.clone();
        tokio::spawn(async move {
            loop {
                let accepted = tokio::select! { _ = cancelled.cancelled() => return, accepted = listener.accept() => accepted };
                let Ok((socket, _)) = accepted else { return; };
                let acceptor = acceptor.clone(); let root = root.clone(); let base = base.clone(); let cancelled = cancelled.clone();
                tokio::spawn(async move {
                    let Ok(mut socket) = acceptor.accept(socket).await else { return; };
                    let mut bytes = Vec::new(); let mut chunk = [0_u8; 4096];
                    loop {
                        let count = socket.read(&mut chunk).await.unwrap_or(0);
                        if count == 0 || bytes.len() > 64 * 1024 { return; }
                        bytes.extend_from_slice(&chunk[..count]);
                        if bytes.windows(4).any(|value| value == b"\r\n\r\n") { break; }
                    }
                    let headers = String::from_utf8_lossy(&bytes);
                    let mut first = headers.lines().next().unwrap_or("").split_ascii_whitespace();
                    let method = first.next().unwrap_or(""); let path = first.next().unwrap_or("");
                    use std::io::Write;
                    writeln!(std::fs::OpenOptions::new().create(true).append(true).open(root.join("provider-calls")).unwrap(), "{method} {path}").unwrap();
                    let authorized = headers.lines().filter_map(|line| line.split_once(':'))
                        .any(|(name, value)| name.eq_ignore_ascii_case("authorization") && value.trim() == "Bearer cutover-test-token");
                    let (status, body, content_type) = if !authorized || root.join("no-forge-account").exists() {
                        (401, b"{}".to_vec(), "application/json")
                    } else { native_fixture_response(&root, &base, provider, method, path, &cancelled).await };
                    let header = format!("HTTP/1.1 {status} Fixture\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Self { origin, pem, stop }
    }
}

async fn native_fixture_response(root: &Path, base: &str, provider: ui::ForgeKind, method: &str, target: &str,
    cancel: &tokio_util::sync::CancellationToken) -> (u16, Vec<u8>, &'static str) {
    use serde_json::json;
    let path = target.split('?').next().unwrap();
    let github = provider == ui::ForgeKind::Github;
    let json = |status, value: serde_json::Value| (status, serde_json::to_vec(&value).unwrap(), "application/json");
    if method != "GET" { return json(405, json!({"message":"This fixture did not authorize a write"})); }
    if path.ends_with("/user") { return json(200, if github { json!({"id":19,"login":"actor"}) } else {json!({"id":19,"username":"actor"})}); }
    if path.ends_with("/personal_access_tokens/self") { return json(200, json!({"id":23,"user_id":19,"active":true,"revoked":false,"scopes":["api"]})); }
    if path.ends_with("/version") || path.ends_with("/metadata") { return json(200, json!({"version":"18.6.0","enterprise":false})); }
    if path.ends_with("/meta") { return json(200, json!({"installed_version":"3.17.0"})); }
    if root.join("work42").is_file()
        && let Some(response) = native_cutover_profile::provider_response(root,base,target)
    { return json(200,response); }
    let repository = if github { "repos/test/repo" } else { "projects/7" };
    if path.ends_with(&format!("/{repository}")) || path.ends_with("/projects/test%2Frepo") || path.ends_with("/repositories/7") {
        let avatar: Option<String> = if root.join("avatar.svg").exists() { Some(format!("{base}/private-avatar")) } else { None };
        return json(200, if github { json!({"id":7,"node_id":"R7","full_name":"test/repo","html_url":format!("{base}/test/repo"),
            "clone_url":format!("{base}/test/repo.git"),"ssh_url":"git@fixture.invalid:test/repo.git","default_branch":"main","fork":false}) }
        else { json!({"id":7,"path_with_namespace":"test/repo","web_url":format!("{base}/test/repo"),"default_branch":"main", "avatar_url":avatar,"only_allow_merge_if_pipeline_succeeds":false,
            "http_url_to_repo":format!("{base}/test/repo.git"),"ssh_url_to_repo":"git@fixture.invalid:test/repo.git"}) });
    }
    if path.ends_with("/avatar") { return match std::fs::read(root.join("avatar.svg")) { Ok(bytes) => (200, bytes, "image/svg+xml"), Err(_) => json(404,json!({})) }; }
    if path.ends_with("/pipelines") || path.ends_with("/statuses") || path.ends_with("/status_checks") || path.contains("/rules/branches/") { return json(200, json!([])); }
    if path.ends_with("/actions/runs") { return json(200,json!({"total_count":0,"workflow_runs":[]})); }
    if path.ends_with("/check-suites") { return json(200,json!({"total_count":0,"check_suites":[]})); }
    if path.ends_with("/protection/required_status_checks") { return json(200,json!({"checks":[]})); }
    if path.ends_with("/check-runs") { return json(200, json!({"total_count":0,"check_runs":[]})); }
    if path.ends_with("/status") { return json(200, json!({"state":"pending","statuses":[]})); }
    let reviews = if github { "/pulls" } else { "/merge_requests" };
    let list = path.ends_with(reviews);
    let detail = path.contains(&format!("{reviews}/"));
    if !list && !detail { return json(404, json!({"message":"Unknown native fixture route"})); }
    if root.join("provider-fail").exists() { return json(403, json!({"message":"Native fixture denied access"})); }
    let phase = if list { "discovery" } else { "detail" };
    let source = if list { "reviews.json" } else { "detail.json" };
    let hook = root.join("discovery-hook");
    if list && hook.exists() {
        let status = tokio::process::Command::new("/bin/sh").arg(&hook).status().await.unwrap();
        assert!(status.success()); std::fs::remove_file(hook).unwrap();
    }
    if list && root.join("validation-hook").exists() { std::fs::write(root.join("validation-armed"), "armed").unwrap(); }
    let mut body: serde_json::Value = std::fs::read(root.join(source)).ok().and_then(|bytes|serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| if list { json!([]) } else { json!({}) });
    let defaults = if github { json!({"id":11,"node_id":"PR11","number":1,"user":null,"body":null,"merged":false,"mergeable":null,
        "draft":false,"head":{"ref":"feature","sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","repo":null},
        "base":{"ref":"main","sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","repo":{"id":7,"node_id":"R7","full_name":"test/repo"}},
        "created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z"}) }
        else { json!({"id":11,"iid":1,"target_project_id":7,"source_project_id":7,"description":null,"author":{"id":19,"username":"actor","name":null},
            "sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","detailed_merge_status":"mergeable","blocking_discussions_resolved":true,
            "should_remove_source_branch":false,"merge_when_pipeline_succeeds":false,"head_pipeline":null,
            "created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z"}) };
    let enrich = |row:&mut serde_json::Value| {
        if let Some(row) = row.as_object_mut() {
            for (key,value) in defaults.as_object().unwrap() { row.entry(key.clone()).or_insert_with(||value.clone()); }
        }
    };
    if let Some(rows) = body.as_array_mut() { for row in rows { enrich(row); } } else { enrich(&mut body); }
    let body = serde_json::to_vec(&body).unwrap();
    let block = root.join(format!("block-{phase}"));
    if block.exists() {
        std::fs::remove_file(block).unwrap();
        std::fs::write(root.join(format!("{phase}-entered")), "entered").unwrap();
        while !root.join(format!("{phase}-release")).exists() {
            tokio::select! { _ = cancel.cancelled() => return json(503,json!({})), _ = tokio::time::sleep(Duration::from_millis(10)) => {} }
        }
    }
    (200, body, "application/json")
}

/// A script the fixture runs: executable by mode on Unix, by extension on
/// Windows.
fn executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

async fn isolated(name: &str) -> Option<tempfile::TempDir> {
    if std::env::var_os(ROOT).is_some() {
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let git = crate::test_support::git_executable();
    executable(&bin.join("git"), &format!(r#"#!/bin/sh
set -eu
root=$NOLI_SETTLEMENT_SMOKE_ROOT
printf '%s\n' "git $*" >> "$root/process-calls"
if [ -f "$root/validation-hook" ] && [ -f "$root/validation-armed" ]; then
  case "$*" in
    *"remote -v"*) /bin/sh "$root/validation-hook"; /bin/rm "$root/validation-hook";;
  esac
fi
exec {} "$@"
"#, crate::test_support::shell_quoted(&git)));
    for tool in ["gh", "glab"] {
        for directory in [&bin, Path::new("/usr/bin"), Path::new("/bin")] {
            assert!(!directory.join(tool).exists(), "qualification requires {tool} absent from the isolated PATH");
        }
    }
    executable(&bin.join("login-shell"), "#!/bin/sh\nexec /bin/sh -c \"$2\"\n");
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
    child.args([name, "--exact", "--include-ignored", "--nocapture", "--test-threads=1"])
        .env_clear()
        .env(ROOT, dir.path())
        .env(GIT, &git)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("SHELL", bin.join("login-shell"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.path().join("gitconfig"))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LANG", "C")
        .kill_on_drop(true);
    let deadline = 240;
    let output = tokio::time::timeout(Duration::from_secs(deadline), child.output())
        .await.expect("isolated runtime smoke exceeded its deadline").unwrap();
    println!("{}", String::from_utf8_lossy(&output.stdout));
    if let Some(evidence) = std::env::var_os("NOLI_CUTOVER_EVIDENCE_DIR") {
        let destination = PathBuf::from(evidence).join(name.replace("::", "-"));
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::write(destination.join("stdout.log"), &output.stdout).unwrap();
        std::fs::write(destination.join("stderr.log"), &output.stderr).unwrap();
        for file in ["provider-calls", "process-calls", "native-work42.json"] {
            if dir.path().join(file).is_file() { std::fs::copy(dir.path().join(file), destination.join(file)).unwrap(); }
        }
    }
    assert!(output.status.success(), "isolated smoke failed: {}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("SMOKE_OK:"), "isolated child must execute its scenario, not match zero tests");
    Some(dir)
}

struct Fixture {
    runtime: Arc<Runtime>,
    root: PathBuf,
    repo: PathBuf,
    project: noli_core::ProjectId,
    provider: NativeProvider,
    account: ui::ForgeAccountId,
    repository_key: String,
}

impl Fixture {
    async fn new(kind: ui::ForgeKind) -> Self {
        let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
        let repo = root.join(format!("repo-{}", uuid::Uuid::new_v4()));
        let provider = NativeProvider::start(root.clone(), kind).await;
        let repository_url = format!("{}/test/repo", provider.origin.web_base);
        std::fs::create_dir(&repo).unwrap();
        let host = Host::local();
        let missing = root.join("missing.git");
        for args in [
            vec!["init", "--initial-branch=main"],
            vec!["-c", "user.name=Smoke", "-c", "user.email=smoke@example.invalid", "commit", "--allow-empty", "-m", "initial"],
            vec!["checkout", "-b", "feature"],
            vec!["remote", "add", "origin", missing.to_str().unwrap()],
            vec!["config", "noli.remote.origin.webUrl", &repository_url],
            vec!["config", "noli.remote.origin.provider", if kind == ui::ForgeKind::Github { "github" } else { "gitlab" }],
            vec!["config", "branch.feature.remote", "origin"],
            vec!["config", "branch.feature.merge", "refs/heads/feature"],
        ] {
            let mut command = noli_host::Exec::new("git", args);
            command.cwd = Some(repo.display().to_string());
            let out = host.exec(command).await.unwrap();
            assert!(out.success(), "Git setup failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        let core = Arc::new(Core::open(&repo.join("state.db")).unwrap());
        let project = noli_core::ProjectId::generate();
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
            project_id: project.clone(), name: "Smoke".into(),
            path: repo.display().to_string(), is_git: true, default_branch: Some("main".into()),
        }], vec![]).unwrap();
        let (mut settings, _) = core.settings().unwrap();
        settings.auto_settle_on_merge = true;
        settings.auto_settle_on_close = true;
        settings.auto_settle_after_days = None;
        settings.refresh_interval_secs = 3600;
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], vec![]).unwrap();
        let runtime = Runtime::with_factory(core, RuntimeConfig {
            identity: ServerIdentity { server_id: "settlement-smoke".into(), server_version: "test".into(), started_ms: 0 },
            data_dir: repo.join("runtime"), host,
            launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: None,
            secrets: Arc::new(crate::secrets::FileStore::new(repo.join("secrets.json"))),
            live: Arc::new(|_, _| {}),
        }, Arc::new(|_| {
            let agent = FakeAgent::new();
            let mut capabilities = FakeAgent::default_capabilities();
            capabilities.set(p::Capability::Resume, p::CapabilityState::Available { detail: "smoke".into() });
            agent.set_capabilities(capabilities);
            Arc::new(agent)
        })).unwrap();
        runtime.register_forge_ca_policy(provider.pem.as_bytes()).unwrap();
        runtime.configure_forge_origin(&provider.origin).unwrap();
        let account = runtime.forge_accounts().connect_token(&provider.origin.id, zeroize::Zeroizing::new("cutover-test-token".into()),
            ui::ForgeCredentialScope::ThisMachine, &tokio_util::sync::CancellationToken::new()).await.unwrap();
        let mut identity = runtime.discover_forge_repository(project.as_str(), repo.to_str().unwrap()).await.unwrap().unwrap();
        let repository = runtime.resolve_forge_identity_for_account(project.as_str(), noli_core::ForgeRemoteDirection::Fetch,
            &mut identity, &account.id, &tokio_util::sync::CancellationToken::new()).await.unwrap();
        runtime.forge_accounts().bind_repository(&repository.repository, &account.id).unwrap();
        runtime.resolve_forge_identity_for_account(project.as_str(), noli_core::ForgeRemoteDirection::Push,
            &mut identity, &account.id, &tokio_util::sync::CancellationToken::new()).await.unwrap();
        Self { runtime, root, repo, project, provider, account: account.id, repository_key: identity.key }
    }

    fn thread(&self, name: &str) -> String {
        self.thread_with_workspace(name, ui::WorkspaceKind::Checkout, "feature")
    }

    fn thread_with_workspace(&self, name: &str, kind: ui::WorkspaceKind, branch: &str) -> String {
        let thread = ThreadId::generate();
        let binding = BindingId::generate();
        let turn = p::TurnId::new(uuid::Uuid::new_v4().to_string());
        self.runtime.core.decide(&thread, &[
            DecidedEvent::ThreadCreated {
                project_id: Some(self.project.clone()), title: name.into(),
                workspace: ui::Workspace { kind, path: self.repo.display().to_string(), branch: Some(branch.into()), base: Some("main".into()) },
                settings: ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None, thinking: None, profile: None },
            },
            DecidedEvent::BindingActivated { binding_id: binding.clone(), session: p::NativeSessionId::new(FakeAgent::SESSION_ID), handle: p::ResumeHandle(serde_json::json!({})), parent: None, branched_from: None },
            DecidedEvent::ThreadReviewContextObserved {
                target_key: self.repository_key(), head_key: self.repository_key(), branch: "feature".into(),
            },
            DecidedEvent::TurnSubmitted { turn_id: turn.clone(), binding_id: binding.clone(), text: "work".into(), images: vec![], delivery: ui::PromptDelivery::Prompt, context_source: None, origin: None },
        ]).unwrap();
        self.runtime.core.record_observed(&thread, &[ObservedEvent {
            binding_id: binding, generation: None,
            event: AgentEvent::TurnEnded { turn: Some(turn), end: p::TurnEnd::Completed, error: None },
        }]).unwrap();
        thread.to_string()
    }

    fn repository_key(&self) -> String { self.repository_key.clone() }
    fn review_url(&self, number: u64) -> String {
        format!("{}/test/repo/{}/{number}", self.provider.origin.web_base,
            if self.provider.origin.provider == ui::ForgeKind::Github { "pull" } else { "-/merge_requests" })
    }
    fn reviews(&self, state: &str, terminal_ms: i64) -> ui::ChangeRequest {
        let time = jiff::Timestamp::from_millisecond(terminal_ms).unwrap().to_string();
        let github = self.provider.origin.provider == ui::ForgeKind::Github;
        let review = if github { serde_json::json!({"id":101,"node_id":"PR101","number":1,"title":"Scripted review","html_url":self.review_url(1),
            "state":if state == "opened" { "open" } else { "closed" },"merged":state == "merged","draft":false,
            "head":{"ref":"feature","sha":"1111111111111111111111111111111111111111","repo":{"id":7,"node_id":"R7","full_name":"test/repo"}},
            "base":{"ref":"main","sha":"2222222222222222222222222222222222222222","repo":{"id":7,"node_id":"R7","full_name":"test/repo"}},
            "merged_at":if state == "merged" {Some(&time)} else {None},"closed_at":if state != "opened" {Some(&time)} else {None},
            "created_at":time,"updated_at":time,"user":{"id":19,"login":"actor"},"body":""}) } else { serde_json::json!({
            "iid": 1, "title": "Scripted review", "web_url": self.review_url(1),
            "state": state, "source_branch": "feature", "target_branch": "main",
            "source_project_id": 7, "target_project_id": 7,
            "merged_at": if state == "merged" { Some(&time) } else { None },
            "closed_at": if state == "closed" { Some(&time) } else { None },
            "draft": false, "id": 101, "description": "", "author": {"id":19,"username":"actor","name":"Actor"},
            "created_at": time, "updated_at": time, "sha": "1111111111111111111111111111111111111111",
            "detailed_merge_status":"mergeable", "blocking_discussions_resolved":true, "merge_when_pipeline_succeeds":false,
        }) };
        std::fs::write(self.root.join("reviews.json"), serde_json::to_vec(&vec![review.clone()]).unwrap()).unwrap();
        std::fs::write(self.root.join("detail.json"), serde_json::to_vec(&review).unwrap()).unwrap();
        ui::ChangeRequest {
            forge: self.provider.origin.provider, host: self.provider.host(), repository: "test/repo".into(), number: 1,
            url: self.review_url(1), title: "Scripted review".into(),
            state: match state { "merged" => ui::ChangeRequestState::Merged, "closed" => ui::ChangeRequestState::Closed, _ => ui::ChangeRequestState::Open },
            draft: false, head_branch: "feature".into(), base_branch: "main".into(), checks: None,
            link: ChangeLinkSource::Branch, merged_ms: (state == "merged").then_some(terminal_ms),
            closed_ms: (state == "closed").then_some(terminal_ms), synced_ms: crate::reactor::now_ms(),
        }
    }

    async fn refresh(&self, thread: &str, force: bool) {
        // Reactor::run schedules refreshes as separate tasks. Keep this fixture's
        // large orchestration poll frame off the native task's default stack too.
        let runtime=self.runtime.clone();let thread=thread.to_owned();
        let mut refresh=tokio::spawn(async move {runtime.reactor.refresh_thread(&runtime,&thread,force).await});
        let result=tokio::time::timeout(Duration::from_secs(75),&mut refresh).await;
        if result.is_err() {refresh.abort();}
        result.expect("reactor refresh exceeded the native quota-window deadline").expect("native refresh task panicked").unwrap();
    }

    fn settled(&self, thread: &str) -> bool {
        self.runtime.summary(thread).unwrap().settlement.settled
    }

    fn event(&self, thread: &str, sup: &Supervisor, event: AgentEvent) {
        self.runtime.consume(thread, sup, event).unwrap();
    }
}

fn work(settled: bool, hidden: u32) -> AgentEvent {
    AgentEvent::Ext { ext: p::ExtEvent::OmpWork { work: Some(p::WorkState {
        settled, streaming: false, admitted_submission: false, queued: hidden, hidden_queued: hidden,
        pending_async_work: !settled && hidden == 0, jobs: vec![], undelivered_results: 0,
    }) } }
}

fn native_state(settled: bool) -> AgentEvent {
    AgentEvent::SessionState { state: p::SessionState {
        status: p::SessionStatus::Idle, model: None, thinking: None, queue: p::QueueState::default(),
        context: None, session_name: None, tokens_per_second: None,
        native_settlement: Some(p::NativeSettlement { settled, queued: u32::from(!settled), pending_async_work: false }),
        todo_phases: vec![], goal: None,
    } }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the isolated fixture wraps Git and the login shell in sh scripts")]
async fn switched_worktree_discovers_already_merged_review_runtime_smoke() {
    let name = "runtime::settlement_smoke_tests::switched_worktree_discovers_already_merged_review_runtime_smoke";
    if isolated(name).await.is_some() { return; }
    let f = Fixture::new(ui::ForgeKind::Gitlab).await;
    // Git is on feature; the Noli-owned branch remains ownership metadata.
    let thread = f.thread_with_workspace("switched worktree", ui::WorkspaceKind::Worktree, "noli/owned");
    f.reviews("merged", crate::reactor::now_ms());
    for _ in 0..4 { f.refresh(&thread, true).await; }
    let calls = std::fs::read_to_string(f.root.join("provider-calls")).unwrap();
    assert!(calls.lines().any(|line| line.contains("/merge_requests?") && line.contains("source_branch=feature") && line.contains("state=all")), "native discovery must query the active Git branch, including terminal reviews: {calls}");
    let summary = f.runtime.summary(&thread).unwrap();
    assert_eq!(summary.workspace.branch.as_deref(), Some("noli/owned"));
    assert_eq!(summary.changes.len(), 1);
    assert_eq!(summary.changes[0].state, ui::ChangeRequestState::Merged);
    assert_eq!(summary.settlement.reason, Some(ui::SettleReason::ChangeMerged));
    assert!(summary.settlement.settled);
    println!("SWITCHED_WORKTREE_SMOKE_OK: first observation of merged review discovers active branch and settles without changing ownership");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the isolated fixture wraps Git and the login shell in sh scripts")]
async fn fetch_failure_does_not_block_fresh_review_settlement_runtime_smoke() {
    let name = "runtime::settlement_smoke_tests::fetch_failure_does_not_block_fresh_review_settlement_runtime_smoke";
    if isolated(name).await.is_some() { return; }
    let f = Fixture::new(ui::ForgeKind::Gitlab).await;
    for (state, reason) in [("merged", ui::SettleReason::ChangeMerged), ("closed", ui::SettleReason::ChangeClosed)] {
        let thread = f.thread(state);
        f.reviews(state, crate::reactor::now_ms());
        f.refresh(&thread, true).await;
        // Initial repository identity changes clear the seeded default;
        // provider default-branch publication deliberately requests a new
        // observation rather than publishing reviews under the old token.
        f.refresh(&thread, false).await;
        let summary = f.runtime.summary(&thread).unwrap();
        assert!(summary.git.as_ref().unwrap().fetch_error.is_some(), "real missing Git remote must remain visible");
        assert_eq!(summary.changes.len(), 1, "Git fetch failure must not suppress exact provider discovery");
        assert!(summary.settlement.settled, "fresh {state} review should settle despite Git transport failure");
        assert_eq!(summary.settlement.reason, Some(reason));
    }
    println!("SETTLEMENT_FETCH_SMOKE_OK: fresh merged and closed provider reviews settle with visible real Git fetch failure");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the isolated fixture wraps Git and the login shell in sh scripts")]
async fn provider_recovery_and_settlement_guards_runtime_smoke() {
    provider_recovery_scenario().await;
}

// Keep synchronous fixture event construction off the polling stack: the original
// combined test poll frame alone consumed0x782e0 bytes in the debug native binary.
fn apply_settlement_guard(f:&Fixture,thread:&str,sup:&Supervisor,guard:&str) {
    match guard {
        "real work" => { f.event(thread,sup,work(false,0)); f.event(thread,sup,AgentEvent::SessionSettlement {settled:true}); }
        "hidden queue" => f.event(thread,sup,work(false,1)),
        "new input" | "old merge" => {
            let turn=p::TurnId::new(uuid::Uuid::new_v4().to_string());
            let binding=f.runtime.core.latest_binding(&ThreadId::new(thread)).unwrap().unwrap();
            let mut events=vec![DecidedEvent::TurnSubmitted {turn_id:turn.clone(),binding_id:binding.id,text:"new work".into(),images:vec![],delivery:ui::PromptDelivery::Prompt,context_source:None,origin:None}];
            if guard=="old merge" {events.push(DecidedEvent::TurnFailed {turn_id:turn,error:"completed fixture".into()});}
            f.runtime.core.decide(&ThreadId::new(thread),&events).unwrap();
        }
        "override" => {f.runtime.core.decide(&ThreadId::new(thread),&[DecidedEvent::ThreadAutoSettleSet {enabled:false}]).unwrap();}
        "kept active" => {f.runtime.core.decide(&ThreadId::new(thread),&[DecidedEvent::ThreadSettled {reason:ui::SettleReason::Manual},DecidedEvent::ThreadUnsettled {by_user:true}]).unwrap();}
        "policy" => {
            let (mut settings,_)=f.runtime.core.settings().unwrap();
            settings.auto_settle_on_merge=false;
            f.runtime.core.apply(None,&CommandId::generate(),vec![DecidedEvent::SettingsChanged {settings}],vec![]).unwrap();
        }
        _=>unreachable!(),
    }
}

async fn provider_recovery_scenario() {
    let name = "runtime::settlement_smoke_tests::provider_recovery_and_settlement_guards_runtime_smoke";
    if isolated(name).await.is_some() { return; }
    let f = Fixture::new(ui::ForgeKind::Gitlab).await;
    let recovery = f.thread("provider recovery");
    let mut stale = f.reviews("merged", crate::reactor::now_ms());
    stale.synced_ms = 1;
    let id = ThreadId::new(&recovery);
    f.runtime.core.decide(&id, &[DecidedEvent::ChangeLinked {
        forge: stale.forge, host: stale.host.clone(), repository: stale.repository.clone(), number: stale.number,
        link: ChangeLinkSource::Manual, url: Some(stale.url.clone()),
    }]).unwrap();
    f.runtime.core.record_change_snapshot(&id, &stale).unwrap();
    std::fs::write(f.root.join("provider-fail"), "fail").unwrap();
    f.refresh(&recovery, true).await;
    assert!(!f.settled(&recovery), "provider errors and stale terminal detail cannot settle");
    assert_eq!(f.runtime.summary(&recovery).unwrap().changes[0].synced_ms, 1, "failure must not relabel stale proof");
    std::fs::remove_file(f.root.join("provider-fail")).unwrap();
    f.refresh(&recovery, false).await;
    assert!(f.settled(&recovery), "next ordinary refresh must recover failed discovery/detail");

    let open = f.thread("open");
    // A fresh terminal manual link must not outweigh an open review
    // discovered for the same exact branch.
    f.reviews("opened", crate::reactor::now_ms());
    f.refresh(&open, true).await;
    assert!(!f.settled(&open));
    assert_eq!(f.runtime.summary(&open).unwrap().changes[0].state, ui::ChangeRequestState::Open);
    let mut merged = f.reviews("merged", crate::reactor::now_ms());
    merged.number = 2;
    merged.url = f.review_url(2);
    f.runtime.core.decide(&ThreadId::new(&open), &[DecidedEvent::ChangeLinked {
        forge: merged.forge, host: merged.host.clone(), repository: merged.repository.clone(), number: merged.number,
        link: ChangeLinkSource::Manual, url: Some(merged.url.clone()),
    }]).unwrap();
    f.runtime.core.record_change_snapshot(&ThreadId::new(&open), &merged).unwrap();
    f.reviews("opened", crate::reactor::now_ms());
    std::fs::write(f.root.join("detail.json"), serde_json::to_vec(&serde_json::json!({
        "iid": 2, "title":"Manual terminal review", "state": "merged", "source_branch": "feature", "target_branch": "main", "source_project_id":7,"target_project_id":7,
        "web_url": merged.url, "merged_at": jiff::Timestamp::from_millisecond(merged.merged_ms.unwrap()).unwrap().to_string(),
    })).unwrap()).unwrap();
    f.refresh(&open, true).await;
    assert!(!f.settled(&open), "fresh merged manual link must not outweigh an open review");

    for guard in ["real work", "hidden queue", "new input", "old merge", "override", "kept active", "policy"] {
        let thread = f.thread(guard);
        let sup = f.runtime.supervisor(&thread);
        let merged_at = crate::reactor::now_ms();
        f.reviews("merged", merged_at);
        if matches!(guard,"new input" | "old merge") {tokio::time::sleep(Duration::from_millis(5)).await;}
        apply_settlement_guard(&f,&thread,&sup,guard);
        f.refresh(&thread, true).await;
        assert!(!f.settled(&thread), "{guard} must prevent automatic settlement");
        assert_eq!(f.runtime.summary(&thread).unwrap().changes.len(), 1, "guards must not disable provider observation");
    }
    // Checkout movement invalidates exact branch associations; a response for
    // feature must not be used after the real repository switches to other.
    let context = f.thread("checkout context");
    let mut command = noli_host::Exec::new("git", ["checkout", "-b", "other"]);
    command.cwd = Some(f.repo.display().to_string());
    assert!(f.runtime.host.exec(command).await.unwrap().success());
    let (mut settings, _) = f.runtime.core.settings().unwrap();
    settings.auto_settle_on_merge = true;
    f.runtime.core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], vec![]).unwrap();
    f.refresh(&context, true).await;
    f.refresh(&context, false).await;
    let summary = f.runtime.summary(&context).unwrap();
    assert_eq!(summary.workspace.branch.as_deref(), Some("other"));
    assert!(summary.changes.is_empty());
    assert!(!summary.settlement.settled);
    println!("SETTLEMENT_GUARDS_SMOKE_OK: provider recovery, stale proof, open, genuine work, hidden queue, new input, old merge, overrides, policy and checkout context");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the isolated fixture wraps Git and the login shell in sh scripts")]
async fn late_native_quiescence_settles_without_periodic_tick_runtime_smoke() {
    let name = "runtime::settlement_smoke_tests::late_native_quiescence_settles_without_periodic_tick_runtime_smoke";
    if isolated(name).await.is_some() { return; }
    for snapshot in ["bridge", "session", "failed bridge"] {
        let f = Fixture::new(ui::ForgeKind::Gitlab).await;
        let thread = f.thread(snapshot);
        let sup = f.runtime.supervisor(&thread);
        sup.agent.execute(Operation::Resume {
            config: p::SessionConfig { working_dir: f.repo.clone(), env: vec![], approval: p::ApprovalPolicy::Never, model: None, thinking: None },
            handle: p::ResumeHandle(serde_json::json!({})),
            history_since: None,
            history_before: Vec::new(),
        }).await.unwrap();
        // The fixture already owns its durable binding; attach the started
        // adapter before exercising normal automatic Stop/drain.
        {
            let mut state = sup.state.lock();
            state.binding = Some(f.runtime.core.latest_binding(&ThreadId::new(&thread)).unwrap().unwrap().id);
            state.generation = 1;
            state.live.process = ui::ProcessState::Live;
        }
        f.runtime.synchronize(&thread, &sup).await.unwrap();
        if snapshot != "session" {
            f.event(&thread, &sup, work(false, 0));
            f.event(&thread, &sup, AgentEvent::SessionSettlement { settled: true });
        } else {
            f.event(&thread, &sup, native_state(false));
        }
        if snapshot == "failed bridge" {
            f.event(&thread, &sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Failed, error: None });
        }
        f.reviews("merged", crate::reactor::now_ms());
        f.refresh(&thread, true).await;
        assert!(!f.settled(&thread));
        // Drain earlier requests synchronously: an in-flight startup/turn
        // refresh must not accidentally make the pre-fix scenario pass.
        let mut requests = f.runtime.reactor.take_test_requests();
        while requests.try_recv().is_ok() {}
        f.event(&thread, &sup, if snapshot != "session" { work(true, 0) } else { native_state(true) });
        let requested = tokio::time::timeout(Duration::from_secs(2), requests.recv())
            .await.expect("late authoritative idle snapshot did not request a refresh").unwrap();
        assert_eq!(requested, thread);
        f.refresh(&requested, false).await;
        assert!(f.settled(&thread), "requested refresh must settle without any periodic tick");
        assert_eq!(f.runtime.live(&thread).process, ui::ProcessState::Exited);
        // Repeated settled snapshots must not create refresh/stop cycles.
        while let Ok(requested) = requests.try_recv() {
            f.refresh(&requested, false).await;
        }
        f.event(&thread, &sup, if snapshot != "session" { work(true, 0) } else { native_state(true) });
        assert!(requests.try_recv().is_err());
        f.runtime.shutdown().await;
    }
    println!("SETTLEMENT_LATE_IDLE_SMOKE_OK: bridge/session quiescence and Failed transition settle without periodic ticks; automatic Stop/drain does not loop");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the isolated fixture wraps Git and the login shell in sh scripts")]
async fn forge_freshness_runtime_smoke() {
    let name = "runtime::settlement_smoke_tests::forge_freshness_runtime_smoke";
    if isolated(name).await.is_some() { return; }
    let f = Fixture::new(ui::ForgeKind::Gitlab).await;
    let thread = f.thread("warm provider cadence");
    std::fs::write(f.root.join("reviews.json"), "[]").unwrap();
    for _ in 0..3 { f.refresh(&thread, true).await; }
    f.reviews("opened", crate::reactor::now_ms());
    f.refresh(&thread, false).await;
    assert!(f.runtime.summary(&thread).unwrap().changes.is_empty(), "warm empty discovery is the negative control");
    f.runtime.reactor.request_fresh(&thread);
    let worker = tokio::spawn(crate::reactor::Reactor::run(Arc::downgrade(&f.runtime)));
    tokio::time::timeout(Duration::from_secs(10), async {
        while f.runtime.summary(&thread).unwrap().changes.is_empty() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.expect("fresh request must discover newly created review under warm empty cadence");
    let sup = f.runtime.supervisor(&thread);
    std::fs::write(f.root.join("block-discovery"), "block").unwrap();
    f.runtime.reactor.request_fresh(&thread);
    tokio::time::timeout(Duration::from_secs(10), async {
        while !f.root.join("discovery-entered").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.expect("provider read must reach controlled in-flight barrier");
    f.reviews("merged", crate::reactor::now_ms());
    f.runtime.core.decide(&ThreadId::new(&thread), &[DecidedEvent::ThreadRenamed { title: "renamed during read".into() }]).unwrap();
    f.event(&thread, &sup, AgentEvent::TurnEnded { turn: None, end: p::TurnEnd::Completed, error: None });
    std::fs::write(f.root.join("discovery-release"), "release").unwrap();
    // A fresh turn-end request made during an old read must survive that read.
    tokio::time::timeout(Duration::from_secs(75), async {
        while !f.settled(&thread) { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.expect("turn completion must bypass the hour-long provider cadence");
    assert_eq!(f.runtime.summary(&thread).unwrap().changes[0].state, ui::ChangeRequestState::Merged);
    worker.abort();
    println!("FORGE_FRESHNESS_SMOKE_OK: native turn completion observes warm-cadence merge without a periodic tick");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the isolated fixture wraps Git and the login shell in sh scripts")]
async fn forge_shared_observation_runtime_smoke() {
    let name = "runtime::settlement_smoke_tests::forge_shared_observation_runtime_smoke";
    if isolated(name).await.is_some() { return; }
    let f = Fixture::new(ui::ForgeKind::Gitlab).await;
    let owner = f.thread("reader");
    let other = f.thread("shared owner");
    let busy = f.thread("busy shared owner");
    f.reviews("opened", crate::reactor::now_ms());
    for thread in [&owner, &other, &busy] { for _ in 0..3 { f.refresh(thread, true).await; } }
    f.event(&busy, &f.runtime.supervisor(&busy), work(false, 1));
    f.reviews("merged", crate::reactor::now_ms());
    crate::sources::link_change(&f.runtime, &owner, &f.review_url(1)).await.unwrap();
    assert_eq!(f.runtime.summary(&other).unwrap().changes[0].state, ui::ChangeRequestState::Open);
    let worker = tokio::spawn(crate::reactor::Reactor::run(Arc::downgrade(&f.runtime)));
    tokio::time::timeout(Duration::from_secs(75), async {
        while !f.settled(&other) || f.runtime.summary(&busy).unwrap().changes[0].state != ui::ChangeRequestState::Merged {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("first terminal manual observation must refresh other linked owners");
    assert!(!f.settled(&busy), "observation propagation must not bypass queued-work guard");
    worker.abort();
    println!("FORGE_SHARED_SMOKE_OK: first merged observation reconciles shared owners while queued work remains active");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the isolated fixture wraps Git and the login shell in sh scripts")]
async fn forge_context_publication_runtime_smoke() {
    let name = "runtime::settlement_smoke_tests::forge_context_publication_runtime_smoke";
    if isolated(name).await.is_some() { return; }
    for (phase, mutation) in [("discovery", "checkout -b other"), ("discovery", "config noli.remote.origin.webUrl https://gitlab.example/other/repo"),
        ("validation", "checkout -b other"), ("validation", "config noli.remote.origin.webUrl https://gitlab.example/other/repo")] {
        let f = Fixture::new(ui::ForgeKind::Gitlab).await;
        let thread = f.thread_with_workspace("external context race", ui::WorkspaceKind::Worktree, "noli/owned");
        std::fs::write(f.root.join("reviews.json"), "[]").unwrap();
        for _ in 0..3 { f.refresh(&thread, true).await; }
        f.reviews("merged", crate::reactor::now_ms());
        let git = crate::test_support::shell_quoted(Path::new(&std::env::var_os(GIT).expect("the parent resolves Git")));
        std::fs::write(f.root.join(format!("{phase}-hook")), format!("set -eu\n{git} -C '{}' {mutation}\n", f.repo.display())).unwrap();
        f.refresh(&thread, true).await;
        let summary = f.runtime.summary(&thread).unwrap();
        assert!(summary.changes.is_empty(), "old-context discovery must not be published after {mutation}");
        assert!(!f.root.join(format!("{phase}-hook")).exists(), "mutation hook must execute");
        assert!(!summary.settlement.settled);
        assert_eq!(summary.workspace.branch.as_deref(), Some("noli/owned"));
        // A following pass observes the new Git context, not the old response.
        std::fs::write(f.root.join("reviews.json"), "[]").unwrap();
        for _ in 0..3 {
            if mutation.starts_with("config ") {
                match f.runtime.reactor.refresh_thread(&f.runtime,&thread,true).await {
                    Ok(())=>{},
                    Err(Failure::Other {class:ui::ErrorClass::Capability,code:"forge_auth",..})=>{},
                    Err(error)=>panic!("Unexpected context refresh failure: {error:?}"),
                }
            } else {f.refresh(&thread,true).await;}
        }
        if mutation.starts_with("config ") {
            assert!(crate::sources::lookup(&f.runtime,&ui::ForgeOriginId("https://gitlab.example".into()),&f.account,"other/repo").await.is_err(),"the new unconnected origin must refuse native lookup");
        }
        assert!(f.runtime.summary(&thread).unwrap().changes.is_empty());
    }
    println!("FORGE_CONTEXT_SMOKE_OK: branch and remote changes during provider discovery reject stale publication");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the isolated fixture wraps Git and the login shell in sh scripts")]
async fn forge_generation_and_settlement_gate_runtime_smoke() {
    let name = "runtime::settlement_smoke_tests::forge_generation_and_settlement_gate_runtime_smoke";
    if isolated(name).await.is_some() { return; }
    let f = Fixture::new(ui::ForgeKind::Gitlab).await;
    let thread = f.thread("configuration flight");
    f.reviews("opened", crate::reactor::now_ms());
    for _ in 0..3 { f.refresh(&thread, true).await; }
    std::fs::write(f.root.join("block-detail"), "block").unwrap();
    let rt = f.runtime.clone();
    let target = thread.clone();
    let url = f.review_url(1);
    let old = tokio::spawn(async move { crate::sources::link_change(&rt, &target, &url).await });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !f.root.join("detail-entered").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    f.runtime.reactor.invalidate();
    f.reviews("merged", crate::reactor::now_ms());
    let new = f.runtime.reactor.read_change(&f.runtime, &thread, &noli_forge::ChangeKey {
        forge: ui::ForgeKind::Gitlab, host: f.provider.host(), repository: "test/repo".into(), number: 1,
    }, Some(&f.review_url(1))).await.unwrap();
    f.runtime.core.record_change_snapshot(&ThreadId::new(&thread), &new).unwrap();
    std::fs::write(f.root.join("detail-release"), "release").unwrap();
    assert!(old.await.unwrap().is_err(), "old configuration-flight manual result must be rejected");
    assert_eq!(f.runtime.summary(&thread).unwrap().changes[0].state, ui::ChangeRequestState::Merged);

    let summary = f.runtime.summary(&thread).unwrap();
    let origins = f.runtime.forge_origins().unwrap();
    let context = noli_forge::review_context(&f.runtime.runner(), f.repo.to_str().unwrap(), "feature", &origins).await.unwrap();
    let config = crate::reactor::config_fingerprint(&f.runtime.runner(), f.repo.to_str().unwrap()).await.unwrap();
    let generation = f.runtime.reactor.observation_generation();
    let sup = f.runtime.supervisor(&thread);
    let guard = sup.action.lock().await;
    let rt = f.runtime.clone();
    let target = thread.clone();
    let settle = tokio::spawn(async move { rt.settle_automatically(&target, ui::SettleReason::ChangeMerged,
        Some((generation, Some((&summary, &context, config))))).await });
    tokio::task::yield_now().await;
    let mut command = noli_host::Exec::new("git", ["checkout", "-b", "other"]);
    command.cwd = Some(f.repo.display().to_string());
    assert!(f.runtime.host.exec(command).await.unwrap().success());
    drop(guard);
    assert!(!settle.await.unwrap().unwrap(), "context token must be checked after action gate acquisition");
    assert!(!f.settled(&thread));
    let generation = f.runtime.reactor.observation_generation();
    let guard = sup.action.lock().await;
    let rt = f.runtime.clone();
    let target = thread.clone();
    let settle = tokio::spawn(async move { rt.settle_automatically(&target, ui::SettleReason::ChangeMerged,
        Some((generation, None))).await });
    tokio::task::yield_now().await;
    f.runtime.reactor.invalidate();
    drop(guard);
    assert!(!settle.await.unwrap().unwrap(), "contextless manual proof must preserve its generation across locks");
    assert!(!f.settled(&thread));
    println!("FORGE_GATE_SMOKE_OK: stale configuration response cannot overwrite fresh state and settlement rechecks context after locks");
}

#[path = "native_cutover_profile.rs"]
mod native_cutover_profile;

#[tokio::test]
#[cfg_attr(windows, ignore = "the isolated fixture wraps Git and the login shell in sh scripts")]
async fn native_provider_lookup_manual_unlink_and_disconnect_runtime_smoke() {
    let name = "runtime::settlement_smoke_tests::native_provider_lookup_manual_unlink_and_disconnect_runtime_smoke";
    if isolated(name).await.is_some() { return; }
    for provider in [ui::ForgeKind::Github, ui::ForgeKind::Gitlab] {
        let f = Fixture::new(provider).await;
        let thread = f.thread("native lookup and manual history");
        f.reviews("opened", crate::reactor::now_ms());
        let info = crate::sources::lookup(&f.runtime,&f.provider.origin.id,&f.account,"test/repo").await.unwrap();
        assert_eq!(info.forge,provider);
        assert_eq!(info.name_with_owner,"test/repo");
        assert_eq!(info.actor.account,f.account);
        let clone_url = info.https_url.as_deref().unwrap();
        assert!(clone_url.starts_with(&f.provider.origin.web_base));
        // Native lookup remains HTTPS. Only Git transport is mapped to this
        // disposable repository, with its explicit forge mapping preserved.
        let gitconfig = f.root.join("gitconfig");
        std::fs::write(&gitconfig, "").unwrap();
        let template = f.root.join(format!("clone-template-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&template).unwrap();
        let template_config = template.join("config");
        let rewrite = format!("url.file://{}.insteadOf", f.repo.display());
        for (file, key, value) in [
            (&gitconfig, rewrite.as_str(), clone_url),
            (&gitconfig, "init.templateDir", template.to_str().unwrap()),
            (&template_config, "noli.remote.origin.webUrl", info.web_url.as_str()),
            (&template_config, "noli.remote.origin.provider", if provider == ui::ForgeKind::Github { "github" } else { "gitlab" }),
        ] {
            let out = f.runtime.host.exec(noli_host::Exec::new("git", ["config", "--file", file.to_str().unwrap(), key, value])).await.unwrap();
            assert!(out.success(), "isolated Git clone mapping failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        let destination = f.root.join(format!("clone-{}", uuid::Uuid::new_v4()));
        let added = crate::sources::add_project(&f.runtime, ui::ProjectSource::Forge {
            repository: info.repository.clone(), account: f.account.clone(),
            protocol: ui::CloneProtocol::Https, destination: destination.display().to_string(),
        }, ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None, thinking: None, profile: None }).await.unwrap();
        // Hang guard only: the clone is a real Git subprocess, which a loaded
        // machine can delay well past ten seconds (#274).
        let cloned = tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                let project = f.runtime.project(&added.project.id).unwrap();
                if project.clone.is_none() { break project; }
                assert!(matches!(project.clone, Some(ui::CloneProgress::Running { .. })), "native clone failed: {:?}", project.clone);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("native clone must finish within the smoke deadline");
        assert!(cloned.is_git);
        assert_eq!(cloned.repository.as_ref().and_then(|identity| identity.repository_ref()).as_ref(), Some(&info.repository));
        assert!(destination.join(".git").is_dir(), "native clone must execute real Git transport");
        let connections = f.runtime.forge_accounts().connections().unwrap();
        assert!(connections.iter().any(|connection|connection.origin.id == f.provider.origin.id && connection.accounts.iter().any(|account|account.id == f.account)));
        let linked = crate::sources::link_change(&f.runtime,&thread,&f.review_url(1)).await.unwrap();
        assert_eq!(linked.changes.len(),1);
        assert_eq!(linked.changes[0].link,ChangeLinkSource::Manual);
        f.runtime.core().apply(Some(&ThreadId::new(&thread)),&CommandId::generate(),vec![DecidedEvent::ChangeUnlinked {
            forge:provider,host:f.provider.host(),repository:"test/repo".into(),number:1,
        }],vec![]).unwrap();
        assert!(f.runtime.summary(&thread).unwrap().changes.is_empty(),"manual unlink removes the association immediately");
        assert!(!f.runtime.core().change_links(&ThreadId::new(&thread)).unwrap().iter().any(|link|link.number==1));
        f.reviews("opened",crate::reactor::now_ms());
        let worker=tokio::spawn(crate::reactor::Reactor::run(Arc::downgrade(&f.runtime)));
        f.runtime.reactor.request_fresh(&thread);
        tokio::time::timeout(Duration::from_secs(75),async {
            while f.runtime.summary(&thread).unwrap().changes.is_empty() {tokio::time::sleep(Duration::from_millis(10)).await;}
        }).await.expect("native branch discovery must consume its context-publication replay");
        worker.abort();
        let discovered=f.runtime.summary(&thread).unwrap();
        assert_eq!(discovered.changes.len(),1,"native branch discovery must create the association");
        let branch=&discovered.changes[0];
        assert_eq!(branch.link,ChangeLinkSource::Branch);
        f.runtime.core().apply(Some(&ThreadId::new(&thread)),&CommandId::generate(),vec![DecidedEvent::ChangeUnlinked {
            forge:branch.forge,host:branch.host.clone(),repository:branch.repository.clone(),number:branch.number,
        }],vec![]).unwrap();
        f.reviews("merged",crate::reactor::now_ms());
        f.refresh(&thread,true).await;
        assert!(f.runtime.summary(&thread).unwrap().changes.is_empty(),"branch dismissal survives native discovery");
        let history = f.runtime.core().change_links(&ThreadId::new(&thread)).unwrap();
        assert!(history.iter().any(|link|link.number == 1 && link.dismissed));
        // Authorization replaced while the addition waits for the project
        // gate: the account stays ready, but this client's authority is gone.
        let waiting_destination = f.root.join(format!("reauthorized-clone-{}", uuid::Uuid::new_v4()));
        let authorized = f.runtime.clones.hooks.authorized.load(std::sync::atomic::Ordering::SeqCst);
        let gate = f.runtime.projects_gate.lock().await;
        let adding = tokio::spawn({
            let runtime = f.runtime.clone();
            let source = ui::ProjectSource::Forge { repository: info.repository.clone(), account: f.account.clone(),
                protocol: ui::CloneProtocol::Https, destination: waiting_destination.display().to_string() };
            async move { crate::sources::add_project(&runtime, source, ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None, thinking: None, profile: None }).await }
        });
        tokio::time::timeout(Duration::from_secs(120), async {
            while f.runtime.clones.hooks.authorized.load(std::sync::atomic::Ordering::SeqCst) == authorized { tokio::time::sleep(Duration::from_millis(5)).await; }
        }).await.expect("authorized before the gate");
        f.runtime.forge_accounts().account_changed(&f.account);
        drop(gate);
        assert!(adding.await.unwrap().is_err(), "a replaced authorization cannot bind after the gate");
        assert!(f.runtime.core().project_by_path(&waiting_destination.display().to_string()).unwrap().is_none());
        let disconnected = f.thread("disconnected cannot settle");
        f.runtime.forge_accounts().logout(&f.account).await.unwrap();
        let denied=f.runtime.reactor.refresh_thread(&f.runtime,&disconnected,true).await.unwrap_err();
        assert!(matches!(denied,Failure::Other {class:ui::ErrorClass::Capability,code:"forge_auth",..}),"disconnected native settlement must refuse its account authority");
        assert!(!f.settled(&disconnected));
        assert!(crate::sources::lookup(&f.runtime,&f.provider.origin.id,&f.account,"test/repo").await.is_err());
        let rejected_destination = f.root.join(format!("disconnected-clone-{}", uuid::Uuid::new_v4()));
        assert!(crate::sources::add_project(&f.runtime, ui::ProjectSource::Forge {
            repository: info.repository.clone(), account: f.account.clone(),
            protocol: ui::CloneProtocol::Https, destination: rejected_destination.display().to_string(),
        }, ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None, thinking: None, profile: None }).await.is_err());
        assert!(!rejected_destination.exists(), "disconnected source cannot start Git clone");
        std::fs::write(&gitconfig, "").unwrap();
        assert_eq!(f.runtime.core().change_links(&ThreadId::new(&thread)).unwrap(),history,"disconnect does not rewrite manual history");
    }
    println!("SMOKE_OK: native GitHub Enterprise/GitLab lookup and Git clone, manual unlink history and disconnected clone/settlement guards");
}
