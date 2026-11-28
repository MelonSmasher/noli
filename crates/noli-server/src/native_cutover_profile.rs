//! Native adaptation of the five primary phases in the accepted work42 archive.
//! Archive SHA256: b2f22deb4546ba5f241df4fa880c6bb5fd074357db2fe16b1cd2d806acbaab73.
//! Measures real Runtime/Git/HTTPS; SQL and live-provider qualification are separate.
use super::*;
use noli_adapter_fake::{OpKind, Reply};
use noli_protocol::Agent;
use serde_json::{Value, json};

pub(super) fn provider_response(root: &Path, base: &str, target: &str) -> Option<Value> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let suffix = path.split_once("/projects/")?.1;
    let (selector, resource) = suffix.split_once('/').unwrap_or((suffix, ""));
    let selector = selector.replace("%2F", "/").replace("%2f", "/");
    let (id, name) = match selector.as_str() {
        "1" | "profile/shared" => (1, "shared"),
        "2" | "profile/independent-a" => (2, "independent-a"),
        "3" | "profile/independent-b" => (3, "independent-b"),
        _ => return None,
    };
    if resource.is_empty() {
        return Some(json!({"id":id,"path_with_namespace":format!("profile/{name}"),"web_url":format!("{base}/profile/{name}"),
            "http_url_to_repo":format!("{base}/profile/{name}.git"),"ssh_url_to_repo":null,"default_branch":"main",
            "only_allow_merge_if_pipeline_succeeds":false,"avatar_url":null}));
    }
    if resource == "pipelines" || resource.ends_with("/statuses") || resource.ends_with("/status_checks") { return Some(json!([])); }
    if !resource.starts_with("merge_requests") { return None; }
    let branch = url::form_urlencoded::parse(query.as_bytes()).find(|(key,_)|key == "source_branch")
        .map(|(_,value)|value.into_owned()).unwrap_or_else(|| if resource == "merge_requests/2" { "other".into() } else { "feature".into() });
    let number = if branch == "other" { 2 } else { 1 };
    let merged = root.join("work42-merged").exists();
    let review = json!({"id":id*100+number,"iid":number,"target_project_id":id,"source_project_id":id,
        "title":"Isolated review","description":"","web_url":format!("{base}/profile/{name}/-/merge_requests/{number}"),
        "state":if merged {"merged"} else {"opened"},"draft":false,"source_branch":branch,"target_branch":"main",
        "sha":"1111111111111111111111111111111111111111","author":{"id":19,"username":"actor","name":"Actor"},
        "created_at":"2026-10-07T05:00:00Z","updated_at":"2026-10-07T05:00:00Z","merged_at":if merged {Some("2026-10-07T05:00:00Z")} else {None},
        "closed_at":null,"head_pipeline":null,"detailed_merge_status":"mergeable","blocking_discussions_resolved":true,
        "should_remove_source_branch":false,"merge_when_pipeline_succeeds":false});
    Some(if resource == "merge_requests" { json!([review]) } else { review })
}

struct StreamingFake { inner: FakeAgent }
#[async_trait::async_trait]
impl Agent for StreamingFake {
    fn info(&self) -> p::AdapterInfo { self.inner.info() }
    fn events(&self) -> futures::stream::BoxStream<'static,p::AgentEvent> { self.inner.events() }
    async fn execute(&self, operation:p::Operation) -> std::result::Result<p::OperationResult,p::AgentError> {
        if let p::Operation::Send { turn,.. } = &operation {
            let message = p::NativeMessageId::new(format!("reply-{turn}"));
            self.inner.push_event(AgentEvent::TurnStarted { turn:Some(turn.clone()) });
            self.inner.push_event(AgentEvent::MessageStarted { message:message.clone(),role:p::MessageRole::Assistant });
            for index in 0..10 {
                tokio::time::sleep(Duration::from_millis(20)).await;
                self.inner.push_event(AgentEvent::MessageDelta {message:message.clone(),block:0,kind:p::DeltaKind::Text,text:format!("Actual isolated runtime streamed reply chunk {index}. ")});
            }
            self.inner.push_event(AgentEvent::MessageCompleted {message});
            self.inner.queue(OpKind::Send,Reply {events:vec![AgentEvent::TurnEnded {turn:Some(turn.clone()),end:p::TurnEnd::Completed,error:None}],outcome:Ok::<_,p::AgentError>(p::OperationResult::Done).into()});
        }
        self.inner.execute(operation).await
    }
}
async fn git(host:&Host, cwd:&Path, args:&[&str]) {
    let mut request = noli_host::Exec::new("git",args.iter().copied()); request.cwd=Some(cwd.display().to_string());
    let result=host.exec(request).await.unwrap();
    assert!(result.success(),"scratch Git failed: {}",String::from_utf8_lossy(&result.stderr));
}
async fn repository(host:&Host,root:&Path,name:&str,base:&str)->PathBuf {
    let bare=root.join(format!("{name}.git")); let checkout=root.join(name);
    git(host,root,&["init","--bare",bare.to_str().unwrap()]).await;
    git(host,root,&["clone",bare.to_str().unwrap(),checkout.to_str().unwrap()]).await;
    git(host,&checkout,&["config","user.name","Isolated Profile"]).await;
    git(host,&checkout,&["config","user.email","profile@example.invalid"]).await;
    git(host,&checkout,&["checkout","-b","main"]).await;
    std::fs::write(checkout.join("tracked.txt"),"baseline\n").unwrap();
    git(host,&checkout,&["add","tracked.txt"]).await; git(host,&checkout,&["commit","-m","Scratch baseline"]).await;
    git(host,&checkout,&["push","-u","origin","main"]).await;
    git(host,&checkout,&["symbolic-ref","refs/remotes/origin/HEAD","refs/remotes/origin/main"]).await;
    git(host,&checkout,&["config","noli.remote.origin.provider","gitlab"]).await;
    git(host,&checkout,&["config","noli.remote.origin.webUrl",&format!("{base}/profile/{name}")]).await;
    git(host,&checkout,&["checkout","-b","feature"]).await; git(host,&checkout,&["push","-u","origin","feature"]).await;
    checkout
}
fn lines(root:&Path,name:&str)->Vec<String> {
    std::fs::read_to_string(root.join(name)).unwrap_or_default().lines().map(str::to_owned).collect()
}
async fn reset(root:&Path)->(std::time::Instant,usize,usize) {
    tokio::time::sleep(Duration::from_millis(200)).await;
    (std::time::Instant::now(),lines(root,"process-calls").len(),lines(root,"provider-calls").len())
}
fn phase(name:&str,root:&Path,start:(std::time::Instant,usize,usize),runtime:&Runtime,workload:&[Value])->Value {
    let cli=lines(root,"process-calls").into_iter().skip(start.1).collect::<Vec<_>>();
    let http=lines(root,"provider-calls").into_iter().skip(start.2).collect::<Vec<_>>();
    let summaries=workload.iter().map(|row|runtime.summary(row["thread_id"].as_str().unwrap()).unwrap()).collect::<Vec<_>>();
    let value=json!({"name":name,"duration_ms":start.0.elapsed().as_millis(),"metrics":{"cli":cli.len(),"http":http.len()},"raw":{"cli":cli,"http":http},"final_threads":summaries});
    println!("NATIVE_WORK42_PHASE {}",json!({"name":name,"metrics":value["metrics"]})); value
}

#[tokio::test(flavor="multi_thread",worker_threads=4)]
#[ignore="exact disposable work42 profile; parent schedules the qualification window"]
async fn profile_native_eighteen_thread_workload() {
    let name="runtime::settlement_smoke_tests::native_cutover_profile::profile_native_eighteen_thread_workload";
    if isolated(name).await.is_some() { return; }
    let root=PathBuf::from(std::env::var_os(ROOT).unwrap());
    std::fs::write(root.join("work42"),"exact primary workload").unwrap();
    let provider=NativeProvider::start(root.clone(),ui::ForgeKind::Gitlab).await;
    let host=Host::local();
    let shared=repository(&host,&root,"shared",&provider.origin.web_base).await;
    let independent_a=repository(&host,&root,"independent-a",&provider.origin.web_base).await;
    let independent_b=repository(&host,&root,"independent-b",&provider.origin.web_base).await;
    let worktree=root.join("shared-other");
    git(&host,&shared,&["worktree","add","-b","other",worktree.to_str().unwrap(),"main"]).await;
    git(&host,&worktree,&["push","-u","origin","other"]).await;
    std::fs::write(worktree.join("dirty.txt"),"worktree-specific dirty state\n").unwrap();
    let core=Arc::new(Core::open(&root.join("state.db")).unwrap());
    let mut workload=Vec::new();
    for (repo,path,count,branch,kind) in [("shared",&shared,12,"feature",ui::WorkspaceKind::Checkout),("shared",&worktree,2,"other",ui::WorkspaceKind::Worktree),("independent-a",&independent_a,2,"feature",ui::WorkspaceKind::Checkout),("independent-b",&independent_b,2,"feature",ui::WorkspaceKind::Checkout)] {
        let project=noli_core::ProjectId::new(format!("profile-{repo}"));
        if branch=="feature" {core.apply(None,&CommandId::generate(),vec![DecidedEvent::ProjectAdded {project_id:project.clone(),name:format!("Profile {repo}"),path:path.display().to_string(),is_git:true,default_branch:Some("main".into())}],vec![]).unwrap();}
        for index in 0..count {
            let thread=ThreadId::new(format!("profile-{repo}-{branch}-{index}"));
            core.apply(Some(&thread),&CommandId::generate(),vec![DecidedEvent::ThreadCreated {project_id:Some(project.clone()),title:format!("{repo} {branch} {index}"),workspace:ui::Workspace {kind,path:path.display().to_string(),branch:Some(branch.into()),base:Some("main".into())},settings:ui::ThreadSettings {approval:ui::ApprovalMode::Never,model:None,thinking:None,profile:None,prewalk:None,auto_compaction:None, extended_context:None}}],vec![]).unwrap();
            workload.push(json!({"thread_id":thread.as_str(),"project_id":project.as_str(),"repo":repo,"branch":branch,"path":path}));
        }
    }
    let agents=Arc::new(parking_lot::Mutex::new(Vec::<Arc<StreamingFake>>::new())); let factory_agents=agents.clone();
    let runtime=Runtime::with_factory(core.clone(),RuntimeConfig {identity:ServerIdentity {server_id:"native-work42".into(),server_version:"profile".into(),started_ms:crate::reactor::now_ms()},data_dir:root.join("runtime"),host:host.clone(),launcher:Arc::new(noli_adapter_omp::LocalLauncher::default()),omp_path:None,secrets:Arc::new(crate::secrets::FileStore::new(root.join("secrets.json"))),live:Arc::new(|_,_|{})},Arc::new(move |_| {let agent=Arc::new(StreamingFake {inner:FakeAgent::new()});factory_agents.lock().push(agent.clone());agent})).unwrap();
    runtime.register_forge_ca_policy(provider.pem.as_bytes()).unwrap(); runtime.configure_forge_origin(&provider.origin).unwrap();
    let account=runtime.forge_accounts().connect_token(&provider.origin.id,zeroize::Zeroizing::new("cutover-test-token".into()),ui::ForgeCredentialScope::ThisMachine,&tokio_util::sync::CancellationToken::new()).await.unwrap();
    for row in workload.iter().filter(|row|row["branch"]=="feature" && row["thread_id"].as_str().unwrap().ends_with("-0")) {
        let project=row["project_id"].as_str().unwrap(); let path=row["path"].as_str().unwrap();
        let mut identity=runtime.discover_forge_repository(project,path).await.unwrap().unwrap();
        let repo=runtime.resolve_forge_identity_for_account(project,noli_core::ForgeRemoteDirection::Fetch,&mut identity,&account.id,&tokio_util::sync::CancellationToken::new()).await.unwrap();
        runtime.forge_accounts().bind_repository(&repo.repository,&account.id).unwrap();
        runtime.resolve_forge_identity_for_account(project,noli_core::ForgeRemoteDirection::Push,&mut identity,&account.id,&tokio_util::sync::CancellationToken::new()).await.unwrap();
    }
    for _ in 0..4 {crate::reactor::refresh_all(&runtime).await;}
    for row in &workload {for _ in 0..3 {runtime.reactor.refresh_thread(&runtime,row["thread_id"].as_str().unwrap(),false).await.unwrap();}}
    assert!(workload.iter().all(|row| {let summary=runtime.summary(row["thread_id"].as_str().unwrap()).unwrap(); summary.git.is_some() && summary.changes.len()==1}));
    let mut phases=Vec::new();
    let start=reset(&root).await; crate::reactor::refresh_all(&runtime).await;
    phases.push(phase("warm-followup",&root,start,&runtime,&workload));
    let loop_task=tokio::spawn(crate::reactor::Reactor::run(Arc::downgrade(&runtime)));
    tokio::time::sleep(Duration::from_secs(3)).await;
    let start=reset(&root).await; tokio::time::sleep(Duration::from_secs(62)).await;
    phases.push(phase("idle-62s",&root,start,&runtime,&workload));
    let active=[("shared","feature"),("shared","other"),("independent-a","feature"),("independent-b","feature")].iter().map(|(repo,branch)|workload.iter().find(|row|row["repo"]==*repo && row["branch"]==*branch).unwrap()["thread_id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let start=reset(&root).await;
    for _ in 0..8 {
        for result in futures::future::join_all(active.iter().map(|thread|runtime.send(thread,"Isolated background profile reply".into(),vec![],ui::PromptDelivery::Prompt))).await {result.unwrap();}
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(agents.lock().iter().all(|agent|agent.inner.received().iter().any(|operation|matches!(operation,p::Operation::Send {..}))));
    assert!(active.iter().all(|thread|runtime.summary(thread).unwrap().activity==ui::ThreadActivity::Idle));
    phases.push(phase("active-32-runtime-replies",&root,start,&runtime,&workload));
    let start=reset(&root).await; std::fs::write(root.join("work42-merged"),"merged").unwrap();
    for row in &workload {runtime.reactor.refresh_thread(&runtime,row["thread_id"].as_str().unwrap(),true).await.unwrap();}
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(workload.iter().all(|row|runtime.summary(row["thread_id"].as_str().unwrap()).unwrap().changes.iter().all(|change|change.state==ui::ChangeRequestState::Merged)));
    phases.push(phase("external-merge-forced-refresh",&root,start,&runtime,&workload));
    for row in &workload {
        let id=row["thread_id"].as_str().unwrap();
        let event=if id.ends_with("-0") {DecidedEvent::ThreadArchived} else if id.ends_with("-1") {DecidedEvent::ThreadSnoozed {until_ms:crate::reactor::now_ms()+86_400_000}} else {DecidedEvent::ThreadSettled {reason:ui::SettleReason::Manual}};
        core.apply(Some(&ThreadId::new(id)),&CommandId::generate(),vec![event],vec![]).unwrap();
    }
    let start=reset(&root).await; crate::reactor::refresh_all(&runtime).await;
    phases.push(phase("quiet-lifecycle-warm-followup",&root,start,&runtime,&workload));
    loop_task.abort();
    let output=json!({"source":"actual isolated Runtime + Git + native HTTPS","baseline_archive_sha256":"b2f22deb4546ba5f241df4fa880c6bb5fd074357db2fe16b1cd2d806acbaab73","workload":workload,"phases":phases,
        "limitations":["No live forge or packaged qualification","SQL is not measured in this request-count adaptation","Git wrappers count direct Git calls; OS exec trace supplies transitive process proof","Provider auth, repository membership and CI requests are all included","Initial draft and quiet lifecycle flags match the archived primary workload; lifecycle regressions remain separate"]});
    std::fs::write(root.join("native-work42.json"),serde_json::to_vec_pretty(&output).unwrap()).unwrap();
    println!("SMOKE_OK: exact native18-thread/four-checkout/five-phase work42 request capture");
}
