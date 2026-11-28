//! Main-agent control of durable thread-owned review watches.
use super::*;
use noli_protocol::{NativeSessionId, ThreadControlRequest};
use crate::runtime::Supervisor;

impl Runtime {
    pub(in crate::runtime) fn consume_forge_watch(self:&Arc<Self>,thread:&str,sup:&Supervisor,request:&ThreadControlRequest) {
        let cancellation=CancellationToken::new();
        let supervisor=self.sessions.lock().get(thread).filter(|current|std::ptr::eq(current.as_ref(),sup)).cloned();
        let owner=supervisor.as_ref().ok_or_else(||Failure::conflict("session_changed","The requesting supervisor changed."))
            .and_then(|_|self.attachment_owner(thread,sup,&request.session)).and_then(|owner| {
                if request.requester.is_some() {return Err(Failure::other(ErrorClass::Auth,"forge_watch_main_only","Only the main agent may arm watches."));}
                let mut state=sup.state.lock();
                if state.reference_calls.len()>=16 || state.reference_calls.contains_key(&request.id) {return Err(Failure::conflict("forge_watch_busy","Too many pending native requests."));}
                state.reference_calls.insert(request.id.clone(),(request.session.clone(),owner.1,cancellation.clone()));
                Ok(owner)
            });
        let generation=owner.as_ref().ok().map(|owner|owner.1);
        let (runtime,thread,request)=(self.clone(),thread.to_owned(),request.clone());
        tokio::spawn(async move {
            let result=async {
                let supervisor=supervisor.as_ref().ok_or_else(||Failure::conflict("session_changed","The requesting supervisor changed."))?;
                let owner=owner?;
                let intent:ForgeWatchToolRequest=serde_json::from_value(request.arguments.clone()).map_err(|_|Failure::input("forge_watch_arguments","Provide start with number and until, stop with watch_id, or list."))?;
                let result=runtime.native_forge_watch(&thread,supervisor,&request.session,owner.clone(),intent,&cancellation).await?;
                if runtime.attachment_owner(&thread,supervisor,&request.session)?!=owner || cancellation.is_cancelled() {return Err(validation_changed());}
                Ok(result)
            }.await;
            let Some(supervisor)=supervisor else {return};
            {let mut state=supervisor.state.lock();if state.reference_calls.get(&request.id).is_some_and(|(session,current,_)|session==&request.session && Some(*current)==generation) {state.reference_calls.remove(&request.id);}}
            let (result,is_error)=match result {Ok(value)=>(value,false),Err(error)=>(serde_json::json!({"status":"error","error":error.to_ui(&request.id)}),true)};
            let _=supervisor.agent.execute(noli_protocol::Operation::ThreadControlReply {request_id:request.id,session:request.session,result,is_error}).await;
        });
    }

    pub(super) async fn native_forge_watch(self:&Arc<Self>,thread:&str,sup:&Arc<Supervisor>,session:&NativeSessionId,owner:(noli_core::BindingId,i64),intent:ForgeWatchToolRequest,cancel:&CancellationToken)->Result<serde_json::Value> {
        intent.validate().map_err(|message|Failure::input("forge_watch_arguments",message))?;
        match intent {
            ForgeWatchToolRequest::List {}=>{
                let (runtime,thread)=(self.clone(),thread.to_owned());
                on_blocking(move||Ok(serde_json::json!({"watches":runtime.core().task_watch_agent_list(&thread)?.iter().map(|watch|serde_json::json!({"watch_id":watch.id,"state":watch.state,"until":watch.agent_until,"outcome":watch.outcome})).collect::<Vec<_>>()}))).await
            },
            ForgeWatchToolRequest::Stop {watch_id}=>{
                let (runtime,thread)=(self.clone(),thread.to_owned());
                on_blocking(move||{
                    let watch=runtime.core().task_watch(&watch_id)?.ok_or_else(||Failure::input("forge_watch_missing","Unknown watch."))?;
                    if watch.agent_until.is_none() || watch.thread_id.as_deref()!=Some(thread.as_str()) {return Err(Failure::input("forge_watch_owner","Watch does not belong to this thread."));}
                    runtime.core().task_watch_control(&thread,&watch_id,WatchAction::Stop,None)?;
                    if let Some((_,cancel))=runtime.task_watchers.active.lock().get(&watch_id) {cancel.cancel();}
                    runtime.publish_task_watches(&thread)?;
                    runtime.task_watchers.kick.notify_one();
                    Ok(serde_json::json!({"watch_id":watch_id,"state":"cancelled"}))
                }).await
            },
            ForgeWatchToolRequest::Start {number,git_ref,run,until}=>{
                let summary={let (runtime,thread)=(self.clone(),thread.to_owned());on_blocking(move||runtime.summary(&thread)).await?};
                if watch_inactive(&summary) {return Err(Failure::input("forge_watch_inactive","Resume this thread before arming a watch."));}
                let project_id=summary.project_id.clone().ok_or_else(||Failure::input("forge_watch_project","The thread must belong to a project."))?;
                let read_owner=ForgeReadOwner::Thread {thread_id:thread.into()};
                let authority=self.forge_read_authority_with_priority(&read_owner,Priority::Interactive,cancel).await?;
                let accounts=self.forge_accounts();
                let client=accounts.client_for_repository_with_priority(&authority.repository,Priority::Interactive,cancel).await.map_err(Failure::forge)?;
                let context=client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
                let reader=crate::runtime::forge_reads::PriorityRequester::new(&client,Priority::Interactive);
                let target=if let Some(number)=number {
                    let resolved=noli_forge::resources::resolve_review(&reader,&context,&number,cancel).await.map_err(Failure::forge)?;
                    let noli_forge::resources::ResourceFetch::Modified {resource,..}=resolved else {return Err(Failure::input("forge_watch_review","A complete native review identity is required."));};
                    WatchTarget::Review {handle:resource.handle,classes:vec![ReviewWatchClass::Review,ReviewWatchClass::Comment,ReviewWatchClass::Checks,ReviewWatchClass::Conflict]}
                } else if let Some(run)=run {
                    run.validate_for(&context).map_err(|message|Failure::input("forge_watch_run",message))?;
                    let ci=noli_forge::forge_ci::read_exact_run(&reader,&context,&run,cancel).await.map_err(Failure::forge)?;
                    if !ci.selected_run.as_ref().is_some_and(|selected|selected.handle.same_resource(&run)) {return Err(Failure::input("forge_watch_run","The exact selected pipeline is unavailable."));}
                    WatchTarget::Ci {handle:run}
                } else {
                    WatchTarget::GitRef {repository:context.repository.clone(),git_ref:git_ref.ok_or_else(||Failure::input("forge_watch_ref","A git ref is required."))?}
                };
                self.ensure_forge_read_authority_with_priority(&read_owner,&authority,Priority::Interactive,cancel).await?;
                client.ensure_current().await.map_err(Failure::forge)?;
                let until=match until {ForgeWatchUntil::Ready=>WatchUntil::Ready,ForgeWatchUntil::Green=>WatchUntil::Green,ForgeWatchUntil::PipelineSuccess=>WatchUntil::PipelineSuccess,ForgeWatchUntil::AnyChange=>WatchUntil::AnyChange};
                let (runtime,thread,sup,session,cancel)=(self.clone(),thread.to_owned(),sup.clone(),session.clone(),cancel.clone());
                on_blocking(move||{
                    if cancel.is_cancelled() || runtime.attachment_owner(&thread,&sup,&session)?!=owner {return Err(validation_changed());}
                    let current=runtime.summary(&thread)?;
                    if watch_inactive(&current) || current.project_id.as_deref()!=Some(project_id.as_str()) || current.workspace.path!=summary.workspace.path {return Err(validation_changed());}
                    let watch=runtime.core().task_watch_agent_install(&WatchOwner {attempt_id:None,thread_id:Some(thread.clone()),project_id,context},target,until,crate::reactor::now_ms())?;
                    runtime.publish_task_watches(&thread)?;
                    runtime.task_watchers.kick.notify_one();
                    Ok(serde_json::json!({"watch_id":watch.id,"state":watch.state,"until":watch.agent_until}))
                }).await
            },
        }
    }
}
