#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use futures::StreamExt;
use noli_adapter_fake::{FakeAgent, OpKind};
use noli_core::{Core, DecidedEvent, ThreadId};
use noli_gateway::caller::CallerIdentity;
use noli_gateway::canonical::{ContentPart, StopReason, StreamEvent};
use noli_gateway::exec::{ClientChunk, ClientOperation, ClientRequest, ClientStream, Executor};
use noli_gateway::ids::{AccountId, MachineId};
use noli_gateway::policy::{AccountRule, ModelRef, RoleName, RoleRoute};
use noli_gateway::policy::project_router::RouteModel;
use noli_gateway::translate::effort::EffortMapping;
use noli_gateway::{AccountStore, Channel, ModelPattern, ModelRule, RoutingPolicy};
use noli_gateway::provider::{anthropic::AnthropicAdapter, openai::OpenAiAdapter};
use noli_gateway::ProviderAdapter;
use noli_host::Host;
use noli_protocol::{self as p, Operation};
use tokio_util::sync::CancellationToken;

#[path = "../../noli-gateway/tests/support/catalog.rs"]
mod fixture;
#[path = "../tests/support/anthropic_artifacts.rs"]
mod artifacts;

fn snapshot(records: Vec<Record>) -> Arc<Snapshot> {
    Arc::new(Snapshot {
        schema_version: 1, snapshot_id: "qualified-snapshot".into(), published_ms: Some(1_700_000_000_000),
        source: "qualified fixture".into(), index_version: "fixture-v1".into(), records,
        digest: "synthetic-digest".into(), exclusions: Vec::new(), original_models: Vec::new(),
    })
}
fn record(model: &str, effort: Option<Effort>, intelligence: u32, cost: u64) -> Record {
    Record {
        id: format!("{model}-{}", effort.map_or("plain", |effort| effort.as_str())),
        family: ProviderFamily::Anthropic, upstream_models: vec![model.into()], effort,
        intelligence_milli: intelligence, cost_per_task_micros: cost,
        estimated: false, deprecated: false,
    }
}
fn option(model: &str, reasoning: bool, levels: &[&str]) -> ui::ModelOption {
    ui::ModelOption { id: format!("noli-anthropic/{model}"), name: model.into(), provider: "not-an-identity".into(),
    reasoning, thinking_levels: levels.iter().map(|level| (*level).into()).collect(),
    context_window: Some(200_000), context_pricing: None, metadata: None, controls: None, strict_tools: None, }
}
fn source(model: &str, account: &str, reasoning: bool) -> RouteModel {
    let mut caps = fixture::caps();
    if reasoning {
        caps.reasoning = true;
        caps.efforts = vec![Effort::None, Effort::Low, Effort::High];
        caps.effort_mapping = Some(EffortMapping {
            levels: [(Effort::None, EffortEncoding::Disabled), (Effort::Low, EffortEncoding::Level(Effort::Low)),
                (Effort::High, EffortEncoding::Level(Effort::High))].into(), budget_range: None,
        });
    }
    RouteModel {
        selector: model.into(), upstream_model: model.into(), account: AccountId::new(account),
        family: ProviderFamily::Anthropic, channel: Channel::ApiKey { workspace_id: None }, capabilities: caps,
        prefix_pinned: false, max_concurrent: None,
    }
}
fn candidates_fixture() -> (RouterConfig, ui::ModelCatalog, Arc<Snapshot>) {
    let config = RouterConfig::compile(RoutingPolicy::default(), [source("reasoning", "a", true), source("plain", "a", false)]);
    let picker = ui::ModelCatalog {
        models: vec![option("reasoning", true, &["none", "low", "high", "max"]), option("plain", false, &[])],
        ..Default::default()
    };
    let feed = snapshot(vec![record("plain", None, 40_000, 10), record("reasoning", Some(Effort::Low), 60_000, 30),
        record("reasoning", Some(Effort::High), 80_000, 100), record("reasoning", Some(Effort::Max), 99_000, 200)]);
    (config, picker, feed)
}

fn requested_profiles_fixture() -> (RouterConfig, ui::ModelCatalog, Arc<Snapshot>) {
    let openai = OpenAiAdapter::new().unwrap();
    let anthropic = AnthropicAdapter::new().unwrap();
    let profiles = [
        (&openai as &dyn ProviderAdapter, "gpt-6-luna", "noli-openai"),
        (&openai as &dyn ProviderAdapter, "gpt-6.1-sol", "noli-openai"),
        (&anthropic as &dyn ProviderAdapter, "claude-haiku-5-5", "noli-anthropic"),
        (&anthropic as &dyn ProviderAdapter, "claude-opus-5-5", "noli-anthropic"),
    ];
    let efforts = [Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh];
    let mut sources = Vec::new();
    let mut models = Vec::new();
    let mut records = Vec::new();
    for (model_index, (adapter, model, provider)) in profiles.into_iter().enumerate() {
        let account = fixture::account(provider, adapter.family(), Channel::ApiKey { workspace_id: None });
        let mut capabilities = adapter.capabilities(&account, model).unwrap();
        assert!(capabilities.reasoning, "{model}");
        for effort in efforts {
            assert!(capabilities.efforts.contains(&effort), "{model}: {effort:?}");
            assert_eq!(capabilities.effort_mapping.as_ref().unwrap().levels.get(&effort),
                Some(&EffortEncoding::Level(effort)), "{model}: {effort:?}");
        }
        // Static OpenAI capabilities omit context. Supply only a synthetic
        // test context, preserving the adapters' actual supported effort maps.
        if capabilities.context_window.is_none() {
            capabilities.context_window = fixture::caps().context_window;
        }
        models.push(ui::ModelOption { id: format!("{provider}/{model}"), name: model.into(), provider: provider.into(),
        reasoning: capabilities.reasoning,
        thinking_levels: capabilities.efforts.iter().map(|effort| effort.as_str().into()).collect(),
        context_window: capabilities.context_window, context_pricing: None, metadata: None, controls: None, strict_tools: capabilities.strict_tools, });
        // Unique generated fixtures. Medium is dominated within each model;
        // the first three Xhigh pairs are dominated by the next model's Low pair.
        for (effort_index, effort) in efforts.into_iter().enumerate() {
            let ordinal = u32::try_from(model_index * efforts.len() + effort_index).unwrap();
            let premium = if effort_index == 1 || (effort_index == 3 && model_index < 3) { 25 } else { 0 };
            let mut measured = record(model, Some(effort), 40_000 + ordinal * 1_000,
                100 + u64::from(ordinal) * 10 + premium);
            measured.family = account.family;
            records.push(measured);
        }
        for effort in [Effort::None, Effort::Minimal, Effort::Max] {
            if !capabilities.efforts.contains(&effort) { continue; }
            let (intelligence, cost) = if effort == Effort::Max {
                (1_000_000 - u32::try_from(model_index).unwrap(), 1)
            } else {
                (10_000 + u32::try_from(model_index).unwrap(), 1_000)
            };
            let mut measured = record(model, Some(effort), intelligence, cost);
            measured.family = account.family;
            records.push(measured);
        }
        sources.push(RouteModel {
            selector: model.into(), upstream_model: model.into(), account: account.id,
            family: account.family, channel: account.channel, capabilities,
            prefix_pinned: false, max_concurrent: None,
        });
    }
    (RouterConfig::compile(RoutingPolicy::default(), sources),
        ui::ModelCatalog { models, ..Default::default() }, snapshot(records))
}

#[test]
fn auto_model_requested_profiles_pair_all_supported_concrete_efforts_and_exclude_measured_max() {
    let (config, picker, feed) = requested_profiles_fixture();
    let candidates = eligible(&config, &picker, &feed, 100, 1);
    let expected: std::collections::BTreeSet<_> = picker.models.iter().flat_map(|option| {
        ["low", "medium", "high", "xhigh"].map(|effort| (option.id.clone(), effort.to_owned()))
    }).collect();
    let actual: std::collections::BTreeSet<_> = candidates.iter()
        .map(|candidate| (candidate.model.clone(), candidate.thinking.clone())).collect();
    assert_eq!(expected.len(), 16);
    assert_eq!(candidates.len(), expected.len());
    assert_eq!(actual, expected);
    assert_eq!(candidates.iter().map(|candidate| candidate.record_id.as_str())
        .collect::<std::collections::BTreeSet<_>>().len(), 16);
    assert_eq!(candidates.iter().map(|candidate| candidate.intelligence_milli)
        .collect::<std::collections::BTreeSet<_>>().len(), 16);
    assert_eq!(candidates.iter().map(|candidate| candidate.cost_per_task_micros)
        .collect::<std::collections::BTreeSet<_>>().len(), 16);
    for candidate in &candidates {
        let measured = feed.records.iter().find(|record| record.id == candidate.record_id).unwrap();
        assert_eq!(candidate.intelligence_milli, measured.intelligence_milli);
        assert_eq!(candidate.cost_per_task_micros, measured.cost_per_task_micros);
        assert_eq!(candidate.thinking, measured.effort.unwrap().as_str());
    }
    let max_records: Vec<_> = feed.records.iter().filter(|record| record.effort == Some(Effort::Max)).collect();
    assert_eq!(max_records.len(), 2);
    for record in max_records {
        let source = &config.models[&record.upstream_models[0]][0];
        assert!(source.capabilities.efforts.contains(&Effort::Max));
        assert_eq!(source.capabilities.effort_mapping.as_ref().unwrap().levels.get(&Effort::Max),
            Some(&EffortEncoding::Level(Effort::Max)));
        assert!(picker.models.iter().any(|option| option.id.split_once('/').is_some_and(|(_, selector)| selector == source.selector)
            && option.thinking_levels.iter().any(|level| level == "max")));
        assert!(candidates.iter().all(|candidate| record.intelligence_milli > candidate.intelligence_milli
            && record.cost_per_task_micros < candidate.cost_per_task_micros));
        assert!(!candidates.iter().any(|candidate| candidate.record_id == record.id));
    }
}

#[test]
fn comparison_omits_unavailable_dataset_models_and_stale_picker_entries() {
    let (config, mut picker, feed) = candidates_fixture();
    picker.models.push(option("unavailable", true, &["low"]));
    let mut feed = (*feed).clone();
    feed.records.push(record("unavailable", Some(Effort::Low), 90_000, 1));
    let result = eligibility(&config, &picker, &feed, 0, 0);
    assert!(result.candidates.iter().all(|pair| pair.model != "noli-openai/unavailable"));
    assert!(result.exclusions.iter().all(|pair| picker.models.iter().any(|option| option.id == pair.model)
        && pair.model.split_once('/').is_some_and(|(_, selector)| config.models.contains_key(selector))));
    assert!(result.exclusions.iter().any(|pair| pair.effort.as_deref() == Some("max")));
}

#[test]
fn comparison_lists_a_model_once_not_again_for_its_shortcut() {
    let mut shortcut = source("reasoning", "a", true);
    shortcut.selector = "default".into();
    let config = RouterConfig::compile(RoutingPolicy::default(), [source("reasoning", "a", true), shortcut]);
    let mut alias = option("default", true, &["low", "high"]);
    alias.metadata = Some(ui::gateway::catalog::ModelMetadata { visibility: Some("shortcut".into()), variant_of: Some("reasoning".into()), ..Default::default() });
    let picker = ui::ModelCatalog { models: vec![option("reasoning", true, &["low", "high"]), alias], ..Default::default() };
    let feed = snapshot(vec![record("reasoning", Some(Effort::Low), 60_000, 30), record("reasoning", Some(Effort::High), 80_000, 100)]);
    let result = eligibility(&config, &picker, &feed, 0, 0);
    assert_eq!(result.candidates.iter().map(|pair| (pair.model.as_str(), pair.thinking.as_str())).collect::<Vec<_>>(),
        [("noli-anthropic/reasoning", "low"), ("noli-anthropic/reasoning", "high")]);
    assert!(result.exclusions.iter().all(|pair| pair.model != "noli-anthropic/default"));
}

#[test]
fn auto_model_requested_profile_frontier_compares_pairs_within_and_across_models() {
    let (config, picker, feed) = requested_profiles_fixture();
    let candidates = eligible(&config, &picker, &feed, 100, 0);
    let dominates = |better: &Candidate, worse: &Candidate| {
        better.intelligence_milli >= worse.intelligence_milli
            && better.cost_per_task_micros <= worse.cost_per_task_micros
            && (better.intelligence_milli > worse.intelligence_milli
                || better.cost_per_task_micros < worse.cost_per_task_micros)
    };
    let expected: std::collections::BTreeSet<_> = candidates.iter()
        .filter(|candidate| !candidates.iter().any(|other| dominates(other, candidate)))
        .map(|candidate| (candidate.model.clone(), candidate.thinking.clone())).collect();
    let mut reversed = candidates.clone(); reversed.reverse();
    let selected = frontier(candidates.clone());
    assert_eq!(frontier(reversed), selected);
    assert_eq!(selected.iter().map(|candidate| (candidate.model.clone(), candidate.thinking.clone()))
        .collect::<std::collections::BTreeSet<_>>(), expected);
    assert_eq!(selected.len(), 9);
    assert!(selected.len() < candidates.len());
    for option in &picker.models {
        assert!(selected.iter().any(|candidate| candidate.model == option.id && candidate.thinking == "low"));
        assert!(selected.iter().any(|candidate| candidate.model == option.id && candidate.thinking == "high"));
        let medium = candidates.iter().find(|candidate| candidate.model == option.id && candidate.thinking == "medium").unwrap();
        assert!(selected.iter().any(|candidate| candidate.model == option.id && dominates(candidate, medium)));
        assert!(!selected.iter().any(|candidate| candidate.model == option.id && candidate.thinking == "medium"));
    }
    for option in &picker.models[..3] {
        let xhigh = candidates.iter().find(|candidate| candidate.model == option.id && candidate.thinking == "xhigh").unwrap();
        assert!(selected.iter().any(|candidate| candidate.model != option.id && candidate.thinking == "low"
            && dominates(candidate, xhigh)));
        assert!(!selected.iter().any(|candidate| candidate.model == option.id && candidate.thinking == "xhigh"));
    }
    assert!(selected.iter().any(|candidate| candidate.model == "noli-anthropic/claude-opus-5-5"
        && candidate.thinking == "xhigh"));
}


#[test]
fn auto_model_exact_identity_supported_efforts_and_context_are_required() {
    let (config, picker, feed) = candidates_fixture();
    let eligible = eligible(&config, &picker, &feed, 100, 0);
    assert_eq!(eligible.len(), 3);
    assert!(eligible.iter().any(|candidate| candidate.model.ends_with("/plain") && candidate.thinking == "off"));
    assert!(!eligible.iter().any(|candidate| candidate.thinking == "max"));
    assert!(super::eligible(&config, &picker, &feed, 200_000, 0).is_empty());
    let mut wrong_family = (*feed).clone();
    for record in &mut wrong_family.records { record.family = ProviderFamily::OpenAi; }
    assert!(super::eligible(&config, &picker, &wrong_family, 100, 0).is_empty());
    let mut wrong_name = (*feed).clone();
    for record in &mut wrong_name.records { record.upstream_models = vec!["Reasoning display name".into()]; }
    assert!(super::eligible(&config, &picker, &wrong_name, 100, 0).is_empty());
    let mut remapped = config.clone();
    remapped.models.get_mut("reasoning").unwrap()[0].capabilities.effort_mapping.as_mut().unwrap()
        .levels.insert(Effort::High, EffortEncoding::Level(Effort::Low));
    assert!(!super::eligible(&remapped, &picker, &feed, 100, 0).iter().any(|candidate| candidate.thinking == "high"));
}

#[test]
fn auto_model_disabled_and_merged_unsupported_sources_are_excluded() {
    let (mut config, picker, feed) = candidates_fixture();
    let disabled = AccountRule { enabled: false, ..Default::default() };
    let policy = RoutingPolicy { accounts: [(AccountId::new("a"), disabled)].into(), ..Default::default() };
    assert!(eligible(&RouterConfig::compile(policy, config.models.values().flatten().cloned()), &picker, &feed, 0, 0).is_empty());
    let mut ambiguous = source("reasoning", "b", true);
    ambiguous.family = ProviderFamily::OpenAi;
    config.models.get_mut("reasoning").unwrap().push(ambiguous);
    assert!(eligible(&config, &picker, &feed, 100, 0).iter().all(|candidate| candidate.model.ends_with("/plain")));
    let mut no_images = config.clone();
    no_images.models.get_mut("plain").unwrap()[0].capabilities.image_in = false;
    assert!(eligible(&no_images, &picker, &feed, 100, 1).is_empty());
    let mut no_tools = config.clone();
    no_tools.models.get_mut("plain").unwrap()[0].capabilities.tools = false;
    assert!(eligible(&no_tools, &picker, &feed, 100, 0).is_empty());
    let mut no_controls = config.clone();
    no_controls.models.get_mut("plain").unwrap()[0].capabilities.controls = None;
    assert!(eligible(&no_controls, &picker, &feed, 100, 0).is_empty());
}

#[test]
fn auto_model_pareto_uses_only_intelligence_and_task_cost_and_retains_ties() {
    let make = |model: &str, intelligence, cost| Candidate {
        model: model.into(), name: model.into(), thinking: "off".into(), record_id: model.into(),
        intelligence_milli: intelligence, cost_per_task_micros: cost, context_window: 200_000, image_in: true,
    };
    let expected = vec![make("equal-a", 50, 1), make("equal-b", 50, 1), make("smarter", 90, 5)];
    let mut input = expected.clone();
    input.extend([make("dominated", 30, 1), make("same-score-expensive", 50, 2), make("worse-expensive", 60, 8)]);
    input.reverse();
    assert_eq!(frontier(input), expected);
    let many: Vec<_> = (0..100).map(|index| make(&format!("model-{index:03}"), index, u64::from(index))).collect();
    let full = frontier(many.clone());
    assert_eq!(full, many);
    let (bounded, representation) = judge_representation(&full);
    assert_eq!(bounded.len(), MAX_FRONTIER);
    assert_eq!(representation.total, 100);
    assert_eq!(bounded.first(), many.first());
    assert_eq!(bounded.last(), many.last());
}

#[test]
fn auto_model_judge_input_is_invariant_to_candidate_identity() {
    let (config, picker, feed) = requested_profiles_fixture();
    let candidates = frontier(eligible(&config, &picker, &feed, 100, 0));
    let (_, representation) = judge_representation(&candidates);
    let original = judge_prompt(&candidates, "Fix a race in the request queue", 0, &representation);
    let mut renamed = candidates.clone();
    for candidate in &mut renamed {
        candidate.model = "different-provider/different-model".into();
        candidate.name = "Different model name".into();
        candidate.record_id = "different-publisher-record".into();
    }
    assert_eq!(original, judge_prompt(&renamed, "Fix a race in the request queue", 0, &representation));
    let task: serde_json::Value = serde_json::from_str(&original).unwrap();
    for pair in task["candidates"].as_array().unwrap() {
        let fields: BTreeSet<_> = pair.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(fields, ["thinking", "intelligence_milli", "cost_per_task_micros", "context_window", "image_in"].into());
    }
}

#[test]
fn auto_model_judge_prompt_and_json_are_bounded_and_strict() {
    let (config, picker, feed) = candidates_fixture();
    let candidates = frontier(eligible(&config, &picker, &feed, 10, 0));
    let (_, representation) = judge_representation(&candidates);
    let prompt = judge_prompt(&candidates, &"é".repeat(MAX_TASK_BYTES), 2, &representation);
    let parsed: serde_json::Value = serde_json::from_str(&prompt).unwrap();
    assert_eq!(parsed["original_task"].as_str().unwrap().len(), MAX_TASK_BYTES);
    assert_eq!(parsed["task_truncated"], true);
    assert!(parse_judgment(r#"{"candidate":0,"reason":"Simple coding task"}"#, candidates.len()).is_some());
    for invalid in [r#"{"candidate":99,"reason":"bad"}"#, r#"{"candidate":0,"reason":""}"#,
        r#"{"candidate":-1,"reason":"bad"}"#, r#"{"candidate":0,"reason":"bad","model":"invented"}"#,
        "```json\n{}\n```", r#"{"candidate":0,"reason":"line\nbreak"}"#]
    { assert!(parse_judgment(invalid, candidates.len()).is_none(), "{invalid}"); }
    let large = serde_json::json!({"candidate":0,"reason":"x".repeat(MAX_REASON_BYTES + 1)}).to_string();
    assert!(parse_judgment(&large, candidates.len()).is_none());
}

struct JudgeScript { text: &'static str, hang: bool }
impl Executor for JudgeScript {
    fn run(&self, caller: Arc<CallerIdentity>, request: ClientRequest, _: CancellationToken) -> ClientStream {
        assert!(matches!(&caller.kind, noli_gateway::caller::CallerKind::Background { component: Component::Other(name), .. } if name == "auto_model"));
        assert_eq!(request.role.as_ref().map(RoleName::as_str), Some("judge"));
        let ClientOperation::Generate(request) = request.operation else { panic!("canonical Judge request required") };
        assert!(request.model.is_empty());
        assert!(request.tools.is_empty());
        assert_eq!(request.output.max_tokens, None, "Judge uses the selected role/model policy, not a guessed universal side-query cap");
        assert_eq!(request.reasoning, None);
        assert_eq!(request.cache, Default::default());
        assert!(request.system.iter().all(|part| matches!(part, ContentPart::Text { cache: None, .. })));
        if self.hang { return ClientStream { items: futures::stream::pending().boxed() }; }
        let text = if self.text == "choose-high" {
            let ContentPart::Text { text, .. } = &request.messages[0].content[0] else { panic!("Judge task JSON required") };
            let task: serde_json::Value = serde_json::from_str(text).unwrap();
            let candidate = task["candidates"].as_array().unwrap().iter().enumerate()
                .max_by_key(|(_, pair)| pair["intelligence_milli"].as_u64().unwrap()).unwrap().0;
            serde_json::json!({"candidate":candidate,"reason":"Measured high effort fits this task."}).to_string()
        } else { self.text.into() };
        ClientStream { items: futures::stream::iter([
            ClientChunk::Event(StreamEvent::ContentBlock { index: 0, content: ContentPart::Text { text, cache: None } }),
            ClientChunk::Event(StreamEvent::Stop(StopReason::EndTurn)),
        ]).boxed() }
    }
}
fn client(text: &'static str, hang: bool) -> GatewayClient {
    let slot = crate::gateway::internal::ExecutorSlot::default();
    slot.install(Arc::new(JudgeScript { text, hang }));
    GatewayClient::new(MachineId::new("auto-model-tests"), Arc::new(crate::gateway::tokens::CallerTokens::default()),
        slot, CancellationToken::new(), Duration::from_secs(300))
}
fn judge_inputs() -> Inputs {
    let (config, picker, feed) = candidates_fixture();
    let frontier = frontier(eligible(&config, &picker, &feed, 10, 0));
    let (_, representation) = judge_representation(&frontier);
    Inputs {
        policy_revision: 17, frontier, representation,
        data: BenchmarkDataStatus { source: feed.source.clone(), snapshot_id: Some(feed.snapshot_id.clone()), digest: Some(feed.digest.clone()), origin: "bundled".into(), checked_ms: None, published_ms: feed.published_ms, stale: true, status: "verified".into() },
        snapshot: Some(feed),
    }
}

#[tokio::test]
async fn auto_model_bad_judge_fails_closed_and_valid_judge_preserves_pair() {
    let invalid = judge(&judge_inputs(), Some(&client(r#"{"candidate":999,"reason":"bad"}"#, false)), "task".into(), "original task", 0).await;
    assert!(matches!(invalid, Err(Failure::Other { code: "auto_model.judge_invalid", .. })));
    let selected = judge(&judge_inputs(), Some(&client(r#"{"candidate":1,"reason":"Low effort is sufficient."}"#, false)), "task".into(), "original task", 0).await.unwrap();
    assert_eq!(selected.model, "noli-anthropic/reasoning");
    assert_eq!(selected.thinking, "low");
    assert!(selected.benchmark_backed);
    assert_eq!(selected.policy_revision, 17);
    assert_eq!(selected.data.unwrap().digest.as_deref(), Some("synthetic-digest"));
    let plain = judge(&judge_inputs(), Some(&client(r#"{"candidate":0,"reason":"No reasoning is required."}"#, false)), "task".into(), "original task", 0).await.unwrap();
    assert_eq!(plain.model, "noli-anthropic/plain");
    assert_eq!(plain.thinking, "off");
    let absent = judge(&judge_inputs(), None, "task".into(), "task", 0).await;
    assert!(matches!(absent, Err(Failure::Other { code: "auto_model.judge_unavailable", .. })));
    let mut no_feed = judge_inputs(); no_feed.snapshot = None;
    assert!(matches!(judge(&no_feed, None, "task".into(), "task", 0).await, Err(Failure::Other { code: "auto_model.frontier_unavailable", .. })));
    let mut empty = judge_inputs(); empty.frontier.clear();
    assert!(matches!(judge(&empty, None, "task".into(), "task", 0).await, Err(Failure::Other { code: "auto_model.frontier_unavailable", .. })));
}

#[tokio::test(start_paused = true)]
async fn auto_model_judge_timeout_does_not_choose_main() {
    let client = client("", true);
    assert!(matches!(judge(&judge_inputs(), Some(&client), "task".into(), "task", 0).await, Err(Failure::Other { code: "auto_model.judge_unavailable", .. })));
}

fn settings(model: &str) -> ui::ThreadSettings {
    ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never,
        model: Some(model.into()), thinking: Some("high".into()), profile: None }
}
fn runtime_at(path: &std::path::Path) -> (Arc<Runtime>, Arc<FakeAgent>) {
    let core = Arc::new(Core::open(&path.join("noli.db")).unwrap());
    let agent = Arc::new(FakeAgent::new());
    let mut capabilities = FakeAgent::default_capabilities();
    for capability in [p::Capability::SlashCommands, p::Capability::Resume] {
        capabilities.set(capability, p::CapabilityState::Available { detail: "auto fixture".into() });
    }
    agent.set_capabilities(capabilities);
    let factory_agent = agent.clone();
    let runtime = Runtime::with_factory(core, crate::runtime::RuntimeConfig {
        identity: crate::runtime::ServerIdentity { server_id: "auto-runtime".into(), server_version: "test".into(), started_ms: 0 },
        data_dir: path.to_owned(), host: Host::local(), launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()),
        omp_path: None, secrets: Arc::new(crate::secrets::FileStore::new(path.join("secrets.json"))), live: Arc::new(|_, _| {}),
    }, Arc::new(move |_| factory_agent.clone())).unwrap();
    let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    let store = runtime.gateway.store().unwrap();
    store.upsert(row.clone()).unwrap();
    let mut reasoning = fixture::model("claude-haiku-5-5");
    reasoning.capabilities = Some(source("reasoning", "account", true).capabilities);
    store.save_catalog_snapshot(&row.id, crate::reactor::now_ms(), Some(vec![reasoning, fixture::model("plain")])).unwrap();
    let mut policy = RoutingPolicy { default_effort: "high".into(), ..Default::default() };
    policy.models.insert(ModelPattern::new("claude-haiku-5-5"), ModelRule { alias: Some("reasoning".into()), ..Default::default() });
    policy.roles.insert(RoleName::new("default"), RoleRoute { primary: ModelRef::new("reasoning"), effort: None, fallbacks: vec![] });
    store.set_policy(store.policy().unwrap().revision, policy).unwrap();
    runtime.gateway.install_executor(Arc::new(JudgeScript { text: "choose-high", hang: false }));
    (runtime, agent)
}

#[tokio::test]
async fn auto_model_conversations_reject_prewalk_before_and_after_selection() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, _) = runtime_at(dir.path());
    let store = runtime.gateway.store().unwrap();
    let mut policy = store.policy().unwrap();
    policy.policy.prewalk.enabled = true;
    store.set_policy(policy.revision, policy.policy).unwrap();
    let thread = runtime.create_thread(None, None, false, None, settings("auto")).await.unwrap();
    assert_eq!(thread.settings.prewalk.as_ref().and_then(|choice| choice.enabled), Some(false));
    let manual = runtime.create_thread(None, None, false, None, settings("noli-anthropic/reasoning")).await.unwrap();
    runtime.set_session(&manual.id, Some(Some("auto".into())), None, None, None).await.unwrap();
    assert_eq!(runtime.summary(&manual.id).unwrap().settings.prewalk.as_ref().and_then(|choice| choice.enabled), Some(false));
    let choice = Some(ui::gateway::policy::PrewalkOverride { enabled: Some(true), target: None });
    assert!(matches!(runtime.set_prewalk(&thread.id, choice.clone()).await,
        Err(Failure::Other { code: "prewalk.auto_model", .. })));
    let mut decision = judge(&judge_inputs(), Some(&client("{\"candidate\":0,\"reason\":\"Suitable\"}", false)),
        thread.id.clone(), "task", 0).await.unwrap();
    decision.model = "noli-anthropic/reasoning".into();
    runtime.core().decide(&ThreadId::new(&thread.id), &[DecidedEvent::ThreadAutoModelSelected { decision }]).unwrap();
    assert!(matches!(runtime.set_prewalk(&thread.id, choice).await,
        Err(Failure::Other { code: "prewalk.auto_model", .. })));
    assert_eq!(runtime.summary(&thread.id).unwrap().settings.auto_compaction, None);
}

#[tokio::test]
async fn auto_model_disabled_model_and_effort_follow_real_projected_picker() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, _) = runtime_at(dir.path());
    let store = runtime.gateway.store().unwrap();
    let mut policy = store.policy().unwrap();
    policy.policy.models.insert(ModelPattern::new("plain"), ModelRule { hidden: true, ..Default::default() });
    policy.policy.models.insert(ModelPattern::new("claude-haiku-5-5"), ModelRule { alias: Some("reasoning".into()), disabled_efforts: [Effort::High].into(), ..Default::default() });
    store.set_policy(policy.revision, policy.policy).unwrap();
    let owner = runtime.clone();
    let (config, picker) = tokio::task::spawn_blocking(move || (
        owner.gateway.router().unwrap().config(), crate::gateway::omp_projection::picker(&owner.gateway)
    )).await.unwrap();
    let mut measured = record("claude-haiku-5-5", Some(Effort::Low), 60_000, 30);
    measured.upstream_models = vec!["claude-haiku-5-5".into()];
    let feed = snapshot(vec![measured]);
    let candidates = eligible(&config, &picker, &feed, 100, 0);

    // Missing task headroom must not bypass conservative context checks.
    let owner = runtime.clone();
    let result = tokio::task::spawn_blocking(move || inputs(&owner, 200_000, 0)).await.unwrap();
    assert!(matches!(result, Err(Failure::Other { code: "auto_model.frontier_unavailable", .. })));
    assert!(candidates.iter().any(|pair| pair.model == "noli-anthropic/reasoning" && pair.thinking == "low"));
    assert!(candidates.iter().all(|pair| pair.thinking == "low"));
}

#[tokio::test]
async fn auto_model_compares_shared_claude_efforts_across_subscription_and_api_key_maps() {
    // #156: subscription discovery declares adaptive levels only; the API-key
    // profile also declares `none` and a raw budget range. The shared levels
    // must reach Comparison and Auto; a selector with no shared level is listed.
    let dir = tempfile::tempdir().unwrap();
    let (runtime, _) = runtime_at(dir.path());
    let store = runtime.gateway.store().unwrap();
    let levels = [Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh, Effort::Max];
    let claude = |id: &str, efforts: &[Effort], encode: fn(Effort) -> EffortEncoding, budget_range: Option<(u32, u32)>| {
        let mut discovered = fixture::model(id);
        let caps = discovered.capabilities.as_mut().unwrap();
        caps.reasoning = true;
        caps.max_output_tokens = Some(128_000);
        caps.efforts = efforts.to_vec();
        caps.effort_mapping = Some(EffortMapping { levels: efforts.iter().map(|effort| (*effort, encode(*effort))).collect(), budget_range });
        discovered
    };
    let api_levels: Vec<_> = std::iter::once(Effort::None).chain(levels).collect();
    for (account, channel, models) in [
        ("api", Channel::ApiKey { workspace_id: None }, vec![claude("claude-opus-5-5", &api_levels, EffortEncoding::Level, Some((1024, 127_999))),
            claude("claude-sonnet-5-5", &[Effort::Low], |_| EffortEncoding::Budget(2048), Some((1024, 127_999)))]),
        ("subscription", Channel::Subscription, vec![claude("claude-opus-5-5", &levels, EffortEncoding::Level, None),
            claude("claude-sonnet-5-5", &[Effort::Low], EffortEncoding::Level, None)]),
    ] {
        let row = fixture::account(account, ProviderFamily::Anthropic, channel);
        store.upsert(row.clone()).unwrap();
        store.save_catalog_snapshot(&row.id, crate::reactor::now_ms(), Some(models)).unwrap();
    }
    let owner = runtime.clone();
    let (picker, config, unavailable) = tokio::task::spawn_blocking(move || {
        crate::gateway::omp_projection::picker_boundary(&owner.gateway)
    }).await.unwrap().unwrap();
    let opus = picker.models.iter().find(|model| model.id == "noli-anthropic/claude-opus-5-5").unwrap();
    assert_eq!(opus.thinking_levels, ["low", "medium", "high", "xhigh", "max"]);
    let feed = snapshot(AUTO_EFFORTS.iter().zip(0..).map(|(effort, rank)| {
        record("claude-opus-5-5", Some(*effort), 60_000 + rank * 1_000, 30 + u64::from(rank) * 10)
    }).collect());
    let boundary = Boundary {
        policy_revision: 0, config, picker, unavailable, snapshot: Some(feed.clone()),
        data: BenchmarkDataStatus { source: feed.source.clone(), snapshot_id: Some(feed.snapshot_id.clone()), digest: Some(feed.digest.clone()), origin: "bundled".into(), checked_ms: None, published_ms: feed.published_ms, stale: true, status: "verified".into() },
    };
    let (comparison, judged) = comparison(&boundary, 100, 0);
    let compared: BTreeSet<_> = comparison.pairs.iter()
        .filter(|pair| pair.model == "noli-anthropic/claude-opus-5-5").map(|pair| pair.effort.as_str()).collect();
    assert_eq!(compared, BTreeSet::from(["low", "medium", "high", "xhigh"]));
    assert!(judged.iter().any(|pair| pair.model == "noli-anthropic/claude-opus-5-5"));
    assert!(comparison.exclusions.iter().any(|exclusion| exclusion.model == "noli-anthropic/claude-sonnet-5-5"
        && exclusion.reason == "Not available yet: thinking options are unavailable"), "{:?}", comparison.exclusions);
}


async fn accepted_prompt_failed(runtime: &Arc<Runtime>, thread: &str, accepted: &ui::TurnAccepted, text: &str, detail: &str) {
    runtime.wait_accepted_effects(thread).await.unwrap();
    let snapshot = runtime.thread_snapshot(thread).unwrap();
    assert!(snapshot.thread.needs_attention);
    let prompt = snapshot.items.iter().find(|item| item.turn_id.as_deref() == Some(accepted.turn_id.as_str())).unwrap();
    assert!(matches!(&prompt.body, ui::TimelineBody::Prompt { text: saved, state: ui::PromptState::Failed, error: Some(error), .. } if saved == text && error.contains(detail)), "{:?}", prompt.body);
}

#[tokio::test]
async fn auto_model_main_with_no_enabled_concrete_effort_fails_before_native_launch() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, agent) = runtime_at(dir.path());
    let store = runtime.gateway.store().unwrap();
    let mut policy = store.policy().unwrap();
    policy.policy.default_effort = "auto".into();
    policy.policy.models.insert(ModelPattern::new("plain"), ModelRule { hidden: true, ..Default::default() });
    policy.policy.models.insert(ModelPattern::new("claude-haiku-5-5"), ModelRule {
        alias: Some("reasoning".into()), disabled_efforts: [Effort::Low, Effort::High].into(), ..Default::default()
    });
    store.set_policy(policy.revision, policy.policy).unwrap();
    let thread = runtime.create_thread(None, None, false, None, settings("auto")).await.unwrap();
    let accepted = runtime.send(&thread.id, "do not launch".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    accepted_prompt_failed(&runtime, &thread.id, &accepted, "do not launch", "frontier").await;
    assert!(!agent.received().iter().any(|operation| matches!(operation,
        Operation::Start { .. } | Operation::Resume { .. })));
    let chosen = runtime.summary(&thread.id).unwrap();
    assert_eq!(chosen.settings.model.as_deref(), Some("auto"));
    assert!(chosen.presentation.auto_model.is_none());
    assert!(!runtime.core().has_turns(&ThreadId::new(&thread.id)).unwrap());
    runtime.shutdown().await;
}

#[tokio::test]
async fn auto_model_unmeasured_main_does_not_launch_or_persist_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, agent) = runtime_at(dir.path());
    let store = runtime.gateway.store().unwrap();
    let account = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    store.save_catalog_snapshot(&account.id, crate::reactor::now_ms(), Some(vec![fixture::model("plain")])).unwrap();
    let thread = runtime.create_thread(None, None, false, None, settings("auto")).await.unwrap();
    let accepted = runtime.send(&thread.id, "plain first prompt".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    accepted_prompt_failed(&runtime, &thread.id, &accepted, "plain first prompt", "frontier").await;
    assert!(runtime.summary(&thread.id).unwrap().presentation.auto_model.is_none());
    assert!(!agent.received().iter().any(|operation| matches!(operation, Operation::Start { .. } | Operation::Resume { .. })));
    runtime.shutdown().await;
}

#[tokio::test]
async fn auto_model_first_choice_is_durable_before_failed_launch_and_retry_does_not_reselect() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, agent) = runtime_at(dir.path());
    let thread = runtime.create_thread(None, None, false, None, settings("auto")).await.unwrap();
    assert_eq!(thread.settings.thinking.as_deref(), Some("auto"));
    agent.queue_result(OpKind::Start, Err(p::AgentError::Agent { message: "first native launch failed".into() }));
    let accepted = runtime.send(&thread.id, "first prompt".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    accepted_prompt_failed(&runtime, &thread.id, &accepted, "first prompt", "first native launch failed").await;
    let chosen = runtime.summary(&thread.id).unwrap();
    let decision = chosen.presentation.auto_model.unwrap();
    assert_eq!(chosen.settings.model.as_deref(), Some(decision.model.as_str()));
    assert_eq!(chosen.settings.thinking.as_deref(), Some(decision.thinking.as_str()));
    assert_eq!(decision.model, "noli-anthropic/reasoning");
    assert_eq!(decision.thinking, "high");
    assert!(decision.benchmark_backed);
    assert!(decision.data.as_ref().unwrap().digest.is_some());
    assert!(!runtime.core().has_turns(&ThreadId::new(&thread.id)).unwrap());
    assert!(agent.received().iter().any(|operation| matches!(operation, Operation::Start { config }
        if config.model.as_deref() == Some(decision.model.as_str())
            && config.thinking.as_deref() == Some(decision.thinking.as_str()))));
    runtime.send(&thread.id, "retry prompt".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    runtime.wait_accepted_effects(&thread.id).await.unwrap();
    let retried = runtime.summary(&thread.id).unwrap();
    assert_eq!(retried.presentation.auto_model.as_ref(), Some(&decision));
    assert_eq!(retried.settings.thinking.as_deref(), Some(decision.thinking.as_str()));
    assert!(agent.received().iter().all(|operation| !matches!(operation,
        Operation::Start { config } | Operation::Resume { config, .. }
            if config.model.as_deref() != Some(decision.model.as_str())
                || config.thinking.as_deref() != Some(decision.thinking.as_str()))));
    runtime.shutdown().await;
    drop(runtime);
    let (restored, resumed_agent) = runtime_at(dir.path());
    let recovered = restored.summary(&thread.id).unwrap();
    assert_eq!(recovered.presentation.auto_model.as_ref(), Some(&decision));
    assert_eq!(recovered.settings.model.as_deref(), Some(decision.model.as_str()));
    assert_eq!(recovered.settings.thinking.as_deref(), Some(decision.thinking.as_str()));
    restored.commands(&thread.id).await.unwrap();
    assert!(resumed_agent.received().iter().any(|operation| matches!(operation, Operation::Resume { config, .. }
        if config.model.as_deref() == Some(decision.model.as_str())
            && config.thinking.as_deref() == Some(decision.thinking.as_str()))));
    assert_eq!(restored.summary(&thread.id).unwrap().presentation.auto_model.as_ref(), Some(&decision));
}

#[tokio::test]
async fn auto_model_manual_override_wins_and_selection_is_locked_after_turns_or_provenance() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, agent) = runtime_at(dir.path());
    let thread = runtime.create_thread(None, None, false, None, settings("auto")).await.unwrap();
    runtime.set_session(&thread.id, Some(Some("noli-anthropic/plain".into())), None, None, None).await.unwrap();
    runtime.send(&thread.id, "manual prompt".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    runtime.wait_accepted_effects(&thread.id).await.unwrap();
    assert!(runtime.summary(&thread.id).unwrap().presentation.auto_model.is_none());
    assert!(runtime.set_session(&thread.id, Some(Some("auto".into())), None, None, None).await.is_err());
    let selected = runtime.create_thread(None, None, false, None, settings("auto")).await.unwrap();
    // One agent instance cannot start two independent native conversations.
    // This scripted launch still traverses the real Runtime journal/outbox.
    agent.queue_result(OpKind::Start, Ok(p::OperationResult::Started {
        session: p::NativeSessionId::new("second-thread"),
        handle: p::ResumeHandle(serde_json::json!({"session":"second-thread"})),
        capabilities: FakeAgent::default_capabilities(),
    }));
    runtime.send(&selected.id, "choose once".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    runtime.wait_accepted_effects(&selected.id).await.unwrap();
    let decision = runtime.summary(&selected.id).unwrap().presentation.auto_model.unwrap();
    runtime.set_session(&selected.id, Some(Some("noli-anthropic/plain".into())), None, None, None).await.unwrap();
    let manually_changed = runtime.summary(&selected.id).unwrap();
    assert_eq!(manually_changed.settings.model.as_deref(), Some("noli-anthropic/plain"));
    assert_eq!(manually_changed.presentation.auto_model.as_ref(), Some(&decision));
    assert!(runtime.set_session(&selected.id, Some(Some("auto".into())), None, None, None).await.is_err());
}

#[tokio::test]
async fn auto_model_pending_launches_are_rejected_and_zero_turn_prewarm_cuts_over_on_send() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, agent) = runtime_at(dir.path());
    let pending = runtime.create_thread(None, None, false, None, settings("auto")).await.unwrap();
    assert!(runtime.commands(&pending.id).await.unwrap_err().to_string().contains("first prompt"));
    assert!(!agent.received().iter().any(|operation| matches!(operation, Operation::Start { .. })));
    let prewarmed = runtime.create_thread(None, None, false, None, settings("noli-anthropic/plain")).await.unwrap();
    runtime.commands(&prewarmed.id).await.unwrap();
    runtime.set_session(&prewarmed.id, Some(Some("auto".into())), None, None, None).await.unwrap();
    // FakeAgent is single-process by default; script its native resume reply
    // and prompt result without changing unrelated adapter behavior.
    agent.queue_result(OpKind::Resume, Ok(p::OperationResult::Started {
        session: p::NativeSessionId::new("prewarmed-resumed"),
        handle: p::ResumeHandle(serde_json::json!({"session":"prewarmed-resumed"})),
        capabilities: FakeAgent::default_capabilities(),
    }));
    agent.queue_result(OpKind::Send, Ok(p::OperationResult::Done));
    runtime.send(&prewarmed.id, "first admitted turn".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    runtime.wait_accepted_effects(&prewarmed.id).await.unwrap();
    let operations = agent.received();
    let stop = operations.iter().position(|operation| matches!(operation, Operation::Stop)).unwrap();
    let resume = operations.iter().position(|operation| matches!(operation, Operation::Resume { config, .. }
        if config.model.as_deref() == Some("noli-anthropic/reasoning")
            && config.thinking.as_deref() == Some("high"))).unwrap();
    assert!(stop < resume);
    let chosen = runtime.summary(&prewarmed.id).unwrap();
    let decision = chosen.presentation.auto_model.unwrap();
    assert_eq!(decision.thinking, "high");
    assert_eq!(chosen.settings.model.as_deref(), Some(decision.model.as_str()));
    assert_eq!(chosen.settings.thinking.as_deref(), Some(decision.thinking.as_str()));
    let id = ThreadId::new(&prewarmed.id);
    let mut legacy = runtime.core().thread(&id).unwrap().settings; legacy.model = Some("auto".into());
    runtime.core().decide(&id, &[DecidedEvent::ThreadSettingsChanged { settings: legacy }]).unwrap();
    assert!(runtime.commands(id.as_str()).await.unwrap_err().to_string().contains("existing conversation"));
    assert!(runtime.send(id.as_str(), "do not reselect".into(), vec![], ui::PromptDelivery::Prompt).await.is_err());
}

#[tokio::test]
#[ignore = "requires exact NOLI_NATIVE_TEST_OMP, NOLI_NATIVE_TEST_SDK, NOLI_NATIVE_TEST_BRIDGE and digest-bound NOLI_PARITY_ARTIFACT_PINS; run under synthetic HOME/network isolation"]
async fn auto_model_actual_native_bundled_selection_and_restart() {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use artifacts::{file_digest as hash_binary, tree_digest as hash_tree};
    fn copy_tree(source: &Path, target: &Path) {
        std::fs::create_dir_all(target).unwrap();
        for entry in std::fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let destination = target.join(entry.file_name());
            if entry.path().is_dir() { copy_tree(&entry.path(), &destination); }
            else { std::fs::copy(entry.path(), destination).unwrap(); }
        }
    }
    struct Script { judges: Arc<AtomicUsize>, turns: Arc<AtomicUsize> }
    impl Executor for Script {
        fn run(&self, caller: Arc<CallerIdentity>, request: ClientRequest, _: CancellationToken) -> ClientStream {
            let role = request.role.clone();
            let ClientOperation::Generate(request) = request.operation else { panic!("generate required") };
            let background = matches!(&caller.kind, noli_gateway::caller::CallerKind::Background { .. });
            let text = if background && role.as_ref().map(RoleName::as_str) == Some("title") {
                "Native Auto qualification".into()
            } else if background {
                assert_eq!(role.as_ref().map(RoleName::as_str), Some("judge"));
                self.judges.fetch_add(1, Ordering::SeqCst);
                let ContentPart::Text { text, .. } = &request.messages[0].content[0] else { panic!("Judge JSON") };
                let task: serde_json::Value = serde_json::from_str(text).unwrap();
                assert_eq!(task["original_task"], "Native measured Auto lifecycle qualification.");
                let pairs = task["candidates"].as_array().unwrap();
                assert!(pairs.iter().all(|pair| pair.get("model").is_none() && pair.get("name").is_none() && pair.get("record_id").is_none()));
                assert!(pairs.iter().all(|pair| matches!(pair["thinking"].as_str(), Some("low" | "medium" | "high" | "xhigh"))));
                serde_json::json!({"candidate":0,"reason":"The least-cost measured frontier pair fits this bounded task."}).to_string()
            } else {
                assert_eq!(request.model, "claude-haiku-5-5");
                let turn = self.turns.fetch_add(1, Ordering::SeqCst) + 1;
                format!("NATIVE_MEASURED_AUTO_TURN_{turn}")
            };
            ClientStream { items: futures::stream::iter([
                ClientChunk::Event(StreamEvent::Start { response_id: Some(format!("msg_native_auto_{}", uuid::Uuid::new_v4().simple())), model: "claude-haiku-5-5".into() }),
                ClientChunk::Event(if background {
                    StreamEvent::ContentBlock { index: 0, content: ContentPart::ProviderNative {
                        protocol: noli_gateway::canonical::WireProtocol::CodexResponses,
                        raw: noli_gateway::canonical::RawJson::from_value(&serde_json::json!({
                            "type":"message", "role":"assistant", "id":"judge-message", "status":"completed",
                            "content":[{"type":"output_text","text":text,"annotations":[]}]
                        })).unwrap(),
                    } }
                } else {
                    StreamEvent::TextDelta { index: 0, text }
                }),
                ClientChunk::Event(StreamEvent::Stop(StopReason::EndTurn)),
            ]).boxed() }
        }
    }
    #[derive(Debug)]
    struct RecordedLauncher(Arc<parking_lot::Mutex<Vec<String>>>);
    #[async_trait::async_trait]
    impl noli_adapter_omp::Launcher for RecordedLauncher {
        async fn launch(&self, command: noli_adapter_omp::LaunchCommand) -> Result<tokio::process::Child, noli_protocol::AgentError> {
            let directory = command.env.iter().find(|(name, _)| name == "NOLI_BRIDGE_DIR").map(|(_, path)| PathBuf::from(path));
            let child = noli_adapter_omp::Launcher::launch(&noli_adapter_omp::LocalLauncher::default(), command).await?;
            if let (Some(directory), Some(pid)) = (directory, child.id()) { self.0.lock().push(directory.join(format!("omp-{pid}.sock")).to_string_lossy().into_owned()); }
            Ok(child)
        }
    }
    fn runtime(path: &Path, judges: Arc<AtomicUsize>, turns: Arc<AtomicUsize>, ipc: Arc<parking_lot::Mutex<Vec<String>>>) -> Arc<Runtime> {
        let runtime = Runtime::new(Arc::new(Core::open(&path.join("core.db")).unwrap()), crate::runtime::RuntimeConfig {
            identity: crate::runtime::ServerIdentity { server_id: "native-auto-qualification".into(), server_version: "qualification".into(), started_ms: 0 },
            data_dir: path.into(), host: Host::local(), launcher: Arc::new(RecordedLauncher(ipc)),
            omp_path: None, secrets: Arc::new(crate::secrets::FileStore::new(path.join("secrets.json"))), live: Arc::new(|_, _| {}),
        }).unwrap();
        let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
        let adapter = AnthropicAdapter::new().unwrap();
        let store = runtime.gateway.store().unwrap();
        store.upsert(row.clone()).unwrap();
        store.save_catalog_snapshot(&row.id, crate::reactor::now_ms(), Some(vec![noli_gateway::DiscoveredModel {
            id: "claude-haiku-5-5".into(), display_name: None, capabilities: adapter.capabilities(&row, "claude-haiku-5-5"),
        }])).unwrap();
        let mut policy = RoutingPolicy::default();
        policy.prewalk.enabled = true;
        policy.prewalk.target = "@slow".into();
        policy.roles.insert(RoleName::new("default"), RoleRoute { primary: ModelRef::new("claude-haiku-5-5"), effort: Some(Effort::Low), fallbacks: vec![] });
        store.set_policy(store.policy().unwrap().revision, policy).unwrap();
        runtime.gateway.attach_runtime(Arc::downgrade(&runtime));
        runtime.gateway.start();
        runtime.gateway.install_executor(Arc::new(Script { judges, turns }));
        runtime
    }
    async fn complete(runtime: &Arc<Runtime>, thread: &str, marker: &str) {
        tokio::time::timeout(std::time::Duration::from_secs(45), async {
            loop {
                let snapshot = runtime.thread_snapshot(thread).unwrap();
                assert_ne!(snapshot.thread.activity, ui::ThreadActivity::Failed, "native qualification failed: {:?}", snapshot.items);
                let binding = runtime.core().active_binding(&ThreadId::new(thread)).unwrap();
                if let Some(file) = binding.as_ref().and_then(|binding| binding.handle.0["sessionFile"].as_str()) {
                    let history = std::fs::read_to_string(file).unwrap_or_default();
                    if history.contains(marker) && runtime.thread_snapshot(thread).unwrap().thread.activity == ui::ThreadActivity::Idle { break; }
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }).await.expect("actual native answer not persisted");
    }
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let binary = PathBuf::from(std::env::var_os("NOLI_NATIVE_TEST_OMP").unwrap());
    let sdk = PathBuf::from(std::env::var_os("NOLI_NATIVE_TEST_SDK").unwrap());
    let bridge = PathBuf::from(std::env::var_os("NOLI_NATIVE_TEST_BRIDGE").unwrap());
    let pins = artifacts::artifact_pins();
    pins.assert_selected(&binary, &sdk, &bridge);
    let bridge_version = pins.bridge_version.as_str();
    let version = pins.omp_version.as_str();
    let asset = crate::managed_omp::platform_asset().unwrap();
    let digest = pins.binary_sha256.clone();
    let managed = data.join("managed-omp");
    let release = managed.join(format!("releases/{version}-{asset}-{digest}"));
    std::fs::create_dir_all(release.join("sdk")).unwrap();
    let executable = release.join(crate::managed_omp::OMP_EXECUTABLE);
    if std::fs::hard_link(&binary, &executable).is_err() { std::fs::copy(&binary, &executable).unwrap(); }
    let copied_digest = hash_binary(&executable);
    assert_eq!(copied_digest, digest);
    copy_tree(sdk.parent().unwrap().parent().unwrap(), &release.join("sdk/node_modules"));
    std::fs::create_dir_all(managed.join("generations/qualification/root")).unwrap();
    let commit = pins.bridge_commit.as_str();
    let bridge_name = format!("{bridge_version}-{commit}");
    std::fs::create_dir_all(data.join("bridge-releases")).unwrap();
    copy_tree(&bridge, &data.join("bridge-releases").join(&bridge_name));
    std::fs::write(data.join("bridge-active.json"), serde_json::json!({"version":bridge_version,"commit":commit}).to_string()).unwrap();
    std::fs::write(managed.join("active.json"), serde_json::json!({"format":1,"id":"qualification","binary":{"version":version,"asset":asset,"sha256":digest},"bridge_version":bridge_version,"bridge_commit":commit,"state_generation":"qualification","previous":null}).to_string()).unwrap();
    let cloned_packages = release.join("sdk/node_modules/@oh-my-pi");
    let package_hashes: std::collections::BTreeMap<_, _> = ["pi-coding-agent", "pi-ai", "pi-agent-core", "pi-utils", "pi-catalog", "pi-wire", "pi-natives"].into_iter().map(|name| {
        let measured = hash_tree(&cloned_packages.join(name));
        assert_eq!(measured, hash_tree(&sdk.parent().unwrap().join(name)), "cloned package content differs: {name}");
        (name, measured)
    }).collect();
    let cloned_bridge = data.join("bridge-releases").join(&bridge_name);
    let bridge_hash = hash_tree(&cloned_bridge);
    assert_eq!(bridge_hash, pins.bridge_sha256);
    println!("ANTHROPIC_AUTO_RUNTIME {}", serde_json::json!({"scenario":"scripted_executor_native_auto", "binary":executable,
        "binary_sha256":copied_digest,"source_binary":binary,"source_sdk_root":sdk,"source_bridge_root":bridge,
        "sdk_root":cloned_packages.join("pi-coding-agent"),"bridge_root":cloned_bridge,"packages_sha256":package_hashes,"bridge_sha256":bridge_hash,
        "runtime_version":version,"bridge_version":bridge_version,"bridge_commit":commit}));
    let judges = Arc::new(AtomicUsize::new(0));
    let turns = Arc::new(AtomicUsize::new(0));
    let ipc = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let first = runtime(data, judges.clone(), turns.clone(), ipc.clone());
    let mut native_settings = first.core().settings().unwrap().0;
    native_settings.omp.profiles[0].source = ui::OmpProfileSource::Managed;
    first.core().apply(None, &noli_core::CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings: native_settings }], vec![]).unwrap();
    let native_target = first.native_target("default").await.unwrap();
    crate::native_settings::run_native(&native_target, "routing_keys", vec![]).await.expect("credential-free routing keys prerequisite");
    drop(native_target);
    let preview = comparison(&boundary(&first.gateway).unwrap(), 0, 0).0;
    assert_eq!(preview.data.origin, "bundled");
    assert!(preview.data.digest.is_some());
    assert!(!preview.pairs.is_empty());
    let thread = first.create_thread(None, None, false, None, settings("auto")).await.unwrap();
    first.send(&thread.id, "Native measured Auto lifecycle qualification.".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    complete(&first, &thread.id, "NATIVE_MEASURED_AUTO_TURN_1").await;
    let mut allowed_origins = vec![format!("http://{}", first.gateway.listener_addr().unwrap())];
    let decision = first.summary(&thread.id).unwrap().presentation.auto_model.unwrap();
    assert!(decision.benchmark_backed);
    assert!(preview.pairs.iter().any(|pair| pair.frontier && pair.model == decision.model && pair.effort == decision.thinking && Some(&pair.record_id) == decision.record_id.as_ref()));
    first.send(&thread.id, "Continue without reselection.".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    complete(&first, &thread.id, "NATIVE_MEASURED_AUTO_TURN_2").await;
    first.shutdown().await; drop(first);
    let reopened = runtime(data, judges.clone(), turns.clone(), ipc.clone());
    assert_eq!(reopened.summary(&thread.id).unwrap().presentation.auto_model.as_ref(), Some(&decision));
    reopened.send(&thread.id, "Resume without reselection.".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    complete(&reopened, &thread.id, "NATIVE_MEASURED_AUTO_TURN_3").await;
    allowed_origins.push(format!("http://{}", reopened.gateway.listener_addr().unwrap()));
    assert_eq!(reopened.summary(&thread.id).unwrap().presentation.auto_model.as_ref(), Some(&decision));
    assert_eq!(judges.load(Ordering::SeqCst), 1);
    assert_eq!(turns.load(Ordering::SeqCst), 3);
    println!("CERTIFIED_NATIVE_MEASURED_AUTO_OK model={} effort={} record={} digest={} judge_calls=1 native_turns=3 restart_retained=true", decision.model, decision.thinking, decision.record_id.unwrap(), decision.data.unwrap().digest.unwrap());
    println!("ANTHROPIC_AUTO_DESTINATIONS {}", serde_json::json!({"allowed_origins":allowed_origins,"allowed_unix_paths":ipc.lock().clone()}));
    reopened.shutdown().await;
}

#[tokio::test]
async fn auto_model_actual_anthropic_judge_role_budget_and_terminal_usage() {
        let fixture = crate::background::production_fixture::Fixture::new().await;
        fixture.reply(r#"{"candidate":0,"reason":"The bounded synthetic task fits this measured pair."}"#);
        let inputs = judge_inputs();
        let decision = judge(&inputs, Some(&fixture.client), "actual-judge".into(), "Original actual Judge task.", 0).await.unwrap();
        assert_eq!(decision.model, inputs.frontier[0].model);
        assert_eq!(decision.thinking, inputs.frontier[0].thinking);
        assert_eq!(decision.record_id.as_deref(), Some(inputs.frontier[0].record_id.as_str()));
        assert_eq!(fixture.mock.requests().len(), 1, "actual Judge never dispatches a hidden fallback or second helper");
        let body = fixture.capture(0, "judge");
        let text = body["messages"][0]["content"].as_array().unwrap().iter().find_map(|block| block["text"].as_str()).unwrap();
        let prompt: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(prompt["original_task"], "Original actual Judge task.");
        assert!(prompt["candidates"].as_array().unwrap().iter().all(|candidate| candidate.get("model").is_none() && candidate.get("record_id").is_none()));
        fixture.usage(1).await;
}

#[cfg(unix)]
#[tokio::test]
async fn subscription_only_judge_before_any_omp_session_has_trusted_auxiliary_context() {
    let fixture = crate::gateway::internal::helper_session_tests::Fixture::new().await;
    let inputs = judge_inputs();
    for _ in 0..2 {
        let decision = judge(&inputs, Some(&fixture.client), "before-omp".into(), "First task before OMP exists.", 0).await.unwrap();
        assert_eq!(decision.model, inputs.frontier[0].model);
        assert_eq!(decision.thinking, inputs.frontier[0].thinking);
    }
    fixture.settled(2).await;
    let captures = fixture.captures();
    assert_eq!(captures.len(), 2, "one subscription attempt for each actual Judge call");
    assert_ne!(captures[0]["session"], captures[1]["session"], "same task ID cannot retain another Judge's native history");
    for capture in captures {
        assert_eq!(capture["purpose"], "auxiliary");
        assert_eq!(capture["model"], "helper-judge");
        assert_eq!(capture["cycles"], 1);
        assert_ne!(capture["session"], "before-omp");
        let content = &capture["body"]["input"][0]["content"];
        let prompt = content.as_array().unwrap().iter().find_map(|part| part["text"].as_str()).unwrap();
        let prompt: serde_json::Value = serde_json::from_str(prompt).unwrap();
        assert_eq!(prompt["original_task"], "First task before OMP exists.");
    }
}
