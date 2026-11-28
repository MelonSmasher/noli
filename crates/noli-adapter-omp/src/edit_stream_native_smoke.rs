//! Opt-in real installed OMP smoke; no downloads, credentials, or user profile.
//! NOLI_EDIT_STREAM_OMP_BIN=/absolute/path/to/omp cargo test -p noli-adapter-omp edit_stream_native_smoke::installed_runtime_streams_hash_anchored_edits -- --ignored --exact --nocapture
use super::*;

async fn scripted_provider(listener: tokio::net::TcpListener) {
    for stage in 0..4 {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        let header_end = loop {
            let mut buffer = [0; 4096];
            let count = socket.read(&mut buffer).await.unwrap();
            assert!(count > 0, "provider request ended before headers");
            bytes.extend_from_slice(&buffer[..count]);
            if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") { break end + 4; }
        };
        let headers = String::from_utf8_lossy(&bytes[..header_end]);
        assert!(headers.starts_with("POST /v1/chat/completions "));
        let length = headers.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().unwrap())
        }).expect("content-length");
        while bytes.len() - header_end < length {
            let mut buffer = [0; 4096];
            let count = socket.read(&mut buffer).await.unwrap();
            assert!(count > 0, "provider request ended before body");
            bytes.extend_from_slice(&buffer[..count]);
        }
        let request: Value = serde_json::from_slice(&bytes[header_end..header_end + length]).unwrap();
        assert_eq!(request["model"], "stable");
        let (name, arguments) = match stage {
            0 => (Some("read"), json!({"path":"a.txt:1-2"})),
            1 => (Some("read"), json!({"path":"b.txt:1-2"})),
            2 => {
                let messages = request["messages"].as_array().unwrap();
                let anchor = |name: &str| -> String {
                    let prefix = format!("[{name}#");
                    messages.iter().rev().filter(|message| message["role"] == "tool").find_map(|message| {
                        let content = message["content"].as_str().map(str::to_owned).unwrap_or_else(|| message["content"].to_string());
                        let start = content.find(&prefix)?;
                        let end = start + content[start..].find(']')? + 1;
                        Some(content[start..end].to_owned())
                    }).expect("official read must publish snapshot anchor")
                };
                (Some("edit"), json!({"input":format!("{}\nPUT 1.=1:\n+alpha changed\n{}\nPUT 2.=2:\n+bravo changed\n",anchor("a.txt"),anchor("b.txt"))}))
            }
            _ => (None, Value::Null),
        };
        if let Some(name) = name {
            assert!(request["tools"].as_array().unwrap().iter().any(|tool| tool["function"]["name"] == name));
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").await.unwrap();
        let chunk = |delta: Value, finish: Value| {
            format!("data: {}\n\n", json!({"id":format!("smoke-{stage}"),"object":"chat.completion.chunk","created":1,
                "model":"stable","choices":[{"index":0,"delta":delta,"finish_reason":finish}]}))
        };
        if let Some(name) = name {
            let call = format!("native-smoke-{stage}");
            socket.write_all(chunk(json!({"role":"assistant","tool_calls":[{"index":0,"id":call,"type":"function",
                "function":{"name":name,"arguments":""}}]}),Value::Null).as_bytes()).await.unwrap();
            let encoded = arguments.to_string();
            // Deliberately expose several different parsed snapshots and let the
            // official native engine settle previews before final execution.
            for fragment in encoded.as_bytes().chunks(if name == "edit" { 18 } else { 64 }) {
                socket.write_all(chunk(json!({"tool_calls":[{"index":0,"function":{
                    "arguments":std::str::from_utf8(fragment).unwrap()}}]}),Value::Null).as_bytes()).await.unwrap();
                if name == "edit" { tokio::time::sleep(Duration::from_millis(120)).await; }
            }
        } else {
            socket.write_all(chunk(json!({"role":"assistant","content":"NATIVE_EDIT_DONE"}),Value::Null).as_bytes()).await.unwrap();
        }
        socket.write_all(chunk(json!({}),json!(if name.is_some() { "tool_calls" } else { "stop" })).as_bytes()).await.unwrap();
        socket.write_all(b"data: [DONE]\n\n").await.unwrap();
        socket.shutdown().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires NOLI_EDIT_STREAM_OMP_BIN pointing at an existing official OMP binary"]
async fn installed_runtime_streams_hash_anchored_edits() {
    let binary = PathBuf::from(std::env::var_os("NOLI_EDIT_STREAM_OMP_BIN").expect("explicit installed binary required"));
    assert!(binary.is_absolute() && binary.is_file());
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    let agent = home.join(".omp/agent");
    let project = scratch.path().join("project");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("a.txt"), "alpha before\nalpha retained\n").unwrap();
    std::fs::write(project.join("b.txt"), "bravo retained\nbravo before\n").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    std::fs::write(agent.join("models.yml"), json!({"providers":{"stream-smoke":{"baseUrl":base,
        "api":"openai-completions","auth":"none","models":[{"id":"stable","name":"Credential-free stream smoke",
            "reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},
            "contextWindow":32768,"maxTokens":1024}]}}}).to_string()).unwrap();
    std::fs::write(agent.join("config.yml"), "edit:\n  mode: hashline\ntools:\n  approvalMode: yolo\n").unwrap();
    let provider = tokio::spawn(scripted_provider(listener));
    let mut command = Command::new(&binary);
    command.env_clear().env("HOME", &home).env("PI_EDIT_VARIANT", "hashline")
        .env("PI_CONFIG_DIR", ".omp").env("PI_CODING_AGENT_DIR", &agent)
        .env("OMP_CONFIG_DIR", ".omp").env("OMP_CODING_AGENT_DIR", &agent)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .current_dir(&project).args(["--mode","rpc","--model","stream-smoke/stable","--tools","read,edit",
            "--no-extensions","--no-skills","--no-rules","--no-lsp","--no-title","--no-prewalk","--auto-approve"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let rpc = super::edit_stream_tests::rpc();
    let events = rpc.hub.subscribe();
    let mut decoder = ChunkDecoder::default();
    let mut frames = Vec::new();
    let mut preview_before_execution = false;
    let mut evolving_before_execution = false;
    let mut seen_inputs = HashSet::new();
    let mut preview_example = None;
    tokio::time::timeout(Duration::from_secs(90), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            let Ok(frame) = serde_json::from_str::<Value>(&line) else { continue; };
            let frame = if frame["type"] == "rpc_chunk" {
                let Some(frame) = decoder.push(&frame).unwrap() else { continue; };
                frame
            } else { frame };
            if frame["type"] == "ready" {
                stdin.write_all(b"{\"id\":\"negotiate\",\"type\":\"negotiate_protocol\",\"protocolVersion\":2}\n").await.unwrap();
                stdin.write_all(b"{\"id\":\"filter\",\"type\":\"set_event_filter\",\"events\":null,\"messageUpdates\":\"full\"}\n").await.unwrap();
            }
            if frame["type"] == "response" && frame["id"] == "filter" {
                assert_eq!(frame["success"], true);
                stdin.write_all(b"{\"id\":\"prompt\",\"type\":\"prompt\",\"message\":\"Read a.txt and b.txt, then apply the scripted multi-file edit.\"}\n").await.unwrap();
            }
            if frame["type"] == "tool_execution_start" && frame["toolName"] == "edit" {
                let state = rpc.state.lock();
                let edit = state.streamed_edits.calls.get("native-smoke-2").expect("production mapping must publish before execution");
                assert!(edit.published.is_some());
                preview_before_execution = edit.preview.as_ref().is_some_and(|preview|
                    preview.files.as_array().is_some_and(|files| files.iter().any(|file| file["diff"].is_string())));
                evolving_before_execution = seen_inputs.len() > 1;
            }
            handle_frame(&rpc, &frame);
            if frame["type"] == "message_update" {
                let state = rpc.state.lock();
                if let Some(edit) = state.streamed_edits.calls.get("native-smoke-2")
                    && let Some(input) = edit.arguments.as_ref().and_then(|args| str_field(args,"input"))
                { seen_inputs.insert(input.to_owned()); }
            }
            if frame["type"] == "tool_stream_update" && frame["toolName"] == "edit"
                && let Some(file) = frame["update"]["files"].as_array()
                    .and_then(|files| files.iter().find(|file| file["diff"].is_string()))
            { preview_example = Some(file.clone()); }
            let done = frame["type"] == "agent_end";
            frames.push(frame);
            if done { break; }
        }
    }).await.expect("installed OMP did not complete scripted stream");
    drop(stdin);
    tokio::time::timeout(Duration::from_secs(15), child.wait()).await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(15), provider).await.unwrap().unwrap();
    assert!(evolving_before_execution, "parsed edit input did not evolve before execution");
    assert!(preview_before_execution, "real computed native preview missing before execution");
    assert_eq!(std::fs::read_to_string(project.join("a.txt")).unwrap(), "alpha changed\nalpha retained\n");
    assert_eq!(std::fs::read_to_string(project.join("b.txt")).unwrap(), "bravo retained\nbravo changed\n");
    let native_start = frames.iter().position(|frame| frame["type"] == "tool_execution_start" && frame["toolName"] == "edit").unwrap();
    assert!(frames[..native_start].iter().any(|frame| frame["type"] == "message_update"
        && frame["assistantMessageEvent"]["partial"]["content"].is_array()));
    let native_result = frames.iter().find(|frame| frame["type"] == "message_end" && frame["message"]["toolName"] == "edit").unwrap();
    let durable = translate::entry(&json!({"id":"edit-result","type":"message","message":native_result["message"]})).unwrap();
    assert!(matches!(durable.content, noli_protocol::EntryContent::ToolResult { ref text, .. }
        if text.contains("alpha changed") && text.contains("bravo changed")), "native final diffs must remain inspectable");
    rpc.hub.close();
    let observed = events.collect::<Vec<_>>().await;
    let edits: Vec<_> = observed.iter().filter_map(|event| match event {
        AgentEvent::ToolStarted { call, name, arguments, .. } if edit_tool(name) => Some((call.as_str(), arguments)), _ => None,
    }).collect();
    assert!(edits.len() >= 3);
    assert!(edits.iter().all(|(call, _)| *call == "native-smoke-2"));
    println!("NATIVE_EDIT_STREAM_OK binary={} edit_events={} parsed_inputs={} preview={}",
        binary.display(), edits.len(), seen_inputs.len(), preview_example.unwrap());
}
