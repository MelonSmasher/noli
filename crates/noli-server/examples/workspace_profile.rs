//! Isolated real-server profiling fixture; no native OMP or user state is used.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::{path::{Path, PathBuf}, sync::Arc, time::Duration};
use parking_lot::Mutex;
use futures::{SinkExt, StreamExt};
use noli_adapter_fake::FakeAgent;
use noli_protocol::{Agent, AgentEvent};
use noli_server::{Config, paths::ServerPaths, runtime::AgentFactory};
use noli_ui_api::SecretStoreKind;
use serde_json::{json, Value};
use noli_platform::ipc::{Endpoint, LocalStream as UnixStream};
use tokio::net::TcpListener;
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};
#[path = "../tests/support/mod.rs"] mod support;
async fn call(ws: &mut WebSocketStream<UnixStream>, id: u64, command: Value) -> Value {
    ws.send(Message::text(json!({"type":"request","id":id,"trace_id":null,"timeout_ms":null,"request":{"command_id":format!("profile-{id}"),"expected":null,"command":command}}).to_string())).await.unwrap();
    loop {
        let msg: Value = serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        if msg["type"] == "ping" { ws.send(Message::text(json!({"type":"pong","nonce":msg["nonce"]}).to_string())).await.unwrap(); }
        if msg["type"] == "result" && msg["id"] == id { assert_eq!(msg["outcome"]["status"], "ok", "{msg}"); return msg["outcome"]["result"]["result"].clone(); }
    }
}
fn event(agent: &FakeAgent, value: Value) { agent.push_event(serde_json::from_value::<AgentEvent>(value).unwrap()); }
#[tokio::main]
async fn main() {
    let root = PathBuf::from(std::env::args().nth(1).expect("new isolated artifact directory"));
    std::fs::create_dir_all(&root).unwrap();
    let root = if root.is_absolute() { root } else { std::env::current_dir().unwrap().join(root) };
    let repo = root.join("repo"); std::fs::create_dir(&repo).expect("fixture directory must be new");
    for args in [vec!["init","-b","main"],vec!["config","user.name","Noli Profile"],vec!["config","user.email","profile@example.invalid"]] { git(&repo, &args); }
    git(&repo,&["config","core.hooksPath","/dev/null"]);
    std::fs::write(repo.join("tracked.md"), "# Profiling checkout\n").unwrap();
    git(&repo,&["add","."]); git(&repo,&["commit","-m","Profile seed"]);
    std::fs::write(repo.join("untracked.md"), "Untracked baseline\n").unwrap();
    let paths = ServerPaths::new(root.join("srv"),root.join("data")); support::managed_selection(&paths.data);
    let agents = Arc::new(Mutex::new(Vec::<FakeAgent>::new())); let captured = agents.clone();
    let factory: AgentFactory = Arc::new(move |_| { let agent = FakeAgent::new(); captured.lock().push(agent.clone()); Arc::new(agent) as Arc<dyn Agent> });
    let running = noli_server::start(Config { paths: paths.clone(), secret_store: SecretStoreKind::File, limits:noli_wire::Limits::DEFAULT, agent:Some(factory) }).await.unwrap();
    let (mut ws,_) = tokio_tungstenite::client_async("ws://noli/ws", noli_platform::ipc::connect(&Endpoint::new(&running.socket)).await.unwrap()).await.unwrap();
    ws.send(Message::text(json!({"type":"hello","wire_version":1,"client":{"name":"workspace-profile","version":"1","device":"isolated"},"credential":null,"features":[]}).to_string())).await.unwrap();
    let welcome:Value=serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    let settings=json!({"approval":"agent_default","model":null,"thinking":null,"profile":null});
    let added=call(&mut ws,1,json!({"command":"projects.add","source":{"kind":"local_folder","path":repo,"create":false},"settings":settings})).await;
    let a=added["thread"]["id"].as_str().unwrap().to_string();
    call(&mut ws,2,json!({"command":"threads.rename","thread_id":a,"title":"A — background replies"})).await;
    let b=call(&mut ws,3,json!({"command":"threads.create","project_id":added["project"]["id"],"title":"B — selected historical Markdown","worktree":false,"base":null,"settings":settings})).await;
    let bid=b["id"].as_str().unwrap().to_string();
    // Start agents through actual server commands, then insert translated provider history events.
    for (id,thread) in [(4,&a),(5,&bid)] { call(&mut ws,id,json!({"command":"turns.send","turn_id":uuid::Uuid::now_v7().to_string(),"thread_id":thread,"text":"Prepare real history","images":[],"delivery":"prompt"})).await; }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let handles=agents.lock().clone();
    for agent in &handles { for i in 0..160 { event(agent,json!({"event":"history.appended","entry":{"id":format!("history-{i}"),"parent":if i==0 {Value::Null}else{json!(format!("history-{}",i-1))},"timestamp_ms":1700000000000i64+i,"content":{"kind":"assistant_message","blocks":[{"type":"text","text":format!("## Historical reply {i}\n\nActual server **history** and renderer Markdown.\n\n```rust\nlet stable = true;\n```\n\n- Preserve repository identity\n- Observe actual Git\n")}],"model":null,"stop":null,"error":null,"usage":null}}})); } }
    let listener=TcpListener::bind("127.0.0.1:0").await.unwrap(); let port=listener.local_addr().unwrap().port();
    std::fs::write(root.join("fixture.json"),serde_json::to_vec_pretty(&json!({"root":root,"repo":repo,"socket":running.socket,"port":port,"a":a,"b":bid,"welcome":welcome,"agents":handles.len()})).unwrap()).unwrap();
    let control=root.join("active"); let background=handles.first().unwrap().clone();
    let tool_control=root.join("tool"); let tool_agent=handles.last().unwrap().clone(); let tool_repo=repo.clone();
    tokio::spawn(async move { loop { tokio::time::sleep(Duration::from_millis(100)).await; if !tool_control.exists() { continue; } std::fs::remove_file(&tool_control).unwrap(); event(&tool_agent,json!({"event":"tool.started","call":"profile-tool","name":"bash","arguments":{"command":"edit tracked.md"},"intent":"Editing fixture checkout"})); std::fs::write(tool_repo.join("tracked.md"),"# Actual tool modified checkout\n").unwrap(); event(&tool_agent,json!({"event":"tool.completed","call":"profile-tool","is_error":false})); }});
    tokio::spawn(async move { let mut i=0; loop { tokio::time::sleep(Duration::from_millis(1000)).await; if !control.exists(){continue} i+=1; event(&background,json!({"event":"turn.started","turn":null})); event(&background,json!({"event":"message.started","message":format!("active-{i}"),"role":"assistant"})); event(&background,json!({"event":"message.delta","message":format!("active-{i}"),"block":0,"kind":"text","text":format!("Background reply {i}")})); event(&background,json!({"event":"message.completed","message":format!("active-{i}")})); event(&background,json!({"event":"turn.ended","turn":null,"end":"completed","error":null})); }});
    println!("READY {port}");
    loop { let (mut tcp,_)=listener.accept().await.unwrap(); let socket=running.socket.clone(); tokio::spawn(async move { let mut unix=noli_platform::ipc::connect(&Endpoint::new(socket)).await.unwrap(); let _=tokio::io::copy_bidirectional(&mut tcp,&mut unix).await; }); }
}
fn git(repo:&Path,args:&[&str]) { assert!(std::process::Command::new("git").arg("-C").arg(repo).args(args).status().unwrap().success()); }
