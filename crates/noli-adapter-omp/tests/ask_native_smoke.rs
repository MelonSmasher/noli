//! Opt-in official-runtime test through the actual adapter launch/answer path.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::{path::PathBuf, sync::Arc, time::Duration};
use futures::StreamExt;
use noli_adapter_omp::{LaunchCommand, Launcher, OmpAdapter, OmpConfig};
use noli_protocol::{Agent, AgentError, AgentEvent, ApprovalPolicy, AskAnswer, InputAnswer, InputKind, Operation, SessionConfig, TurnId};
use serde_json::{Value, json};
use tokio::process::{Child, Command};

#[derive(Debug)]
struct InstalledLauncher { binary: PathBuf, home: PathBuf, extension: PathBuf, sdk: Option<PathBuf> }
#[async_trait::async_trait]
impl Launcher for InstalledLauncher {
    async fn launch(&self, launch: LaunchCommand) -> Result<Child, AgentError> {
        let agent = self.home.join(".omp/agent");
        let mut command = Command::new(&self.binary);
        if self.sdk.is_some() {
            command.arg(self.home.join("managed-cli.mjs"));
        }
        command.env_clear()
            .env("HOME", &self.home).env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("PI_CONFIG_DIR", ".omp").env("PI_CODING_AGENT_DIR", &agent)
            .env("OMP_CONFIG_DIR", ".omp").env("OMP_CODING_AGENT_DIR", &agent)
            .envs(self.sdk.iter().map(|sdk| ("NOLI_OMP_SDK_ROOT", sdk)))
            .env("NOLI_OMP_STRIPPED_ENV", "[]")
            .current_dir(launch.working_dir).args(launch.args)
            .args(["--no-skills", "--no-rules", "--no-lsp", "--no-prewalk", "-e"])
            .arg(&self.extension)
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()).kill_on_drop(true).spawn()
            .map_err(|error| AgentError::Internal { message: error.to_string() })
    }
}

#[tokio::test]
#[ignore = "requires NOLI_ASK_OMP_BIN pointing to an installed official OMP runtime"]
async fn installed_runtime_native_ask_round_trip() {
    let binary = PathBuf::from(std::env::var_os("NOLI_ASK_OMP_BIN").expect("explicit official binary required"));
    assert!(binary.is_absolute() && binary.is_file());
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    std::fs::create_dir_all(home.join(".omp/agent")).unwrap();
    std::fs::write(home.join(".omp/agent/models.yml"), json!({"providers":{"ask-smoke":{"baseUrl":"http://127.0.0.1:9/v1","api":"openai-completions","auth":"none","models":[{"id":"offline","name":"Offline command smoke","reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":32768,"maxTokens":1024}]}}}).to_string()).unwrap();
    let extension = scratch.path().join("ask.ts");
    std::fs::write(&extension, r#"export default function (pi) {
      pi.registerCommand('noli-ask-smoke', { handler: async (_args, ctx) => {
        const result = await ctx.ui.askDialog([
          {id:'features',question:'Choose features',multi:true,options:[{label:'Inline cards',description:'Keep context'},{label:'Nested tree'},{label:'Cost totals'}],recommended:0},
          {id:'surface',question:'Choose surface',options:[{label:'Popover'},{label:'Overview'}]}
        ]);
        ctx.ui.notify(JSON.stringify(result), 'info');
      }});
    }"#).unwrap();
    let adapter = OmpAdapter::with_launcher(Arc::new(InstalledLauncher { binary, home, extension, sdk: None }), OmpConfig::default());
    let mut events = adapter.events();
    adapter.execute(Operation::Start { config: SessionConfig {
        working_dir: scratch.path().to_owned(), env: Vec::new(), approval: ApprovalPolicy::AgentDefault,
        model: Some("ask-smoke/offline".into()), thinking: None,
    }}).await.unwrap();
    // Extension commands can await user input before the send acknowledgement.
    let send = adapter.execute(Operation::Send { turn: TurnId::new("ask-smoke"), text: "/noli-ask-smoke".into(), images: Vec::new() });
    let round_trip = async {
        let mut correlated = false;
        while let Some(event) = events.next().await {
            match event {
                AgentEvent::TurnStarted { turn: Some(turn) } if turn.as_str() == "ask-smoke" => {
                    correlated = true;
                }
                AgentEvent::InputRequested { request, input: InputKind::Ask { questions }, .. } => {
                    assert!(correlated, "native dialog must identify its in-flight prompt before the acknowledgement/history echo");
                    assert_eq!(questions.len(), 2);
                    assert!(questions[0].multi);
                    assert!(!questions[1].multi);
                    adapter.execute(Operation::Answer { request, answer: InputAnswer::Ask { answers: vec![
                        AskAnswer { id: "features".into(), selected_options: vec!["Inline cards".into(), "Nested tree".into()], custom_input: Some("Keyboard shortcuts".into()) },
                        AskAnswer { id: "surface".into(), selected_options: vec!["Popover".into()], custom_input: None },
                    ] }}).await.unwrap();
                }
                AgentEvent::Notice { message, .. } if message.starts_with("{\"kind\":\"submit\"") => {
                    let result: Value = serde_json::from_str(&message).unwrap();
                    assert_eq!(result["results"][0]["selectedOptions"], json!(["Inline cards", "Nested tree"]));
                    assert_eq!(result["results"][0]["customInput"], "Keyboard shortcuts");
                    assert_eq!(result["results"][1]["selectedOptions"], json!(["Popover"]));
                    return;
                }
                _ => {}
            }
        }
        panic!("official runtime ended before returning ask results");
    };
    tokio::time::timeout(Duration::from_secs(45), async {
        let (sent, ()) = tokio::join!(send, round_trip);
        sent.unwrap();
    }).await.expect("official native ask round trip timed out");
    adapter.execute(Operation::Stop).await.unwrap();
}

#[tokio::test]
#[ignore = "requires NOLI_ASK_OMP_BIN (Bun) and NOLI_ASK_SDK_ROOT (official OMP 19 SDK)"]
async fn installed_runtime_form_ask_round_trip() {
    let binary = PathBuf::from(std::env::var_os("NOLI_ASK_OMP_BIN").expect("explicit runtime required"));
    let sdk = PathBuf::from(std::env::var_os("NOLI_ASK_SDK_ROOT").expect("explicit official SDK required"));
    assert!(binary.is_absolute() && binary.is_file() && sdk.is_absolute());
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    std::fs::create_dir_all(home.join(".omp/agent")).unwrap();
    std::fs::write(home.join("managed-cli.mjs"), include_str!("../src/managed-cli.mjs")).unwrap();
    std::fs::write(home.join(".omp/agent/models.yml"), json!({"providers":{"ask-smoke":{"baseUrl":"http://127.0.0.1:9/v1","api":"openai-completions","auth":"none","models":[{"id":"offline","name":"Offline form smoke","reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":32768,"maxTokens":1024}]}}}).to_string()).unwrap();
    let extension = scratch.path().join("form-smoke.ts");
    std::fs::write(&extension, r#"export default function (pi) {
      pi.registerCommand('noli-form-smoke', { handler: async (_args, ctx) => {
        const { AskTool } = await import(process.env.NOLI_OMP_SDK_ROOT + '/src/tools/ask.ts');
        const tool = new AskTool({settings:pi.pi.Settings.instance,hasUI:false,getPlanModeState:()=>({enabled:true})});
        const result = await tool.execute('native-form', {html:`<form><p>Keep the requested spacing.</p>
          <label>What should I do?<textarea name="task" required>Initial task</textarea></label>
          <fieldset><legend>Features</legend><label><input type="checkbox" name="features" value="fast">Fast</label><label><input type="checkbox" name="features" value="safe">Safe</label></fieldset>
          <label>Retries<input name="retries" type="number" min="1" max="5" value="2"></label></form>`}, undefined, undefined,
          {hasUI:true,ui:ctx.ui,abort:()=>{throw new Error('unexpected cancellation');}});
        ctx.ui.notify('FORM_RESULT:' + JSON.stringify(result), 'info');
      }});
    }"#).unwrap();
    let adapter = OmpAdapter::with_launcher(Arc::new(InstalledLauncher { binary, home, extension, sdk: Some(sdk) }), OmpConfig::default());
    let mut events = adapter.events();
    adapter.execute(Operation::Start { config: SessionConfig {
        working_dir: scratch.path().to_owned(), env: Vec::new(), approval: ApprovalPolicy::AgentDefault,
        model: Some("ask-smoke/offline".into()), thinking: None,
    }}).await.unwrap();
    let send = async {
        adapter.execute(Operation::Send { turn: TurnId::new("form-smoke"), text: "/noli-form-smoke".into(), images: Vec::new() }).await.unwrap();
    };
    let mut observed = Vec::new();
    let round_trip = async {
        let mut submissions = 0;
        while let Some(event) = events.next().await {
            if observed.len() < 20 { observed.push(format!("{event:?}")); }
            match event {
                AgentEvent::InputRequested { request, input: InputKind::Ask { questions }, .. } => {
                    assert_eq!(questions.len(), 3, "one native form stays one dock request");
                    let task = questions[0].form.as_ref().unwrap();
                    assert_eq!(questions[0].question, "What should I do?");
                    assert!(task.text.as_ref().unwrap().multiline && task.required);
                    if submissions == 1 {
                        assert_eq!(task.text.as_ref().unwrap().value, "  Preserve\n spacing  ");
                        assert_eq!(questions[1].form.as_ref().unwrap().initial, ["Fast", "Safe"]);
                        assert_eq!(questions[2].form.as_ref().unwrap().error.as_deref(), Some("Must be at most 5"));
                    }
                    assert!(submissions < 2, "valid correction must finish the form");
                    adapter.execute(Operation::Answer { request, answer: InputAnswer::Ask { answers: vec![
                        AskAnswer { id: questions[0].id.clone(), selected_options: vec![], custom_input: Some("  Preserve\n spacing  ".into()) },
                        AskAnswer { id: questions[1].id.clone(), selected_options: vec!["Fast".into(), "Safe".into()], custom_input: None },
                        AskAnswer { id: questions[2].id.clone(), selected_options: vec![], custom_input: Some(if submissions == 0 { "9" } else { "3" }.into()) },
                    ] }}).await.unwrap();
                    submissions += 1;
                }
                AgentEvent::InputRequested { input, .. } => panic!("form escaped to a primitive prompt: {input:?}"),
                AgentEvent::Notice { message, .. } if message.starts_with("FORM_RESULT:") => {
                    let result: Value = serde_json::from_str(message.strip_prefix("FORM_RESULT:").unwrap()).unwrap();
                    assert_eq!(submissions, 2);
                    assert_eq!(result["details"]["answers"][0]["answer"], "  Preserve\n spacing  ");
                    assert_eq!(result["details"]["answers"][1]["answer"], "Fast, Safe");
                    assert_eq!(result["details"]["answers"][2]["answer"], "3");
                    return;
                }
                AgentEvent::Notice { message, .. } if message.contains("command:noli-form-smoke failed") => panic!("native form command failed: {message}"),
                AgentEvent::Notice { level: noli_protocol::NoticeLevel::Error, message, .. } => panic!("native form failed: {message}"),
                AgentEvent::TurnEnded { error: Some(error), .. } => panic!("native turn failed: {error:?}"),
                _ => {}
            }
        }
        panic!("official runtime ended before returning form answers");
    };
    tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(send, round_trip);
    }).await.unwrap_or_else(|_| panic!("official form ask round trip timed out: {observed:#?}"));
    adapter.execute(Operation::Stop).await.unwrap();
}

#[tokio::test]
#[ignore = "requires NOLI_ASK_OMP_BIN (Bun) and NOLI_ASK_SDK_ROOT (official OMP 19.0.1 SDK)"]
async fn installed_runtime_form_inactivity_round_trip() {
    let binary = PathBuf::from(std::env::var_os("NOLI_ASK_OMP_BIN").expect("explicit runtime required"));
    let sdk = PathBuf::from(std::env::var_os("NOLI_ASK_SDK_ROOT").expect("explicit official SDK required"));
    assert!(binary.is_absolute() && binary.is_file() && sdk.is_absolute());
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    std::fs::create_dir_all(home.join(".omp/agent")).unwrap();
    std::fs::write(home.join("managed-cli.mjs"), include_str!("../src/managed-cli.mjs")).unwrap();
    std::fs::write(home.join(".omp/agent/models.yml"), json!({"providers":{"ask-smoke":{"baseUrl":"http://127.0.0.1:9/v1","api":"openai-completions","auth":"none","models":[{"id":"offline","name":"Offline form inactivity smoke","reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":32768,"maxTokens":1024}]}}}).to_string()).unwrap();
    let extension = scratch.path().join("form-inactivity-smoke.ts");
    std::fs::write(&extension, r#"export default function (pi) {
      pi.registerCommand('noli-form-inactivity-smoke', { handler: async (_args, ctx) => {
        let timeouts = 0;
        const result = await ctx.ui.formDialog(`<form>
          <label>Task<textarea name="task" required>Initial task</textarea></label>
          <fieldset><legend>Features</legend><label><input type="checkbox" name="features" value="fast">Fast</label><label><input type="checkbox" name="features" value="safe">Safe</label></fieldset>
          <label>Retries<input name="retries" type="number" min="1" max="5" value="2"></label></form>`,
          {timeout:1000,onTimeout:()=>{timeouts++;}});
        ctx.ui.notify('FORM_INACTIVITY_RESULT:' + JSON.stringify({result,timeouts}), 'info');
      }});
    }"#).unwrap();
    let adapter = OmpAdapter::with_launcher(Arc::new(InstalledLauncher { binary, home, extension, sdk:Some(sdk) }), OmpConfig::default());
    let mut events = adapter.events();
    adapter.execute(Operation::Start { config:SessionConfig {
        working_dir:scratch.path().to_owned(), env:Vec::new(), approval:ApprovalPolicy::AgentDefault,
        model:Some("ask-smoke/offline".into()), thinking:None,
    }}).await.unwrap();
    let send = async {
        adapter.execute(Operation::Send { turn:TurnId::new("form-inactivity-smoke"), text:"/noli-form-inactivity-smoke".into(), images:Vec::new() }).await.unwrap();
    };
    let mut observed = Vec::new();
    let round_trip = async {
        let mut requests = 0;
        while let Some(event) = events.next().await {
            if observed.len() < 30 { observed.push(format!("{event:?}")); }
            match event {
                AgentEvent::InputRequested { request, input:InputKind::Ask { questions }, timeout_ms, .. } => {
                    requests += 1;
                    assert!(requests <= 2, "inactivity must return invalid drafts without reopening validation");
                    assert_eq!(questions.len(), 3);
                    assert_eq!(timeout_ms, None, "active forms cannot carry the fixed native RPC deadline");
                    assert_eq!(questions[0].form.as_ref().unwrap().inactivity_timeout_ms, Some(1_000));
                    assert!(questions[1..].iter().all(|question| question.form.as_ref().unwrap().inactivity_timeout_ms.is_none()));
                    let answers = |task: &str, features: &[&str], retries: &str| vec![
                        AskAnswer { id:questions[0].id.clone(), selected_options:vec![], custom_input:Some(task.into()) },
                        AskAnswer { id:questions[1].id.clone(), selected_options:features.iter().map(|value| (*value).into()).collect(), custom_input:None },
                        AskAnswer { id:questions[2].id.clone(), selected_options:vec![], custom_input:Some(retries.into()) },
                    ];
                    if requests == 1 {
                        // Spend part of the original interval, then force native
                        // validation to reissue the form with a fresh interval.
                        tokio::time::sleep(Duration::from_millis(600)).await;
                        adapter.execute(Operation::Answer { request, answer:InputAnswer::Ask {
                            answers:answers("First draft", &["Fast"], "9"),
                        }}).await.unwrap();
                    } else {
                        assert_eq!(questions[0].form.as_ref().unwrap().text.as_ref().unwrap().value, "First draft");
                        assert_eq!(questions[2].form.as_ref().unwrap().error.as_deref(), Some("Must be at most 5"));
                        for text in ["edit one", "edit two", "edit three", "  Latest\n draft  "] {
                            tokio::time::sleep(Duration::from_millis(400)).await;
                            adapter.execute(Operation::InputActivity {
                                request:request.clone(), answers:answers(text, &["Safe"], "9"),
                            }).await.expect("active edits beyond opening and retry deadlines must remain live");
                        }
                        // Leave the invalid number untouched: true inactivity
                        // must return this latest draft, not reopen validation.
                    }
                }
                AgentEvent::InputRequested { input, .. } => panic!("form escaped to a primitive prompt: {input:?}"),
                AgentEvent::Notice { message, .. } if message.starts_with("FORM_INACTIVITY_RESULT:") => {
                    let result:Value = serde_json::from_str(message.strip_prefix("FORM_INACTIVITY_RESULT:").unwrap()).unwrap();
                    assert_eq!(requests, 2);
                    assert_eq!(result["timeouts"], 1);
                    assert_eq!(result["result"]["timedOut"], true);
                    assert_eq!(result["result"]["data"]["task"], "  Latest\n draft  ");
                    assert_eq!(result["result"]["data"]["features"], json!(["safe"]));
                    assert_eq!(result["result"]["data"]["retries"], 9);
                    return;
                }
                AgentEvent::Notice { message, .. } if message.contains("command:noli-form-inactivity-smoke failed") => panic!("native inactivity command failed: {message}"),
                AgentEvent::Notice { level:noli_protocol::NoticeLevel::Error, message, .. } => panic!("native inactivity form failed: {message}"),
                AgentEvent::TurnEnded { error:Some(error), .. } => panic!("native inactivity turn failed: {error:?}"),
                _ => {}
            }
        }
        panic!("official runtime ended before returning inactive form");
    };
    tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(send, round_trip);
    }).await.unwrap_or_else(|_| panic!("official form inactivity smoke timed out: {observed:#?}"));
    adapter.execute(Operation::Stop).await.unwrap();
}
