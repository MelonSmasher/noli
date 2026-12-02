//! Tool-free background completions through the Gateway's accounting executor.
//! Explicit title/commit/Judge roles retain their configured output policy.
//! The executor owns title's available-small-model default; the native Claude
//! adapter owns its structured title profile. Other helpers/providers keep their
//! existing contracts: no universal token cap, cache warming or speculative retry.
use std::collections::BTreeMap;
use std::time::Duration;

use futures::StreamExt;
use noli_gateway::caller::Component;
use noli_gateway::canonical::{
    CanonicalRequest, ContentPart, Message, Role, StopReason, StreamEvent,
};
use noli_gateway::exec::ClientChunk;
use noli_gateway::policy::RoleName;

use crate::gateway::internal::{GatewayClient, RoleOrModel};
use crate::runtime::{Failure, Result};

const MAX_OUTPUT_BYTES: usize = 64 * 1024;

pub(crate) async fn complete(
    client: &GatewayClient,
    component: Component,
    task_id: String,
    role: &'static str,
    system: &str,
    prompt: String,
    timeout: Duration,
) -> Result<String> {
    let failed = || {
        Failure::internal(
            "background.failed",
            "The background model request did not complete successfully.",
        )
    };
    let request = CanonicalRequest {
        model: String::new(),
        system: vec![ContentPart::Text {
            text: system.into(),
            cache: None,
        }],
        messages: vec![Message {
            role: Role::User,
            content: vec![ContentPart::Text {
                text: prompt,
                cache: None,
            }],
        }],
        tools: Vec::new(),
        tool_choice: None,
        parallel_tool_calls: None,
        reasoning: None,
        output: Default::default(),
        cache: Default::default(),
        stream: true,
        metadata: Default::default(),
        extensions: Default::default(),
    };
    tokio::time::timeout(timeout, async {
        let mut response = client
            .complete(
                component,
                task_id,
                RoleOrModel::Role(RoleName::new(role)),
                request,
            )
            .map_err(|error| Failure::internal("background.dispatch",
                format!("The background model request was not admitted: {error}")))?;
        let mut blocks = BTreeMap::<u32, String>::new();
        let mut size = 0usize;
        while let Some(chunk) = response.items.next().await {
            match chunk {
                ClientChunk::Event(StreamEvent::TextDelta { index, text }) => {
                    size = size.checked_add(text.len()).ok_or_else(failed)?;
                    if size > MAX_OUTPUT_BYTES {
                        return Err(failed());
                    }
                    blocks.entry(index).or_default().push_str(&text);
                }
                ClientChunk::Event(StreamEvent::ContentBlock { index, content }) => {
                    size -= blocks.remove(&index).map_or(0, |text| text.len());
                    let text = match content {
                        ContentPart::Text { text, .. } => Some(text),
                        ContentPart::ProviderNative { protocol: noli_gateway::canonical::WireProtocol::OpenAiResponses | noli_gateway::canonical::WireProtocol::CodexResponses, raw } => {
                            let value = raw.parse::<serde_json::Value>().map_err(|_| failed())?;
                            if value["type"] == "message" && value["role"] == "assistant" {
                                let parts = value["content"].as_array().ok_or_else(failed)?;
                                let mut text = String::new();
                                for part in parts {
                                    if part["type"] != "output_text" { return Err(failed()); }
                                    let part = part["text"].as_str().ok_or_else(failed)?;
                                    if size.saturating_add(text.len()).saturating_add(part.len()) > MAX_OUTPUT_BYTES { return Err(failed()); }
                                    text.push_str(part);
                                }
                                Some(text)
                            } else { None }
                        }
                        _ => None,
                    };
                    if let Some(text) = text {
                        size = size.checked_add(text.len()).ok_or_else(failed)?;
                        if size > MAX_OUTPUT_BYTES {
                            return Err(failed());
                        }
                        blocks.insert(index, text);
                    }
                }
                ClientChunk::Event(StreamEvent::Stop(
                    StopReason::EndTurn | StopReason::StopSequence,
                )) => {
                    let text = blocks.into_values().collect::<String>();
                    return if text.trim().is_empty() {
                        Err(Failure::internal("background.empty", "The background model returned no text."))
                    } else {
                        Ok(text)
                    };
                }
                // Gateway errors render public, credential-free text only.
                ClientChunk::Event(StreamEvent::Error(error)) => {
                    return Err(Failure::internal("background.failed",
                        format!("The background model request failed: {error}")));
                }
                ClientChunk::Event(StreamEvent::Stop(reason)) => {
                    return Err(Failure::internal("background.stopped",
                        format!("The background model stopped without a result ({reason:?}).")));
                }
                _ => {}
            }
        }
        Err(Failure::internal("background.incomplete", "The background model response ended without a stop."))
    })
    .await
    .map_err(|_| {
        Failure::internal(
            "background.timeout",
            "Background model generation timed out.",
        )
    })?
}

pub(crate) async fn commit_message(
    client: &GatewayClient,
    task_id: String,
    diff: String,
) -> Result<String> {
    let text = complete(
        client,
        Component::CommitMessage,
        task_id,
        "commit",
        crate::commit_format::SYSTEM,
        format!("<diff>\n{diff}\n</diff>"),
        Duration::from_secs(180),
    )
    .await?;
    crate::commit_format::parse(&text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use noli_gateway::caller::CallerIdentity;
    use noli_gateway::exec::{ClientRequest, ClientStream, Executor};
    use noli_gateway::ids::MachineId;
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    struct Script(Vec<StreamEvent>);
    impl Executor for Script {
        fn run(
            &self,
            _: Arc<CallerIdentity>,
            _: ClientRequest,
            _: CancellationToken,
        ) -> ClientStream {
            ClientStream {
                items: futures::stream::iter(self.0.clone().into_iter().map(ClientChunk::Event))
                    .boxed(),
            }
        }
    }
    fn client(executor: Arc<dyn Executor>) -> GatewayClient {
        let slot = crate::gateway::internal::ExecutorSlot::default();
        slot.install(executor);
        GatewayClient::new(
            MachineId::new("test"),
            Arc::new(crate::gateway::tokens::CallerTokens::default()),
            slot,
            CancellationToken::new(),
            Duration::from_secs(300),
        )
    }


    #[tokio::test]
    async fn background_responses_completed_native_message_replaces_streamed_draft() {
        let events = vec![
            StreamEvent::TextDelta { index: 1, text: "draft".into() },
            StreamEvent::ContentBlock { index: 1, content: ContentPart::ProviderNative {
                protocol: noli_gateway::canonical::WireProtocol::CodexResponses,
                raw: noli_gateway::canonical::RawJson::from_value(&serde_json::json!({
                    "type":"message", "role":"assistant", "id":"msg_test", "status":"completed",
                    "content":[{"type":"output_text","text":"{\"candidate\":0,", "annotations":[]},
                        {"type":"output_text","text":"\"reason\":\"Suitable\"}", "annotations":[]}]
                })).unwrap(),
            } },
            StreamEvent::Stop(StopReason::EndTurn),
        ];
        assert_eq!(complete(&client(Arc::new(Script(events))), Component::Other("auto_model".into()),
            "task".into(), "judge", "system", "prompt".into(), Duration::from_secs(1)).await.unwrap(),
            "{\"candidate\":0,\"reason\":\"Suitable\"}");
    }

    #[tokio::test]
    async fn title_uses_authoritative_structured_result_and_rejects_invalid_json() {
        let events = vec![
            StreamEvent::TextDelta { index: 0, text: r#"{"title":"Draft"}"#.into() },
            StreamEvent::ContentBlock { index: 0, content: ContentPart::Text {
                text: r#"{"title":"Gateway title identity"}"#.into(), cache: None,
            } },
            StreamEvent::Stop(StopReason::EndTurn),
        ];
        assert_eq!(crate::titles::generate(&client(Arc::new(Script(events))),
            "title-task".into(), "Original session input").await.unwrap(), "Gateway title identity");
        let events = vec![
            StreamEvent::TextDelta { index: 0, text: r#"{"title":false}"#.into() },
            StreamEvent::Stop(StopReason::EndTurn),
        ];
        assert!(crate::titles::generate(&client(Arc::new(Script(events))),
            "title-task".into(), "Original session input").await.is_err());
    }
    #[tokio::test]
    async fn gateway_background_accepts_only_complete_text_and_replaces_authoritative_blocks() {
        let successful = vec![
            StreamEvent::ReasoningDelta {
                index: 0,
                text: "private reasoning".into(),
            },
            StreamEvent::TextDelta {
                index: 1,
                text: "draft".into(),
            },
            StreamEvent::ContentBlock {
                index: 1,
                content: ContentPart::Text {
                    text: "fix: keep final message".into(),
                    cache: None,
                },
            },
            StreamEvent::Stop(StopReason::EndTurn),
        ];
        assert_eq!(
            commit_message(
                &client(Arc::new(Script(successful))),
                "task".into(),
                "diff".into()
            )
            .await
            .unwrap(),
            "fix: kept final message"
        );
        for ending in [
            None,
            Some(StreamEvent::Stop(StopReason::MaxTokens)),
            Some(StreamEvent::Stop(StopReason::Refusal)),
            Some(StreamEvent::Error(
                noli_gateway::canonical::GatewayError::Internal,
            )),
        ] {
            let events = std::iter::once(StreamEvent::TextDelta {
                index: 0,
                text: "partial".into(),
            })
            .chain(ending)
            .collect();
            assert!(
                commit_message(
                    &client(Arc::new(Script(events))),
                    "task".into(),
                    "diff".into()
                )
                .await
                .is_err()
            );
        }
        assert!(
            commit_message(
                &client(Arc::new(Script(vec![StreamEvent::Stop(
                    StopReason::EndTurn
                )]))),
                "task".into(),
                "diff".into()
            )
            .await
            .is_err()
        );
    }

    struct Capture(tokio::sync::mpsc::UnboundedSender<(noli_gateway::caller::CallerKind, Option<RoleName>, CanonicalRequest)>);
    impl Executor for Capture {
        fn run(&self, caller: Arc<CallerIdentity>, request: ClientRequest, _: CancellationToken) -> ClientStream {
            let noli_gateway::exec::ClientOperation::Generate(body) = request.operation else { panic!("helper generation") };
            self.0.send((caller.kind.clone(), request.role, body)).unwrap();
            ClientStream { items: futures::stream::iter([
                ClientChunk::Event(StreamEvent::TextDelta { index: 0, text: "fix: fixed fixture handling".into() }),
                ClientChunk::Event(StreamEvent::Stop(StopReason::EndTurn)),
            ]).boxed() }
        }
    }

    #[tokio::test]
    async fn helper_constructors_preserve_roles_original_input_and_model_owned_budgets() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client(Arc::new(Capture(tx)));
        let original = "😀".repeat(4010);
        crate::titles::generate(&client, "title-task".into(), &original).await.unwrap();
        commit_message(&client, "commit-task".into(), "synthetic diff".into()).await.unwrap();
        for (component, role, task, expected_prompt) in [
            (Component::ThreadTitle, "title", "title-task", "😀".repeat(4000)),
            (Component::CommitMessage, "commit", "commit-task", "<diff>\nsynthetic diff\n</diff>".into()),
        ] {
            let (caller, target, request) = rx.recv().await.unwrap();
            assert!(matches!(caller, noli_gateway::caller::CallerKind::Background { component: actual, task_id } if actual == component && task_id == task));
            assert_eq!(target.as_ref().map(RoleName::as_str), Some(role));
            assert!(request.model.is_empty(), "role resolution belongs to the executor");
            assert!(request.tools.is_empty());
            assert_eq!(request.reasoning, None);
            assert_eq!(request.output.max_tokens, None, "constructor must not invent a universal side-query cap");
            assert_eq!(request.cache, Default::default());
            assert_eq!(request.system.len(), 1);
            assert!(matches!(&request.system[0], ContentPart::Text { cache: None, .. }));
            assert_eq!(request.messages.len(), 1);
            assert_eq!(request.messages[0].role, Role::User);
            assert_eq!(request.messages[0].content, vec![ContentPart::Text { text: expected_prompt, cache: None }]);
        }
        assert!(rx.try_recv().is_err(), "constructors must not spawn extra helpers");
    }

    struct Hanging(tokio::sync::mpsc::UnboundedSender<CancellationToken>);
    impl Executor for Hanging {
        fn run(
            &self,
            _: Arc<CallerIdentity>,
            _: ClientRequest,
            cancel: CancellationToken,
        ) -> ClientStream {
            self.0.send(cancel).unwrap();
            ClientStream {
                items: futures::stream::pending().boxed(),
            }
        }
    }
    #[tokio::test(start_paused = true)]
    async fn gateway_background_timeout_cancels_execution_without_fallback() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client(Arc::new(Hanging(tx)));
        let task =
            tokio::spawn(
                async move { crate::titles::generate(&client, "task".into(), "prompt").await },
            );
        let cancel = rx.recv().await.unwrap();
        tokio::time::advance(Duration::from_secs(91)).await;
        assert!(task.await.unwrap().is_err());
        assert!(cancel.is_cancelled());
    }
}

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../noli-gateway/tests/support/mod.rs"]
mod producer_test_support;

/// Shared only by source-level regression tests. Rust helpers do not traverse
/// OMP: this composes their genuine GatewayClient/executor/provider path.
#[cfg(test)]
pub(crate) mod production_fixture {
    use super::*;
    use std::sync::Arc;
    use async_trait::async_trait;
    use noli_gateway::{AccessGrant, AccessProvider, AccountId, AccountRecord, AccountState, AccountStore, AuthError, AuthHeader,
        Channel, ConcurrencyPermit, DiscoveredModel, GatewayError, MachineId, ProviderAdapter, ProviderRegistry, SecretRef, SecretSyncScope};
    use noli_gateway::catalog::CatalogStore;
    use noli_gateway::exec::{ExecutionSnapshot, ExecutionSource, GatewayExecutor};
    use noli_gateway::ledger::store::GatewayStore;
    use noli_gateway::policy::{ModelRef, RoleRoute, RoutingPolicy, ScheduleMode};
    use noli_gateway::provider::anthropic::AnthropicAdapter;
    use noli_gateway::router::{AttemptObservation, Busy, ReasonCode, RouteCandidate, RouteError, RouteRequest, Router};
    use super::producer_test_support::mock_upstream::{MockUpstream, Reply, SseEvent};
    use serde_json::{Value, json};
    use tokio_util::sync::CancellationToken;

    struct Access;
    #[async_trait]
    impl AccessProvider for Access {
        async fn access(&self, _: &AccountId) -> std::result::Result<AccessGrant, AuthError> {
            Ok(AccessGrant { header: AuthHeader::Header { name: "x-api-key".parse().unwrap(), value: "synthetic-loopback-only".to_owned().into() }, expires_ms: None, generation: noli_gateway::auth::refresh::CredentialGeneration::default(),
            scopes: noli_gateway::auth::GrantedScopes::Known(["user:inference".to_owned()].into()) })
        }
        fn invalidate(&self, _: &AccountId) {}
    }
    struct Source(ExecutionSnapshot);
    #[async_trait]
    impl ExecutionSource for Source {
        async fn snapshot(&self) -> std::result::Result<ExecutionSnapshot, GatewayError> { Ok(self.0.clone()) }
        async fn debit(&self, _: &Arc<noli_gateway::CallerIdentity>, _: &noli_gateway::AttemptId) -> std::result::Result<(), GatewayError> { Ok(()) }
    }
    struct Routes(Channel);
    impl Router for Routes {
        fn plan(&self, request: &RouteRequest<'_>) -> std::result::Result<Vec<RouteCandidate>, RouteError> {
            Ok(vec![RouteCandidate { account: AccountId::new("helper-fixture"), requested_model: request.model.into(), upstream_model: request.model.into(),
                channel: self.0.clone(), reason: ReasonCode::ColdPick(ScheduleMode::Balanced) }])
        }
        fn admit(&self, candidate: &RouteCandidate) -> std::result::Result<ConcurrencyPermit, Busy> { Ok(ConcurrencyPermit::unlimited(candidate.account.clone())) }
        fn observe(&self, _: &RouteCandidate, _: &AttemptObservation) {}
    }
    pub(crate) struct Fixture {
        _directory: tempfile::TempDir,
        pub(crate) client: GatewayClient,
        pub(crate) store: Arc<GatewayStore>,
        pub(crate) mock: MockUpstream,
        pub(crate) expected: BTreeMap<&'static str, (&'static str, &'static str)>,
        _cancel: tokio_util::sync::DropGuard,
    }
    impl Fixture {
        pub(crate) async fn new() -> Self {
            Self::with_catalog(&["claude-sonnet-4-6", "claude-opus-4-6"], true).await
        }
        /// `roles: false` leaves the routing policy without any role, as a
        /// fresh installation that only added a Claude account.
        pub(crate) async fn with_catalog(listed: &[&str], roles: bool) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let mock = MockUpstream::start().await;
            let store = Arc::new(GatewayStore::open(directory.path()).unwrap());
            let catalog = CatalogStore::new(store.clone());
            let adapter = Arc::new(AnthropicAdapter::with_base_url(format!("{}/", mock.base_url()).parse().unwrap()).unwrap());
            let id = AccountId::new("helper-fixture");
            let channel = Channel::ApiKey { workspace_id: None };
            let account = AccountRecord { id: id.clone(), family: noli_gateway::ProviderFamily::Anthropic, channel: channel.clone(), label: "Synthetic helpers".into(),
                plan: None, secret: SecretRef::for_account(&id), state: AccountState::Ready, origin: MachineId::new("local"), sync: SecretSyncScope::ThisMachine, created_ms: 0, updated_ms: 0 };
            store.upsert(account.clone()).unwrap();
            let models: Vec<_> = listed.iter().map(|model| DiscoveredModel { id: (*model).into(), display_name: None, capabilities: adapter.capabilities(&account, model) }).collect();
            store.save_catalog_snapshot(&id, 1, Some(models)).unwrap();
            catalog.register(adapter.clone()).unwrap();
            let mut policy = RoutingPolicy::default();
            let mut expected = BTreeMap::new();
            for (role, model, effort) in [("title", "claude-sonnet-4-6", noli_gateway::Effort::Low), ("commit", "claude-opus-4-6", noli_gateway::Effort::High), ("judge", "claude-sonnet-4-6", noli_gateway::Effort::Medium)] {
                if !roles { break; }
                expected.insert(role, (model, effort.as_str()));
                policy.roles.insert(RoleName::new(role), RoleRoute { primary: ModelRef::new(model), effort: Some(effort), fallbacks: vec![] });
            }
            let mut providers = ProviderRegistry::new(); providers.register(adapter).unwrap();
            let source = Source(ExecutionSnapshot { policy: Arc::new(policy), catalog: Arc::new(catalog.snapshot(2).unwrap()), accounts: [(id, account)].into(),
                providers, router: Arc::new(Routes(channel)), rounds: 1 });
            let slot = crate::gateway::internal::ExecutorSlot::default();
            let executor = Arc::new(GatewayExecutor { origin: MachineId::new("local"), source: Arc::new(source), ledger: store.clone(), access: Arc::new(Access),
                images: noli_gateway::images::ImageProcessor::new(store.clone(), Default::default()).unwrap(),
                timeouts: noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(30)), keepalive: Duration::from_secs(1) });
            slot.install(executor.clone());
            let cancel = CancellationToken::new();
            let tokens = Arc::new(crate::gateway::tokens::CallerTokens::default());
            let client = GatewayClient::new(MachineId::new("local"), tokens.clone(), slot, cancel.clone(), Duration::from_secs(300));
            Self { _directory: directory, client, store, mock, expected, _cancel: cancel.drop_guard() }
        }
        pub(crate) fn reply(&self, text: &str) {
            let events = [
                json!({"type":"message_start","message":{"id":"helper-response","type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":11,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":3}}),
                json!({"type":"message_stop"}),
            ];
            self.mock.push(axum::http::Method::POST, "/v1/messages", Reply::sse(events.into_iter().map(|event| SseEvent::named(event["type"].as_str().unwrap().to_owned(), event.to_string()))));
        }
        pub(crate) fn capture(&self, index: usize, role: &str) -> Value {
            let requests = self.mock.requests(); let request = &requests[index];
            assert_eq!(request.path, "/v1/messages");
            let bytes = if request.headers.get("content-encoding").is_some_and(|value| value == "gzip") {
                let mut bytes = Vec::new(); std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(request.body.as_ref()), &mut bytes).unwrap(); bytes
            } else { request.body.to_vec() };
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let (model, effort) = self.expected[role];
            assert_eq!(body["model"], model); assert_eq!(body["output_config"]["effort"], effort);
            assert!(body["tools"].as_array().is_none_or(Vec::is_empty));
            assert!(body.get("cache_control").is_none());
            assert!(body["system"].as_array().unwrap().iter().all(|block| block.get("cache_control").is_none()));
            body
        }
        pub(crate) async fn usage(&self, expected: i64) {
            let counts = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let counts = self.store.read(|connection| connection.query_row("SELECT COUNT(*), COALESCE(SUM(status='succeeded'),0), SUM(input), SUM(output), SUM(cache_read), SUM(cache_write) FROM attempts", [],
                        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, Option<i64>>(2)?, row.get::<_, Option<i64>>(3)?, row.get::<_, Option<i64>>(4)?, row.get::<_, Option<i64>>(5)?)))
                        .map_err(|_| noli_gateway::StoreError::Corrupt("helper terminal usage".into()))).await.unwrap();
                    if counts.1 >= expected { break counts; }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.expect("every helper dispatch must persist terminal successful usage");
            assert_eq!(counts, (expected, expected, Some(11 * expected), Some(3 * expected), Some(0), Some(0)));
        }
    }
    #[tokio::test]
    async fn actual_metered_anthropic_title_commit_roles_budgets_and_terminal_usage() {
            let fixture = Fixture::new().await;
            fixture.reply("Bounded metered task");
            let prompt = "😀".repeat(4010);
            assert_eq!(crate::titles::generate(&fixture.client, "actual-title".into(), &prompt).await.unwrap(), "Bounded metered task");
            fixture.reply("fix: preserved helper ownership");
            assert_eq!(commit_message(&fixture.client, "actual-commit".into(), "synthetic diff".into()).await.unwrap(), "fix: preserved helper ownership");
            assert_eq!(fixture.mock.requests().len(), 2, "one dispatch per actual admitted helper");
            let title = fixture.capture(0, "title");
            assert_eq!(title["messages"][0]["content"][0]["text"], "😀".repeat(4000));
            assert!(fixture.capture(1, "commit")["messages"].to_string().contains("<diff>\\nsynthetic diff\\n</diff>"));
            fixture.usage(2).await;
    }

    #[tokio::test]
    async fn first_prompt_title_without_roles_uses_an_available_model() {
        for (listed, model, response) in [
            (&["claude-haiku-5-5", "claude-sonnet-4-6"][..], "claude-haiku-5-5", r#"{"title":"Widget parser"}"#),
            (&["claude-sonnet-4-5", "claude-sonnet-4-6"][..], "claude-sonnet-4-5", "```json\n{\"title\":\"Widget parser\"}\n```"),
        ] {
            let fixture = Fixture::with_catalog(listed, false).await;
            fixture.reply(response);
            assert_eq!(crate::titles::generate(&fixture.client, "title-thread".into(), "Fix the widget parser").await.unwrap(), "Widget parser");
            let requests = fixture.mock.requests();
            assert_eq!(requests.len(), 1);
            let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
            assert_eq!(body["model"], model);
            fixture.usage(1).await;
        }
    }

}
