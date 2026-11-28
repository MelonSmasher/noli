//! The server's protocol, from a client's side: a real server on a Unix
//! socket in a temp dir, an in-process fake agent, and a WebSocket client.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use noli_adapter_fake::FakeAgent;
use noli_protocol::{Agent, AgentError, AgentEvent, Operation, OperationResult};
use noli_server::paths::ServerPaths;
use noli_server::runtime::AgentFactory;
use noli_server::{Config, Running};
use noli_ui_api::{
    ApprovalMode, CommandId, CommandRequest, Cursor, ErrorClass, ProjectSource, PromptDelivery,
    SecretStoreKind, ShellItem, SnapshotReason, StreamItem, StreamRequest, TerminalInputState,
    TerminalItem, ThreadSettings, UiCommand, UiCommandResult,
};
use noli_wire::{
    ClientInfo, ClientMessage, Limits, Outcome, RefusedCode, RequestId, ServerMessage, StreamEnd,
};
use noli_platform::ipc::{Endpoint, LocalStream as UnixStream};
use tokio::sync::Notify;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

const WAIT: Duration = Duration::from_secs(10);

/// A fake agent whose `list_commands` waits until released, so one request
/// can be held open while others finish.
#[derive(Debug)]
struct Gated {
    inner: FakeAgent,
    gate: Arc<Notify>,
}

#[async_trait::async_trait]
impl Agent for Gated {
    fn info(&self) -> noli_protocol::AdapterInfo {
        self.inner.info()
    }
    async fn execute(&self, operation: Operation) -> Result<OperationResult, AgentError> {
        if matches!(operation, Operation::ListCommands) {
            self.gate.notified().await;
        }
        self.inner.execute(operation).await
    }
    fn events(&self) -> futures::stream::BoxStream<'static, AgentEvent> {
        self.inner.events()
    }
}

struct Server {
    _dir: tempfile::TempDir,
    paths: ServerPaths,
    running: Option<Running>,
    gate: Arc<Notify>,
    limits: Limits,
}

impl Server {
    async fn start() -> Self {
        Self::with_limits(Limits::DEFAULT).await
    }

    async fn with_limits(limits: Limits) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServerPaths::new(dir.path().join("srv"), dir.path().join("data"));
        let gate = Arc::new(Notify::new());
        let running = launch_with(&paths, gate.clone(), limits.clone())
            .await
            .expect("start");
        Self {
            _dir: dir,
            paths,
            running: Some(running),
            gate,
            limits,
        }
    }

    fn socket(&self) -> PathBuf {
        self.paths.socket()
    }

    async fn restart(&mut self) {
        let running = self.running.take().expect("running");
        running.shutdown();
        running.wait().await.expect("stopped");
        self.running = Some(
            launch_with(&self.paths, self.gate.clone(), self.limits.clone())
                .await
                .expect("restart"),
        );
    }

    fn folder(&self, name: &str) -> String {
        self._dir.path().join(name).to_string_lossy().into_owned()
    }
}

async fn launch(
    paths: &ServerPaths,
    gate: Arc<Notify>,
) -> Result<Running, noli_server::StartError> {
    launch_with(paths, gate, Limits::DEFAULT).await
}

async fn launch_with(
    paths: &ServerPaths,
    gate: Arc<Notify>,
    limits: Limits,
) -> Result<Running, noli_server::StartError> {
    support::managed_selection(&paths.data);
    let factory: AgentFactory = Arc::new(move |_launcher| {
        Arc::new(Gated {
            inner: FakeAgent::new(),
            gate: gate.clone(),
        }) as Arc<dyn Agent>
    });
    noli_server::start(Config {
        paths: paths.clone(),
        secret_store: SecretStoreKind::File,
        limits,
        agent: Some(factory),
    })
    .await
}

struct Client {
    ws: WebSocketStream<UnixStream>,
    next: u64,
}

async fn connect_raw(socket: &Path) -> WebSocketStream<UnixStream> {
    let stream = noli_platform::ipc::connect(&Endpoint::new(socket)).await.expect("connect");
    let (ws, _) = tokio_tungstenite::client_async("ws://noli/ws", stream)
        .await
        .expect("upgrade");
    ws
}

fn hello(wire_version: u32) -> ClientMessage {
    ClientMessage::Hello {
        wire_version,
        client: ClientInfo { name: "test".into(), version: "0".into(), device: "here".into(), kind: None },
        credential: None,
        features: Vec::new(),
    }
}

impl Client {
    async fn connect(socket: &Path) -> Self {
        let mut client = Self {
            ws: connect_raw(socket).await,
            next: 1,
        };
        client.send(&hello(noli_wire::WIRE_VERSION)).await;
        match client.recv().await {
            ServerMessage::Welcome { .. } => client,
            other => panic!("expected welcome, got {other:?}"),
        }
    }

    async fn send(&mut self, message: &ClientMessage) {
        self.ws
            .send(Message::text(noli_wire::encode(message).unwrap()))
            .await
            .expect("send");
    }

    /// The next protocol message, answering pings.
    async fn recv(&mut self) -> ServerMessage {
        loop {
            let frame = tokio::time::timeout(WAIT, self.ws.next())
                .await
                .expect("timed out waiting for the server")
                .expect("connection open")
                .expect("frame");
            if let Message::Text(text) = frame {
                let message: ServerMessage = noli_wire::decode(&text).expect("decode");
                if let ServerMessage::Ping { nonce } = message {
                    self.send(&ClientMessage::Pong { nonce }).await;
                    continue;
                }
                return message;
            }
        }
    }

    fn id(&mut self) -> RequestId {
        self.next += 1;
        RequestId(self.next)
    }

    async fn request(&mut self, request: CommandRequest) -> RequestId {
        let id = self.id();
        self.send(&ClientMessage::Request {
            id,
            trace_id: None,
            timeout_ms: None,
            request,
        })
        .await;
        id
    }

    /// Runs one request and waits for its result, keeping other messages
    /// out of the way.
    async fn call(&mut self, request: CommandRequest) -> Outcome {
        let id = self.request(request).await;
        loop {
            if let ServerMessage::Result { id: got, outcome } = self.recv().await
                && got == id
            {
                return outcome;
            }
        }
    }

    async fn ok(&mut self, request: CommandRequest) -> UiCommandResult {
        match self.call(request).await {
            Outcome::Ok { result } => result,
            Outcome::Err { error } => panic!("command failed: {error:?}"),
        }
    }
}

fn read(command: UiCommand) -> CommandRequest {
    CommandRequest {
        command_id: None,
        expected: None,
        command,
    }
}

fn mutate(command: UiCommand) -> CommandRequest {
    CommandRequest {
        command_id: Some(CommandId(uuid::Uuid::now_v7().to_string())),
        expected: None,
        command,
    }
}

#[tokio::test]
async fn chat_width_patch_is_projected_and_survives_restart() {
    let mut server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let UiCommandResult::SettingsGet(initial) = client.ok(read(UiCommand::SettingsGet)).await else { panic!("settings.get"); };
    assert_eq!(initial.chat_width, noli_ui_api::ChatWidth::Comfortable);
    for width in [noli_ui_api::ChatWidth::Wide, noli_ui_api::ChatWidth::Full] {
        let UiCommandResult::SettingsPatch(updated) = client.ok(mutate(UiCommand::SettingsPatch {
            patch: noli_ui_api::SettingsPatch { chat_width: Some(width), ..Default::default() },
        })).await else { panic!("settings.patch"); };
        assert_eq!(updated.chat_width, width);
        drop(client);
        server.restart().await;
        client = Client::connect(&server.socket()).await;
        let UiCommandResult::SettingsGet(reopened) = client.ok(read(UiCommand::SettingsGet)).await else { panic!("settings.get"); };
        assert_eq!(reopened.chat_width, width);
        assert_eq!(reopened.revision, updated.revision);
    }
}

async fn preferences_get(client: &mut Client) -> noli_ui_api::PreferencesSnapshot {
    let UiCommandResult::PreferencesGet(snapshot) = client.ok(read(UiCommand::PreferencesGet)).await else { panic!("preferences.get") };
    snapshot
}

async fn preference_edits(client: &mut Client, edits: Vec<noli_ui_api::PreferenceEdit>) -> noli_ui_api::PreferencesSnapshot {
    let expected = preferences_get(client).await.revision;
    let command = UiCommand::PreferencesApply { request: noli_ui_api::PreferencesApply { expected, scope: noli_ui_api::PreferenceScope::ThisMachine, edits } };
    let UiCommandResult::PreferencesApply(snapshot) = client.ok(mutate(command)).await else { panic!("preferences.apply") };
    snapshot
}

fn login(request: noli_ui_api::ForgeLoginRequest) -> CommandRequest {
    read(UiCommand::ForgeLogin { request })
}

#[tokio::test]
async fn login_rpc_is_connection_owned_ephemeral_and_request_cancellation_is_not_disconnect() {
    use noli_ui_api::{ForgeAccountsRequest, ForgeCredentialScope, ForgeKind, ForgeLoginBegin,
        ForgeLoginRequest as Request, ForgeLoginResponse as Response, ForgeLoginState,
        ForgePublicRegistration, PreferenceChange, PreferenceEdit, PreferenceKey, PreferenceValue};
    let server = Server::start().await;
    let mut owner = Client::connect(&server.socket()).await;
    let mut other = Client::connect(&server.socket()).await;
    let origin = noli_forge::origins::default_origin(ForgeKind::Gitlab, "https://login-rpc.example").unwrap();
    owner.ok(mutate(UiCommand::Forge { request: ForgeAccountsRequest::ConfigureOrigin { origin: origin.clone(), ca_pem: None } })).await;
    let UiCommandResult::ForgeLogin(Response::Configuration(absent)) = owner.ok(login(Request::Configuration { origin: origin.id.clone() })).await else { panic!("configuration"); };
    assert!(absent.registration.is_none());
    preference_edits(&mut owner, vec![PreferenceEdit { key: PreferenceKey::ForgeRegistration { origin: origin.id.clone() },
        change: PreferenceChange::Set(PreferenceValue::ForgeRegistration(Some(ForgePublicRegistration::Gitlab {
            client_id: "dedicated-rpc-fixture".into(), redirect_uri: "http://127.0.0.1:48901/oauth/gitlab/callback".into(),
        }))) }]).await;
    let UiCommandResult::ForgeLogin(Response::Configuration(configuration)) = owner.ok(login(Request::Configuration { origin: origin.id.clone() })).await else { panic!("configuration"); };
    let request = ForgeLoginBegin { origin: origin.id.clone(), scope: ForgeCredentialScope::ThisMachine, reconnect: None };
    assert!(matches!(owner.call(login(Request::Begin { request: request.clone(), configuration_revision: absent.revision })).await, Outcome::Err { error } if error.code == "forge.login.configuration"));
    let UiCommandResult::ForgeLogin(Response::Snapshot(mut snapshot)) = owner.ok(login(Request::Begin { request, configuration_revision: configuration.revision })).await else { panic!("begin"); };
    while snapshot.challenge.is_none() {
        let UiCommandResult::ForgeLogin(Response::Snapshot(next)) = owner.ok(login(Request::Observe { id: snapshot.id.clone(), after: snapshot.sequence })).await else { panic!("challenge"); };
        snapshot = next;
    }
    assert!(matches!(snapshot.state, ForgeLoginState::AwaitingApproval { .. }));
    for request in [Request::Observe { id: snapshot.id.clone(), after: 0 }, Request::Cancel { id: snapshot.id.clone() }] {
        assert!(matches!(other.call(login(request)).await, Outcome::Err { error } if error.code == "forge.login.not_found"));
    }
    let pending = owner.request(login(Request::Observe { id: snapshot.id.clone(), after: snapshot.sequence })).await;
    owner.send(&ClientMessage::Cancel { id: pending }).await;
    loop { if let ServerMessage::Result { id, .. } = owner.recv().await && id == pending { break; } }
    let UiCommandResult::ForgeLogin(Response::Snapshot(still_active)) = owner.ok(login(Request::Observe { id: snapshot.id.clone(), after: 0 })).await else { panic!("observe after request cancellation"); };
    assert!(still_active.challenge.is_some());
    let durable = mutate(UiCommand::ForgeLogin { request: Request::Cancel { id: snapshot.id.clone() } });
    assert!(matches!(owner.call(durable).await, Outcome::Err { error } if error.class == ErrorClass::Input));
    owner.ok(login(Request::Cancel { id: snapshot.id.clone() })).await;
    let final_result = owner.call(login(Request::Observe { id: snapshot.id, after: still_active.sequence })).await;
    match final_result {
        Outcome::Ok { result: UiCommandResult::ForgeLogin(Response::Snapshot(value)) } => assert!(value.state.is_terminal()),
        Outcome::Err { error } => assert_eq!(error.code, "forge.login.cancelled"),
        _ => panic!("cancel result"),
    }
}

fn remote_preference_edits(entries: &[(&str, &str)]) -> Vec<noli_ui_api::PreferenceEdit> {
    entries.iter().map(|(repository, reference)| noli_ui_api::PreferenceEdit {
        key: noli_ui_api::PreferenceKey::RemoteBranch { repository: (*repository).into() },
        change: noli_ui_api::PreferenceChange::Set(noli_ui_api::PreferenceValue::RemoteBranch(Some((*reference).into()))),
    }).collect()
}

#[tokio::test]
async fn task_dismissal_rejects_stale_clients_and_survives_restart_without_duplicate_settings_events() {
    let mut server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let mut peer = Client::connect(&server.socket()).await;
    let initial = preferences_get(&mut peer).await;
    let edit = |seconds| noli_ui_api::PreferenceEdit { key: noli_ui_api::PreferenceKey::TaskDismissal, change: noli_ui_api::PreferenceChange::Set(noli_ui_api::PreferenceValue::TaskDismissal(seconds)) };
    let saved = preference_edits(&mut client, vec![edit(0)]).await;
    let stale = UiCommand::PreferencesApply { request: noli_ui_api::PreferencesApply { expected: initial.revision, scope: noli_ui_api::PreferenceScope::ThisMachine, edits: vec![edit(900)] } };
    let Outcome::Err { error } = peer.call(mutate(stale)).await else { panic!("stale preference accepted") };
    assert_eq!(error.class, ErrorClass::Conflict);
    assert_eq!(error.code, "preferences.stale");
    let invalid = UiCommand::PreferencesApply { request: noli_ui_api::PreferencesApply { expected: saved.revision.clone(), scope: noli_ui_api::PreferenceScope::ThisMachine, edits: vec![edit(31)] } };
    let Outcome::Err { error } = peer.call(mutate(invalid)).await else { panic!("invalid delay accepted") };
    assert_eq!(error.class, ErrorClass::Input);
    assert_eq!(preferences_get(&mut client).await, saved);
    let UiCommandResult::SettingsGet(settings) = client.ok(read(UiCommand::SettingsGet)).await else { panic!("settings.get") };
    assert_eq!(settings.task_dismissal.as_ref().unwrap().seconds, 0);
    drop((client, peer));
    server.restart().await;
    let mut client = Client::connect(&server.socket()).await;
    let UiCommandResult::SettingsGet(reopened) = client.ok(read(UiCommand::SettingsGet)).await else { panic!("settings.get") };
    assert_eq!(reopened.task_dismissal, settings.task_dismissal);
    assert_eq!(reopened.revision, settings.revision);
    assert_eq!(preferences_get(&mut client).await, saved);
}

#[tokio::test]
async fn remote_branch_preferences_preserve_other_repositories_and_inheritance_across_restart() {
    let mut server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let one = "github.com/team/one";
    let two = "gitlab.com/team/two";
    preference_edits(&mut client, remote_preference_edits(&[(one, "refs/remotes/origin/main"), (two, "refs/remotes/upstream/feature/topic")])).await;
    let mut peer = Client::connect(&server.socket()).await;
    preference_edits(&mut peer, remote_preference_edits(&[(one, "refs/remotes/origin/feature/new")])).await;
    let UiCommandResult::SettingsGet(changed) = client.ok(read(UiCommand::SettingsGet)).await else { panic!("settings.get") };
    assert_eq!(changed.remote_branch_preferences.len(), 2);
    assert_eq!(changed.remote_branch_preferences[one].reference, "refs/remotes/origin/feature/new");
    assert_eq!(changed.remote_branch_preferences[two].reference, "refs/remotes/upstream/feature/topic");
    preference_edits(&mut client, vec![noli_ui_api::PreferenceEdit { key: noli_ui_api::PreferenceKey::RemoteBranch { repository: one.into() }, change: noli_ui_api::PreferenceChange::Inherit }]).await;
    let UiCommandResult::SettingsGet(expected) = client.ok(read(UiCommand::SettingsGet)).await else { panic!("settings.get") };
    assert!(!expected.remote_branch_preferences.contains_key(one));
    assert_eq!(expected.remote_branch_preferences[two].reference, "refs/remotes/upstream/feature/topic");
    drop((client, peer));
    server.restart().await;
    let mut client = Client::connect(&server.socket()).await;
    let UiCommandResult::SettingsGet(reopened) = client.ok(read(UiCommand::SettingsGet)).await else { panic!("settings.get") };
    assert_eq!(reopened.remote_branch_preferences, expected.remote_branch_preferences);
    assert_eq!(reopened.revision, expected.revision);
}

#[tokio::test]
async fn invalid_remote_branch_preferences_reject_the_entire_desired_transaction() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let before = preferences_get(&mut client).await;
    let UiCommandResult::SettingsGet(effective) = client.ok(read(UiCommand::SettingsGet)).await else { panic!("settings.get") };
    for (repository, reference) in [
        ("", "refs/remotes/origin/main"), ("  ", "refs/remotes/origin/main"),
        ("Git.Example/Team/Repo", "refs/remotes/origin/main"), ("/private/repo", "refs/remotes/origin/main"),
        ("git.example/team/repo", "origin/main"), ("git.example/team/repo", "refs/heads/main"),
        ("git.example/team/repo", "refs/remotes/origin"), ("git.example/team/repo", "refs/remotes/origin/"),
        ("git.example/team/repo", "refs/remotes//main"), ("git.example/team/repo", "refs/remotes/origin/a..b"),
        ("git.example/team/repo", "refs/remotes/origin/main."), ("git.example/team/repo", "refs/remotes/origin/a//b"),
        ("git.example/team/repo", "refs/remotes/origin/a\\b"), ("git.example/team/repo", "refs/remotes/origin/a\nb"),
        ("git.example/team/repo", "refs/remotes/origin/a?b"), ("git.example/team/repo", "refs/remotes/origin/a b"),
        ("git.example/team/repo", "refs/remotes/origin/main.lock"), ("git.example/team/repo", "refs/remotes/origin/.hidden"),
        ("git.example/team/repo", "refs/remotes/origin/main@{1}"),
    ] {
        let request = noli_ui_api::PreferencesApply { expected: before.revision.clone(), scope: noli_ui_api::PreferenceScope::ThisMachine,
            edits: remote_preference_edits(&[("git.example/another/repository", "refs/remotes/origin/main"), (repository, reference)]) };
        let Outcome::Err { error } = client.call(mutate(UiCommand::PreferencesApply { request })).await else { panic!("invalid preference accepted") };
        assert_eq!(error.class, ErrorClass::Input);
        assert_eq!(error.code, "preferences.invalid");
        assert_eq!(preferences_get(&mut client).await, before);
        let UiCommandResult::SettingsGet(after) = client.ok(read(UiCommand::SettingsGet)).await else { panic!("settings.get") };
        assert_eq!(after, effective);
    }
}

#[tokio::test]
async fn source_only_preferences_reach_the_latest_stream_without_changing_effective_settings() {
    let server = Server::start().await;
    let mut writer = Client::connect(&server.socket()).await;
    let mut reader = Client::connect(&server.socket()).await;
    let UiCommandResult::SettingsGet(before) = writer.ok(read(UiCommand::SettingsGet)).await else { panic!("settings.get") };
    let id = reader.id();
    reader.send(&ClientMessage::Open { id, stream: StreamRequest::Preferences, credit: 0 }).await;
    reader.ok(read(UiCommand::PreferencesGet)).await;
    let key = noli_ui_api::PreferenceKey::RefreshIntervalSecs;
    preference_edits(&mut writer, vec![noli_ui_api::PreferenceEdit { key: key.clone(), change: noli_ui_api::PreferenceChange::Default }]).await;
    let expected = preference_edits(&mut writer, vec![noli_ui_api::PreferenceEdit { key: key.clone(), change: noli_ui_api::PreferenceChange::Inherit }]).await;
    reader.ok(read(UiCommand::PreferencesGet)).await;
    reader.send(&ClientMessage::Credit { id, frames: 1 }).await;
    let ServerMessage::Items { id: observed, items } = reader.recv().await else { panic!("missing preference frame") };
    assert_eq!(observed, id);
    let [StreamItem::Preferences(snapshot)] = items.as_slice() else { panic!("unexpected preference frame") };
    assert_eq!(snapshot, &expected);
    assert!(snapshot.entries.iter().find(|entry| entry.key == key).unwrap().local.is_none());
    let UiCommandResult::SettingsGet(after) = writer.ok(read(UiCommand::SettingsGet)).await else { panic!("settings.get") };
    assert_eq!(after, before);
    reader.send(&ClientMessage::Cancel { id }).await;
    let ServerMessage::End { id: ended, end } = reader.recv().await else { panic!("preference stream did not cancel") };
    assert_eq!(ended, id);
    assert_eq!(end, StreamEnd::Cancelled);
}

fn settings() -> ThreadSettings {
    ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None,
    thinking: None,
    profile: None, }
}

/// Adds a project in a new folder and returns its first thread's id.
async fn add_project(client: &mut Client, path: String) -> String {
    match client
        .ok(mutate(UiCommand::ProjectsAdd {
            source: ProjectSource::LocalFolder { path, create: true },
            settings: settings(),
        }))
        .await
    {
        UiCommandResult::ProjectsAdd(added) => added.thread.expect("thread").id,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn child_history_is_captured_before_view_and_readable_after_server_restart() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ServerPaths::new(dir.path().join("srv"), dir.path().join("data"));
    support::managed_selection(&paths.data);
    let agent = Arc::new(FakeAgent::new());
    let captured_agent = agent.clone();
    let mut capabilities = FakeAgent::default_capabilities();
    capabilities.set(noli_protocol::Capability::SlashCommands, noli_protocol::CapabilityState::Available { detail: "smoke".into() });
    agent.set_capabilities(capabilities);
    let running = noli_server::start(Config { paths: paths.clone(), secret_store: SecretStoreKind::File, limits: Limits::DEFAULT,
        agent: Some(Arc::new(move |_| captured_agent.clone())) }).await.unwrap();
    let mut client = Client::connect(&paths.socket()).await;
    let thread = add_project(&mut client, dir.path().join("project").display().to_string()).await;
    client.ok(read(UiCommand::SessionCommands { thread_id: thread.clone() })).await;
    let roster: noli_protocol::AgentsListResult = serde_json::from_value(serde_json::json!({
        "agents":[{"id":"unopened","agent":"task","status":"completed","state":"idle","kind":"sub","live":true,"streaming":false,
            "tool_count":0,"tokens":0,"cost":0,"duration_ms":0}],
        "capabilities":{},"discovery":{"status":"not_requested","reason":null,"detail":"","restored":[],"pending":[]},"definitions":[]
    })).unwrap();
    let output = noli_protocol::AgentOutput { agent_id: "unopened".into(), text: "Stored before viewing 🐝".into(),
        spans: vec![noli_protocol::AgentOutputSpan { id: "native-reply".into(), role: "assistant".into(), tool: None, created_ms: 42, start: 0, end: 24 }], next_offset: None };
    agent.queue_result(noli_adapter_fake::OpKind::AgentsOutput, Ok(OperationResult::AgentsOutput { output: output.clone(), revision: None }));
    agent.push_event(AgentEvent::Ext { ext: noli_protocol::ExtEvent::OmpAgentControls { controls: roster } });
    let core = noli_core::Core::open(&paths.database()).unwrap();
    tokio::time::timeout(WAIT, async {
        loop {
            let binding = core.thread(&noli_core::ThreadId::new(&thread)).unwrap().binding_id.unwrap();
            if core.child_output(&noli_core::ThreadId::new(&thread), &noli_core::BindingId::new(binding), "unopened", None, 200).unwrap().is_some() { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    // No child-output request occurred before the server-owned snapshot.
    client.ok(mutate(UiCommand::SessionStop { thread_id: thread.clone() })).await;
    drop(client);
    running.shutdown(); running.wait().await.unwrap(); drop(core);
    let restarted_agent = Arc::new(FakeAgent::new());
    let factory_agent = restarted_agent.clone();
    let restarted = noli_server::start(Config { paths: paths.clone(), secret_store: SecretStoreKind::File, limits: Limits::DEFAULT,
        agent: Some(Arc::new(move |_| factory_agent.clone())) }).await.unwrap();
    let mut client = Client::connect(&paths.socket()).await;
    let saved = client.ok(read(UiCommand::AgentsOutput { thread_id: thread.clone(), agent_id: "unopened".into(), offset: None, limit: None })).await;
    assert_eq!(saved, UiCommandResult::AgentsOutput(output));
    let UiCommandResult::AgentsList(roster) = client.ok(read(UiCommand::AgentsList { thread_id: thread.clone(), persisted: None })).await else { panic!("roster"); };
    assert_eq!(roster.agents[0].id, "unopened");
    assert!(!roster.agents[0].live);
    assert!(restarted_agent.received().is_empty());
    client.ok(mutate(UiCommand::ThreadsDelete { thread_id: thread })).await;
    drop(client); restarted.shutdown(); restarted.wait().await.unwrap();
}

#[tokio::test]
async fn project_icon_reads_registered_root_over_authenticated_rpc() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let folder = server.folder("icon-project");
    std::fs::create_dir(&folder).unwrap();
    let UiCommandResult::ProjectsAdd(added) = client.ok(mutate(UiCommand::ProjectsAdd {
        source: ProjectSource::LocalFolder { path: folder.clone(), create: false },
        settings: settings(),
    })).await else { panic!("project result"); };
    let command = UiCommand::ProjectsIcon { project_id: added.project.id.clone() };
    assert_eq!(client.ok(read(command.clone())).await, UiCommandResult::ProjectsIcon(None));
    std::fs::write(Path::new(&folder).join("logo.svg"), b"<svg/>").unwrap();
    let UiCommandResult::ProjectsIcon(Some(icon)) = client.ok(read(command.clone())).await else {
        panic!("icon result");
    };
    assert_eq!(icon.path, "logo.svg");
    assert!(icon.data_url.starts_with("data:image/png;base64,"));
    assert_eq!(icon.variants.len(), 8);
    let mut unauthenticated = Client { ws: connect_raw(&server.socket()).await, next: 1 };
    let mut unauthenticated_hello = hello(noli_wire::WIRE_VERSION);
    if let ClientMessage::Hello { credential, .. } = &mut unauthenticated_hello {
        *credential = Some(noli_wire::Credential::Bearer { token: "dummy-unissued-icon-cache-token".into() });
    }
    unauthenticated.send(&unauthenticated_hello).await;
    assert!(matches!(unauthenticated.recv().await, ServerMessage::Refused { .. }), "cache replication requires an authenticated connection");
    drop(unauthenticated);
    let cache = UiCommand::ProjectsIconCache { project_id: added.project.id.clone(), asset: icon.clone(), replaces_source_hash: None, removed: None };
    assert_eq!(cache.meta().scope, noli_ui_api::Scope::Read);
    assert_eq!(client.ok(read(cache.clone())).await, UiCommandResult::ProjectsIconCache(false), "checkout source remains authoritative");
    let Outcome::Err { error } = client.call(mutate(cache.clone())).await else { panic!("cache refresh cannot carry a mutation receipt"); };
    assert_eq!(error.class, ErrorClass::Input);
    let expected = CommandRequest { command_id: None, expected: Some(added.project.revision), command: cache };
    let Outcome::Err { error } = client.call(expected).await else { panic!("cache refresh cannot carry revision preconditions"); };
    assert_eq!(error.class, ErrorClass::Input);
    assert_eq!(client.ok(read(command.clone())).await, UiCommandResult::ProjectsIcon(Some(icon)), "cache RPC does not change checkout discovery");
    let Outcome::Err { error } = client.call(mutate(command)).await else { panic!("read envelope rejected"); };
    assert_eq!(error.class, ErrorClass::Input);
    let peer_folder = server.folder("icon-peer");
    std::fs::create_dir(&peer_folder).unwrap();
    for path in [&folder, &peer_folder] {
        for args in [vec!["init"], vec!["remote", "add", "origin", "https://github.com/icon-fixture/repository.git"]] {
            assert!(std::process::Command::new("git").arg("-C").arg(path).args(args).output().unwrap().status.success());
        }
    }
    // Local registration reconciles the repository identity in the background; rescan forces it.
    let UiCommandResult::ProjectsAdd(peer) = client.ok(mutate(UiCommand::ProjectsAdd { source: ProjectSource::LocalFolder { path: peer_folder.clone(), create: false }, settings: settings() })).await else { panic!("peer project"); };
    let UiCommandResult::ProjectsIcon(Some(asset)) = client.ok(read(UiCommand::ProjectsIcon { project_id: added.project.id.clone() })).await else { panic!("source icon"); };
    client.ok(read(UiCommand::ServerRescan)).await;
    let import = UiCommand::ProjectsIconCache { project_id: peer.project.id.clone(), asset: asset.clone(), replaces_source_hash: None, removed: None };
    assert_eq!(client.ok(read(import.clone())).await, UiCommandResult::ProjectsIconCache(true));
    assert_eq!(client.ok(read(import)).await, UiCommandResult::ProjectsIconCache(true), "blind resend is idempotent");
    assert_eq!(client.ok(read(UiCommand::ProjectsIcon { project_id: peer.project.id.clone() })).await, UiCommandResult::ProjectsIcon(Some(asset.clone())));
    assert_eq!(client.ok(read(UiCommand::ProjectsIconCache { project_id: peer.project.id.clone(), asset: asset.clone(), replaces_source_hash: None, removed: Some(true) })).await, UiCommandResult::ProjectsIconCache(false), "another checkout's authoritative source protects the shared hash");
    assert_eq!(client.ok(read(UiCommand::ProjectsIcon { project_id: peer.project.id })).await, UiCommandResult::ProjectsIcon(Some(asset)));
    drop(client);
    server.running.as_ref().unwrap().shutdown();
    server.running.unwrap().wait().await.unwrap();
}

#[tokio::test]
async fn workspace_file_reference_search_runs_on_authenticated_owning_server() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let folder = server.folder("file-reference-project");
    let thread = add_project(&mut client, folder.clone()).await;
    std::fs::create_dir_all(Path::new(&folder).join("docs")).unwrap();
    std::fs::write(Path::new(&folder).join("docs/My notes (draft).md"), "reference body").unwrap();
    let command = UiCommand::WorkspaceSearchFiles { thread_id: thread.clone(), query: "notes".into() };
    // The walk has a 200 ms wall-clock budget: a server stalled during it
    // returns what it found so far, marked truncated. That is still only
    // matches; ask again until the server reports a complete walk.
    let deadline = tokio::time::Instant::now() + WAIT;
    let result = loop {
        let UiCommandResult::WorkspaceSearchFiles(result) = client.ok(read(command.clone())).await else {
            panic!("workspace search result");
        };
        if !result.truncated { break result; }
        assert!(result.paths.iter().all(|path| path == "docs/My notes (draft).md"), "{result:?}");
        assert!(tokio::time::Instant::now() < deadline, "the search never completed: {result:?}");
    };
    assert_eq!(result.paths, ["docs/My notes (draft).md"]);
    let summary = task_dismiss_snapshot(&mut client, &thread).await;
    assert!(summary.binding_id.is_none(), "file discovery must not start OMP");
    let Outcome::Err { error } = client.call(mutate(command)).await else { panic!("read envelope required"); };
    assert_eq!(error.class, ErrorClass::Input);
    drop(client);
    server.running.as_ref().unwrap().shutdown();
    server.running.unwrap().wait().await.unwrap();
}

async fn task_dismiss_snapshot(client: &mut Client, thread: &str) -> noli_ui_api::ThreadSummary {
    let id = client.id();
    client.send(&ClientMessage::Open {
        id, stream: StreamRequest::Thread { thread_id: thread.into(), after: None }, credit: 1_000,
    }).await;
    let mut summary = None;
    loop {
        if let ServerMessage::Items { id: got, items } = client.recv().await
            && got == id
        {
            for item in items {
                match item {
                    StreamItem::Thread(noli_ui_api::ThreadItem::Snapshot { snapshot, .. }) => summary = Some(snapshot.thread),
                    StreamItem::Thread(noli_ui_api::ThreadItem::Summary { thread, .. }) => summary = Some(thread),
                    StreamItem::Thread(noli_ui_api::ThreadItem::Synced { .. }) => return summary.expect("thread snapshot"),
                    _ => {}
                }
            }
        }
    }
}

#[tokio::test]
async fn task_dismiss_syncs_two_clients_and_survives_server_restart() {
    let mut server = Server::start().await;
    let mut actor = Client::connect(&server.socket()).await;
    let thread = add_project(&mut actor, server.folder("shared-task-dismissal")).await;
    actor.ok(mutate(UiCommand::TurnsSend {
        thread_id: thread.clone(), turn_id: uuid::Uuid::now_v7().to_string(), text: "Start session".into(), images: vec![], delivery: PromptDelivery::Prompt,
        context_source: None,
    })).await;
    let mut peer = Client::connect(&server.socket()).await;
    // turns.send acknowledges durable acceptance; the session starts afterwards.
    let deadline = tokio::time::Instant::now() + WAIT;
    let initial = loop {
        let snapshot = task_dismiss_snapshot(&mut peer, &thread).await;
        if snapshot.binding_id.is_some() { break snapshot; }
        assert!(tokio::time::Instant::now() < deadline, "the accepted prompt never started a session");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(initial.presentation.dismissed_task_lists.is_empty());
    let binding_id = initial.binding_id.expect("started binding");
    let tasks = vec![noli_ui_api::TaskListItem { phase: "Work".into(), text: "Shared task".into() }];
    let UiCommandResult::ThreadsDismissTasks(updated) = actor.ok(mutate(UiCommand::ThreadsDismissTasks {
        thread_id: thread.clone(), binding_id: binding_id.clone(), tasks: tasks.clone(),
    })).await else { panic!("dismiss result"); };
    assert_eq!(updated.presentation.dismissed_task_lists, vec![noli_ui_api::TaskListDismissal { binding_id, tasks }]);
    loop {
        if let ServerMessage::Items { items, .. } = peer.recv().await {
            if items.into_iter().any(|item| matches!(item,
                StreamItem::Thread(noli_ui_api::ThreadItem::Summary { thread: summary, .. })
                    if summary.presentation == updated.presentation)) { break; }
        }
    }
    let mut reconnect = Client::connect(&server.socket()).await;
    assert_eq!(task_dismiss_snapshot(&mut reconnect, &thread).await.presentation, updated.presentation);
    drop((actor, peer, reconnect));
    server.restart().await;
    let mut fresh = Client::connect(&server.socket()).await;
    assert_eq!(task_dismiss_snapshot(&mut fresh, &thread).await.presentation, updated.presentation);
    drop(fresh);
    server.running.as_ref().unwrap().shutdown();
    server.running.unwrap().wait().await.unwrap();
}

#[tokio::test]
async fn durable_queue_syncs_two_rpc_clients_rejects_stale_edits_and_survives_restart() {
    use noli_ui_api::{ImageAttachment, MessageQueue, QueueHold, QueuedMessage, ThreadItem};

    async fn open_queue(client: &mut Client, thread: &str) -> (RequestId, MessageQueue) {
        let id = client.id();
        client.send(&ClientMessage::Open {
            id, stream: StreamRequest::Thread { thread_id: thread.into(), after: None }, credit: 1_000,
        }).await;
        let mut queue = None;
        loop {
            if let ServerMessage::Items { id: got, items } = client.recv().await && got == id {
                for item in items {
                    match item {
                        StreamItem::Thread(ThreadItem::Snapshot { snapshot, .. }) => queue = Some(snapshot.queued),
                        StreamItem::Thread(ThreadItem::Queued { queue: next, .. }) => queue = Some(next),
                        StreamItem::Thread(ThreadItem::Synced { .. }) => return (id, queue.expect("queue snapshot")),
                        _ => {}
                    }
                }
            }
        }
    }

    async fn queue_at(client: &mut Client, stream: RequestId, revision: u64) -> MessageQueue {
        loop {
            if let ServerMessage::Items { id, items } = client.recv().await && id == stream {
                for item in items {
                    if let StreamItem::Thread(ThreadItem::Queued { queue, .. }) = item && queue.revision >= revision { return queue; }
                }
            }
        }
    }

    let mut server = Server::start().await;
    let mut writer = Client::connect(&server.socket()).await;
    let thread = add_project(&mut writer, server.folder("durable-shared-queue")).await;
    drop(writer);
    let running = server.running.take().unwrap();
    running.shutdown();
    running.wait().await.unwrap();
    let image = ImageAttachment {
        name: "queued.png".into(), mime_type: "image/png".into(),
        data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=".into(),
    };
    let first = uuid::Uuid::now_v7().to_string();
    let second = uuid::Uuid::now_v7().to_string();
    {
        let core = noli_core::Core::open(&server.paths.database()).unwrap();
        core.decide(&noli_core::ThreadId::new(&thread), &[
            noli_core::DecidedEvent::QueuedMessageAdded { message: QueuedMessage {
                id: first.clone(), text: "duplicate queue text".into(), context_source: None,
                images: vec![image.clone()], created_ms: 1, updated_ms: 1,
            } },
            noli_core::DecidedEvent::MessageQueueHeld { reason: QueueHold::Stopped },
        ]).unwrap();
    }
    server.running = Some(launch_with(&server.paths, server.gate.clone(), server.limits.clone()).await.unwrap());
    let mut writer = Client::connect(&server.socket()).await;
    let mut one = Client::connect(&server.socket()).await;
    let mut two = Client::connect(&server.socket()).await;
    let (one_stream, initial) = open_queue(&mut one, &thread).await;
    let (two_stream, peer_initial) = open_queue(&mut two, &thread).await;
    assert_eq!(initial, peer_initial);
    assert!(initial.held.is_some());
    assert_eq!(initial.items[0].images, vec![image.clone()]);
    let UiCommandResult::QueuedAdd(added) = writer.ok(mutate(UiCommand::QueuedAdd {
        thread_id: thread.clone(), id: second.clone(), text: "duplicate queue text".into(),
        context_source: None, images: vec![image.clone()],
    })).await else { panic!("queued.add") };
    let observed = queue_at(&mut one, one_stream, added.revision).await;
    assert_eq!(observed, queue_at(&mut two, two_stream, added.revision).await);
    assert_eq!(observed.items.iter().map(|item| &item.id).collect::<Vec<_>>(), vec![&first, &second]);
    writer.ok(mutate(UiCommand::QueuedMove {
        thread_id: thread.clone(), id: second.clone(), expected_revision: observed.revision, before_id: Some(first.clone()),
    })).await;
    let moved = queue_at(&mut one, one_stream, observed.revision + 1).await;
    assert_eq!(moved, queue_at(&mut two, two_stream, observed.revision + 1).await);
    assert_eq!(moved.items.iter().map(|item| &item.id).collect::<Vec<_>>(), vec![&second, &first]);
    let Outcome::Err { error } = two.call(mutate(UiCommand::QueuedEdit {
        thread_id: thread.clone(), id: first.clone(), expected_revision: observed.revision,
        text: "stale overwrite".into(), context_source: None, images: vec![],
    })).await else { panic!("stale queue edit must be rejected") };
    assert_eq!(error.class, ErrorClass::Conflict);
    drop(writer); drop(one); drop(two);
    server.restart().await;
    let mut one = Client::connect(&server.socket()).await;
    let mut two = Client::connect(&server.socket()).await;
    let (_, recovered) = open_queue(&mut one, &thread).await;
    let (_, peer_recovered) = open_queue(&mut two, &thread).await;
    assert_eq!(recovered, peer_recovered);
    assert!(recovered.held.is_some(), "restart never silently resumes the queue");
    assert_eq!(recovered.items, moved.items);
    assert!(recovered.items.iter().all(|item| item.images == vec![image.clone()]));
}

/// Positions of the shell items in one frame; `Synced` and snapshot
/// items are reported separately.
#[derive(Debug, Default)]
struct ShellLog {
    positions: Vec<Cursor>,
    snapshot: Option<(SnapshotReason, Cursor)>,
    synced: Option<Cursor>,
}

impl ShellLog {
    fn apply(&mut self, items: Vec<StreamItem>) {
        for item in items {
            let StreamItem::Shell(item) = item else {
                panic!("not a shell item: {item:?}");
            };
            match item {
                ShellItem::Snapshot {
                    reason, position, ..
                } => self.snapshot = Some((reason, position)),
                ShellItem::Synced { position } => self.synced = Some(position),
                ShellItem::Project { position, .. }
                | ShellItem::ProjectRemoved { position, .. }
                | ShellItem::Thread { position, .. }
                | ShellItem::ThreadRemoved { position, .. }
                | ShellItem::ThreadDeleted { position, .. }
                | ShellItem::CloneFinished { position, .. } => self.positions.push(position),
            }
        }
    }

    fn last(&self) -> Cursor {
        self.positions
            .iter()
            .copied()
            .chain(self.synced)
            .chain(self.snapshot.map(|s| s.1))
            .max()
            .unwrap_or_default()
    }
}

/// Opens a shell stream and reads until `synced`.
async fn open_shell(client: &mut Client, after: Option<Cursor>) -> (RequestId, ShellLog) {
    let id = client.id();
    client
        .send(&ClientMessage::Open {
            id,
            stream: StreamRequest::Shell { after },
            credit: 1_000,
        })
        .await;
    let mut log = ShellLog::default();
    while log.synced.is_none() {
        match client.recv().await {
            ServerMessage::Items { id: got, items } if got == id => log.apply(items),
            ServerMessage::End { id: got, end } if got == id => panic!("ended: {end:?}"),
            _ => {}
        }
    }
    (id, log)
}
#[tokio::test]
#[cfg_attr(windows, ignore = "the terminal script is POSIX shell (stty, printf, read); tests/terminal_windows.rs covers ConPTY")]
async fn terminal_input_is_ephemeral_and_runtime_sequenced_over_authenticated_rpc() {
    let server = Server::start().await;
    // Unix same-UID authentication is exercised by Client::connect/Welcome.
    let mut client = Client::connect(&server.socket()).await;
    let thread_id = add_project(&mut client, server.folder("terminal-security")).await;
    let UiCommandResult::TerminalOpen(opened) = client.ok(mutate(UiCommand::TerminalOpen {
        thread_id, cols: 80, rows: 24, shell_integration: true,
    })).await else { panic!("terminal open result"); };
    let terminal_id = opened.terminal_id;
    let db = rusqlite::Connection::open(server.paths.database()).unwrap();
    let before: i64 = db.query_row("SELECT count(*) FROM rpc_receipts", [], |r| r.get(0)).unwrap();
    let setup = b"stty -echo; printf 'READY_%s\\n' AUDIT; IFS= read -r value; printf 'DONE_%s\\n' AUDIT; stty echo\n".to_vec();
    client.ok(read(UiCommand::TerminalWrite { terminal_id: terminal_id.clone(), sequence: 1, data: setup })).await;
    let mut offset = 0;
    let deadline = tokio::time::Instant::now() + WAIT;
    let mut output = String::new();
    loop {
        let UiCommandResult::TerminalRead(frame) = client.ok(read(UiCommand::TerminalRead {
            terminal_id: terminal_id.clone(), after: offset,
        })).await else { panic!("read result"); };
        offset = frame.offset;
        output.push_str(&frame.data);
        if output.contains("READY_AUDIT") { break; }
        assert!(tokio::time::Instant::now() < deadline, "no-echo prompt did not become ready");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Dummy marker only; never use real credentials in this regression.
    let dummy = "dummy-audit-input-7a17";
    let input = UiCommand::TerminalWrite {
        terminal_id: terminal_id.clone(), sequence: 2, data: format!("{dummy}\n").into_bytes(),
    };
    for _ in 0..2 {
        let UiCommandResult::TerminalWrite(ack) = client.ok(read(input.clone())).await else { panic!("write result"); };
        assert_eq!(ack.sequence, 2);
    }
    let mut subsequent = String::new();
    loop {
        let UiCommandResult::TerminalRead(frame) = client.ok(read(UiCommand::TerminalRead {
            terminal_id: terminal_id.clone(), after: offset,
        })).await else { panic!("read result"); };
        offset = frame.offset;
        assert_eq!(frame.input_sequence, 2);
        subsequent.push_str(&frame.data);
        if subsequent.contains("DONE_AUDIT") { break; }
        assert!(tokio::time::Instant::now() < deadline, "no-echo read did not complete");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!subsequent.contains(dummy), "dummy no-echo input was echoed");
    let mismatch = UiCommand::TerminalWrite { terminal_id: terminal_id.clone(), sequence: 2, data: b"different\n".to_vec() };
    assert!(matches!(client.call(read(mismatch)).await, Outcome::Err { error } if error.class == ErrorClass::Conflict));
    drop(client);
    let mut client = Client::connect(&server.socket()).await;
    let UiCommandResult::TerminalRead(reconnected) = client.ok(read(UiCommand::TerminalRead {
        terminal_id: terminal_id.clone(), after: offset,
    })).await else { panic!("reconnected read result"); };
    assert_eq!(reconnected.input_sequence, 2, "sequence survives connection replacement");
    // A retained identical frame may explicitly be resolved after reconnect.
    let UiCommandResult::TerminalWrite(ack) = client.ok(read(input)).await else { panic!("write result"); };
    assert_eq!(ack.sequence, 2);
    let UiCommandResult::TerminalInterrupt(ack) = client.ok(read(UiCommand::TerminalInterrupt {
        terminal_id: terminal_id.clone(), sequence: 3,
    })).await else { panic!("interrupt result"); };
    assert_eq!(ack.sequence, 3);
    let after: i64 = db.query_row("SELECT count(*) FROM rpc_receipts", [], |r| r.get(0)).unwrap();
    assert_eq!(after, before, "terminal input must not create durable receipts");
    let retained: i64 = db.query_row(
        "SELECT count(*) FROM rpc_receipts WHERE instr(fingerprint, ?1) > 0 OR instr(COALESCE(outcome, ''), ?1) > 0",
        [dummy], |r| r.get(0),
    ).unwrap();
    assert_eq!(retained, 0, "dummy input was retained in a receipt");
    client.ok(mutate(UiCommand::TerminalClose { terminal_id })).await;
}

/// A terminal stream as a renderer would apply it, plus the results of
/// requests that arrived meanwhile.
struct Term {
    id: RequestId,
    text: String,
    /// The end of the output applied.
    offset: Option<u64>,
    /// Every reset/output item in order: (echo fence, start, data); resets
    /// have no fence.
    outputs: Vec<(Option<u64>, u64, String)>,
    state: Option<TerminalInputState>,
    exited: Option<u64>,
    ended: Option<StreamEnd>,
    results: std::collections::HashMap<RequestId, Outcome>,
    /// The discipline of every `output` item, with its data.
    disciplines: Vec<(noli_ui_api::TerminalDiscipline, String)>,
}

impl Term {
    async fn open(client: &mut Client, terminal_id: &str, after: Option<u64>, credit: u32) -> Self {
        let id = client.id();
        client.send(&ClientMessage::Open {
            id,
            stream: StreamRequest::Terminal { terminal_id: terminal_id.into(), after: after.map(Cursor) },
            credit,
        }).await;
        Self {
            id, text: String::new(), offset: after, outputs: Vec::new(), state: None,
            exited: None, ended: None, results: std::collections::HashMap::new(), disciplines: Vec::new(),
        }
    }

    async fn handle(&mut self, client: &mut Client, message: ServerMessage) {
        match message {
            ServerMessage::Items { id, items } if id == self.id => {
                for item in items {
                    let StreamItem::Terminal(item) = item else { panic!("not a terminal item: {item:?}") };
                    assert!(self.exited.is_none(), "{item:?} after exited");
                    match item {
                        TerminalItem::Reset { offset, data, .. } => {
                            self.outputs.push((None, offset.0 - data.len() as u64, data.clone()));
                            self.text = data;
                            self.offset = Some(offset.0);
                        }
                        TerminalItem::Output { offset, data, echo_fence, discipline } => {
                            self.disciplines.push((discipline, data.clone()));
                            let start = offset.0 - data.len() as u64;
                            assert_eq!(Some(start), self.offset, "output must continue exactly where the last ended");
                            self.outputs.push((Some(echo_fence), start, data.clone()));
                            self.text.push_str(&data);
                            self.offset = Some(offset.0);
                        }
                        TerminalItem::Input(state) => self.state = Some(state),
                        TerminalItem::Exited { offset } => {
                            assert_eq!(Some(offset.0), self.offset, "exit comes after all output");
                            self.exited = Some(offset.0);
                        }
                    }
                }
                client.send(&ClientMessage::Credit { id: self.id, frames: 1 }).await;
            }
            ServerMessage::End { id, end } if id == self.id => self.ended = Some(end),
            ServerMessage::Result { id, outcome } => {
                self.results.insert(id, outcome);
            }
            _ => {}
        }
    }

    async fn until(&mut self, client: &mut Client, what: &str, done: impl Fn(&Self) -> bool) {
        tokio::time::timeout(WAIT, async {
            while !done(self) {
                let message = client.recv().await;
                self.handle(client, message).await;
            }
        }).await.unwrap_or_else(|_| panic!("timed out waiting for {what}: {:?}", self.text));
    }

    /// Applies whatever arrives for `quiet`.
    async fn drain(&mut self, client: &mut Client, quiet: Duration) {
        while let Ok(frame) = tokio::time::timeout(quiet, client.ws.next()).await {
            let Message::Text(text) = frame.expect("open").expect("frame") else { continue };
            match noli_wire::decode(&text).expect("decode") {
                ServerMessage::Ping { nonce } => client.send(&ClientMessage::Pong { nonce }).await,
                message => self.handle(client, message).await,
            }
        }
    }

    async fn call(&mut self, client: &mut Client, command: UiCommand) -> Outcome {
        let id = client.request(read(command)).await;
        self.until(client, "a result", move |t| t.results.contains_key(&id)).await;
        self.results.remove(&id).expect("result")
    }

    async fn write(&mut self, client: &mut Client, terminal_id: &str, sequence: u64, data: &[u8]) {
        let outcome = self.call(client, UiCommand::TerminalWrite {
            terminal_id: terminal_id.into(), sequence, data: data.to_vec(),
        }).await;
        assert!(matches!(outcome, Outcome::Ok { .. }), "{outcome:?}");
    }

    fn settled(&self) -> u64 {
        self.state.map_or(0, |s| s.settled)
    }

    /// Replaces the account login shell with a clean `/bin/sh` and waits for
    /// its prompt over this stream, which needs credit. Login-shell startup
    /// (profile/rc files, runner hooks) can take seconds on a loaded runner,
    /// so budgets start after this. The prompt is written split so the
    /// echoed command never matches it.
    async fn fixture_shell(&mut self, client: &mut Client, terminal_id: &str, sequence: u64) {
        self.write(client, terminal_id, sequence, b"exec env ENV= PS1='RPC_''FIXTURE> ' /bin/sh -i\n").await;
        self.until(client, "the fixture shell", |t| t.text.ends_with(FIXTURE_PROMPT)).await;
    }
}

/// The prompt of [`Term::fixture_shell`].
const FIXTURE_PROMPT: &str = "RPC_FIXTURE> ";

async fn open_terminal(client: &mut Client, server: &Server, name: &str) -> String {
    let thread_id = add_project(client, server.folder(name)).await;
    let UiCommandResult::TerminalOpen(opened) = client.ok(mutate(UiCommand::TerminalOpen {
        thread_id, cols: 80, rows: 24, shell_integration: true,
    })).await else { panic!("terminal open result"); };
    opened.terminal_id
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the fixture shell is /bin/sh; tests/terminal_windows.rs covers ConPTY")]
async fn terminal_stream_pushes_output_without_reads() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let terminal_id = open_terminal(&mut client, &server, "terminal-push").await;
    let mut term = Term::open(&mut client, &terminal_id, Some(0), 16).await;
    // Only writes: every byte of output arrives by push.
    let opened = tokio::time::Instant::now();
    term.fixture_shell(&mut client, &terminal_id, 1).await;
    let startup = opened.elapsed();
    let ready = term.text.len();
    let written = tokio::time::Instant::now();
    // One budget covers the write's acknowledgement and the pushed output:
    // the write consumes stream items while it waits, so PUSH_OK may land there.
    tokio::time::timeout(Duration::from_secs(2), async {
        term.write(&mut client, &terminal_id, 2, b"printf 'PUSH_%s\\n' OK\n").await;
        term.until(&mut client, "PUSH_OK", |t| t.text[ready..].contains("PUSH_OK")).await;
    })
    .await
    .expect("written and pushed within 2 s");
    eprintln!("terminal push: shell startup {startup:?}, write sent → output pushed {:?}", written.elapsed());
    assert_eq!(term.outputs[0].1, 0, "a stream after 0 starts with output at 0, not a reset");
    assert!(term.outputs.iter().all(|o| o.0.is_some()));
    let id = client.request(mutate(UiCommand::TerminalClose { terminal_id })).await;
    term.until(&mut client, "the close", move |t| t.results.contains_key(&id)).await;
    assert!(matches!(term.results[&id], Outcome::Ok { .. }));
    term.until(&mut client, "the end", |t| t.ended.is_some()).await;
    assert!(matches!(&term.ended, Some(StreamEnd::Failed { error }) if error.code == "terminal.missing"), "{:?}", term.ended);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the terminal script is POSIX shell (printf); tests/terminal_windows.rs covers ConPTY")]
async fn terminal_stream_resumes_by_offset_without_duplication() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let terminal_id = open_terminal(&mut client, &server, "terminal-resume").await;
    let mut first = Term::open(&mut client, &terminal_id, None, 16).await;
    first.write(&mut client, &terminal_id, 1, b"printf 'RES_%s\\n' ONE\n").await;
    first.until(&mut client, "RES_ONE", |t| t.text.contains("RES_ONE")).await;
    let resumed_at = first.offset.expect("offset");
    assert!(first.outputs[0].0.is_none(), "a fresh stream starts with a reset");
    drop(client);

    let mut client = Client::connect(&server.socket()).await;
    let mut second = Term::open(&mut client, &terminal_id, Some(resumed_at), 16).await;
    second.write(&mut client, &terminal_id, 2, b"printf 'RES_%s\\n' TWO\n").await;
    second.until(&mut client, "RES_TWO", |t| t.text.contains("RES_TWO")).await;
    let (fence, start, _) = &second.outputs[0];
    assert!(fence.is_some(), "a resumed stream doesn't reset");
    assert_eq!(*start, resumed_at);

    let Outcome::Ok { result: UiCommandResult::TerminalRead(all) } = second.call(&mut client, UiCommand::TerminalRead {
        terminal_id: terminal_id.clone(), after: 0,
    }).await else { panic!("read") };
    second.until(&mut client, "the read's offset", |t| t.offset >= Some(all.offset)).await;
    let mut rendered = first.text[..usize::try_from(resumed_at).unwrap()].to_owned();
    rendered.push_str(&second.text);
    assert_eq!(&rendered[..all.data.len()], all.data, "the two streams together are the PTY's output");
    client.ok(mutate(UiCommand::TerminalClose { terminal_id })).await;
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the terminal script is POSIX shell (head, tr, /dev/zero); tests/terminal_windows.rs covers ConPTY")]
async fn terminal_stream_credit_zero_sends_nothing_then_resets_when_pruned() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let terminal_id = open_terminal(&mut client, &server, "terminal-pruned").await;
    let mut term = Term::open(&mut client, &terminal_id, Some(0), 0).await;
    term.write(&mut client, &terminal_id, 1, b"head -c 1200000 /dev/zero | tr '\\0' x; printf '\\nBIG_%s\\n' DONE\n").await;
    let mut offset = 0;
    let mut tail = String::new();
    tokio::time::timeout(Duration::from_secs(30), async {
        while !tail.contains("BIG_DONE") {
            let Outcome::Ok { result: UiCommandResult::TerminalRead(frame) } = term.call(&mut client, UiCommand::TerminalRead {
                terminal_id: terminal_id.clone(), after: offset,
            }).await else { panic!("read") };
            offset = frame.offset;
            let start = tail.floor_char_boundary(tail.len().saturating_sub(64));
            tail = format!("{}{}", &tail[start..], frame.data);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("big output");
    assert!(offset > 1024 * 1024);
    assert!(term.outputs.is_empty() && term.state.is_none(), "no credit, nothing sent");
    client.send(&ClientMessage::Credit { id: term.id, frames: 4 }).await;
    term.until(&mut client, "the first item", |t| !t.outputs.is_empty()).await;
    let (fence, start, data) = &term.outputs[0];
    assert!(fence.is_none(), "the stream fell behind the ring: reset");
    assert!(*start > 0 && data.len() <= 1024 * 1024);
    assert!(data.contains("BIG_DONE"));
    client.ok(mutate(UiCommand::TerminalClose { terminal_id })).await;
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the fixture shell is /bin/sh; tests/terminal_windows.rs covers ConPTY")]
async fn terminal_stream_reports_settlement_fence_and_discipline() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let terminal_id = open_terminal(&mut client, &server, "terminal-settle").await;
    let mut term = Term::open(&mut client, &terminal_id, None, 64).await;
    // Pin the fixture shell and prompt; runner dotfiles may install slow ZLE
    // hooks which consume input while recovering from Ctrl+C.
    term.fixture_shell(&mut client, &terminal_id, 1).await;
    term.until(&mut client, "the fixture shell's settlement", |t| t.settled() >= 1).await;
    let mut sequence = 2;
    let ready = term.text.len();
    term.write(&mut client, &terminal_id, sequence, b"printf 'READY_%s\\n' OK\n").await;
    term.until(&mut client, "READY_OK and the prompt", |t| t.text[ready..].contains("READY_OK") && t.text.ends_with(FIXTURE_PROMPT) && t.settled() >= 2).await;

    // Echo at the fixture shell's prompt arrives fenced at or after the
    // keystroke. A writer preempted between write and publish may fence one
    // echo lower (the bound is conservative), so allow retries.
    let mut fenced = false;
    for _ in 0..3 {
        sequence += 1;
        let mark = term.outputs.len();
        let s = sequence;
        term.write(&mut client, &terminal_id, s, b"q").await;
        term.until(&mut client, "the echo", move |t| t.outputs[mark..].iter().any(|o| o.2.contains('q')) && t.settled() >= s).await;
        let echo = term.outputs[mark..].iter().find(|o| o.2.contains('q')).expect("echo");
        if echo.0 >= Some(s) { fenced = true; break; }
    }
    assert!(fenced, "echo was never fenced after its keystroke");
    // Clear the typed line.
    sequence += 1;
    let interrupted = term.text.len();
    let Outcome::Ok { .. } = term.call(&mut client, UiCommand::TerminalInterrupt { terminal_id: terminal_id.clone(), sequence }).await else { panic!("interrupt") };
    let s = sequence;
    term.until(&mut client, "the recovered prompt and interrupt settlement", move |t| {
        t.text[interrupted..].contains(FIXTURE_PROMPT) && t.settled() >= s
    }).await;

    // Kernel echo in canonical mode on an idle program: each keystroke
    // settles on its own, with nothing else written, and is not muted.
    // Whether quiet output or the 64 ms cap settles it depends on the
    // measured echo latency, i.e. on machine load, so the quiet rule is
    // proven with injected instants in `terminal::tests` instead.
    sequence += 1;
    term.write(&mut client, &terminal_id, sequence, b"printf 'ECHO_%s\\n' ON; IFS= read -r value; printf 'ECHO_%s\\n' OFF\n").await;
    term.until(&mut client, "a canonical echoing read", |t| {
        t.text.contains("ECHO_ON") && t.state.is_some_and(|s| s.discipline.canonical && s.discipline.echo)
    }).await;
    term.drain(&mut client, Duration::from_millis(200)).await;
    let mut latencies = Vec::new();
    for byte in b"abcdefgh" {
        sequence += 1;
        let s = sequence;
        let started = tokio::time::Instant::now();
        client.request(read(UiCommand::TerminalWrite { terminal_id: terminal_id.clone(), sequence: s, data: vec![*byte] })).await;
        term.until(&mut client, "settlement", move |t| t.settled() >= s).await;
        latencies.push(started.elapsed());
        let state = term.state.expect("state");
        assert!(state.delivered >= s && state.muted < s, "{state:?}");
    }
    latencies.sort();
    let (best, median) = (latencies[0], latencies[latencies.len() / 2]);
    eprintln!("terminal settlement (write sent → settled received), idle canonical echo: min {best:?}, median {median:?}, all {latencies:?}");
    sequence += 1;
    term.write(&mut client, &terminal_id, sequence, b"\n").await;
    term.until(&mut client, "ECHO_OFF", |t| t.text.contains("ECHO_OFF")).await;
    assert!(term.text.contains("abcdefgh\r\nECHO_OFF"), "every keystroke reported unmuted was echoed: {:?}", term.text);

    // A password prompt: canonical without echo; input there is muted.
    let mark = term.text.len();
    sequence += 1;
    term.write(&mut client, &terminal_id, sequence, b"stty -echo; printf 'MUTE_%s\\n' ON; IFS= read -r value; stty echo; printf 'MUTE_%s\\n' OFF\n").await;
    term.until(&mut client, "a no-echo read", |t| {
        t.text.contains("MUTE_ON") && t.state.is_some_and(|s| s.discipline.canonical && !s.discipline.echo)
    }).await;
    // `stty -echo` ran before the printf, so the output carrying the prompt
    // already reports the mode it set.
    let prompt = term.disciplines.iter().find(|(_, data)| data.contains("MUTE_ON")).expect("prompt output");
    assert!(prompt.0.canonical && !prompt.0.echo, "{:?}", prompt.0);
    sequence += 1;
    let s = sequence;
    term.write(&mut client, &terminal_id, s, b"dummy-hidden-4f1c\n").await;
    term.until(&mut client, "muted input", move |t| t.state.is_some_and(|state| state.muted >= s)).await;
    term.until(&mut client, "MUTE_OFF", |t| t.text.contains("MUTE_OFF")).await;
    assert!(!term.text[mark..].contains("dummy-hidden-4f1c"));

    // Echo is back on for the next canonical read.
    sequence += 1;
    term.write(&mut client, &terminal_id, sequence, b"printf 'BACK_%s\\n' ON; IFS= read -r value\n").await;
    term.until(&mut client, "echo on again", |t| {
        t.text.contains("BACK_ON") && t.state.is_some_and(|s| s.discipline.canonical && s.discipline.echo)
    }).await;
    sequence += 1;
    term.write(&mut client, &terminal_id, sequence, b"\n").await;

    // Raw mode isn't canonical.
    sequence += 1;
    term.write(&mut client, &terminal_id, sequence, b"stty raw -echo; printf 'RAW_%s\\n' ON; od -An -tx1 -N 1; stty sane; printf 'RAW_%s\\n' OFF\n").await;
    term.until(&mut client, "raw mode", |t| {
        t.text.contains("RAW_ON") && t.state.is_some_and(|s| !s.discipline.canonical)
    }).await;
    sequence += 1;
    term.write(&mut client, &terminal_id, sequence, b"x").await;
    term.until(&mut client, "RAW_OFF", |t| t.text.contains("RAW_OFF")).await;
    client.ok(mutate(UiCommand::TerminalClose { terminal_id })).await;
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the terminal script is POSIX shell (stty, printf, read); tests/terminal_windows.rs covers ConPTY")]
async fn terminal_stream_reports_the_prompt_echo_mode_with_its_output() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let terminal_id = open_terminal(&mut client, &server, "terminal-password").await;
    let mut term = Term::open(&mut client, &terminal_id, None, 64).await;
    term.write(&mut client, &terminal_id, 1, b"printf 'PW_%s\\n' READY\n").await;
    term.until(&mut client, "PW_READY", |t| t.text.contains("PW_READY")).await;
    term.drain(&mut client, Duration::from_millis(300)).await;
    // No input item is waited for: the prompt's own output must say echo is
    // off. Several rounds, so a fast prompt can't hide a stale sample.
    for round in 0..5 {
        let mark = term.disciplines.len();
        let command = format!("stty -echo; printf '%s_%s: ' Pass {round}; IFS= read -r value; stty echo; printf '\\n'\n");
        term.write(&mut client, &terminal_id, 2 + round * 2, command.as_bytes()).await;
        // Only printf's output contains this; the echoed command doesn't.
        let prompt = format!("Pass_{round}: ");
        let wanted = prompt.clone();
        term.until(&mut client, "the password prompt", move |t| t.disciplines[mark..].iter().any(|(_, data)| data.contains(&wanted))).await;
        let (discipline, data) = term.disciplines[mark..].iter().find(|(_, data)| data.contains(&prompt)).expect("prompt");
        assert!(discipline.canonical && !discipline.echo, "round {round}: {data:?} reported {discipline:?}");
        term.write(&mut client, &terminal_id, 3 + round * 2, b"dummy\n").await;
    }
    client.ok(mutate(UiCommand::TerminalClose { terminal_id })).await;
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the fixture shell is /bin/sh; tests/terminal_windows.rs covers ConPTY")]
async fn terminal_output_keeps_the_echo_mode_it_was_printed_under() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let terminal_id = open_terminal(&mut client, &server, "terminal-stale-mode").await;
    let mut shell = Term::open(&mut client, &terminal_id, Some(0), 16).await;
    shell.fixture_shell(&mut client, &terminal_id, 1).await;
    client.send(&ClientMessage::Cancel { id: shell.id }).await;
    let prompt_end = shell.offset.expect("prompt offset");
    // No credit: the frame is built only after echo was restored, so a
    // termios sample taken when the frame is built would be wrong.
    // Keep the command alive after MODE_DONE: interactive shells can disable
    // canonical echo again before the PTY reader samples the final output.
    let mut term = Term::open(&mut client, &terminal_id, Some(prompt_end), 0).await;
    term.write(&mut client, &terminal_id, 2, b"stty -echo; printf '%s_%s: ' Hidden Prompt; sleep 0.3; stty echo; printf '\\n%s_%s\\n' MODE DONE; IFS= read -r value\n").await;
    let mut offset = prompt_end;
    let mut text = String::new();
    tokio::time::timeout(WAIT, async {
        while !text.contains("MODE_DONE") {
            let Outcome::Ok { result: UiCommandResult::TerminalRead(frame) } = term.call(&mut client, UiCommand::TerminalRead {
                terminal_id: terminal_id.clone(), after: offset,
            }).await else { panic!("read") };
            offset = frame.offset;
            text.push_str(&frame.data);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("the echo-restored marker arrived");
    assert!(term.disciplines.is_empty(), "no credit, nothing sent");
    client.send(&ClientMessage::Credit { id: term.id, frames: 64 }).await;
    term.until(&mut client, "everything", |t| t.text.contains("MODE_DONE")).await;
    let (prompt, data) = term.disciplines.iter().find(|(_, data)| data.contains("Hidden_Prompt: ")).expect("prompt item");
    assert!(prompt.canonical && !prompt.echo, "{data:?} reported {prompt:?}");
    let (done, _) = term.disciplines.iter().find(|(_, data)| data.contains("MODE_DONE")).expect("done item");
    assert!(done.echo, "{done:?}");
    client.ok(mutate(UiCommand::TerminalClose { terminal_id })).await;
}

#[tokio::test]
#[cfg_attr(windows, ignore = "the fixture shell is /bin/sh; tests/terminal_windows.rs covers ConPTY")]
async fn terminal_stream_ends_completed_after_exit() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let terminal_id = open_terminal(&mut client, &server, "terminal-exit").await;
    let mut term = Term::open(&mut client, &terminal_id, None, 16).await;
    term.fixture_shell(&mut client, &terminal_id, 1).await;
    term.write(&mut client, &terminal_id, 2, b"printf 'BYE_%s\\n' NOW; exit\n").await;
    term.until(&mut client, "the end", |t| t.ended.is_some()).await;
    assert!(term.text.contains("BYE_NOW"));
    assert_eq!(term.exited, term.offset, "exited at the end of the output");
    assert_eq!(term.ended, Some(StreamEnd::Completed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(windows, ignore = "the fixture shell is /bin/sh; tests/terminal_windows.rs covers ConPTY")]
async fn out_of_order_writes_are_admitted_in_order() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let terminal_id = open_terminal(&mut client, &server, "terminal-order").await;
    let mut shell = Term::open(&mut client, &terminal_id, Some(0), 16).await;
    shell.fixture_shell(&mut client, &terminal_id, 1).await;
    client.send(&ClientMessage::Cancel { id: shell.id }).await;
    let write = |sequence: u64, data: &str| read(UiCommand::TerminalWrite {
        terminal_id: terminal_id.clone(), sequence, data: data.as_bytes().to_vec(),
    });
    // RPC dispatch is concurrent even on one connection. Wait for sequence 3's
    // acknowledgement so it is observably held before sequence 2 can arrive.
    let UiCommandResult::TerminalWrite(third) = client.ok(write(3, "printf '%s\\n' B\n")).await else {
        panic!("write result");
    };
    assert_eq!(third.sequence, 1, "3 is held without admitting any input after the fixture's 1");
    let UiCommandResult::TerminalWrite(second) = client.ok(write(2, "printf 'ORD_%s' A; ")).await else {
        panic!("write result");
    };
    assert_eq!(second.sequence, 3, "applying 2 applies the held 3");
    let mut term = Term::open(&mut client, &terminal_id, shell.offset, 16).await;
    term.until(&mut client, "writes applied in order", |t| t.text.contains("ORD_AB")).await;
    client.ok(mutate(UiCommand::TerminalClose { terminal_id })).await;
}

#[tokio::test]
async fn welcome_enables_only_known_features() {
    let server = Server::start().await;
    let mut client = Client { ws: connect_raw(&server.socket()).await, next: 1 };
    let ClientMessage::Hello { wire_version, client: info, credential, .. } = hello(noli_wire::WIRE_VERSION) else { unreachable!() };
    client.send(&ClientMessage::Hello {
        wire_version, client: info, credential,
        features: vec!["terminal.stream".into(), "bogus".into()],
    }).await;
    match client.recv().await {
        ServerMessage::Welcome { features, .. } => assert_eq!(features, vec![noli_wire::FEATURE_TERMINAL_STREAM.to_owned()]),
        other => panic!("expected welcome, got {other:?}"),
    }
    // A client that asks for nothing gets nothing.
    let mut plain = Client { ws: connect_raw(&server.socket()).await, next: 1 };
    plain.send(&hello(noli_wire::WIRE_VERSION)).await;
    match plain.recv().await {
        ServerMessage::Welcome { features, .. } => assert!(features.is_empty()),
        other => panic!("expected welcome, got {other:?}"),
    }
}

/// The current server advertises every implemented feature and its UI API
/// versions in the descriptor and the welcome, grants them all to a client
/// offering them, and serves reads from the gated families instead of
/// closing on an unknown command.
#[tokio::test]
async fn the_current_server_advertises_every_feature_and_serves_them() {
    let server = Server::start().await;
    let mut client = Client { ws: connect_raw(&server.socket()).await, next: 1 };
    let ClientMessage::Hello { wire_version, client: info, credential, .. } = hello(noli_wire::WIRE_VERSION) else { unreachable!() };
    let all = noli_wire::features::feature_names();
    client.send(&ClientMessage::Hello { wire_version, client: info, credential, features: all.clone() }).await;
    match client.recv().await {
        ServerMessage::Welcome { server: descriptor, features, .. } => {
            assert_eq!(descriptor.features, all, "the descriptor lists every feature");
            assert_eq!(descriptor.ui_api_versions, vec![noli_ui_api::UI_API_VERSION]);
            assert_eq!(descriptor.wire_versions, vec![noli_wire::WIRE_VERSION]);
            assert_eq!(features, all, "every offered feature is granted");
        }
        other => panic!("expected welcome, got {other:?}"),
    }
    // An answer, success or a command error, proves the family is
    // implemented: an unknown command would close the connection instead.
    for command in [
        UiCommand::PreferencesGet,
        UiCommand::Gateway { request: noli_ui_api::GatewayRequest::AccountsList },
        UiCommand::TaskDispatcher { project_id: "missing".into() },
        UiCommand::MeshControllers,
    ] {
        assert!(noli_wire::features::command_feature(&command).is_some(), "{command:?} is gated");
        let _ = client.call(read(command)).await;
    }
}

#[tokio::test]
async fn deleted_thread_replay_never_resurrects_summary_or_clone_link() {
    let mut server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let thread = add_project(&mut client, server.folder("deleted")).await;
    client.ok(mutate(UiCommand::ThreadsRename { thread_id: thread.clone(), title: "changed".into() })).await;
    client.ok(mutate(UiCommand::ThreadsDelete { thread_id: thread.clone() })).await;
    drop(client);
    server.restart().await;
    let mut client = Client::connect(&server.socket()).await;
    let id = client.id();
    client.send(&ClientMessage::Open { id, stream: StreamRequest::Shell { after: Some(Cursor(0)) }, credit: 1_000 }).await;
    let mut deleted = false;
    loop {
        match client.recv().await {
            ServerMessage::Items { id: got, items } if got == id => {
                let mut synced = false;
                for item in items {
                    match item {
                        StreamItem::Shell(ShellItem::Thread { thread: summary, .. }) => assert_ne!(summary.id, thread),
                        StreamItem::Shell(ShellItem::CloneFinished { thread_id, .. }) => assert_ne!(thread_id, thread),
                        StreamItem::Shell(ShellItem::ThreadDeleted { thread_id, .. }) if thread_id == thread => deleted = true,
                        StreamItem::Shell(ShellItem::Synced { .. }) => synced = true,
                        _ => {}
                    }
                }
                if synced { break; }
            }
            ServerMessage::End { id: got, end } if got == id => panic!("replay ended: {end:?}"),
            _ => {}
        }
    }
    assert!(deleted);
    assert!(matches!(client.call(mutate(UiCommand::ThreadsUnarchive { thread_id: thread })).await, Outcome::Err { .. }));
}

#[tokio::test]
async fn open_thread_stream_receives_deletion_instead_of_archive_summary() {
    let server = Server::start().await;
    let mut actor = Client::connect(&server.socket()).await;
    let thread = add_project(&mut actor, server.folder("live-deletion")).await;
    let mut reader = Client::connect(&server.socket()).await;
    let id = reader.id();
    reader.send(&ClientMessage::Open { id, stream: StreamRequest::Thread { thread_id: thread.clone(), after: None }, credit: 1_000 }).await;
    loop {
        if let ServerMessage::Items { items, .. } = reader.recv().await
            && items.iter().any(|item| matches!(item, StreamItem::Thread(noli_ui_api::ThreadItem::Synced { .. })))
        { break; }
    }
    actor.ok(mutate(UiCommand::ThreadsDelete { thread_id: thread })).await;
    loop {
        match reader.recv().await {
            ServerMessage::Items { items, .. } => {
                if items.iter().any(|item| matches!(item, StreamItem::Thread(noli_ui_api::ThreadItem::Deleted { .. }))) { break; }
            }
            ServerMessage::End { end, .. } => panic!("stream ended before deletion: {end:?}"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn tombstoned_thread_reopens_with_authoritative_deletion_for_every_cursor() {
    let mut server = Server::with_limits(Limits { max_replay_items: 1, ..Limits::DEFAULT }).await;
    let mut actor = Client::connect(&server.socket()).await;
    let thread = add_project(&mut actor, server.folder("offline-deletion")).await;
    let journal = noli_core::Core::open(&server.paths.database()).unwrap();
    let offline = journal.head().unwrap();
    actor.ok(mutate(UiCommand::ThreadsRename { thread_id: thread.clone(), title: "new title".into() })).await;
    actor.ok(mutate(UiCommand::ThreadsDelete { thread_id: thread.clone() })).await;
    drop(actor);
    let head = journal.head().unwrap();
    // All reset paths must deliver an authoritative removal. In particular,
    // Ahead must reset native clients whose retained cursor exceeds this head.
    for (after, reason) in [
        (None, SnapshotReason::Initial),
        (Some(offline), SnapshotReason::TooMany),
        (Some(head), SnapshotReason::Initial),
        (Some(Cursor(head.0 + 1_000)), SnapshotReason::Ahead),
    ] {
        assert_reopened_thread_deleted(&server, &thread, after, head, reason).await;
    }
    journal.prune_journal(journal.head().unwrap()).unwrap();
    drop(journal);
    server.restart().await;
    // The deletion journal entry is gone; the retained tombstone remains
    // authoritative on an offline reconnect and an initial subscription.
    for (after, reason) in [
        (Some(offline), SnapshotReason::Pruned),
        (None, SnapshotReason::Initial),
        (Some(Cursor(head.0 + 1_000)), SnapshotReason::Ahead),
    ] {
        assert_reopened_thread_deleted(&server, &thread, after, head, reason).await;
    }
}

async fn assert_reopened_thread_deleted(
    server: &Server,
    thread: &str,
    after: Option<Cursor>,
    head: Cursor,
    expected_reason: SnapshotReason,
) {
    let mut reader = Client::connect(&server.socket()).await;
    let id = reader.id();
    reader.send(&ClientMessage::Open {
        id, stream: StreamRequest::Thread { thread_id: thread.into(), after }, credit: 1_000,
    }).await;
    let mut deleted = false;
    loop {
        match reader.recv().await {
            ServerMessage::Items { id: got, items } if got == id => {
                for item in items {
                    match item {
                        StreamItem::Thread(noli_ui_api::ThreadItem::Deleted { position, reason }) => {
                            assert_eq!(position, head);
                            assert_eq!(reason, Some(expected_reason));
                            deleted = true;
                        }
                        StreamItem::Thread(noli_ui_api::ThreadItem::Synced { position }) => {
                            assert_eq!(position, head);
                            assert!(deleted, "deletion must precede synced");
                            return;
                        }
                        StreamItem::Thread(noli_ui_api::ThreadItem::Snapshot { .. } | noli_ui_api::ThreadItem::Summary { .. }) => panic!("deleted thread was rendered as present"),
                        _ => {}
                    }
                }
            }
            ServerMessage::End { id: got, end } if got == id => panic!("reopened tombstone failed: {end:?}"),
            _ => {}
        }
    }
}

/// Collects shell items on `id` until `until` holds.
async fn read_shell(
    client: &mut Client,
    id: RequestId,
    log: &mut ShellLog,
    until: impl Fn(&ShellLog) -> bool,
) {
    while !until(log) {
        if let ServerMessage::Items { id: got, items } = client.recv().await
            && got == id
        {
            log.apply(items);
        }
    }
}

#[tokio::test]
async fn a_client_with_another_wire_version_is_refused() {
    let server = Server::start().await;
    let mut ws = connect_raw(&server.socket()).await;
    ws.send(Message::text(noli_wire::encode(&hello(99)).unwrap()))
        .await
        .unwrap();
    let text = ws.next().await.unwrap().unwrap().into_text().unwrap();
    match noli_wire::decode::<ServerMessage>(&text).unwrap() {
        ServerMessage::Refused { code, .. } => assert_eq!(code, RefusedCode::WireVersion),
        other => panic!("{other:?}"),
    }
    // Then the server closes.
    match ws.next().await {
        None | Some(Err(_)) | Some(Ok(Message::Close(_))) => {}
        Some(Ok(other)) => panic!("after refused: {other:?}"),
    }

    // Anything before hello is a protocol error, refused the same way.
    let mut ws = connect_raw(&server.socket()).await;
    ws.send(Message::text(
        noli_wire::encode(&ClientMessage::Ping { nonce: 1 }).unwrap(),
    ))
    .await
    .unwrap();
    let text = ws.next().await.unwrap().unwrap().into_text().unwrap();
    assert!(matches!(
        noli_wire::decode::<ServerMessage>(&text).unwrap(),
        ServerMessage::Refused {
            code: RefusedCode::ProtocolError,
            ..
        }
    ));
}

#[tokio::test]
async fn results_arrive_in_completion_order_not_request_order() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let thread = add_project(&mut client, server.folder("p")).await;
    // Held by the gated agent until released.
    let slow = client
        .request(read(UiCommand::SessionCommands {
            thread_id: thread.clone(),
        }))
        .await;
    let fast = client.request(read(UiCommand::SettingsGet)).await;
    match client.recv().await {
        ServerMessage::Result { id, outcome } => {
            assert_eq!(id, fast, "the fast request answers first");
            assert!(matches!(outcome, Outcome::Ok { .. }));
        }
        other => panic!("{other:?}"),
    }
    // The agent is started lazily by the slow request; give it a moment to
    // reach the gate, then release it.
    tokio::time::sleep(Duration::from_millis(200)).await;
    server.gate.notify_one();
    match client.recv().await {
        ServerMessage::Result { id, outcome } => {
            assert_eq!(id, slow);
            // The fake has no models capability: what matters is that this
            // is the agent's own answer, released by the gate.
            match outcome {
                Outcome::Ok { result } => {
                    assert!(matches!(result, UiCommandResult::SessionCommands(_)))
                }
                Outcome::Err { error } => assert_eq!(error.class, ErrorClass::Capability),
            }
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_resumed_shell_stream_replays_exactly_what_was_missed() {
    let mut server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let (stream, mut log) = open_shell(&mut client, None).await;
    assert_eq!(log.snapshot.map(|s| s.0), Some(SnapshotReason::Initial));
    let first = add_project(&mut client, server.folder("a")).await;
    read_shell(&mut client, stream, &mut log, |l| !l.positions.is_empty()).await;
    let seen = log.last();
    drop(client);

    // Changes while nobody is connected, across a restart too.
    let mut other = Client::connect(&server.socket()).await;
    let second = add_project(&mut other, server.folder("b")).await;
    other
        .ok(mutate(UiCommand::ThreadsRename {
            thread_id: first.clone(),
            title: "renamed".into(),
        }))
        .await;
    drop(other);
    server.restart().await;

    let mut client = Client::connect(&server.socket()).await;
    let (_, resumed) = open_shell(&mut client, Some(seen)).await;
    assert_eq!(resumed.snapshot, None, "resumed, not snapshotted");
    // Exactly the positions after `seen` up to `synced`, each once, in order.
    // Later positions are live changes (background status reads after the
    // restart), delivered after the replay.
    let synced = resumed.synced.expect("synced");
    let journal = noli_core::Core::open(&server.paths.database()).unwrap();
    let expected: Vec<Cursor> = journal
        .journal_after(seen, noli_core::JournalFilter::Shell, 1_000)
        .unwrap()
        .iter()
        .map(noli_core::JournalEntry::position)
        .take_while(|p| *p <= synced)
        .collect();
    assert!(!expected.is_empty());
    let mut got = resumed.positions.clone();
    got.dedup();
    assert_eq!(got, expected, "no loss, no duplicates");
    assert!(resumed.positions.iter().all(|p| *p > seen));
    let _ = second;
}

#[tokio::test]
async fn a_shell_stream_snapshots_when_it_cannot_replay() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    add_project(&mut client, server.folder("a")).await;
    let (_, log) = open_shell(&mut client, None).await;
    let head = log.last();

    // Ahead of this server's journal: another server's cursor.
    let (_, ahead) = open_shell(&mut client, Some(Cursor(head.0 + 1_000))).await;
    assert_eq!(ahead.snapshot.map(|s| s.0), Some(SnapshotReason::Ahead));

    // Pruned: the journal no longer has what came after the cursor.
    add_project(&mut client, server.folder("b")).await;
    let journal = noli_core::Core::open(&server.paths.database()).unwrap();
    journal.prune_journal(journal.head().unwrap()).unwrap();
    let (_, pruned) = open_shell(&mut client, Some(head)).await;
    assert_eq!(pruned.snapshot.map(|s| s.0), Some(SnapshotReason::Pruned));

    // Background writes may advance the journal between reading its head and
    // admitting the stream. Replay only those new positions, without a snapshot.
    let requested = journal.head().unwrap();
    let (_, current) = open_shell(&mut client, Some(requested)).await;
    assert_eq!(current.snapshot, None);
    let synced = current.synced.expect("synced");
    let expected: Vec<Cursor> = journal
        .journal_after(requested, noli_core::JournalFilter::Shell, 1_000)
        .unwrap()
        .iter()
        .map(noli_core::JournalEntry::position)
        .take_while(|position| *position <= synced)
        .collect();
    assert!(current.positions.iter().all(|position| *position > requested));
    let got: Vec<Cursor> = current.positions.iter().copied()
        .take_while(|position| *position <= synced).collect();
    assert_eq!(got, expected, "no loss, duplicate or replay before the requested cursor");
}

#[tokio::test]
async fn a_stream_without_credit_sends_nothing_until_granted() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let id = client.id();
    client
        .send(&ClientMessage::Open {
            id,
            stream: StreamRequest::Settings,
            credit: 0,
        })
        .await;
    // A request round trip proves the stream had its chance to send.
    client.ok(read(UiCommand::SettingsGet)).await;
    client.send(&ClientMessage::Credit { id, frames: 1 }).await;
    match client.recv().await {
        ServerMessage::Items { id: got, items } => {
            assert_eq!(got, id);
            assert!(matches!(items.as_slice(), [StreamItem::Settings(_)]));
        }
        other => panic!("{other:?}"),
    }
    client.send(&ClientMessage::Cancel { id }).await;
    loop {
        if let ServerMessage::End { id: got, end } = client.recv().await {
            assert_eq!(got, id);
            assert_eq!(end, StreamEnd::Cancelled);
            break;
        }
    }
}

#[tokio::test]
async fn mutations_run_once_per_command_id() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let thread = add_project(&mut client, server.folder("p")).await;

    let rename = |title: &str| UiCommand::ThreadsRename {
        thread_id: thread.clone(),
        title: title.into(),
    };
    let request = mutate(rename("once"));
    let first = client.call(request.clone()).await;
    let revision = match &first {
        Outcome::Ok {
            result: UiCommandResult::ThreadsRename(summary),
        } => summary.revision,
        other => panic!("{other:?}"),
    };
    // The same request again: the stored outcome, nothing runs.
    assert_eq!(client.call(request.clone()).await, first);
    // The same id for something else: refused.
    let reused = CommandRequest {
        command: rename("twice"),
        ..request.clone()
    };
    match client.call(reused).await {
        Outcome::Err { error } => {
            assert_eq!(error.class, ErrorClass::Conflict);
            assert_eq!(error.code, "command.id_reused");
        }
        other => panic!("{other:?}"),
    }
    // A mutation without a command id is malformed.
    match client.call(read(rename("no id"))).await {
        Outcome::Err { error } => assert_eq!(error.code, "command.id_required"),
        other => panic!("{other:?}"),
    }
    // An outdated expected revision changes nothing.
    let stale = CommandRequest {
        expected: Some(Cursor(revision.0 - 1)),
        ..mutate(rename("stale"))
    };
    match client.call(stale).await {
        Outcome::Err { error } => assert_eq!(error.code, "revision.stale"),
        other => panic!("{other:?}"),
    }
    let current = CommandRequest {
        expected: Some(revision),
        ..mutate(rename("current"))
    };
    match client.call(current).await {
        Outcome::Ok {
            result: UiCommandResult::ThreadsRename(summary),
        } => assert_eq!(summary.title, "current"),
        other => panic!("{other:?}"),
    }
    // What became of each.
    match client
        .ok(read(UiCommand::CommandsStatus {
            command_id: request.command_id.clone().unwrap(),
        }))
        .await
    {
        UiCommandResult::CommandsStatus(status) => assert!(matches!(
            *status,
            noli_ui_api::CommandStatus::Succeeded { .. }
        )),
        other => panic!("{other:?}"),
    }
    match client
        .ok(read(UiCommand::CommandsStatus {
            command_id: CommandId("never-sent".into()),
        }))
        .await
    {
        UiCommandResult::CommandsStatus(status) => {
            assert_eq!(*status, noli_ui_api::CommandStatus::NotReceived)
        }
        other => panic!("{other:?}"),
    }
}

/// Cancellation must remain reachable while an expected-revision mutation
/// owns the aggregate exclusively and native work waits for cancellation.
#[tokio::test]
async fn jobs_cancel_bypasses_exclusive_mutation_but_checks_revision() {
    struct AwaitCancel {
        inner: FakeAgent,
        entered: Arc<Notify>,
        cancelled: Arc<Notify>,
    }
    #[async_trait::async_trait]
    impl Agent for AwaitCancel {
        fn info(&self) -> noli_protocol::AdapterInfo { self.inner.info() }
        fn events(&self) -> futures::stream::BoxStream<'static, AgentEvent> { self.inner.events() }
        async fn execute(&self, operation: Operation) -> Result<OperationResult, AgentError> {
            match operation {
                Operation::Handoff { .. } => {
                    self.entered.notify_one();
                    self.cancelled.notified().await;
                    Ok(OperationResult::Done)
                }
                Operation::CancelJob { .. } => {
                    self.cancelled.notify_one();
                    Ok(OperationResult::JobCancelled { cancelled: true })
                }
                other => self.inner.execute(other).await,
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let paths = ServerPaths::new(dir.path().join("srv"), dir.path().join("data"));
    let entered = Arc::new(Notify::new());
    let cancelled = Arc::new(Notify::new());
    let make_entered = entered.clone();
    let factory: AgentFactory = Arc::new(move |_| Arc::new(AwaitCancel {
        inner: FakeAgent::new(), entered: make_entered.clone(), cancelled: cancelled.clone(),
    }));
    support::managed_selection(&paths.data);
    let running = noli_server::start(Config { paths: paths.clone(), secret_store: SecretStoreKind::File,
        limits: Limits::DEFAULT, agent: Some(factory) }).await.unwrap();
    let mut actor = Client::connect(&paths.socket()).await;
    let thread = add_project(&mut actor, dir.path().join("project").display().to_string()).await;
    let core = noli_core::Core::open(&paths.database()).unwrap();
    let revision = core.thread(&noli_core::ThreadId::new(&thread)).unwrap().revision;
    let mut handoff = mutate(UiCommand::SessionHandoff { thread_id: thread.clone() });
    handoff.expected = Some(revision);
    let handoff_id = actor.request(handoff).await;
    tokio::time::timeout(WAIT, entered.notified()).await.unwrap();
    let mut control = Client::connect(&paths.socket()).await;
    let command = || UiCommand::JobsCancel { thread_id: thread.clone(), job_id: "job".into() };
    let mut stale = mutate(command());
    stale.expected = Some(Cursor(0));
    assert!(matches!(control.call(stale).await, Outcome::Err { error } if error.code == "revision.stale"));
    let mut current = mutate(command());
    current.expected = Some(core.thread(&noli_core::ThreadId::new(&thread)).unwrap().revision);
    assert!(matches!(control.ok(current).await, UiCommandResult::JobsCancel(result) if result.cancelled));
    loop {
        if let ServerMessage::Result { id, outcome } = actor.recv().await && id == handoff_id {
            assert!(matches!(outcome, Outcome::Ok { result: UiCommandResult::SessionHandoff }));
            break;
        }
    }
    running.shutdown();
    running.wait().await.unwrap();
}

#[tokio::test]
async fn a_turn_accepted_before_a_disconnect_finishes() {
    let server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    let thread = add_project(&mut client, server.folder("p")).await;
    let request = mutate(UiCommand::TurnsSend {
        thread_id: thread.clone(),
        turn_id: uuid::Uuid::now_v7().to_string(),
        text: "hello".into(),
        context_source: None,
        images: vec![],
        delivery: PromptDelivery::Prompt,
    });
    client.request(request.clone()).await;
    drop(client);
    let mut client = Client::connect(&server.socket()).await;
    let id = request.command_id.clone().unwrap();
    for _ in 0..100 {
        match client
            .ok(read(UiCommand::CommandsStatus {
                command_id: id.clone(),
            }))
            .await
        {
            UiCommandResult::CommandsStatus(status) => match *status {
                noli_ui_api::CommandStatus::Succeeded { .. } => return,
                noli_ui_api::CommandStatus::Running | noli_ui_api::CommandStatus::NotReceived => {}
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the turn never finished");
}

#[tokio::test]
async fn only_one_server_runs_per_directory() {
    let server = Server::start().await;
    match launch(&server.paths, Arc::new(Notify::new())).await {
        Err(noli_server::StartError::Locked(_)) => {}
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("a second server started"),
    }
    // The first one still answers.
    let mut client = Client::connect(&server.socket()).await;
    client.ok(read(UiCommand::SettingsGet)).await;
}

#[tokio::test]
async fn revoking_a_session_closes_its_connection() {
    let server = Server::start().await;
    let mut victim = Client {
        ws: connect_raw(&server.socket()).await,
        next: 1,
    };
    victim.send(&hello(noli_wire::WIRE_VERSION)).await;
    let session = match victim.recv().await {
        ServerMessage::Welcome { session, .. } => session.session_id,
        other => panic!("{other:?}"),
    };
    let mut admin = Client::connect(&server.socket()).await;
    admin
        .ok(mutate(UiCommand::AccessRevoke {
            session_id: session,
        }))
        .await;
    match victim.recv().await {
        ServerMessage::Closing { reason, .. } => {
            assert_eq!(reason, noli_wire::CloseReason::SessionRevoked)
        }
        other => panic!("{other:?}"),
    }
    // The revoking session is unaffected.
    admin.ok(read(UiCommand::SettingsGet)).await;
}

#[tokio::test]
async fn old_journal_entries_are_pruned_but_the_newest_are_kept() {
    let keep = 3;
    // Keep age retention separate from the live replay-size budget. Restart
    // can append new observations after the retained three-row suffix.
    let mut server = Server::start().await;
    let mut client = Client::connect(&server.socket()).await;
    add_project(&mut client, server.folder("a")).await;
    let (_, log) = open_shell(&mut client, None).await;
    let early = log.last();
    add_project(&mut client, server.folder("b")).await;
    add_project(&mut client, server.folder("c")).await;
    drop(client);
    // Shutdown can journal final process/activity changes. Freeze the retained
    // suffix only after every writer has stopped, not while the server is live.
    let running = server.running.take().expect("running");
    running.shutdown();
    running.wait().await.expect("stopped");
    let head = noli_core::Core::open(&server.paths.database())
        .unwrap()
        .head()
        .unwrap();
    // Everything is older than the retention period.
    let db = rusqlite::Connection::open(server.paths.database()).unwrap();
    db.execute("UPDATE journal SET created_ms = 0", []).unwrap();
    drop(db);
    let core = noli_core::Core::open(&server.paths.database()).unwrap();
    core.prune_journal_older_than(1, u64::from(keep)).unwrap();
    let db = rusqlite::Connection::open(server.paths.database()).unwrap();
    let retained: u32 = db.query_row("SELECT COUNT(*) FROM journal WHERE created_ms = 0", [], |row| row.get(0)).unwrap();
    assert_eq!(retained, keep, "exact historical suffix survives the age sweep");
    drop(db);
    drop(core);
    // Startup runs the sweep.
    server.running = Some(launch_with(&server.paths, server.gate.clone(), server.limits.clone()).await.expect("restart"));

    let recent = Cursor(head.0 - u64::from(keep));
    assert!(early < recent);
    let mut client = Client::connect(&server.socket()).await;
    let (_, pruned) = open_shell(&mut client, Some(early)).await;
    assert_eq!(pruned.snapshot.map(|s| s.0), Some(SnapshotReason::Pruned));
    // Startup/reconnection may append fresh observations after the retained
    // historical suffix. Bound replay from the current head, not the old one.
    let head = pruned.last();
    let recent = Cursor(head.0 - 1);
    let (_, kept) = open_shell(&mut client, Some(recent)).await;
    assert_eq!(kept.snapshot, None, "the newest positions still replay");
    assert!(kept.positions.contains(&head), "the newest retained position replays");
    let synced = kept.synced.expect("replay synced");
    assert!(kept.positions.iter().all(|p| *p > recent && *p <= synced));
}

#[tokio::test]
async fn mesh_ingress_requires_preface_and_reports_paired_authentication() {
    use tokio::io::AsyncWriteExt;

    let server = Server::start().await;
    let socket = server.paths.dir.join("mesh-ingress.sock");
    let unframed = noli_platform::ipc::connect(&Endpoint::new(&socket)).await.unwrap();
    assert!(tokio_tungstenite::client_async("ws://noli/ws", unframed).await.is_err());

    let mut stream = noli_platform::ipc::connect(&Endpoint::new(&socket)).await.unwrap();
    stream.write_all(format!("{{\"version\":1,\"controller_id\":\"{}\"}}\n", "b".repeat(64)).as_bytes()).await.unwrap();
    let (ws, _) = tokio_tungstenite::client_async("ws://noli/ws", stream).await.unwrap();
    let mut client = Client { ws, next: 1 };
    client.send(&hello(noli_wire::WIRE_VERSION)).await;
    match client.recv().await {
        ServerMessage::Welcome { session, .. } => {
            assert_eq!(session.method, noli_ui_api::AuthMethod::PairedKey);
            assert_eq!(session.scopes, noli_server::auth::ALL_SCOPES);
        }
        other => panic!("expected paired welcome, got {other:?}"),
    }
    let result = client.ok(read(UiCommand::ServerInfo)).await;
    assert!(matches!(result, UiCommandResult::ServerInfo(_)));
    drop(client);
    server.running.as_ref().unwrap().shutdown();
    server.running.unwrap().wait().await.unwrap();
}
