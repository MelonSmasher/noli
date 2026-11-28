#![allow(clippy::unwrap_used)]

use parking_lot::Mutex;

use noli_forge::{
    Cmd, CmdOutput, ForgeError, RunError, Runner,
    lookup, parse_change_reference,
};
use noli_ui_api::ForgeKind;

struct ContextRunner {
    calls: Mutex<Vec<Cmd>>,
    respond: Box<dyn Fn(&Cmd) -> CmdOutput + Send + Sync>,
}

impl ContextRunner {
    fn new(respond: impl Fn(&Cmd) -> CmdOutput + Send + Sync + 'static) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            respond: Box::new(respond),
        }
    }

    fn count(&self) -> usize {
        self.calls.lock().len()
    }
}

#[async_trait::async_trait]
impl Runner for ContextRunner {
    async fn run(&self, cmd: Cmd) -> Result<CmdOutput, RunError> {
        let result = if cmd.program == "ssh" {
            output(0, &format!("hostname {}\nport 22\nuser git\n", cmd.args.last().unwrap()), "")
        } else { (self.respond)(&cmd) };
        self.calls.lock().push(cmd);
        Ok(result)
    }
}

fn output(code: i32, stdout: &str, stderr: &str) -> CmdOutput {
    CmdOutput {
        code: Some(code),
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.as_bytes().to_vec(),
        timed_out: false,
        truncated: false,
    }
}


struct NativeLookupFixture {
    origin: noli_ui_api::ForgeOrigin,
    value: serde_json::Value,
    calls: std::sync::atomic::AtomicUsize,
}
impl noli_forge::transport::ForgeRequester for NativeLookupFixture {
    fn origin(&self) -> &noli_ui_api::ForgeOrigin { &self.origin }
    async fn request(&self, request: noli_forge::transport::ApiRequest, _: &tokio_util::sync::CancellationToken) -> Result<noli_forge::transport::ApiResponse, ForgeError> {
        assert!(!request.is_mutation());
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(noli_forge::transport::ApiResponse { status: 200, headers: Default::default(), body: noli_forge::transport::ApiBody::Bytes(serde_json::to_vec(&self.value).unwrap()), validators: Default::default(), truncation: None })
    }
}

#[tokio::test]
async fn native_lookup_keeps_explicit_origin_stable_selector_and_clone_metadata() {
    use noli_forge::origins::{RepositorySelector, default_origin};
    use noli_ui_api::StableRepositoryId;
    let fixture = NativeLookupFixture {
        origin: default_origin(ForgeKind::Gitlab, "http://127.0.0.1:8443/git").unwrap(),
        value: serde_json::json!({"id":42,"path_with_namespace":"group/repo","web_url":"http://127.0.0.1:8443/git/group/repo","http_url_to_repo":"http://127.0.0.1:8443/git/group/repo.git","ssh_url_to_repo":"ssh://git@git.example:2222/group/repo.git","default_branch":"trunk"}),
        calls: Default::default(),
    };
    let cancel = tokio_util::sync::CancellationToken::new();
    let wrong_provider = RepositorySelector::Stable(StableRepositoryId::Github { repository_id: "42".into(), node_id: "node42".into() });
    assert!(lookup(&fixture, &wrong_provider, &cancel).await.is_err());
    assert_eq!(fixture.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    let selected = StableRepositoryId::Gitlab { project_id: "42".into() };
    let result = lookup(&fixture, &RepositorySelector::Stable(selected.clone()), &cancel).await.unwrap();
    assert_eq!(result.resolved.repository.repository.origin, fixture.origin.id);
    assert_eq!(result.resolved.repository.repository.id, selected);
    assert_eq!(result.ssh_url.as_deref(), Some("ssh://git@git.example:2222/group/repo.git"));
    assert_eq!(result.https_url.as_deref(), Some("http://127.0.0.1:8443/git/group/repo.git"));
    assert_eq!(result.resolved.repository.default_branch.as_deref(), Some("trunk"));
    assert!(lookup(&fixture, &RepositorySelector::Path("other/repository".into()), &cancel).await.is_err());
    let mut invalid_clone = fixture;
    invalid_clone.value["http_url_to_repo"] = serde_json::json!("http://secret@127.0.0.1:8443/git/group/repo.git");
    assert!(lookup(&invalid_clone, &RepositorySelector::Stable(selected), &cancel).await.is_err());
}



#[tokio::test]
async fn review_context_tracking_default_does_not_select_wrong_head() {
    let runner = ContextRunner::new(|cmd| {
        if cmd.args.first().is_some_and(|a| a == "remote") {
            return output(0, "origin git@github.com:alice/fork.git (fetch)\norigin git@github.com:alice/fork.git (push)\nupstream git@github.com:org/repo.git (fetch)\nupstream git@github.com:org/repo.git (push)\n", "");
        }
        if cmd.args.first().is_some_and(|arg| arg == "config") && !cmd.args.iter().any(|arg| arg == "--local") {
            output(0, "branch.topic.remote\nupstream\0branch.topic.merge\nrefs/heads/main\0", "")
        } else { output(1, "", "") }
    });
    let context = noli_forge::review_context(&runner, "/checkout", "topic", &[]).await.unwrap();
    assert_eq!(context.head.path, "alice/fork");
    assert_eq!(context.target.path, "org/repo");
    assert_eq!(context.target_branch.as_deref(), Some("main"));
}

#[tokio::test]
async fn mapped_ssh_alias_preserves_web_scheme_authority_and_rejects_credentials() {
    let runner = ContextRunner::new(|_| output(0, "noli.remote.origin.weburl\nhttp://git.example:8443/group/repo\0noli.remote.origin.provider\ngitlab\0", ""));
    let repo = noli_forge::mapped_identity(&runner, "/checkout", "origin", "ssh://git@alias:2222/group/repo", &[]).await.unwrap().unwrap();
    assert_eq!(repo.host, "git.example:8443");
    assert_eq!(repo.key, "git.example:8443/group/repo");
    assert_eq!(repo.web_url.as_deref(), Some("http://git.example:8443/group/repo"));
    assert_eq!(repo.forge, Some(ForgeKind::Gitlab));
    let unsafe_runner = ContextRunner::new(|_| output(0, "noli.remote.origin.weburl\nhttps://user:password@git.example/group/repo\0", ""));
    assert!(noli_forge::mapped_identity(&unsafe_runner, "/checkout", "origin", "git@alias:group/repo", &[]).await.is_err());
}


#[tokio::test]
async fn ambiguous_remotes_require_explicit_target_without_config_mutation() {
    let runner = ContextRunner::new(|cmd| {
        if cmd.args.first().is_some_and(|a| a == "remote") {
            output(0, "origin git@github.com:alice/fork.git (fetch)\norigin git@github.com:alice/fork.git (push)\nteam git@github.com:org/repo.git (fetch)\n", "")
        } else { output(1, "", "") }
    });
    assert!(matches!(noli_forge::review_context(&runner, "/checkout", "topic", &[]).await, Err(ForgeError::Input(_))));
    let context = noli_forge::review_context_for_target(&runner, "/checkout", "topic", &[], Some("team")).await.unwrap();
    assert_eq!(context.target.path, "org/repo");
    assert_eq!(context.head.path, "alice/fork");
}

#[tokio::test]
async fn checked_identity_distinguishes_remote_failure_from_absence() {
    let failed = ContextRunner::new(|_| output(128, "", "not a git repository"));
    assert!(noli_forge::repository_identity_checked(&failed, "/checkout", &[]).await.is_err());
    let empty = ContextRunner::new(|_| output(0, "", ""));
    assert!(noli_forge::repository_identity_checked(&empty, "/checkout", &[]).await.unwrap().is_none());
}


fn mapped_push_runner(push_url: &'static str) -> ContextRunner {
    ContextRunner::new(move |cmd| {
        if cmd.args.first().is_some_and(|arg| arg == "remote") {
            return output(0, &format!("origin ssh://git@alias:2222/org/repo (fetch)\norigin {push_url} (push)\n"), "");
        }
        if cmd.args.iter().any(|arg| arg == "--local") {
            output(0, "noli.remote.origin.weburl\nhttp://git.example:8080/org/repo\0noli.remote.origin.provider\ngitlab\0", "")
        } else { output(1, "", "") }
    })
}

#[tokio::test]
async fn mapped_remote_preserves_distinct_fork_push_repository() {
    let runner = mapped_push_runner("git@git.example:alice/fork.git");
    let context = noli_forge::review_context(&runner, "/checkout", "topic", &[]).await.unwrap();
    assert_eq!(context.target.path, "org/repo");
    assert_eq!(context.head.path, "alice/fork");
    assert_eq!(context.head.host, "git.example:8080");
    assert_eq!(context.head.web_url.as_deref(), Some("http://git.example:8080/alice/fork"));
}

#[tokio::test]
async fn mapped_remote_rejects_mixed_host_or_unidentified_distinct_push() {
    for url in ["git@github.com:alice/fork.git", "/different/local/repository"] {
        let runner = mapped_push_runner(url);
        assert!(matches!(noli_forge::review_context(&runner, "/checkout", "topic", &[]).await, Err(ForgeError::Input(_))));
    }
}

#[tokio::test]
async fn unused_incompatible_backup_push_does_not_poison_selected_origin() {
    for choose_backup in [false, true] {
        let runner = ContextRunner::new(move |cmd| {
            if cmd.args.first().is_some_and(|arg| arg == "remote") {
                return output(0, "origin git@gitlab.com:org/repo.git (fetch)\norigin git@gitlab.com:org/repo.git (push)\nbackup git@gitlab.com:org/repo.git (fetch)\nbackup git@github.com:org/repo.git (push)\n", "");
            }
            if choose_backup && cmd.args.first().is_some_and(|arg| arg == "config") && !cmd.args.iter().any(|arg| arg == "--local") {
                return output(0, "branch.topic.pushremote\nbackup\0", "");
            }
            output(1, "", "")
        });
        let identity = noli_forge::repository_identity_checked(&runner, "/checkout", &[]).await.unwrap().unwrap();
        assert_eq!(identity.remote, "origin");
        let result = noli_forge::review_context(&runner, "/checkout", "topic", &[]).await;
        if choose_backup {
            assert!(matches!(result, Err(ForgeError::Input(_))));
        } else {
            let context = result.unwrap();
            assert_eq!(context.publish_remote.as_deref(), Some("origin"));
            assert_eq!(context.head.host, "gitlab.com");
        }
    }
}

#[tokio::test]
async fn explicit_http_push_preserves_exact_authority_and_scheme() {
    for url in ["http://git.example:8081/alice/fork.git", "https://git.example:8080/alice/fork.git"] {
        let runner = mapped_push_runner(url);
        assert!(noli_forge::repository_identity_checked(&runner, "/checkout", &[]).await.unwrap().is_some());
        assert!(matches!(noli_forge::review_context(&runner, "/checkout", "topic", &[]).await, Err(ForgeError::Input(_))));
    }
    let runner = mapped_push_runner("http://git.example:8080/alice/fork.git");
    let context = noli_forge::review_context(&runner, "/checkout", "topic", &[]).await.unwrap();
    assert_eq!(context.head.path, "alice/fork");
    assert_eq!(context.head.web_url.as_deref(), Some("http://git.example:8080/alice/fork"));
}

#[test]
fn default_http_ports_preserve_public_provider_and_enterprise_identity() {
    for (with_port, canonical, provider) in [
        ("https://github.com:443/org/repo", "https://github.com/org/repo", Some(ForgeKind::Github)),
        ("https://gitlab.com:443/org/repo", "https://gitlab.com/org/repo", Some(ForgeKind::Gitlab)),
        ("https://ghe.example:443/org/repo", "https://ghe.example/org/repo", None),
        ("http://git.example:80/org/repo", "http://git.example/org/repo", None),
    ] {
        let explicit = noli_forge::identity_from_url("origin", with_port, &[]).unwrap();
        let implicit = noli_forge::identity_from_url("origin", canonical, &[]).unwrap();
        assert_eq!(explicit.key, implicit.key);
        assert_eq!(explicit.host, implicit.host);
        assert_eq!(explicit.web_url, implicit.web_url);
        assert_eq!(explicit.forge, provider);
    }
    assert_eq!(noli_forge::parse_remote_url("https://ghe.example:8443/org/repo").unwrap().host, "ghe.example:8443");
    assert_eq!(noli_forge::parse_remote_url("http://git.example:443/org/repo").unwrap().host, "git.example:443");
}



#[tokio::test]
async fn explicit_head_remote_overrides_branch_publish_configuration() {
    let runner = ContextRunner::new(|cmd| {
        if cmd.args.first().is_some_and(|arg| arg == "remote") {
            return output(0, "origin git@github.com:alice/fork.git (fetch)\norigin git@github.com:alice/fork.git (push)\nupstream git@github.com:org/repo.git (fetch)\nupstream git@github.com:org/repo.git (push)\n", "");
        }
        if cmd.args.first().is_some_and(|arg| arg == "config") && !cmd.args.iter().any(|arg| arg == "--local") { return output(0, "branch.topic.pushremote\nupstream\0", ""); }
        output(1, "", "")
    });
    let context = noli_forge::review_context_for_remotes(&runner, "/checkout", "topic", &[], Some("upstream"), Some("origin")).await.unwrap();
    assert_eq!(context.head.path, "alice/fork");
    assert_eq!(context.publish_remote.as_deref(), Some("origin"));
}


#[tokio::test]
async fn explicit_head_target_schemes_must_match_before_provider_calls() {
    let local = ContextRunner::new(|cmd| {
        if cmd.args.first().is_some_and(|arg| arg == "remote") {
            return output(0, "origin https://gitlab.com:8080/alice/fork (fetch)\norigin https://gitlab.com:8080/alice/fork (push)\nupstream http://gitlab.com:8080/org/repo (fetch)\n", "");
        }
        if cmd.args.iter().any(|arg| arg == "--local") { return output(0, "noli.remote.origin.provider\ngitlab\0noli.remote.upstream.provider\ngitlab\0", ""); }
        output(1, "", "")
    });
    assert!(matches!(noli_forge::review_context(&local, "/checkout", "topic", &[]).await, Err(ForgeError::Input(_))));
}

#[tokio::test]
async fn multiple_push_schemes_do_not_collapse_into_one_repository_identity() {
    let runner = ContextRunner::new(|cmd| {
        if cmd.args.first().is_some_and(|arg| arg == "remote") {
            return output(0, "origin git@gitlab.com:org/repo.git (fetch)\norigin http://gitlab.com:8080/org/repo (push)\norigin https://gitlab.com:8080/org/repo (push)\n", "");
        }
        output(1, "", "")
    });
    assert!(matches!(noli_forge::review_context(&runner, "/checkout", "topic", &[]).await, Err(ForgeError::Input(_))));
}


#[tokio::test]
async fn retired_cloud_urls_are_plain_git_locations_not_service_targets() {
    let runner = ContextRunner::new(|_| panic!("retired endpoints must not invoke tools"));
    for url in ["https://bitbucket.org/team/repo", "https://dev.azure.com/org/project/_git/repo", "https://org.visualstudio.com/project/_git/repo"] {
        let identity = noli_forge::identity_from_url("origin",url,&[]).unwrap();
        assert!(identity.forge.is_none());
        let selected = noli_forge::origins::default_origin(ForgeKind::Gitlab, "https://gitlab.com").unwrap();
        assert!(noli_forge::origins::repository_path(&selected, url).is_err());
    }
    for url in ["https://bitbucket.org/team/repo/pull-requests/7", "https://dev.azure.com/org/project/_git/repo/pullrequest/7"] {
        assert!(parse_change_reference(url,None).is_err());
    }
    assert_eq!(runner.count(),0);
}
