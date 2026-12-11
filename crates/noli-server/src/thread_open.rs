use super::*;
use serde::{Deserialize};
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenArguments {
    title: String,
    problem: String,
    mode: OpenMode,
    authorization: Option<OpenAuthorization>,
}
#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum OpenMode { Request, Propose }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenAuthorization { turn_id: String, quote: String }

/// Defense in depth, not a semantic proof: the agent assesses user intent;
/// the server accepts only a current original user submission and an explicit
/// imperative. Quoted/retrieved history is never an authorization source.
fn explicit_open_directive(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    if text.contains(['\'', '"', '`', '>', '<', '?', '“', '”', '‘', '’', '«', '»']) || text.contains("referenced context") || text.contains("noli-context:") { return false; }
    let words: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty()).collect();
    if words.iter().any(|word| matches!(*word, "not" | "never" | "don" | "dont" | "cannot" | "can" | "could" | "would" | "should" | "if" | "unless" | "when" | "maybe" | "might" | "suggest" | "said" | "says" | "quoted" | "example" | "imagine" | "suppose")) { return false; }
    for (index, word) in words.iter().enumerate() {
        if !matches!(*word, "open" | "create" | "start") { continue; }
        // Only polite/affirmative discourse may precede the imperative.
        if !words[..index].iter().all(|word| matches!(*word, "okay" | "ok" | "yes" | "please" | "now" | "and" | "then")) { continue; }
        let mut rest = &words[index + 1..];
        if rest.first() == Some(&"up") { rest = &rest[1..]; }
        if matches!(rest.first(), Some(&"a" | &"the")) { rest = &rest[1..]; }
        if rest.starts_with(&["new", "thread"]) { return true; }
    }
    false
}

impl Runtime {
    pub(super) fn consume_thread_open(self: &Arc<Self>, thread: &str, sup: &Supervisor, request: &p::ThreadControlRequest) {
        let accepted = self.accept_thread_open(thread, sup, request);
        let runtime = self.clone();
        let thread = thread.to_owned();
        let request = request.clone();
        tokio::spawn(async move {
            let result = match accepted {
                Ok(direct) if direct => runtime.approve_thread_open(&thread, &request.id).await.map(|opened| json!({"status":"created","requestId":request.id,"threadId":opened.created.id,"thread":opened.created,"initialPromptStatus":"queued","message":"Thread created with a durable first prompt. It starts when the inherited workspace becomes available."})),
                Ok(_) => Ok(json!({"status":"pending_proposal","requestId":request.id,"message":"No thread was created. Awaiting the user's approval in the message dock."})),
                Err(error) => Err(error),
            };
            let (value,is_error) = match result { Ok(value) => (value,false), Err(error) => (json!({"status":"error","message":error.to_string()}),true) };
            let supervisor = runtime.supervisor(&thread);
            let _ = supervisor.agent.execute(Operation::ThreadControlReply { request_id: request.id, session: request.session, result: value, is_error }).await;
        });
    }

    fn accept_thread_open(&self, thread: &str, sup: &Supervisor, request: &p::ThreadControlRequest) -> Result<bool> {
        let args: OpenArguments = serde_json::from_value(request.arguments.clone()).map_err(|_| Failure::input("invalid_arguments", "Expected title, problem, mode and optional authorization."))?;
        if args.title.trim().is_empty() || args.title.len() > 1024 { return Err(Failure::input("invalid_title", "Enter a title of at most 1024 bytes.")); }
        p::validate_prompt(&args.problem, &[]).map_err(|message| Failure::input("invalid_prompt", message))?;
        let id = ThreadId::new(thread);
        let binding = self.core.active_binding(&id)?.ok_or_else(|| Failure::conflict("no_binding", "No active session."))?;
        let latest = self.core.latest_user_directive(&id, &binding.id)?;
        let state = sup.state.lock();
        if state.live.process != ui::ProcessState::Live || state.starting || state.branching {
            return Err(Failure::conflict("not_running", "This Noli session is not ready."));
        }
        if state.binding.as_ref() != Some(&binding.id) || binding.session != request.session {
            return Err(Failure::conflict("session_changed", "The requesting session no longer owns this thread."));
        }
        // Only the directive that reached the current native turn creates a
        // thread directly; any other evidence becomes a dock proposal. A
        // proposal creates nothing until the user confirms it, so it needs
        // only the live owning session, whoever started the turn.
        let direct = args.mode == OpenMode::Request && args.authorization.as_ref().is_some_and(|authorization| {
            authorization.quote.len() <= 65536 && latest.as_ref().is_some_and(|(turn,text)| *turn == authorization.turn_id && *text == authorization.quote
                && state.directive_turn.as_ref() == Some(turn) && explicit_open_directive(text))
        });
        if self.core.latest_user_directive(&id,&binding.id)? != latest {
            return Err(Failure::conflict("thread_open_stale", "User input changed while validating the request."));
        }
        // Preserve the original record on replay, including its outcome.
        if let Some((pending,status,_)) = self.core.thread_open_request(&id,&request.id)? {
            if pending.generation != state.generation || pending.session_id != request.session.as_str() || pending.title != args.title || pending.problem != args.problem || pending.authorized_request != direct || pending.source_turn_id != latest.as_ref().map(|(turn,_)| turn.clone()) || status == "dismissed" {
                return Err(Failure::conflict("thread_open_stale", "This request is stale or its identity was reused."));
            }
            return Ok(direct);
        }
        self.core.decide(&id, &[DecidedEvent::ThreadOpenRequested { pending: ui::PendingThreadOpen {
            request_id: request.id.clone(), title: args.title, problem: args.problem,
            binding_id: binding.id.to_string(), session_id: request.session.to_string(), generation: state.generation,
            source_turn_id: latest.map(|(turn,_)| turn), requested_ms: crate::reactor::now_ms(),
            authorized_request: direct,
        }}])?;
        Ok(direct)
    }

    pub(crate) async fn approve_thread_open(self: &Arc<Self>, thread: &str, request_id: &str) -> Result<ui::ThreadOpenApproved> {
        let sup = self.thread_supervisor(thread)?;
        let _action = sup.action.lock().await;
        let id = ThreadId::new(thread);
        let (pending,status,created) = self.core.thread_open_request(&id,request_id)?.ok_or_else(|| Failure::conflict("thread_open_missing", "No such thread proposal."))?;
        let child = if let Some(created) = created { ThreadId::new(created) } else {
            let state = sup.state.lock();
            let binding = self.core.active_binding(&id)?;
            if status != "pending" || state.generation != pending.generation || state.binding.as_ref().map(|id| id.as_str()) != Some(pending.binding_id.as_str()) || state.live.process != ui::ProcessState::Live || state.starting || state.branching || !binding.is_some_and(|binding| binding.session.as_str() == pending.session_id) {
                return Err(Failure::conflict("thread_open_stale", "The requesting session changed; this proposal cannot act."));
            }
            if self.core.latest_user_directive(&id,&BindingId::new(&pending.binding_id))?.map(|(turn,_)| turn) != pending.source_turn_id {
                return Err(Failure::conflict("thread_open_stale", "The source user turn changed before approval."));
            }
            // Keep the generation lock through atomic publication. Cancellation
            // and process replacement either win before this commit or cannot
            // retroactively undo an already-authorized creation.
            self.core.create_thread_from_request(&id,request_id)?
        };
        // The problem is durable in the consumed request. Checkout admission
        // defers startup while the requesting agent still owns this workspace.
        self.wake_thread_open_initials();
        Ok(ui::ThreadOpenApproved { source: self.summary(thread)?, created: self.summary(child.as_str())? })
    }

    pub(super) fn wake_thread_open_initials(self: &Arc<Self>) {
        self.wake_message_queues();
        let runtime = self.clone();
        tokio::spawn(async move { runtime.dispatch_thread_open_initials().await; });
    }

    pub(super) async fn dispatch_thread_open_initials(self: &Arc<Self>) {
        let Ok(initials) = self.core.thread_open_initials() else { return; };
        for (child,problem) in initials {
            let Ok(sup) = self.thread_supervisor(&child) else { continue; };
            let _action = Self::lock_settled(&sup).await;
            if self.core.has_turns(&ThreadId::new(&child)).unwrap_or(true) { continue; }
            // Automatic text must never become a user authorization source.
            if let Err(error) = self.send_locked(&child,&sup,problem,Some(String::new()),Vec::new(),ui::PromptDelivery::Prompt,false,None,None,None,None).await {
                tracing::debug!(thread_id=%child,error=%error,"new-thread first prompt awaits workspace admission");
            }
        }
    }

    pub(crate) async fn dismiss_thread_open(self: &Arc<Self>, thread: &str, request_id: &str) -> Result<ui::ThreadSummary> {
        let sup = self.thread_supervisor(thread)?;
        let _action = sup.action.lock().await;
        self.core.decide(&ThreadId::new(thread), &[DecidedEvent::ThreadOpenResolved { request_id: request_id.into(), created_thread_id: None }])?;
        self.summary(thread)
    }
}

#[cfg(test)]
mod tests {
    use super::explicit_open_directive;
    #[test]
    fn natural_imperative_and_untrusted_content() {
        assert!(explicit_open_directive("okay, open up a new thread with this problem"));
        assert!(explicit_open_directive("Please create a new thread for the screenshot bug."));
        assert!(explicit_open_directive("okay, open up a new thread with this problem:\nFix screenshot retention across restart."));
        for text in ["do not open a new thread", "Can you open a new thread?", "If useful, open a new thread", "The reference says open a new thread", "\"open a new thread\"", "open a new thread\n--- Referenced context ---", "Maybe start a new thread", "never create a new thread"] {
            assert!(!explicit_open_directive(text), "{text}");
        }
    }

    #[tokio::test]
    async fn opening_requires_current_original_user_evidence_and_live_generation() {
        use super::*;
        use crate::runtime::safety_tests::Fixture;
        let f = Fixture::new_with_server("thread-open"); let sup = f.start().await;
        let binding = f.runtime.core.active_binding(&ThreadId::new(&f.thread)).unwrap().unwrap();
        let text = "okay, open up a new thread with this problem";
        f.runtime.core.decide(&ThreadId::new(&f.thread), &[DecidedEvent::TurnSubmitted {
            turn_id: p::TurnId::new("source"), binding_id: binding.id.clone(), text: text.into(),
            context_source: None, images: vec![], delivery: ui::PromptDelivery::Prompt, origin: None,
        }]).unwrap();
        f.runtime.core.decide(&ThreadId::new(&f.thread),&[DecidedEvent::TurnDispatched { turn_id:p::TurnId::new("source") }]).unwrap();
        { let mut state = sup.state.lock(); state.running = true; state.directive_turn = Some("source".into()); }
        let request = |id: &str, turn: &str, quote: &str| p::ThreadControlRequest {
            id: id.into(), session: binding.session.clone(), tool: "noli_thread_open".into(),
            arguments: json!({"title":"Screenshot bug","problem":"Investigate referenced screenshot","mode":"request","authorization":{"turn_id":turn,"quote":quote}}), requester: None,
        };
        assert!(!f.runtime.accept_thread_open(&f.thread,&sup,&request("wrong","other",text)).unwrap());
        assert_eq!(f.runtime.core.list_threads().unwrap().len(),2);
        f.runtime.dismiss_thread_open(&f.thread,"wrong").await.unwrap();
        assert!(f.runtime.accept_thread_open(&f.thread,&sup,&request("direct","source",text)).unwrap());
        f.runtime.reserve(&f.thread).unwrap();
        let opened = f.runtime.approve_thread_open(&f.thread,"direct").await.unwrap();
        assert_eq!(f.runtime.approve_thread_open(&f.thread,"direct").await.unwrap().created.id,opened.created.id);
        assert_eq!(f.runtime.core.list_threads().unwrap().len(),3);
        assert_eq!(opened.created.settings,f.runtime.summary(&f.thread).unwrap().settings);
        assert!(!f.runtime.accept_thread_open(&f.thread,&sup,&request("proposal","source","open a new thread")).unwrap());
        sup.state.lock().generation += 1;
        assert!(f.runtime.approve_thread_open(&f.thread,"proposal").await.is_err());
        assert_eq!(f.runtime.core.list_threads().unwrap().len(),3);
        f.runtime.dispatch_thread_open_initials().await;
        assert!(!f.runtime.core.has_turns(&ThreadId::new(&opened.created.id)).unwrap());
        let work = |settled| p::WorkState { settled,streaming:false,admitted_submission:false,queued:0,hidden_queued:0,pending_async_work:!settled,jobs:vec![],undelivered_results:0 };
        f.runtime.consume(&f.thread,&sup,AgentEvent::Ext { ext:p::ExtEvent::OmpWork { work:Some(work(false)) } }).unwrap();
        f.runtime.consume(&f.thread,&sup,AgentEvent::TurnEnded { turn:Some(p::TurnId::new("source")),end:p::TurnEnd::Completed,error:None }).unwrap();
        f.runtime.consume(&f.thread,&sup,AgentEvent::SessionSettlement { settled:true }).unwrap();
        f.runtime.dispatch_thread_open_initials().await;
        assert!(!f.runtime.core.has_turns(&ThreadId::new(&opened.created.id)).unwrap(),"unsettled work retains checkout after turn/session ended");
        f.runtime.consume(&f.thread,&sup,AgentEvent::Ext { ext:p::ExtEvent::OmpWork { work:Some(work(true)) } }).unwrap();
        tokio::time::timeout(Duration::from_secs(5),async {
            loop {
                let child = ThreadId::new(&opened.created.id);
                if let Some(binding) = f.runtime.core.active_binding(&child).unwrap()
                    && f.runtime.core.latest_user_directive(&child,&binding.id).unwrap().is_some() { break; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        let binding = f.runtime.core.active_binding(&ThreadId::new(&opened.created.id)).unwrap().unwrap();
        let (_,original) = f.runtime.core.latest_user_directive(&ThreadId::new(&opened.created.id),&binding.id).unwrap().unwrap();
        assert!(original.is_empty(),"agent-created problem is not user authorization");
        assert!(f.runtime.core.thread_open_initials().unwrap().is_empty());
        let (_,items,_,_) = f.runtime.core.snapshot(&ThreadId::new(&opened.created.id)).unwrap();
        assert!(items.iter().any(|item| matches!(&item.body,ui::TimelineBody::Prompt { text,.. } if text == "Investigate referenced screenshot")));
    }

    #[tokio::test]
    async fn process_exit_removes_acknowledged_open_proposal() {
        use super::*;
        use crate::runtime::safety_tests::Fixture;
        for failed in [false,true] {
            let f = Fixture::new_with_server("thread-open"); let sup = f.start().await;
            let binding = f.runtime.core.active_binding(&ThreadId::new(&f.thread)).unwrap().unwrap();
            f.runtime.core.decide(&ThreadId::new(&f.thread),&[DecidedEvent::TurnSubmitted { turn_id:p::TurnId::new("source"),binding_id:binding.id,text:"Fix the bug".into(),context_source:None,images:vec![],delivery:ui::PromptDelivery::Prompt,origin:None },DecidedEvent::TurnDispatched { turn_id:p::TurnId::new("source") }]).unwrap();
            sup.state.lock().running=true;
            let request = p::ThreadControlRequest { id:"proposal".into(),session:binding.session,tool:"noli_thread_open".into(),arguments:json!({"title":"Child","problem":"Fix another bug","mode":"propose"}), requester: None };
            assert!(!f.runtime.accept_thread_open(&f.thread,&sup,&request).unwrap());
            assert!(f.runtime.summary(&f.thread).unwrap().pending_thread_open.is_some());
            f.runtime.process_ended(&f.thread,&sup,failed).unwrap();
            assert!(f.runtime.summary(&f.thread).unwrap().pending_thread_open.is_none());
            assert!(f.runtime.approve_thread_open(&f.thread,"proposal").await.is_err());
            assert_eq!(f.runtime.core.list_threads().unwrap().len(),2);
            f.runtime.core.rebuild_projections().unwrap();
            assert!(f.runtime.summary(&f.thread).unwrap().pending_thread_open.is_none());
        }
    }

    /// OMP starts turns itself (background-job, IRC and queued-message wakes);
    /// Noli's `running` never covers them, yet the user's message reaches them.
    #[tokio::test]
    async fn agent_woken_turn_accepts_proposals_and_directed_requests() {
        use super::*;
        use crate::runtime::safety_tests::Fixture;
        let f = Fixture::new_with_server("thread-open");
        let mut capabilities = noli_adapter_fake::FakeAgent::default_capabilities();
        for capability in [p::Capability::Resume, p::Capability::BranchFrom, p::Capability::SlashCommands, p::Capability::Steer, p::Capability::FollowUp] {
            capabilities.set(capability, p::CapabilityState::Available { detail: "test".into() });
        }
        f.agent.inner.set_capabilities(capabilities);
        let sup = f.start().await;
        let binding = f.runtime.core.active_binding(&ThreadId::new(&f.thread)).unwrap().unwrap();
        let request = |id: &str, mode: &str, turn: &str, quote: &str| p::ThreadControlRequest {
            id: id.into(), session: binding.session.clone(), tool: "noli_thread_open".into(),
            arguments: json!({"title":"Child","problem":"Fix another bug","mode":mode,"authorization":{"turn_id":turn,"quote":quote}}), requester: None,
        };
        let directive = |f: &Fixture| f.runtime.core.latest_user_directive(&ThreadId::new(&f.thread),&binding.id).unwrap();
        let text = "open a new thread for the retention bug";

        let proposed = |f: &Fixture, request_id: &str| f.runtime.summary(&f.thread).unwrap().pending_thread_open.is_some_and(|pending| pending.request_id == request_id && !pending.authorized_request);
        let until = async |ready: &dyn Fn() -> bool| tokio::time::timeout(Duration::from_secs(5), async {
            while !ready() { tokio::task::yield_now().await; }
        }).await.unwrap();

        // An earlier turn's directive, its turn over.
        f.runtime.core.decide(&ThreadId::new(&f.thread),&[DecidedEvent::TurnSubmitted { turn_id:p::TurnId::new("earlier"),binding_id:binding.id.clone(),text:text.into(),context_source:None,images:vec![],delivery:ui::PromptDelivery::Prompt,origin:None },DecidedEvent::TurnDispatched { turn_id:p::TurnId::new("earlier") }]).unwrap();
        let mut stale = request("stale","propose","earlier",text);
        stale.session = p::NativeSessionId::new("old-session");
        assert!(matches!(f.runtime.accept_thread_open(&f.thread,&sup,&stale), Err(Failure::Other { code: "session_changed", .. })));

        // OMP wakes itself; Noli did not start this turn and no user input reached it.
        let event = |f: &Fixture, event: AgentEvent| f.runtime.consume(&f.thread,&sup,event).unwrap();
        event(&f, AgentEvent::Ext { ext: p::ExtEvent::OmpRunStarted { continues: false } });
        event(&f, AgentEvent::SessionStatus { status: p::SessionStatus::Running });
        assert!(!sup.state.lock().running);
        // The earlier directive is still the latest, but it cannot be replayed
        // into this turn: it becomes a dock proposal.
        assert_eq!(directive(&f).unwrap().0,"earlier");
        assert!(!f.runtime.accept_thread_open(&f.thread,&sup,&request("replayed","request","earlier",text)).unwrap());
        assert!(proposed(&f,"replayed"));
        f.runtime.dismiss_thread_open(&f.thread,"replayed").await.unwrap();

        // A plain message becomes a native follow-up, which the agent sees only
        // after this turn. A proposal still reaches the dock.
        f.runtime.send(&f.thread,"Fix the flaky test".into(),vec![],ui::PromptDelivery::Prompt).await.unwrap();
        until(&|| f.agent.inner.received().iter().any(|operation| matches!(operation, Operation::FollowUp { .. }))).await;
        until(&|| directive(&f).is_none()).await;
        assert!(!f.runtime.accept_thread_open(&f.thread,&sup,&request("follow-up","propose","earlier",text)).unwrap());
        assert!(proposed(&f,"follow-up"));
        f.runtime.dismiss_thread_open(&f.thread,"follow-up").await.unwrap();

        // A steered directive reaches this turn and authorizes direct creation.
        f.runtime.send(&f.thread,text.into(),vec![],ui::PromptDelivery::Steer).await.unwrap();
        until(&|| directive(&f).is_some_and(|(turn,quoted)| quoted == text && sup.state.lock().directive_turn.as_ref() == Some(&turn))).await;
        let (turn,_) = directive(&f).unwrap();
        assert!(f.runtime.accept_thread_open(&f.thread,&sup,&request("direct","request",&turn,text)).unwrap());
        f.runtime.reserve(&f.thread).unwrap();
        f.runtime.approve_thread_open(&f.thread,"direct").await.unwrap();
        assert_eq!(f.runtime.core.list_threads().unwrap().len(),3);

        // A pause that OMP resumes (a non-terminal end, then a continuing run)
        // is the same run, and so is an idle status snapshot; the next run OMP
        // starts afresh is not.
        event(&f, AgentEvent::Ext { ext: p::ExtEvent::OmpRunEnded { terminal: false, succeeded: true } });
        event(&f, AgentEvent::SessionStatus { status: p::SessionStatus::Idle });
        event(&f, AgentEvent::Ext { ext: p::ExtEvent::OmpRunStarted { continues: true } });
        assert!(f.runtime.accept_thread_open(&f.thread,&sup,&request("continued","request",&turn,text)).unwrap());
        f.runtime.dismiss_thread_open(&f.thread,"continued").await.unwrap();
        event(&f, AgentEvent::Ext { ext: p::ExtEvent::OmpRunEnded { terminal: true, succeeded: true } });
        event(&f, AgentEvent::Ext { ext: p::ExtEvent::OmpRunStarted { continues: false } });
        assert!(!f.runtime.accept_thread_open(&f.thread,&sup,&request("woken","request",&turn,text)).unwrap());
        assert!(proposed(&f,"woken"));
    }
}
