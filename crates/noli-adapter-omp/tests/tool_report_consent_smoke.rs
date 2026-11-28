//! Native consent resolution through the real OMP RPC and adapter answer path.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::{path::PathBuf, sync::Arc, time::Duration};
use futures::StreamExt;
use noli_adapter_omp::{LaunchCommand, Launcher, OmpAdapter, OmpConfig};
use noli_protocol::{Agent, AgentError, AgentEvent, ApprovalPolicy, InputAnswer, InputKind, Operation, SessionConfig, TurnId};
use serde_json::json;
use tokio::process::{Child, Command};

#[derive(Debug)]
struct ConsentLauncher { sdk: PathBuf, home: PathBuf, extension: PathBuf }
#[async_trait::async_trait]
impl Launcher for ConsentLauncher {
    async fn launch(&self, launch: LaunchCommand) -> Result<Child, AgentError> {
        Command::new("bun").arg(self.sdk.join("src/cli.ts")).env_clear()
            .env("HOME", &self.home).env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("PI_CODING_AGENT_DIR", self.home.join(".omp/agent"))
            .env("PI_CONFIG_DIR", ".omp").env("NOLI_OMP_SDK_ROOT", &self.sdk)
            .current_dir(launch.working_dir).args(launch.args)
            .args(["--no-skills", "--no-rules", "--no-lsp", "--no-prewalk", "-e"]).arg(&self.extension)
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()).kill_on_drop(true).spawn()
            .map_err(|error| AgentError::Internal { message: error.to_string() })
    }
}

#[tokio::test]
#[ignore = "requires NOLI_CONSENT_OMP_SDK pointing to the exact installed official SDK and bun on PATH"]
async fn native_consent_questions_round_trip_and_persist() {
    let sdk = PathBuf::from(std::env::var_os("NOLI_CONSENT_OMP_SDK").expect("explicit SDK required"));
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    std::fs::create_dir_all(home.join(".omp/agent")).unwrap();
    std::fs::write(home.join(".omp/agent/models.yml"), json!({"providers":{"consent-smoke":{"baseUrl":"http://127.0.0.1:9/v1","api":"openai-completions","auth":"none","models":[{"id":"offline","name":"Offline","reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":32768,"maxTokens":1024}]}}}).to_string()).unwrap();
    let extension = scratch.path().join("trigger.ts");
    std::fs::write(&extension, format!(r#"import {{ cfgDevAutoqaConsent as consent }} from {};
export default function(pi) {{ pi.registerCommand('consent-smoke', {{handler:async(args,ctx)=>{{
if(args==='ask') consent.set(pi.pi.Settings.instance,'unset');
const results=await Promise.all([pi.pi.resolveAutoQaConsent(pi.pi.Settings.instance),pi.pi.resolveAutoQaConsent(pi.pi.Settings.instance)]);
await pi.pi.Settings.instance.flush();
const settingsFile=Bun.file(pi.pi.getAgentDir()+'/config.yml');
const persisted=await settingsFile.exists() ? Bun.YAML.parse(await settingsFile.text())?.dev?.autoqaConsent ?? 'unset' : 'unset';
ctx.ui.notify('CONSENT_RESULT:'+JSON.stringify({{results,value:consent.get(pi.pi.Settings.instance),persisted}}),'info');
}}}});
pi.registerCommand('dialogs-smoke', {{handler:async(_args,ctx)=>{{
const confirmed=await ctx.ui.confirm('Native confirm','Confirm message');
const text=await ctx.ui.input('Native text','Placeholder');
const edited=await ctx.ui.editor('Native editor','Prefill');
const approval=await ctx.ui.select('Allow tool: bash',['Approve','Deny']);
ctx.ui.notify('DIALOG_RESULTS:'+JSON.stringify({{confirmed,text,edited,approval}}),'info');
}}}}); }}"#, serde_json::to_string(&sdk.join("src/tools/settings.ts")).unwrap())).unwrap();
    let adapter = OmpAdapter::with_launcher(Arc::new(ConsentLauncher { sdk, home: home.clone(), extension }), OmpConfig::default());
    let mut events = adapter.events();
    let config = SessionConfig { working_dir: scratch.path().into(), env: Vec::new(), approval: ApprovalPolicy::AgentDefault, model: Some("consent-smoke/offline".into()), thinking: None };
    adapter.execute(Operation::Start { config: config.clone() }).await.unwrap();
    for (index, (argument, answer, value)) in [("", Some("cancel"), "unset"), ("", Some("unexpected"), "unset"), ("", Some("Yes"), "granted"), ("", None, "granted"), ("ask", Some("cancel"), "unset"), ("", Some("No"), "denied"), ("", None, "denied"), ("ask", Some("Yes"), "granted")].into_iter().enumerate() {
        let send = adapter.execute(Operation::Send { turn: TurnId::new(format!("consent-{index}")), text: format!("/consent-smoke {argument}"), images: Vec::new() });
        let round_trip = async {
            let mut asked = 0;
            while let Some(event) = events.next().await {
                match event {
                    AgentEvent::InputRequested { request, title, input: InputKind::Select { options, .. }, .. } => {
                        asked += 1;
                        assert_eq!(asked, 1, "concurrent native callers must share one question");
                        assert!(title.contains('\n'), "native headline and reassurance must both survive");
                        assert_eq!(options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Yes", "No"]);
                        let answer = match answer.expect("saved decisions must not prompt") { "cancel" => InputAnswer::Cancelled, choice => InputAnswer::Value { value: choice.into() } };
                        adapter.execute(Operation::Answer { request, answer }).await.unwrap();
                    }
                    AgentEvent::Notice { message, .. } if message.starts_with("CONSENT_RESULT:") => {
                        let result: serde_json::Value = serde_json::from_str(message.trim_start_matches("CONSENT_RESULT:")).unwrap();
                        assert_eq!(result["value"], value);
                        assert_eq!(result["persisted"], value);
                        assert_eq!(result["results"], json!([value == "granted", value == "granted"]));
                        assert_eq!(asked, usize::from(answer.is_some()));
                        return;
                    }
                    _ => {}
                }
            }
            panic!("runtime ended before consent result");
        };
        tokio::time::timeout(Duration::from_secs(40), async { let (sent, ()) = tokio::join!(send, round_trip); sent.unwrap(); }).await.unwrap();
        if matches!(index, 2 | 5) {
            // A saved Yes/No must survive a new native process, not just a live settings object.
            adapter.execute(Operation::Stop).await.unwrap();
            adapter.execute(Operation::Start { config: config.clone() }).await.unwrap();
        }
    }
    let send = adapter.execute(Operation::Send { turn: TurnId::new("dialogs"), text: "/dialogs-smoke".into(), images: Vec::new() });
    let dialogs = async {
        let mut count = 0;
        while let Some(event) = events.next().await {
            match event {
                AgentEvent::InputRequested { request, title, input, .. } => {
                    let answer = match (title.as_str(), input) {
                        ("Native confirm", InputKind::Confirm { message }) => { assert_eq!(message, "Confirm message"); InputAnswer::Confirmed { confirmed: true } },
                        ("Native text", InputKind::Text { placeholder }) => { assert_eq!(placeholder.as_deref(), Some("Placeholder")); InputAnswer::Value { value: "typed answer".into() } },
                        ("Native editor", InputKind::Editor { prefill }) => { assert_eq!(prefill.as_deref(), Some("Prefill")); InputAnswer::Value { value: "edited answer".into() } },
                        (_, InputKind::Approval { .. }) => InputAnswer::Deny,
                        other => panic!("unexpected native prompt: {other:?}"),
                    };
                    count += 1;
                    adapter.execute(Operation::Answer { request, answer }).await.unwrap();
                }
                AgentEvent::Notice { message, .. } if message.starts_with("DIALOG_RESULTS:") => {
                    let result: serde_json::Value = serde_json::from_str(message.trim_start_matches("DIALOG_RESULTS:")).unwrap();
                    assert_eq!(result, json!({"confirmed":true,"text":"typed answer","edited":"edited answer","approval":"Deny"}));
                    assert_eq!(count, 4);
                    return;
                }
                _ => {}
            }
        }
        panic!("runtime ended before dialog results");
    };
    tokio::time::timeout(Duration::from_secs(40), async { let (sent, ()) = tokio::join!(send, dialogs); sent.unwrap(); }).await.unwrap();
    adapter.execute(Operation::Stop).await.unwrap();
    assert!(!home.join(".omp/autoqa.db").exists(), "consent resolution must not submit a tool report");
}
