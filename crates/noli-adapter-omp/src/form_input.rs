//! Transient native-form drafts and event-driven, resettable idle deadlines.
use super::*;
use noli_protocol::{AskAnswer, AskQuestion};
use tokio::time::{Instant as Deadline, sleep_until};

#[derive(Debug)]
pub(super) struct Inactivity {
    interval: Duration,
    deadline: Deadline,
    draft: Vec<AskAnswer>,
    pub(super) changed: Arc<Notify>,
}

impl Inactivity {
    pub(super) fn new(questions: &[AskQuestion]) -> Option<Self> {
        let milliseconds = questions.first()?.form.as_ref()?.inactivity_timeout_ms?;
        let interval = Duration::from_millis(milliseconds);
        let deadline = Deadline::now().checked_add(interval)?;
        let draft = questions.iter().map(|question| {
            let form = question.form.as_ref();
            AskAnswer {
                id: question.id.clone(),
                selected_options: form.map(|form| form.initial.clone()).unwrap_or_default(),
                custom_input: form.map(|form| form.text.as_ref().map(|text| text.value.clone())
                    .unwrap_or_else(|| form.custom_value.clone())),
            }
        }).collect();
        Some(Self { interval, deadline, draft, changed: Arc::new(Notify::new()) })
    }

    pub(super) fn reset(&mut self) {
        self.deadline = Deadline::now() + self.interval;
        self.changed.notify_one();
    }
}

impl Drop for Inactivity {
    fn drop(&mut self) {
        // Removal, native withdrawal, binding replacement and process exit all
        // release the sleeper immediately, even when it is queued for stdin.
        self.changed.notify_one();
    }
}

pub(super) fn is_current(input: &OpenInput, changed: &Arc<Notify>) -> bool {
    input.inactivity.as_ref().is_some_and(|timer| Arc::ptr_eq(&timer.changed, changed))
}

pub(super) fn activity(rpc: &Rpc, request: &NativeRequestId, answers: Vec<AskAnswer>) -> Result<OperationResult, AgentError> {
    let mut state = rpc.state.lock();
    if state.closed.is_some() || state.stopping || state.changing_session || state.answering.contains(request.as_str()) {
        return Err(AgentError::Conflict { message: format!("input request {request} is no longer accepting activity") });
    }
    let input = state.inputs.get_mut(request.as_str()).ok_or_else(|| AgentError::Conflict {
        message: format!("input request {request} is not open"),
    })?;
    let timer = input.inactivity.as_mut().ok_or_else(|| AgentError::Input {
        message: format!("input request {request} is not an inactivity-timed form"),
    })?;
    if Deadline::now() >= timer.deadline {
        return Err(AgentError::Conflict { message: format!("input request {request} timed out") });
    }
    // Partial required controls are valid drafts; ordering, option membership,
    // multiplicity and custom-input permissions are identical to submission.
    validate_ask_answers(&input.questions, &answers, false)?;
    timer.draft = answers;
    timer.reset();
    Ok(OperationResult::Done)
}

pub(super) async fn write_answer(rpc: &Rpc, request: &str, changed: &Arc<Notify>, response: &Value) -> Result<(), RpcError> {
    let mut line = serde_json::to_vec(response).map_err(|error| RpcError::Closed(error.to_string()))?;
    line.push(b'\n');
    let mut stdin = rpc.stdin.lock().await;
    {
        let state = rpc.state.lock();
        if state.closed.is_some() || state.stopping || state.changing_session
            || !state.inputs.get(request).is_some_and(|input| is_current(input, changed))
            || state.cancelled_answers.contains(request)
        {
            return Err(RpcError::Failed { code: Some("input_closed".into()), message: format!("input request {request} is no longer open") });
        }
    }
    // The final identity check is after writer acquisition. Native abort remains
    // authoritative if it arrives after a complete frame has started writing.
    write_stdin_line(&mut stdin, &line).await
}

pub(super) fn spawn(rpc: &Arc<Rpc>, request: String, changed: Arc<Notify>) {
    let rpc = Arc::downgrade(rpc);
    tokio::spawn(async move {
        loop {
            // Register before snapshotting so removal/reset cannot be lost.
            let notified = changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let deadline = {
                let Some(rpc) = rpc.upgrade() else { return; };
                let state = rpc.state.lock();
                if state.closed.is_some() || state.stopping || state.changing_session { return; }
                let Some(input) = state.inputs.get(&request).filter(|input| is_current(input, &changed)) else { return; };
                if state.answering.contains(&request) { None }
                else { input.inactivity.as_ref().map(|timer| timer.deadline) }
            };
            if let Some(deadline) = deadline {
                tokio::select! {
                    biased;
                    _ = &mut notified => continue,
                    _ = sleep_until(deadline) => {}
                }
            } else {
                // A user answer stops the clock while its writer is pending.
                notified.await;
                continue;
            }
            let Some(owner) = rpc.upgrade() else { return; };
            let mut stdin = tokio::select! {
                biased;
                _ = &mut notified => continue,
                stdin = owner.stdin.lock() => stdin,
            };
            let snapshot = {
                let state = owner.state.lock();
                if state.closed.is_some() || state.stopping || state.changing_session { return; }
                let Some(input) = state.inputs.get(&request).filter(|input| is_current(input, &changed)) else { return; };
                let Some(timer) = input.inactivity.as_ref() else { return; };
                if state.answering.contains(&request) || Deadline::now() < timer.deadline { continue; }
                (timer.deadline, timer.draft.clone())
            };
            let answers: Vec<Value> = snapshot.1.iter().map(|answer| json!({
                "id": answer.id,
                "selectedOptions": [],
                "customInput": json!({
                    "noli_form_timeout": true,
                    "selected_options": answer.selected_options,
                    "custom_input": answer.custom_input.as_deref().unwrap_or_default(),
                }).to_string(),
            })).collect();
            let response = json!({"type":"extension_ui_response", "id":request, "answers":answers});
            let mut line = match serde_json::to_vec(&response) {
                Ok(line) => line,
                Err(error) => {
                    owner.emit_notice(NoticeLevel::Error, &format!("Could not encode form timeout: {error}"), None);
                    return;
                }
            };
            line.push(b'\n');
            {
                let mut state = owner.state.lock();
                if state.closed.is_some() || state.stopping || state.changing_session { return; }
                let Some(input) = state.inputs.get(&request).filter(|input| is_current(input, &changed)) else { return; };
                if input.inactivity.as_ref().is_none_or(|timer| timer.deadline != snapshot.0)
                    || state.answering.contains(&request)
                { continue; }
                // Claim only after acquiring stdin and rechecking the snapshot:
                // edits and user answers always beat a queued timeout writer.
                state.answering.insert(request.clone());
            }
            let written = write_stdin_line(&mut stdin, &line).await;
            drop(stdin);
            let mut state = owner.state.lock();
            if state.inputs.get(&request).is_some_and(|input| !is_current(input, &changed)) { return; }
            state.answering.remove(&request);
            let cancelled = state.cancelled_answers.remove(&request);
            if state.inputs.remove(&request).is_some() && !cancelled {
                if let Err(error) = written {
                    owner.emit_notice(NoticeLevel::Error, &format!("Could not return inactive form: {error:?}"), None);
                    owner.emit(AgentEvent::InputCancelled { request: NativeRequestId::new(&request) });
                } else {
                    owner.emit(AgentEvent::InputResolved { request: NativeRequestId::new(&request) });
                }
            }
            return;
        }
    });
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use tokio::io::Lines;

    async fn fixture() -> (Arc<Rpc>, Child, Lines<BufReader<ChildStdout>>, watch::Sender<bool>) {
        let mut child = Command::new("sh")
            .args(["-c", "while IFS= read -r line; do printf '%s\\n' \"$line\"; done"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (history, _) = mpsc::unbounded_channel();
        let (exit, exited) = watch::channel(false);
        let rpc = Arc::new(Rpc {
            hub: Arc::new(Hub::default()), state: Mutex::new(RpcState::default()),
            stdin: tokio::sync::Mutex::new(child.stdin.take()), next_id: AtomicU64::new(0),
            history, state_refresh: Arc::new(Notify::new()), exited, pid: None, bridge: None,
        });
        (rpc, child, lines, exit)
    }

    fn frame(id: &str, interval: u64) -> Value {
        json!({"type":"extension_ui_request", "id":id, "method":"ask", "timeout":1, "questions":[
            {"id":"body", "question":"Body", "options":[], "form":{
                "required":true, "custom":false, "initial":[], "inactivity_timeout_ms":interval,
                "text":{"value":"  initial\n", "placeholder":"Body", "multiline":true}}},
            {"id":"choice", "question":"Choice", "options":[{"label":"A"},{"label":"B"}], "form":{
                "required":true, "custom":false, "initial":["A"], "text":null}},
            {"id":"multi", "question":"More", "multi":true, "options":[{"label":"A"},{"label":"B"}], "form":{
                "required":false, "custom":true, "custom_value":"  default other\n", "initial":["B"], "text":null}}
        ]})
    }

    fn draft(text: &str, choice: &[&str], custom: Option<&str>) -> Vec<AskAnswer> {
        vec![
            AskAnswer { id:"body".into(), selected_options:vec![], custom_input:Some(text.into()) },
            AskAnswer { id:"choice".into(), selected_options:choice.iter().map(|value| (*value).into()).collect(), custom_input:None },
            AskAnswer { id:"multi".into(), selected_options:vec!["B".into()], custom_input:custom.map(str::to_owned) },
        ]
    }

    fn expire(rpc: &Rpc, id: &str) -> Arc<Notify> {
        let mut state = rpc.state.lock();
        let timer = state.inputs.get_mut(id).unwrap().inactivity.as_mut().unwrap();
        timer.deadline = Deadline::now() - Duration::from_millis(1);
        timer.changed.notify_one();
        Arc::clone(&timer.changed)
    }

    async fn response(lines: &mut Lines<BufReader<ChildStdout>>) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await
            .expect("form response must arrive").unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn no_response(lines: &mut Lines<BufReader<ChildStdout>>, duration: Duration) {
        assert!(tokio::time::timeout(duration, lines.next_line()).await.is_err(), "a stale or premature response reached OMP");
    }

    async fn released(changed: &Arc<Notify>) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while Arc::strong_count(changed) != 1 { tokio::task::yield_now().await; }
        }).await.expect("removed form must drop its timer task");
    }

    fn timeout_draft(response: &Value) -> Vec<Value> {
        response["answers"].as_array().unwrap().iter().map(|answer| {
            assert_eq!(answer["selectedOptions"], json!([]), "private envelope avoids native single-select rejection");
            serde_json::from_str(answer["customInput"].as_str().unwrap()).unwrap()
        }).collect()
    }

    #[tokio::test]
    async fn inactivity_returns_defaults_or_latest_incomplete_literal_draft() {
        let (rpc, mut child, mut lines, _exit) = fixture().await;
        let mut events = rpc.hub.subscribe();
        handle_frame(&rpc, &frame("defaults", 60_000));
        assert!(matches!(events.next().await, Some(AgentEvent::InputRequested { timeout_ms:None, .. })));
        expire(&rpc, "defaults");
        let result = response(&mut lines).await;
        assert_eq!(result["id"], "defaults");
        assert_eq!(timeout_draft(&result), vec![
            json!({"noli_form_timeout":true, "selected_options":[], "custom_input":"  initial\n"}),
            json!({"noli_form_timeout":true, "selected_options":["A"], "custom_input":""}),
            json!({"noli_form_timeout":true, "selected_options":["B"], "custom_input":"  default other\n"}),
        ]);
        assert!(matches!(events.next().await, Some(AgentEvent::InputResolved { .. })));

        handle_frame(&rpc, &frame("partial", 60_000));
        assert!(matches!(events.next().await, Some(AgentEvent::InputRequested { .. })));
        let answers = draft(" \n\t ", &[], Some("  literal custom\n "));
        assert!(matches!(activity(&rpc, &NativeRequestId::new("partial"), answers), Ok(OperationResult::Done)));
        assert!(tokio::time::timeout(Duration::from_millis(20), events.next()).await.is_err(), "activity cannot resolve or publish an answer");
        expire(&rpc, "partial");
        let decoded = timeout_draft(&response(&mut lines).await);
        assert_eq!(decoded[0]["custom_input"], " \n\t ");
        assert_eq!(decoded[1]["selected_options"], json!([]));
        assert_eq!(decoded[2]["custom_input"], "  literal custom\n ");
        assert!(matches!(events.next().await, Some(AgentEvent::InputResolved { .. })));
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn inactivity_repeated_edits_extend_a_full_interval_past_opening_deadline() {
        let (rpc, mut child, mut lines, _exit) = fixture().await;
        handle_frame(&rpc, &frame("active", 1_000));
        let opening = rpc.state.lock().inputs["active"].inactivity.as_ref().unwrap().deadline;
        for text in ["first edit", "  newest\n draft  "] {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let edited = Deadline::now();
            activity(&rpc, &NativeRequestId::new("active"), draft(text, &["B"], None)).unwrap();
            assert!(rpc.state.lock().inputs["active"].inactivity.as_ref().unwrap().deadline >= edited + Duration::from_secs(1));
        }
        no_response(&mut lines, Duration::from_millis(300)).await;
        assert!(Deadline::now() >= opening, "editing must outlive the initial deadline");
        let decoded = timeout_draft(&response(&mut lines).await);
        assert_eq!(decoded[0]["custom_input"], "  newest\n draft  ");
        assert_eq!(decoded[1]["selected_options"], json!(["B"]));
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn inactivity_invalid_activity_never_extends_or_replaces_the_draft() {
        let (rpc, mut child, mut lines, _exit) = fixture().await;
        handle_frame(&rpc, &frame("validation", 60_000));
        let original = rpc.state.lock().inputs["validation"].inactivity.as_ref().unwrap().deadline;
        let mut wrong_order = draft("bad", &["A"], None);
        wrong_order.swap(0, 1);
        let mut disallowed = draft("bad", &["A"], None);
        disallowed[1].custom_input = Some("other".into());
        for answers in [vec![], wrong_order, disallowed, draft("bad", &["missing"], None),
            draft("bad", &["A","A"], None), draft("bad", &["A","B"], None)]
        {
            assert!(matches!(activity(&rpc, &NativeRequestId::new("validation"), answers), Err(AgentError::Input { .. })));
            assert_eq!(rpc.state.lock().inputs["validation"].inactivity.as_ref().unwrap().deadline, original);
        }
        let mut blank_custom = draft("", &["A"], None);
        blank_custom[1].custom_input = Some(" \n ".into());
        activity(&rpc, &NativeRequestId::new("validation"), blank_custom).unwrap();
        let changed = expire(&rpc, "validation");
        assert!(matches!(activity(&rpc, &NativeRequestId::new("validation"), draft("late", &["B"], None)), Err(AgentError::Conflict { .. })));
        let decoded = timeout_draft(&response(&mut lines).await);
        assert_eq!(decoded[0]["custom_input"], "");
        assert_eq!(decoded[1]["custom_input"], " \n ");
        released(&changed).await;
        assert!(matches!(activity(&rpc, &NativeRequestId::new("validation"), draft("withdrawn", &[], None)), Err(AgentError::Conflict { .. })));
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn inactivity_queued_timeout_loses_to_withdrawal_exit_or_replacement() {
        let (rpc, mut child, mut lines, _exit) = fixture().await;
        for action in ["withdrawal", "exit", "replacement"] {
            let held = rpc.stdin.lock().await;
            handle_frame(&rpc, &frame("race", 60_000));
            let changed = expire(&rpc, "race");
            tokio::task::yield_now().await;
            // The timer may be waiting for stdin; unrelated state stays usable.
            assert!(rpc.state.try_lock().is_some());
            match action {
                "withdrawal" => handle_frame(&rpc, &json!({"type":"extension_ui_request", "method":"cancel", "targetId":"race"})),
                "exit" => {
                    let mut state = rpc.state.lock();
                    state.closed = Some("test process exited".into());
                    state.inputs.clear();
                }
                _ => handle_frame(&rpc, &frame("race", 60_000)),
            }
            drop(held);
            released(&changed).await;
            no_response(&mut lines, Duration::from_millis(25)).await;
            if action == "replacement" {
                expire(&rpc, "race");
                assert_eq!(timeout_draft(&response(&mut lines).await)[0]["custom_input"], "  initial\n");
            }
            rpc.state.lock().closed = None;
        }
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn inactivity_user_answer_or_cancel_wins_a_queued_timeout_and_retry_is_fresh() {
        let (rpc, mut child, mut lines, _exit) = fixture().await;
        for cancelled in [false, true] {
            let held = rpc.stdin.lock().await;
            handle_frame(&rpc, &frame("answer-race", 60_000));
            let changed = expire(&rpc, "answer-race");
            tokio::task::yield_now().await;
            let answer_rpc = Arc::clone(&rpc);
            let answer = tokio::spawn(async move {
                let adapter = OmpAdapter::new(None, OmpConfig::default());
                adapter.answer(&answer_rpc, NativeRequestId::new("answer-race"), if cancelled {
                    InputAnswer::Cancelled
                } else { InputAnswer::Ask { answers:draft("submitted", &["B"], None) } }).await
            });
            tokio::time::timeout(Duration::from_secs(2), async {
                while !rpc.state.lock().answering.contains("answer-race") { tokio::task::yield_now().await; }
            }).await.unwrap();
            drop(held);
            assert!(matches!(answer.await.unwrap(), Ok(OperationResult::Done)));
            let result = response(&mut lines).await;
            if cancelled { assert_eq!(result["cancelled"], true); }
            else { assert_eq!(serde_json::from_str::<String>(result["answers"][0]["customInput"].as_str().unwrap()).unwrap(), "submitted"); }
            released(&changed).await;
            no_response(&mut lines, Duration::from_millis(25)).await;
        }
        let reopened = Deadline::now();
        let mut retry = frame("retry", 60_000);
        retry["questions"][0]["form"]["text"]["value"] = " corrected draft ".into();
        retry["questions"][0]["form"]["error"] = "Please correct this".into();
        handle_frame(&rpc, &retry);
        assert!(rpc.state.lock().inputs["retry"].inactivity.as_ref().unwrap().deadline >= reopened + Duration::from_secs(60));
        expire(&rpc, "retry");
        assert_eq!(timeout_draft(&response(&mut lines).await)[0]["custom_input"], " corrected draft ");
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn inactivity_withdrawal_suppresses_a_blocked_user_answer_frame() {
        let (rpc, mut child, mut lines, _exit) = fixture().await;
        let held = rpc.stdin.lock().await;
        handle_frame(&rpc, &frame("withdraw-answer", 60_000));
        let changed = Arc::clone(&rpc.state.lock().inputs["withdraw-answer"].inactivity.as_ref().unwrap().changed);
        let adapter = OmpAdapter::new(None, OmpConfig::default());
        let (result, ()) = tokio::join!(
            adapter.answer(&rpc, NativeRequestId::new("withdraw-answer"), InputAnswer::Ask { answers:draft("late", &["B"], None) }),
            async {
                tokio::task::yield_now().await;
                handle_frame(&rpc, &json!({"type":"extension_ui_request", "method":"cancel", "targetId":"withdraw-answer"}));
                drop(held);
            }
        );
        assert!(matches!(result, Err(AgentError::Conflict { .. })));
        released(&changed).await;
        no_response(&mut lines, Duration::from_millis(25)).await;
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn inactivity_is_absent_for_legacy_or_untimed_forms() {
        let (rpc, mut child, mut lines, _exit) = fixture().await;
        let mut untimed = frame("untimed", 60_000);
        untimed["questions"][0]["form"].as_object_mut().unwrap().remove("inactivity_timeout_ms");
        untimed["timeout"] = 5_000.into();
        handle_frame(&rpc, &untimed);
        assert!(rpc.state.lock().inputs["untimed"].inactivity.is_none());
        assert!(rpc.state.lock().inputs["untimed"].deadline.is_some());
        assert!(matches!(activity(&rpc, &NativeRequestId::new("untimed"), draft("bad", &["A"], None)), Err(AgentError::Input { .. })));
        handle_frame(&rpc, &json!({"type":"extension_ui_request", "id":"legacy", "method":"ask", "questions":[{"id":"q", "question":"Pick", "options":[{"label":"A"}]}]}));
        assert!(rpc.state.lock().inputs["legacy"].inactivity.is_none());
        no_response(&mut lines, Duration::from_millis(25)).await;
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }
}
