#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::runtime::{RuntimeConfig, ServerIdentity};
use noli_adapter_fake::FakeAgent;
use noli_core::{BindingId, Core};

fn context(branch: &str) -> noli_forge::ReviewContext {
    let identity =
        noli_forge::identity_from_url("origin", "https://github.com/example/repo", &[]).unwrap();
    noli_forge::ReviewContext {
        head: identity.clone(),
        target: identity,
        branch: branch.into(),
        target_branch: Some("main".into()),
        publish_remote: Some("origin".into()),
        candidates: vec![],
    }
}
fn change(state: ui::ChangeRequestState, synced_ms: i64) -> ui::ChangeRequest {
    ui::ChangeRequest {
        forge: ui::ForgeKind::Github,
        host: "github.com".into(),
        repository: "example/repo".into(),
        number: 1,
        url: "https://github.com/example/repo/pull/1".into(),
        title: "Review".into(),
        state,
        draft: false,
        head_branch: "feature".into(),
        base_branch: "main".into(),
        checks: Some(ui::ChecksState::Passing),
        link: ChangeLinkSource::Branch,
        merged_ms: None,
        closed_ms: None,
        synced_ms,
    }
}
fn receipt(reactor: &Reactor, context: &noli_forge::ReviewContext, age: Duration) {
    reactor.discovered.lock().insert(
        "thread".into(),
        Discovery {
            at: Instant::now() - age,
            context: context_key(context),
            config: 7,
            generation: reactor.generation.load(Ordering::Acquire),
        },
    );
}
#[test]
fn discovery_cadences_follow_open_empty_terminal_and_configured_interval() {
    let reactor = Reactor::new();
    let context = context("feature");
    let interval = Duration::from_secs(120);
    for changes in [vec![], vec![change(ui::ChangeRequestState::Open, 1)]] {
        receipt(&reactor, &context, Duration::from_secs(60));
        assert!(!reactor.should_discover("thread", &context, 7, &changes, interval, false));
        receipt(&reactor, &context, Duration::from_secs(120));
        assert!(reactor.should_discover("thread", &context, 7, &changes, interval, false));
    }
    for state in [
        ui::ChangeRequestState::Closed,
        ui::ChangeRequestState::Merged,
    ] {
        let changes = [change(state, 1)];
        receipt(&reactor, &context, Duration::from_secs(120));
        assert!(!reactor.should_discover("thread", &context, 7, &changes, interval, false));
        assert!(
            reactor.should_discover("thread", &context, 7, &changes, interval, true),
            "candidate/explicit refresh bypasses terminal cadence"
        );
        receipt(&reactor, &context, Schedule::CLOSED);
        assert!(reactor.should_discover("thread", &context, 7, &changes, interval, false));
    }
}
#[test]
fn discovery_receipts_invalidate_on_context_config_and_generation() {
    let reactor = Reactor::new();
    let context = context("feature");
    let interval = Duration::from_secs(60);
    receipt(&reactor, &context, Duration::ZERO);
    assert!(!reactor.should_discover("thread", &context, 7, &[], interval, false));
    assert!(reactor.should_discover("thread", &context, 8, &[], interval, false));
    let mut changed = context.clone();
    changed.branch = "other".into();
    assert!(reactor.should_discover("thread", &changed, 7, &[], interval, false));
    changed = context.clone();
    changed.head.path = "fork/repo".into();
    changed.head.key = "github.com/fork/repo".into();
    assert!(reactor.should_discover("thread", &changed, 7, &[], interval, false));
    changed = context.clone();
    changed.target.web_url = Some("http://github.com/example/repo".into());
    assert!(reactor.should_discover("thread", &changed, 7, &[], interval, false));
    reactor.invalidate();
    assert!(reactor.should_discover("thread", &context, 7, &[], interval, false));
}

struct Fixture {
    runtime: Arc<Runtime>,
    dir: tempfile::TempDir,
}
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(Core::open(&dir.path().join("state.db")).unwrap());
    let runtime = Runtime::with_factory(
        core,
        RuntimeConfig {
            identity: ServerIdentity {
                server_id: "reactor-tests".into(),
                server_version: "test".into(),
                started_ms: 0,
            },
            data_dir: dir.path().join("runtime"),
            host: noli_host::Host::local(),
            launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()),
            omp_path: None,
            secrets: Arc::new(crate::secrets::FileStore::new(
                dir.path().join("secrets.json"),
            )),
            live: Arc::new(|_, _| {}),
        },
        Arc::new(|_| Arc::new(FakeAgent::new())),
    )
    .unwrap();
    Fixture { runtime, dir }
}
fn thread(f: &Fixture, name: &str) -> ThreadId {
    let thread = ThreadId::new(name);
    let binding = BindingId::new(format!("binding-{name}"));
    f.runtime
        .core()
        .decide(
            &thread,
            &[
                DecidedEvent::ThreadCreated {
                    project_id: None,
                    title: name.into(),
                    workspace: ui::Workspace {
                        kind: ui::WorkspaceKind::Temporary,
                        path: f.dir.path().to_string_lossy().into_owned(),
                        branch: None,
                        base: None,
                    },
                    settings: ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None,
                    thinking: None,
                    profile: None, },
                },
                DecidedEvent::BindingActivated {
                    binding_id: binding.clone(),
                    session: noli_protocol::NativeSessionId::new(name),
                    handle: noli_protocol::ResumeHandle(serde_json::json!({})),
                    parent: None,
                    branched_from: None,
                },
                DecidedEvent::TurnSubmitted {
                    turn_id: noli_protocol::TurnId::new(format!("turn-{name}")),
                    binding_id: binding,
                    text: "Work".into(),
                    images: vec![],
                    delivery: ui::PromptDelivery::Prompt,
                    context_source: None,
                    origin: None,
                },
                DecidedEvent::TurnFailed {
                    turn_id: noli_protocol::TurnId::new(format!("turn-{name}")),
                    error: "Isolated completed work".into(),
                },
            ],
        )
        .unwrap();
    thread
}
#[tokio::test]
async fn publication_revalidates_own_context_but_not_unrelated_thread_output() {
    let f = fixture();
    let first = thread(&f, "first");
    let second = thread(&f, "second");
    let observed = f.runtime.summary(first.as_str()).unwrap();
    f.runtime
        .core()
        .decide(
            &second,
            &[DecidedEvent::ThreadRenamed {
                title: "Other changed".into(),
            }],
        )
        .unwrap();
    assert!(
        publication_head(&f.runtime, &observed, None)
            .unwrap()
            .is_some()
    );
    f.runtime
        .core()
        .decide(
            &first,
            &[DecidedEvent::ThreadCheckoutObserved {
                branch: Some("other".into()),
            }],
        )
        .unwrap();
    assert!(
        publication_head(&f.runtime, &observed, None)
            .unwrap()
            .is_none()
    );
}
#[tokio::test]
async fn shared_original_timestamps_cannot_settle_stale_or_future_reviews() {
    for synced_ms in [1, now_ms() + 3_600_000, now_ms()] {
        let f = fixture();
        let first = thread(&f, "first");
        let second = thread(&f, "second");
        let mut review = change(ui::ChangeRequestState::Merged, synced_ms);
        review.merged_ms = Some(now_ms());
        let observations = Observations::default();
        *slot(&observations.changes, (0, "native-actor-context".into(), ChangeKey::of(&review)))
            .lock()
            .await = Some(Ok(review.clone()));
        for id in [&first, &second] {
            f.runtime
                .core()
                .decide(
                    id,
                    &[DecidedEvent::ChangeLinked {
                        forge: review.forge,
                        host: review.host.clone(),
                        repository: review.repository.clone(),
                        number: review.number,
                        link: ChangeLinkSource::Manual,
                        url: Some(review.url.clone()),
                    }],
                )
                .unwrap();
            let shared = slot(&observations.changes, (0, "native-actor-context".into(), ChangeKey::of(&review)));
            let shared = shared.lock().await;
            f.runtime
                .core()
                .record_change_snapshot(id, shared.as_ref().unwrap().as_ref().unwrap())
                .unwrap();
            assert_eq!(
                f.runtime.summary(id.as_str()).unwrap().changes[0].synced_ms,
                synced_ms
            );
            let settled = f
                .runtime
                .settle_automatically(id.as_str(), ui::SettleReason::ChangeMerged, None)
                .await
                .unwrap();
            assert_eq!(settled, synced_ms > 1 && synced_ms <= now_ms());
        }
    }
}


#[tokio::test]
async fn effective_git_config_digest_detects_remote_tracking_and_review_changes() {
    let root = tempfile::tempdir().unwrap();
    let host = noli_host::Host::local();
    let path = root.path().to_str().unwrap();
    let git = |args: Vec<&str>| {
        let mut request = noli_host::Exec::new("git", args);
        request.cwd = Some(path.into());
        request
    };
    assert!(host.exec(git(vec!["init"])).await.unwrap().success());
    let runner = crate::host_runner::HostRunner::new(host.clone());
    let mut old = config_fingerprint(&runner, path).await.unwrap();
    for (key, value) in [
        ("remote.origin.url", "https://github.com/example/repo"),
        ("branch.feature.remote", "origin"),
        ("branch.feature.merge", "refs/heads/main"),
        ("noli.reviewRemote", "origin"),
        (
            "noli.remote.origin.webUrl",
            "https://github.com/example/fork",
        ),
    ] {
        assert!(
            host.exec(git(vec!["config", key, value]))
                .await
                .unwrap()
                .success()
        );
        let current = config_fingerprint(&runner, path).await.unwrap();
        assert_ne!(old, current);
        old = current;
    }
}

#[tokio::test]
async fn effective_git_config_digest_rejects_incomplete_output() {
    struct TruncatedConfig;
    #[async_trait::async_trait]
    impl noli_forge::Runner for TruncatedConfig {
        async fn run(&self, command: noli_forge::Cmd) -> std::result::Result<noli_forge::CmdOutput, noli_forge::RunError> {
            let config = command.args.first().is_some_and(|arg| arg == "config");
            Ok(noli_forge::CmdOutput { code: Some(0), truncated: config,
                stdout: if config { b"file:/checkout/.git/config\0noli.reviewremote\norigin\0".to_vec() } else { Vec::new() },
                ..Default::default() })
        }
    }
    assert!(config_fingerprint(&TruncatedConfig, "/checkout").await.is_err());
}

#[tokio::test(start_paused = true)]
async fn turn_refresh_requests_do_not_postpone_periodic_recovery() {
    let f = fixture();
    let requested = thread(&f, "requested");
    let periodic = thread(&f, "periodic");
    let (mut settings, _) = f.runtime.core().settings().unwrap();
    settings.refresh_interval_secs = 10;
    settings.auto_settle_after_days = None;
    f.runtime
        .core()
        .apply(
            None,
            &CommandId::generate(),
            vec![DecidedEvent::SettingsChanged { settings }],
            vec![],
        )
        .unwrap();
    let task = tokio::spawn(Reactor::run(Arc::downgrade(&f.runtime)));
    for _ in 0..128 {
        tokio::task::yield_now().await;
    }
    assert!(
        f.runtime
            .reactor
            .refreshed
            .lock()
            .contains_key(periodic.as_str())
    );
    f.runtime.reactor.refreshed.lock().clear();
    for _ in 0..9 {
        tokio::time::advance(Duration::from_secs(1)).await;
        f.runtime.reactor.request(requested.as_str());
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }
        assert!(
            !f.runtime
                .reactor
                .refreshed
                .lock()
                .contains_key(periodic.as_str())
        );
    }
    tokio::time::advance(Duration::from_secs(1)).await;
    for _ in 0..128 {
        tokio::task::yield_now().await;
    }
    assert!(
        f.runtime
            .reactor
            .refreshed
            .lock()
            .contains_key(periodic.as_str()),
        "continuous request traffic must not starve periodic recovery"
    );
    task.abort();
}

fn git(dir: &std::path::Path, args: &[&str]) {
    assert!(std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success());
}

fn project(f: &Fixture, path: &std::path::Path) -> String {
    let id = ProjectId::generate();
    f.runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
        project_id: id.clone(), name: "project".into(), path: path.to_str().unwrap().into(),
        is_git: true, default_branch: None,
    }], Vec::new()).unwrap();
    id.to_string()
}

/// A reconcile blocked in Git holds only its own project's slot: another
/// project reconciles meanwhile (PERFORMANCE.md §3, lock freedom).
#[cfg(unix)]
#[tokio::test]
async fn reconcile_does_not_hold_projects_across_a_gated_git_call() {
    use std::os::unix::fs::OpenOptionsExt;
    let f = fixture();
    let root = std::fs::canonicalize(f.dir.path()).unwrap();
    let (blocked, free) = (root.join("blocked"), root.join("free"));
    for dir in [&blocked, &free] {
        std::fs::create_dir(dir).unwrap();
        git(dir, &["init", "-q"]);
    }
    // Every Git command in `blocked` reads its config, whose include is a
    // FIFO: it waits until a writer opens and closes it.
    let fifo = root.join("gate");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    git(&blocked, &["config", "include.path", fifo.to_str().unwrap()]);
    let (blocked, free) = (project(&f, &blocked), project(&f, &free));
    let pending = tokio::spawn({
        let runtime = f.runtime.clone();
        async move { runtime.reconcile_project(&blocked, true).await }
    });
    // A non-blocking writer opens only once Git is reading the FIFO.
    let writer = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match std::fs::OpenOptions::new().write(true).custom_flags(nix::libc::O_NONBLOCK).open(&fifo) {
                Ok(writer) => break writer,
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    }).await.expect("Git is blocked reading the gated config");
    tokio::time::timeout(Duration::from_secs(20), f.runtime.reconcile_project(&free, true))
        .await
        .expect("another project reconciles while one is blocked in Git")
        .unwrap();
    assert!(!pending.is_finished(), "the gated reconcile is still in Git");
    // Later Git commands read an ordinary empty include.
    std::fs::remove_file(&fifo).unwrap();
    std::fs::write(&fifo, "").unwrap();
    drop(writer);
    tokio::time::timeout(Duration::from_secs(20), pending).await.expect("released").unwrap().unwrap();
}

/// Threads sharing a change each observe its transition; only the first
/// observation of a state scans every thread.
#[tokio::test]
async fn repeated_change_state_is_broadcast_once() {
    let f = fixture();
    let mut requests = f.runtime.reactor.take_test_requests();
    let linked = thread(&f, "linked");
    let mut observed = change(ui::ChangeRequestState::Merged, now_ms());
    f.runtime.core().decide(&linked, &[DecidedEvent::ChangeLinked {
        forge: observed.forge, host: observed.host.clone(), repository: observed.repository.clone(),
        number: observed.number, link: ChangeLinkSource::Manual, url: Some(observed.url.clone()),
    }]).unwrap();
    f.runtime.reactor.observed_change(&f.runtime, &observed).unwrap();
    assert_eq!(requests.try_recv().unwrap(), linked.as_str());
    f.runtime.reactor.observed_change(&f.runtime, &observed).unwrap();
    assert!(requests.try_recv().is_err(), "the same state is not broadcast again");
    observed.state = ui::ChangeRequestState::Closed;
    f.runtime.reactor.observed_change(&f.runtime, &observed).unwrap();
    assert_eq!(requests.try_recv().unwrap(), linked.as_str(), "a new state is");
}

/// An archived owner is skipped by a broadcast; unarchiving re-reads it and
/// resets suppression, so a later same-state broadcast reaches it too.
#[tokio::test]
async fn unarchived_owner_is_not_missed_by_broadcast_suppression() {
    let f = fixture();
    let mut requests = f.runtime.reactor.take_test_requests();
    let owner = thread(&f, "owner");
    let observed = change(ui::ChangeRequestState::Merged, now_ms());
    f.runtime.core().decide(&owner, &[DecidedEvent::ChangeLinked {
        forge: observed.forge, host: observed.host.clone(), repository: observed.repository.clone(),
        number: observed.number, link: ChangeLinkSource::Manual, url: Some(observed.url.clone()),
    }, DecidedEvent::ThreadArchived]).unwrap();
    f.runtime.reactor.observed_change(&f.runtime, &observed).unwrap();
    assert!(requests.try_recv().is_err(), "an archived owner is not requested");
    f.runtime.execute(ui::UiCommand::ThreadsUnarchive { thread_id: owner.to_string() }).await.unwrap();
    assert_eq!(requests.try_recv().unwrap(), owner.as_str(), "unarchive re-reads the owner");
    f.runtime.reactor.observed_change(&f.runtime, &observed).unwrap();
    assert_eq!(requests.try_recv().unwrap(), owner.as_str(), "suppression was reset");
}

/// Opens and closes a FIFO writer whenever Git waits to read it, until `done`.
async fn feed(fifo: &std::path::Path, done: impl Fn() -> bool) {
    use std::os::unix::fs::OpenOptionsExt;
    tokio::time::timeout(Duration::from_secs(30), async {
        while !done() {
            if let Ok(writer) = std::fs::OpenOptions::new().write(true).custom_flags(nix::libc::O_NONBLOCK).open(fifo) { drop(writer); }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("fed");
}

/// A repository whose config includes `<name>.extra` (empty) and then a FIFO
/// gate: every Git command in it blocks until the gate is fed.
fn gated_repository(f: &Fixture, name: &str) -> (String, std::path::PathBuf, std::path::PathBuf) {
    let root = std::fs::canonicalize(f.dir.path()).unwrap();
    let repository = root.join(name);
    std::fs::create_dir(&repository).unwrap();
    git(&repository, &["init", "-q"]);
    let extra = root.join(format!("{name}.extra"));
    std::fs::write(&extra, "").unwrap();
    git(&repository, &["config", "--add", "include.path", extra.to_str().unwrap()]);
    let fifo = root.join(format!("{name}.gate"));
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    git(&repository, &["config", "--add", "include.path", fifo.to_str().unwrap()]);
    (project(f, &repository), repository, fifo)
}

async fn in_git(fifo: &std::path::Path) {
    use std::os::unix::fs::OpenOptionsExt;
    tokio::time::timeout(Duration::from_secs(20), async {
        while std::fs::OpenOptions::new().write(true).custom_flags(nix::libc::O_NONBLOCK).open(fifo).is_err() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("in Git");
}

/// A reconcile that needs Git blocks on the unfed gate; one that does not
/// finishes at once.
async fn needs_git(f: &Fixture, id: &str, fifo: &std::path::Path) -> bool {
    let pending = tokio::spawn({
        let (runtime, id) = (f.runtime.clone(), id.to_owned());
        async move { runtime.reconcile_project(&id, false).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let blocked = !pending.is_finished();
    feed(fifo, || pending.is_finished()).await;
    pending.await.unwrap().unwrap();
    blocked
}

/// Callers sharing a failed reconcile all get the leader's error, code included.
#[cfg(unix)]
#[tokio::test]
async fn shared_reconcile_failure_keeps_its_error_code() {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let f = fixture();
    let (id, _, fifo) = gated_repository(&f, "failing");
    let spawn = |force| tokio::spawn({
        let (runtime, id) = (f.runtime.clone(), id.clone());
        async move { runtime.reconcile_project(&id, force).await }
    });
    let first = spawn(true);
    in_git(&fifo).await;
    let second = spawn(false);
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Malformed config makes every Git command fail.
    tokio::time::timeout(Duration::from_secs(30), async {
        while !first.is_finished() {
            if let Ok(mut writer) = std::fs::OpenOptions::new().write(true).custom_flags(nix::libc::O_NONBLOCK).open(&fifo) {
                let _ = writer.write_all(b"[broken\n");
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("failed");
    let leader = first.await.unwrap().unwrap_err().to_ui("");
    let shared = tokio::time::timeout(Duration::from_secs(2), second).await.expect("shared").unwrap().unwrap_err().to_ui("");
    assert_ne!(leader.code, "project.reconcile_failed");
    assert_eq!((shared.class, shared.code, shared.message), (leader.class, leader.code, leader.message));
}

/// Callers for one project share the reconcile in flight: when it ends,
/// a caller that arrived meanwhile has its answer without running Git.
#[cfg(unix)]
#[tokio::test]
async fn same_project_callers_share_the_reconcile_in_flight() {
    let f = fixture();
    let (id, _, fifo) = gated_repository(&f, "shared");
    let first = tokio::spawn({
        let (runtime, id) = (f.runtime.clone(), id.clone());
        async move { runtime.reconcile_project(&id, true).await }
    });
    in_git(&fifo).await;
    let second = tokio::spawn({
        let (runtime, id) = (f.runtime.clone(), id.clone());
        async move { runtime.reconcile_project(&id, false).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    feed(&fifo, || first.is_finished()).await;
    // No one feeds the FIFO now: a second run would block in Git.
    tokio::time::timeout(Duration::from_secs(2), second).await.expect("shared the in-flight result").unwrap().unwrap();
    first.await.unwrap().unwrap();
}

/// An unchanged repository's periodic reconcile runs no Git at all; a
/// changed one does (PERFORMANCE.md §6, idle means idle).
#[cfg(unix)]
#[tokio::test]
async fn unchanged_repository_tick_runs_no_git() {
    let f = fixture();
    let (id, repository, fifo) = gated_repository(&f, "idle");
    let path = repository.to_str().unwrap().to_owned();
    // An include whose target does not exist yet, quoted and commented.
    let mut config = std::fs::read_to_string(repository.join(".git/config")).unwrap();
    config.push_str("[include]\n\tpath = \"missing dir.cfg\" ; created later\n");
    std::fs::write(repository.join(".git/config"), config).unwrap();
    let baseline = tokio::spawn({
        let (runtime, id) = (f.runtime.clone(), id.clone());
        async move { runtime.reconcile_project(&id, false).await }
    });
    feed(&fifo, || baseline.is_finished()).await;
    baseline.await.unwrap().unwrap();
    let age = |f: &Fixture, by: Duration| f.runtime.reactor.projects.lock().get_mut(&path).unwrap().at -= by;
    age(&f, Duration::from_secs(6));
    // Any Git command would block on the unfed FIFO.
    tokio::time::timeout(Duration::from_secs(2), f.runtime.reconcile_project(&id, false))
        .await.expect("an unchanged tick runs no Git").unwrap();
    // A checkout switch moves HEAD: the next tick reads Git again.
    std::fs::write(repository.join(".git/HEAD"), "ref: refs/heads/other\n").unwrap();
    age(&f, Duration::from_secs(6));
    assert!(needs_git(&f, &id, &fifo).await, "a HEAD change is read again");
    // So is a change to an included config, though the including file is unchanged.
    age(&f, Duration::from_secs(6));
    assert!(!needs_git(&f, &id, &fifo).await, "unchanged again");
    std::fs::write(repository.with_extension("extra"), "[noli]\n\tprobe = 1\n").unwrap();
    age(&f, Duration::from_secs(6));
    assert!(needs_git(&f, &id, &fifo).await, "an included config change is read again");
    // Creating the missing include target is read again too.
    age(&f, Duration::from_secs(6));
    assert!(!needs_git(&f, &id, &fifo).await, "unchanged again");
    std::fs::write(repository.join(".git/missing dir.cfg"), "[noli]\n\tlater = 1\n").unwrap();
    age(&f, Duration::from_secs(6));
    assert!(needs_git(&f, &id, &fifo).await, "a created include target is read again");
    // Unchanged files are still fully re-read after the backstop.
    age(&f, FULL_REREAD);
    assert!(needs_git(&f, &id, &fifo).await, "the backstop re-reads an unchanged repository");
}

#[test]
fn git_values_parse_quotes_escapes_and_comments() {
    assert_eq!(git_value(" \"missing dir.cfg\" ; comment"), "missing dir.cfg");
    assert_eq!(git_value(" plain.cfg # comment"), "plain.cfg");
    assert_eq!(git_value(" a b \"#c\"\\\" "), "a b #c\"");
}

/// Literal SSH includes are followed recursively, cycles included, and a
/// change to a nested target changes the stamp.
#[test]
fn nested_ssh_includes_are_stamped() {
    let home = tempfile::tempdir().unwrap();
    let ssh = home.path().join(".ssh");
    std::fs::create_dir(&ssh).unwrap();
    std::fs::write(ssh.join("config"), "Include a.conf\n").unwrap();
    std::fs::write(ssh.join("a.conf"), "Include ~/.ssh/b.conf\n").unwrap();
    std::fs::write(ssh.join("b.conf"), "Include a.conf\nHost example\n").unwrap();
    let env = vec![("HOME".to_owned(), home.path().to_string_lossy().into_owned())];
    let files = dependency_files(&[], &env, &[]);
    assert!(files.contains(&ssh.join("a.conf")) && files.contains(&ssh.join("b.conf")));
    let before = git_stamp(&files, env.clone());
    std::fs::write(ssh.join("b.conf"), "Include a.conf\nHost example\n  Port 2222\n").unwrap();
    assert_ne!(git_stamp(&files, env), before);
}
