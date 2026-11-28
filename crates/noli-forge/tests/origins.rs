#![allow(clippy::unwrap_used)]

use noli_forge::{Cmd, CmdOutput, ForgeError, RunError, Runner};
use noli_forge::origins::{
    RepositorySelector, default_origin, origin_for_ssh_host, origin_for_url, parse_repository_response,
    repository_endpoint, repository_path, resolve_remote_location, validate_origin,
};
use noli_ui_api::{ForgeKind, StableRepositoryId};
use parking_lot::Mutex;
use serde_json::json;

struct SshRunner { commands: Mutex<Vec<Cmd>>, hostname: &'static str }

#[async_trait::async_trait]
impl Runner for SshRunner {
    async fn run(&self, command: Cmd) -> Result<CmdOutput, RunError> {
        assert_eq!(command.program, "ssh");
        assert_eq!(command.cwd.as_deref(), Some("/owning/checkout"));
        assert_eq!(command.args.first().map(String::as_str), Some("-G"));
        self.commands.lock().push(command);
        Ok(CmdOutput { code: Some(0), stdout: format!("hostname {}\nport 2222\nuser git\n", self.hostname).into_bytes(), ..Default::default() })
    }
}

#[tokio::test]
async fn ssh_transport_port_and_owning_machine_alias_never_become_api_authority() {
    let runner = SshRunner { commands: Mutex::new(Vec::new()), hostname: "git.selfhosted.example" };
    let origin = default_origin(ForgeKind::Gitlab, "https://git.selfhosted.example").unwrap();
    for url in ["ssh://git@git.selfhosted.example:2222/MelonSmasher/noli.git", "git@work-forge:MelonSmasher/noli.git"] {
        let remote = resolve_remote_location(&runner, "/owning/checkout", url).await.unwrap().unwrap();
        assert_eq!(remote.host, "git.selfhosted.example");
        assert_eq!(remote.path, "MelonSmasher/noli");
        let discovered = origin_for_url(&format!("https://{}/{}", remote.host, remote.path), None, std::slice::from_ref(&origin)).unwrap().unwrap();
        assert_eq!(discovered.id.0, "https://git.selfhosted.example");
        assert_eq!(discovered.rest_base, "https://git.selfhosted.example/api/v4");
    }
    let calls = runner.commands.lock();
    assert_eq!(calls[0].args, ["-G", "-l", "git", "-p", "2222", "--", "git.selfhosted.example"]);
    assert_eq!(calls[1].args, ["-G", "-l", "git", "--", "work-forge"]);
}

#[tokio::test]
async fn ssh_discovery_failure_and_option_looking_hosts_fail_closed() {
    let runner = SshRunner { commands: Mutex::new(Vec::new()), hostname: "bad host" };
    assert!(resolve_remote_location(&runner, "/owning/checkout", "git@work:group/repo").await.is_err());
    assert!(resolve_remote_location(&runner, "/owning/checkout", "git@-proxy:group/repo").await.is_err());
    assert_eq!(runner.commands.lock().len(), 1);
}

#[tokio::test]
async fn truncated_ssh_configuration_cannot_supply_host_authority_or_a_fingerprint() {
    struct TruncatedSsh;
    #[async_trait::async_trait]
    impl Runner for TruncatedSsh {
        async fn run(&self, command: Cmd) -> Result<CmdOutput, RunError> {
            let ssh = command.program == "ssh";
            Ok(CmdOutput { code: Some(0), truncated: ssh, stdout: if ssh {
                b"hostname github.com\n".to_vec()
            } else { b"origin git@work:owner/repo.git (fetch)\n".to_vec() }, ..Default::default() })
        }
    }
    assert!(resolve_remote_location(&TruncatedSsh, "/checkout", "git@work:owner/repo.git").await.is_err());
    assert!(noli_forge::origins::ssh_context_fingerprint(&TruncatedSsh, "/checkout").await.is_err());
}

#[test]
fn nested_paths_enterprise_deployment_prefixes_and_explicit_api_ports() {
    let enterprise = default_origin(ForgeKind::Github, "https://enterprise.example:8443/forge/").unwrap();
    assert_eq!(enterprise.rest_base, "https://enterprise.example:8443/forge/api/v3");
    assert_eq!(enterprise.graphql_base.as_deref(), Some("https://enterprise.example:8443/forge/api/graphql"));
    assert_eq!(repository_path(&enterprise, "https://enterprise.example:8443/forge/Owner/Repo").unwrap(), "Owner/Repo");
    assert!(repository_path(&enterprise, "https://enterprise.example:8443/forgery/Owner/Repo").is_err());
    assert!(repository_path(&enterprise, "https://other.example/forge/Owner/Repo").is_err());
    assert_eq!(repository_endpoint(ForgeKind::Gitlab, &RepositorySelector::Path("Group/Sub/Project".into())).unwrap(), "projects/Group%2FSub%2FProject");
    assert_eq!(default_origin(ForgeKind::Github, "https://github.com").unwrap().rest_base, "https://api.github.com");
    assert_eq!(origin_for_ssh_host("enterprise.example", std::slice::from_ref(&enterprise)).unwrap(), Some(enterprise.clone()));
    let second = default_origin(ForgeKind::Github, "https://enterprise.example/another").unwrap();
    assert!(origin_for_ssh_host("enterprise.example", &[enterprise, second]).is_err());
}

#[test]
fn unknown_hosts_are_not_provider_guesses() {
    for host in ["github.corporate.invalid", "gitlab.internal.invalid", "git.selfhosted.example"] {
        assert!(origin_for_url(&format!("https://{host}/group/repo"), None, &[]).unwrap().is_none());
    }
    assert_eq!(origin_for_url("https://github.com/owner/repo", None, &[]).unwrap().unwrap().provider, ForgeKind::Github);
    assert!(origin_for_url("https://github.com:8443/owner/repo", None, &[]).unwrap().is_none());
}

#[test]
fn rejects_credentials_encoded_boundaries_and_noncanonical_origin_ids() {
    for base in ["https://user:secret@forge.example", "https://forge.example/a/../b", "https://forge.example/%2e%2e", "https://forge.example?token=secret", "file:///forge"] {
        assert!(default_origin(ForgeKind::Gitlab, base).is_err(), "{base}");
    }
    let mut origin = default_origin(ForgeKind::Gitlab, "https://forge.example").unwrap();
    origin.id.0 = "https://another.example".into();
    assert!(validate_origin(&origin).is_err());
}

fn gitlab_response(id: u64, path: &str) -> serde_json::Value {
    json!({"id": id, "path_with_namespace": path, "web_url": format!("https://git.selfhosted.example/{path}"), "default_branch": "main"})
}

#[test]
fn stable_id_survives_rename_and_transfer_but_rejects_substitution() {
    let origin = default_origin(ForgeKind::Gitlab, "https://git.selfhosted.example").unwrap();
    let first = parse_repository_response(&origin, &RepositorySelector::Path("Old/Repo".into()), &gitlab_response(4242, "Old/Repo"), 100).unwrap();
    let selector = RepositorySelector::Stable(first.repository.repository.id.clone());
    assert_eq!(repository_endpoint(origin.provider, &selector).unwrap(), "projects/4242");
    let moved = parse_repository_response(&origin, &selector, &gitlab_response(4242, "New/Sub/Renamed"), 200).unwrap();
    assert_eq!(first.repository.repository, moved.repository.repository);
    assert_eq!(moved.repository.path, "New/Sub/Renamed");
    assert!(matches!(parse_repository_response(&origin, &selector, &gitlab_response(38, "New/Sub/Renamed"), 200), Err(ForgeError::Conflict(_))));
    let unchanged = parse_repository_response(&origin, &selector, &gitlab_response(4242, "New/Sub/Renamed"), 300).unwrap();
    assert_eq!(moved, unchanged);
}

#[test]
fn fork_and_upstream_remain_distinct_stable_repositories() {
    let origin = default_origin(ForgeKind::Gitlab, "https://git.selfhosted.example").unwrap();
    let mut response = gitlab_response(99, "User/Fork");
    response["forked_from_project"] = gitlab_response(4242, "Group/Sub/Project");
    let fork = parse_repository_response(&origin, &RepositorySelector::Path("User/Fork".into()), &response, 100).unwrap();
    let upstream = fork.upstream.unwrap();
    assert_ne!(fork.repository.repository, upstream.repository);
    assert_eq!(fork.repository.upstream, Some(upstream.repository));
    assert_eq!(fork.repository.path, "User/Fork");
}

#[test]
fn github_keeps_numeric_and_node_identity_without_javascript_precision_loss() {
    let origin = default_origin(ForgeKind::Github, "https://github.com").unwrap();
    let id = 9_007_199_254_740_993_u64;
    let response = json!({"id": id, "node_id": "R_node", "full_name": "Owner/Repo", "html_url": "https://github.com/Owner/Repo", "default_branch": "main"});
    let repository = parse_repository_response(&origin, &RepositorySelector::Path("Owner/Repo".into()), &response, 1).unwrap().repository;
    assert_eq!(repository.repository.id, StableRepositoryId::Github { repository_id: id.to_string(), node_id: "R_node".into() });
    let selector = RepositorySelector::Stable(repository.repository.id);
    assert_eq!(repository_endpoint(origin.provider, &selector).unwrap(), "repositories/9007199254740993");
    let mut substituted = response;
    substituted["node_id"] = json!("R_different");
    assert!(matches!(parse_repository_response(&origin, &selector, &substituted, 2), Err(ForgeError::Conflict(_))));
}

#[tokio::test]
async fn native_transport_probes_and_resolves_renamed_stable_repository() {
    use noli_forge::origins::{probe_origin, resolve_repository};
    use noli_forge::transport::{ActorContext, NativeTransport, TransportConfig};
    use noli_ui_api::ForgeCapabilityState;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_util::sync::CancellationToken;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let origin = default_origin(ForgeKind::Gitlab, &base).unwrap();
    let server = tokio::spawn(async move {
        for (path, status, body) in [
            ("/api/v4/version", 200, json!({"version": "18.3.1", "revision": "test"})),
            ("/api/v4/metadata", 401, json!({"message": "unauthorized"})),
            ("/api/v4/projects/Group%2FSub%2FProject", 200, json!({"id": 4242, "path_with_namespace": "Group/Sub/Project", "web_url": format!("{base}/Group/Sub/Project"), "default_branch": "main"})),
            ("/api/v4/projects/4242", 200, json!({"id": 4242, "path_with_namespace": "Transferred/Renamed", "web_url": format!("{base}/Transferred/Renamed"), "default_branch": "main"})),
        ] {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            loop {
                let mut part = [0u8; 1024];
                let count = stream.read(&mut part).await.unwrap();
                assert_ne!(count, 0);
                bytes.extend_from_slice(&part[..count]);
                assert!(bytes.len() < 16384);
                if bytes.windows(4).any(|window| window == b"\r\n\r\n") { break; }
            }
            let request = String::from_utf8(bytes).unwrap();
            assert_eq!(request.lines().next().unwrap(), format!("GET {path} HTTP/1.1"));
            assert!(!request.to_ascii_lowercase().contains("authorization:"));
            let body = body.to_string();
            let reply = format!("HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", if status == 200 { "OK" } else { "Unauthorized" }, body.len());
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let transport = NativeTransport::new(TransportConfig { allow_loopback_http: true, ..Default::default() }).unwrap();
    let client = transport.client(origin, None, ActorContext::PublicMetadata).unwrap();
    let cancel = CancellationToken::new();
    let probe = probe_origin(&client, &cancel).await.unwrap();
    assert_eq!(probe.version.as_deref(), Some("18.3.1"));
    assert_eq!(probe.api_version.as_deref(), Some("v4"));
    assert_eq!(probe.capabilities["version"], ForgeCapabilityState::Supported);
    assert!(matches!(probe.capabilities["metadata"], ForgeCapabilityState::Unknown { .. }));
    assert!(matches!(probe.capabilities["graphql"], ForgeCapabilityState::Unknown { .. }));
    let initial = resolve_repository(&client, RepositorySelector::Path("Group/Sub/Project".into()), &cancel).await.unwrap();
    let renamed = resolve_repository(&client, RepositorySelector::Stable(initial.repository.repository.id.clone()), &cancel).await.unwrap();
    assert_eq!(initial.repository.repository, renamed.repository.repository);
    assert_eq!(renamed.repository.path, "Transferred/Renamed");
    server.await.unwrap();
}

#[tokio::test]
async fn real_ssh_effective_configuration_resolves_alias_and_detects_changes() {
    use std::path::PathBuf;
    struct IsolatedSsh { directory: PathBuf }
    impl Drop for IsolatedSsh {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.directory); }
    }
    #[async_trait::async_trait]
    impl Runner for IsolatedSsh {
        async fn run(&self, command: Cmd) -> Result<CmdOutput, RunError> {
            if command.program == "git" {
                return Ok(match command.args.first().map(String::as_str) {
                    Some("config") => CmdOutput { code: Some(1), ..Default::default() },
                    Some("remote") => CmdOutput { code: Some(0), stdout: b"origin git@fixture-alias:Group/Sub/Project.git (fetch)\n".to_vec(), ..Default::default() },
                    _ => panic!("unexpected Git command in alias fixture"),
                });
            }
            assert_eq!(command.program, "ssh");
            let mut process = tokio::process::Command::new("ssh");
            process.arg("-F").arg(self.directory.join("ssh_config"))
                .args(&command.args).current_dir(&self.directory).kill_on_drop(true);
            let output = tokio::time::timeout(command.timeout, process.output()).await
                .map_err(|_| RunError("isolated SSH discovery timed out".into()))?
                .map_err(|_| RunError("OpenSSH is required for the owning-host alias fixture".into()))?;
            if output.stdout.len() > command.max_output || output.stderr.len() > command.max_output {
                return Err(RunError("isolated SSH discovery exceeded output bound".into()));
            }
            Ok(CmdOutput { code: output.status.code(), stdout: output.stdout, stderr: output.stderr, timed_out: false, truncated: false })
        }
    }
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let directory = std::env::temp_dir().join(format!("noli-identity-ssh-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let runner = IsolatedSsh { directory };
    let config = runner.directory.join("ssh_config");
    std::fs::write(&config, "Host fixture-alias\n  HostName git.selfhosted.example\n  Port 2222\n  User git\n").unwrap();
    let initial = resolve_remote_location(&runner, runner.directory.to_str().unwrap(), "git@fixture-alias:Group/Sub/Project.git").await.unwrap().unwrap();
    assert_eq!(initial.host, "git.selfhosted.example");
    assert_eq!(initial.path, "Group/Sub/Project");
    let origin = default_origin(ForgeKind::Gitlab, "https://git.selfhosted.example").unwrap();
    assert_eq!(origin_for_ssh_host(&initial.host, std::slice::from_ref(&origin)).unwrap().unwrap().id.0, "https://git.selfhosted.example");
    for url in ["git@fixture-alias:Group/Sub/Project.git", "ssh://git@fixture-alias:2222/Group/Sub/Project.git"] {
        let identity = noli_forge::mapped_identity(&runner, runner.directory.to_str().unwrap(), "origin", url, std::slice::from_ref(&origin)).await.unwrap().unwrap();
        assert_eq!(identity.key, "fixture-alias/group/sub/project");
        assert_eq!(identity.host, "git.selfhosted.example");
        assert_eq!(identity.path, "Group/Sub/Project");
        assert_eq!(identity.origin, Some(origin.id.clone()));
    }
    let fingerprint = noli_forge::origins::ssh_context_fingerprint(&runner, runner.directory.to_str().unwrap()).await.unwrap();
    assert_eq!(fingerprint, noli_forge::origins::ssh_context_fingerprint(&runner, runner.directory.to_str().unwrap()).await.unwrap());
    std::fs::write(&config, "Host fixture-alias\n  HostName different.example\n  Port 2222\n  User git\n").unwrap();
    let changed = resolve_remote_location(&runner, runner.directory.to_str().unwrap(), "git@fixture-alias:Group/Sub/Project.git").await.unwrap().unwrap();
    assert_ne!(initial, changed);
    assert_eq!(changed.host, "different.example");
    assert!(origin_for_ssh_host(&changed.host, &[]).unwrap().is_none());
    let changed_identity = noli_forge::mapped_identity(&runner, runner.directory.to_str().unwrap(), "origin", "git@fixture-alias:Group/Sub/Project.git", std::slice::from_ref(&origin)).await.unwrap().unwrap();
    assert_eq!(changed_identity.key, "fixture-alias/group/sub/project");
    assert!(changed_identity.origin.is_none());
    assert_ne!(fingerprint, noli_forge::origins::ssh_context_fingerprint(&runner, runner.directory.to_str().unwrap()).await.unwrap());
    println!("owning-host ssh -G: fixture-alias -> git.selfhosted.example; SSH2222 -> HTTPS443; config replacement -> unsupported different.example");
}

#[tokio::test]
async fn mapped_fetch_and_push_aliases_resolve_independently_without_overwriting_the_fork() {
    struct AliasReviewRunner { incompatible_push: bool, mapped: bool }
    #[async_trait::async_trait]
    impl Runner for AliasReviewRunner {
        async fn run(&self, command: Cmd) -> Result<CmdOutput, RunError> {
            let (code, text) = if command.program == "ssh" {
                let host = if self.incompatible_push && command.args.last().is_some_and(|host| host == "push-alias") {
                    "unrelated.example"
                } else { "git.example" };
                (0, format!("hostname {host}\nport 2222\nuser git\n"))
            } else if command.args.first().is_some_and(|arg| arg == "remote") {
                (0, "origin git@fetch-alias:Group/Upstream.git (fetch)\norigin git@push-alias:User/Fork.git (push)\n".into())
            } else if command.args.first().is_some_and(|arg| arg == "symbolic-ref") {
                (0, "origin/main".into())
            } else {
                if command.args.iter().any(|arg| arg == "--local") {
                    if self.mapped { (0, "noli.remote.origin.weburl\nhttps://git.example/Group/Upstream\0noli.remote.origin.provider\ngitlab\0".into()) }
                    else { (1, String::new()) }
                } else { (0, "branch.feature.remote\norigin\0branch.feature.merge\nrefs/heads/feature\0".into()) }
            };
            Ok(CmdOutput { code: Some(code), stdout: text.into_bytes(), ..Default::default() })
        }
    }
    let origin = default_origin(ForgeKind::Gitlab, "https://git.example").unwrap();
    let mapped = AliasReviewRunner { incompatible_push: false, mapped: true };
    let rejected = AliasReviewRunner { incompatible_push: true, mapped: true };
    let literal = noli_forge::review_context(&AliasReviewRunner { incompatible_push: false, mapped: false }, "/checkout", "feature", std::slice::from_ref(&origin)).await.unwrap();
    assert_eq!(literal.target.key, "fetch-alias/group/upstream");
    assert_eq!(literal.head.key, "push-alias/user/fork");
    assert_eq!(literal.target.host, "git.example");
    assert_eq!(literal.head.host, "git.example");
    let context = noli_forge::review_context(&mapped, "/checkout", "feature", std::slice::from_ref(&origin)).await.unwrap();
    let selected = noli_forge::identity_for_remote(&mapped, "/checkout", "origin", true, std::slice::from_ref(&origin)).await.unwrap();
    assert_eq!(selected.path, "User/Fork");
    assert_eq!(selected.key, "git.example/user/fork");
    assert!(noli_forge::identity_for_remote(&rejected, "/checkout", "origin", true, std::slice::from_ref(&origin)).await.is_err());
    assert!(noli_forge::identity_for_remote(&mapped, "/checkout", "missing", false, std::slice::from_ref(&origin)).await.is_err());
    assert_eq!(context.target.path, "Group/Upstream");
    assert_eq!(context.head.path, "User/Fork");
    assert_eq!(context.target.key, "git.example/group/upstream");
    assert_eq!(context.head.key, "git.example/user/fork");
    assert_eq!(context.target.origin, Some(origin.id.clone()));
    assert_eq!(context.head.origin, Some(origin.id));
    assert!(noli_forge::review_context(&rejected, "/checkout", "feature", &[]).await.is_err());
}

#[tokio::test]
async fn incomplete_metadata_never_certifies_a_deployment_version() {
    use noli_forge::origins::probe_origin;
    use noli_forge::transport::{ActorContext, NativeTransport, TransportConfig};
    use noli_ui_api::ForgeCapabilityState;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for (body, object) in [("{}", true), (r#"{"version":""}"#, true), (r#"{"version":"  "}"#, true), (r#"{"version":42}"#, true), ("[]", false), ("null", false)] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..if object { 2 } else { 1 } {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 4096];
                socket.read(&mut request).await.unwrap();
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            }
        });
        let transport = NativeTransport::new(TransportConfig { allow_loopback_http: true, ..Default::default() }).unwrap();
        let origin = default_origin(ForgeKind::Gitlab, &format!("http://{address}")).unwrap();
        let client = transport.client(origin, None, ActorContext::PublicMetadata).unwrap();
        let result = probe_origin(&client, &tokio_util::sync::CancellationToken::new()).await;
        if object {
            let probe = result.unwrap();
            assert!(probe.version.is_none());
            assert!(probe.api_version.is_none());
            assert!(matches!(probe.capabilities["version"], ForgeCapabilityState::Unknown { .. }));
            assert!(matches!(probe.capabilities["metadata"], ForgeCapabilityState::Unknown { .. }));
            assert_eq!(probe.limitations.len(), 2);
        } else { assert!(matches!(result, Err(ForgeError::Failed(_)))); }
        server.await.unwrap();
    }
}
