//! Explicit human consent, retained only in the owning live native session.
use std::time::{Duration, Instant};
use noli_core::{BindingId, ThreadId};
use noli_protocol::NativeSessionId;
use noli_ui_api::{ForgeCacheContext, ForgeCiDataSelection, ForgeReadContentClass, ForgeResourceKind, Scope};
use super::{Failure, Result, Runtime};

const GRANT_BYTES: u32 = 256 * 1024;
const GRANT_PAGES: u32 = 16;
/// A permission, and a denial, last this long.
const GRANT_LIFETIME: Duration = Duration::from_secs(300);
const MAX_GRANTS: usize = 32;

/// One exact content selection in one owning native session.
struct Scoped {
    session: NativeSessionId,
    owner: (BindingId, i64),
    context: ForgeCacheContext,
    selection: ForgeCiDataSelection,
    class: ForgeReadContentClass,
}
impl Scoped {
    fn owned(&self, session: &NativeSessionId, owner: &(BindingId, i64), context: &ForgeCacheContext) -> bool {
        self.session == *session && self.owner == *owner && self.context == *context
    }
    fn selects(&self, selection: &ForgeCiDataSelection, class: &ForgeReadContentClass) -> bool { self.selection == *selection && self.class == *class }
}
/// `automatic`: recorded because the thread's approval mode is Yolo, not by a
/// person's answer; it lasts only while the thread stays in Yolo.
struct Grant { id: String, scope: Scoped, deadline: Instant, bytes: u32, pages: u32, automatic: bool }
struct Denial { scope: Scoped, deadline: Instant }
#[derive(Default)]
pub(super) struct ReadGrants { entries: Vec<Grant>, pending: Vec<PendingConsent>, denials: Vec<Denial> }
struct PendingConsent { id: String, scope: Scoped }
fn denied() -> Failure { Failure::other(noli_ui_api::ErrorClass::Auth, "forge_content_consent_required", "This exact CI content needs current human permission in Noli. Answer its permission question in the message dock, then retry the native read. The model cannot grant itself access.") }
fn refused() -> Failure { Failure::other(noli_ui_api::ErrorClass::Auth, "forge_content_consent_denied", "A human denied this exact CI content read in Noli. Continue without it; do not ask again for this content.") }
fn full() -> Failure { Failure::conflict("forge_grants_busy", "Too many CI content permissions are active. Wait for one to expire before permitting another.") }
impl ReadGrants {
    fn prune(&mut self, session: &NativeSessionId, owner: &(BindingId, i64), context: &ForgeCacheContext) {
        let now = Instant::now();
        self.pending.retain(|prompt| prompt.scope.owned(session, owner, context));
        self.entries.retain(|grant| grant.scope.owned(session, owner, context) && grant.deadline > now && grant.bytes > 0 && grant.pages > 0);
        self.denials.retain(|denial| denial.scope.owned(session, owner, context) && denial.deadline > now);
    }
    pub(super) fn authorize(&mut self, session: &NativeSessionId, owner: &(BindingId, i64), context: &ForgeCacheContext,
        selection: &ForgeCiDataSelection, class: &ForgeReadContentClass) -> Result<String> {
        self.existing(session, owner, context, selection, class).map(|(id, _)| id).ok_or_else(denied)
    }
    /// The current grant for this exact content, and whether Yolo recorded it.
    fn existing(&mut self, session: &NativeSessionId, owner: &(BindingId, i64), context: &ForgeCacheContext,
        selection: &ForgeCiDataSelection, class: &ForgeReadContentClass) -> Option<(String, bool)> {
        self.prune(session, owner, context);
        self.entries.iter().find(|grant| grant.scope.selects(selection, class)).map(|grant| (grant.id.clone(), grant.automatic))
    }
    /// Yolo grants exact content without a dock question, with a person's
    /// grant's limits. A person's standing denial of the same content still wins.
    fn grant_automatically(&mut self, scope: Scoped) -> Result<String> {
        self.prune(&scope.session, &scope.owner, &scope.context);
        if let Some(grant) = self.entries.iter().find(|grant| grant.scope.selects(&scope.selection, &scope.class)) { return Ok(grant.id.clone()); }
        if self.denials.iter().any(|denial| denial.scope.selects(&scope.selection, &scope.class)) { return Err(refused()); }
        if !self.has_room(&scope) { return Err(full()); }
        let id = uuid::Uuid::new_v4().to_string();
        self.entries.push(Grant { id: id.clone(), scope, deadline: Instant::now() + GRANT_LIFETIME, bytes: GRANT_BYTES, pages: GRANT_PAGES, automatic: true });
        Ok(id)
    }
    /// After the thread leaves Yolo its automatic grants stop authorizing new
    /// reads; a person's grants are kept.
    fn revoke_automatic(&mut self, selection: &ForgeCiDataSelection, class: &ForgeReadContentClass) {
        self.entries.retain(|grant| !(grant.automatic && grant.scope.selects(selection, class)));
    }
    pub(super) fn consume(&mut self, id: &str, session: &NativeSessionId, owner: &(BindingId, i64),
        context: &ForgeCacheContext, bytes: usize) -> Result<()> {
        self.prune(session, owner, context);
        let grant = self.entries.iter_mut().find(|grant| grant.id == id).ok_or_else(denied)?;
        let bytes = u32::try_from(bytes).map_err(|_| denied())?;
        if bytes > grant.bytes || grant.pages == 0 { return Err(denied()); }
        grant.bytes -= bytes;
        grant.pages -= 1;
        Ok(())
    }
    /// Whether a model request may raise a new dock question for this content:
    /// not while one is pending, and not while a human's denial stands.
    fn may_ask(&mut self, session: &NativeSessionId, owner: &(BindingId, i64), context: &ForgeCacheContext,
        selection: &ForgeCiDataSelection, class: &ForgeReadContentClass) -> Result<()> {
        self.prune(session, owner, context);
        if self.denials.iter().any(|denial| denial.scope.selects(selection, class)) { return Err(refused()); }
        if self.pending.iter().any(|prompt| prompt.scope.selects(selection, class)) { return Err(denied()); }
        if self.pending.len() >= MAX_GRANTS { return Err(Failure::conflict("forge_grants_busy", "Answer an existing CI content question before requesting another.")); }
        Ok(())
    }
    /// Checked before a permission is recorded, so the dock never says
    /// Permitted for a grant that could not be kept.
    fn has_room(&mut self, scope: &Scoped) -> bool {
        self.prune(&scope.session, &scope.owner, &scope.context);
        self.entries.iter().filter(|grant| !grant.scope.selects(&scope.selection, &scope.class)).count() < MAX_GRANTS
    }
    fn answer(&mut self, pending: PendingConsent, confirmed: bool) -> Result<()> {
        let deadline = Instant::now() + GRANT_LIFETIME;
        if confirmed {
            if !self.has_room(&pending.scope) { return Err(full()); }
            self.entries.retain(|grant| !grant.scope.selects(&pending.scope.selection, &pending.scope.class));
            self.entries.push(Grant { id: uuid::Uuid::new_v4().to_string(), scope: pending.scope, deadline, bytes: GRANT_BYTES, pages: GRANT_PAGES, automatic: false });
        } else {
            self.denials.retain(|denial| !denial.scope.selects(&pending.scope.selection, &pending.scope.class));
            if self.denials.len() >= MAX_GRANTS { self.denials.remove(0); }
            self.denials.push(Denial { scope: pending.scope, deadline });
        }
        Ok(())
    }
}

fn validate_content_selection(context: &ForgeCacheContext, selection: &ForgeCiDataSelection, class: &ForgeReadContentClass) -> Result<()> {
    selection.run.validate_for(context).map_err(|message| Failure::input("forge_grant_selection", message))?;
    selection.job.validate_for(context).map_err(|message| Failure::input("forge_grant_selection", message))?;
    if selection.run.kind != ForgeResourceKind::Pipeline || selection.job.kind != ForgeResourceKind::Job
        || !matches!(selection.sha.len(), 40 | 64) || !selection.sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        || selection.attempt == Some(0)
        || matches!(class, ForgeReadContentClass::Report { artifact_id: Some(id) } if id.is_empty() || id.len() > 128 || !id.bytes().all(|byte| byte.is_ascii_digit())) {
        return Err(Failure::input("forge_grant_selection", "Choose an exact native job, revision and report."));
    }
    Ok(())
}

impl Runtime {
    fn authenticate_ci_content_controller(&self, caller: &crate::rpc::Caller) -> Result<()> {
        if !caller.scopes.contains(&Scope::Admin) || caller.session_id.is_empty() || caller.connection_lifetime().is_none() { return Err(denied()); }
        let controller = caller.forge_controller.as_ref().ok_or_else(denied)?;
        self.forge_logins.controller_current(controller).map_err(|_| denied())
    }
    pub(super) async fn native_ci_content_consent(self: &std::sync::Arc<Self>, thread: &str,
        session: &NativeSessionId, owner: &(BindingId, i64), context: &ForgeCacheContext,
        selection: &ForgeCiDataSelection, class: &ForgeReadContentClass) -> Result<String> {
        validate_content_selection(context, selection, class)?;
        let supervisor = self.supervisor(thread);
        let scope = || Scoped { session: session.clone(), owner: owner.clone(), context: context.clone(), selection: selection.clone(), class: class.clone() };
        // A person's grant answers at once; an automatic one only while the thread is still in Yolo.
        if let Some((grant, false)) = supervisor.state.lock().forge_read_grants.existing(session, owner, context, selection, class) { return Ok(grant); }
        // Yolo approves CI content reads as it approves writes. The mode is
        // resolved off the state lock (an inherited default reads native
        // settings); boxed, so that large future stays off the read's stack.
        if Box::pin(self.native_forge_write_policy(thread)).await.is_some() {
            return supervisor.state.lock().forge_read_grants.grant_automatically(scope());
        }
        let pending = {
            let mut state = supervisor.state.lock();
            let grants = &mut state.forge_read_grants;
            grants.revoke_automatic(selection, class);
            if let Ok(grant) = grants.authorize(session, owner, context, selection, class) { return Ok(grant); }
            grants.may_ask(session, owner, context, selection, class)?;
            let id = format!("forge-read:{}", uuid::Uuid::new_v4());
            grants.pending.push(PendingConsent { id: id.clone(), scope: scope() });
            id
        };
        let session = session.clone(); let expected = owner.clone(); let selection = selection.clone(); let class = class.clone();
        let id = pending.clone();
        let result = self.accept_blocking(thread, move |runtime, thread, sup, _running| {
            if runtime.attachment_owner(thread, sup, &session)? != expected { return Err(denied()); }
            runtime.core.decide(&ThreadId::new(thread), &[noli_core::DecidedEvent::ForgeReadConsentRequested {
                binding_id: expected.0, generation: expected.1, request_id: noli_protocol::NativeRequestId::new(id), selection, class,
            }])?;
            runtime.refresh_activity(thread, sup)?;
            Ok(())
        }).await;
        if result.is_err() { supervisor.state.lock().forge_read_grants.pending.retain(|p| p.id != pending); }
        result?;
        Err(denied())
    }

    /// Only the authenticated controller route handles these server-owned questions.
    pub(crate) async fn answer_forge_read_consent(self: &std::sync::Arc<Self>, thread: &str,
        caller: &crate::rpc::Caller, request_id: &str, answer: noli_ui_api::InputAnswer) -> Result<()> {
        self.authenticate_ci_content_controller(caller)?;
        let confirmed = match answer {
            noli_ui_api::InputAnswer::Confirmed { confirmed } => confirmed,
            noli_ui_api::InputAnswer::Cancel => false,
            _ => return Err(Failure::input("forge_read_consent_answer", "Confirm or deny this exact CI content permission.")),
        };
        let thread_id = ThreadId::new(thread); let request = noli_protocol::NativeRequestId::new(request_id);
        let core = self.core.clone(); let lookup_thread = thread_id.clone(); let lookup_request = request.clone();
        let live = tokio::task::spawn_blocking(move || core.live_input(&lookup_thread, &lookup_request)).await
            .map_err(|_| Failure::internal("forge_read_consent", "Consent lookup worker stopped."))??.ok_or_else(denied)?;
        let noli_ui_api::InputPrompt::ForgeReadConsent { selection, class } = serde_json::from_str(&live.prompt_json)
            .map_err(|_| denied())? else { return Err(denied()); };
        let supervisor = self.supervisor(thread);
        {
            let state = supervisor.state.lock();
            if state.binding.as_ref() != Some(&live.binding_id) || Some(state.generation) != live.generation
                || state.live.process != noli_ui_api::ProcessState::Live { return Err(denied()); }
        }
        // Consent changes no provider state. Validate the already captured account
        // lease locally; never run git, installation HTTP or refresh on this reply.
        let context = {
            let state = supervisor.state.lock();
            state.forge_read_grants.pending.iter().find(|pending| pending.id == request_id
                && pending.scope.owner.0 == live.binding_id && Some(pending.scope.owner.1) == live.generation
                && pending.scope.selects(&selection, &class)).map(|pending| pending.scope.context.clone())
                .ok_or_else(denied)?
        };
        if confirmed {
            let lease = self.forge_accounts().cache_lease_for_repository(&context.repository).await.map_err(Failure::forge)?;
            if lease.context() != &context { return Err(denied()); }
            lease.ensure_current().await.map_err(Failure::forge)?;
        }
        self.authenticate_ci_content_controller(caller)?;
        let id = request_id.to_owned();
        let controller = caller.clone();
        self.accept_blocking(thread, move |runtime, thread, sup, _running| {
            runtime.authenticate_ci_content_controller(&controller)?;
            {
                // Decide before recording the answer: a permission that could not
                // be kept must never read as Permitted in the dock.
                let mut state = sup.state.lock();
                if state.binding.as_ref() != Some(&live.binding_id) || Some(state.generation) != live.generation { return Err(denied()); }
                let grants = &mut state.forge_read_grants;
                let pending = grants.pending.iter().find(|pending| pending.id == id).ok_or_else(denied)?;
                if confirmed && !grants.has_room(&Scoped { session: pending.scope.session.clone(), owner: pending.scope.owner.clone(), context: context.clone(), selection: selection.clone(), class: class.clone() }) { return Err(full()); }
            }
            runtime.core.decide(&ThreadId::new(thread), &[noli_core::DecidedEvent::InputAnswered {
                binding_id: live.binding_id.clone(), request_id: request, answer: if confirmed { "Permitted native CI content read" } else { "Denied native CI content read" }.into(),
            }])?;
            {
                let mut state = sup.state.lock();
                if state.binding.as_ref() != Some(&live.binding_id) || Some(state.generation) != live.generation { return Err(denied()); }
                let grants = &mut state.forge_read_grants;
                let index = grants.pending.iter().position(|pending| pending.id == id).ok_or_else(denied)?;
                let mut pending = grants.pending.remove(index);
                pending.scope.context = context;
                grants.answer(pending, confirmed)?;
            }
            runtime.refresh_activity(thread, sup)?;
            Ok(())
        }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn context() -> ForgeCacheContext {
        serde_json::from_value(json!({"repository":{"origin":"https://forge.example:8443","id":{"provider":"gitlab","project_id":"42"}},
            "account":"selected","authorization_generation":1,"binding_generation":1,"origin_revision":1,"ca_policy":null})).unwrap()
    }
    fn selection() -> ForgeCiDataSelection {
        let handle = |kind: &str, id: &str| json!({"origin":"https://forge.example:8443","account":"selected","repository":{"provider":"gitlab","project_id":"42"},
            "kind":kind,"resource":{"type":"gitlab","id":id,"number":null},"web_url":format!("https://forge.example:8443/group/project/-/{kind}s/{id}")});
        serde_json::from_value(json!({"run":handle("pipeline","1"),"job":handle("job","2"),"sha":"a".repeat(40),"attempt":null})).unwrap()
    }
    fn scope(class: ForgeReadContentClass) -> Scoped {
        Scoped { session:NativeSessionId::new("session"),owner:(BindingId::new("binding"),1),context:context(),selection:selection(),class }
    }
    fn granted() -> ReadGrants {
        ReadGrants { entries: vec![Grant { id:"opaque-grant".into(),scope:scope(ForgeReadContentClass::Log),deadline:Instant::now()+GRANT_LIFETIME,bytes:GRANT_BYTES,pages:GRANT_PAGES,automatic:false }], ..ReadGrants::default() }
    }

    #[test]
    fn consent_defaults_off_and_never_crosses_native_context() {
        let session = NativeSessionId::new("session"); let owner = (BindingId::new("binding"),1);
        assert!(ReadGrants::default().authorize(&session,&owner,&context(),&selection(),&ForgeReadContentClass::Log).is_err());
        assert!(granted().authorize(&session,&owner,&context(),&selection(),&ForgeReadContentClass::Log).is_ok());
        assert!(granted().authorize(&NativeSessionId::new("forged"),&owner,&context(),&selection(),&ForgeReadContentClass::Log).is_err());
        assert!(granted().authorize(&session,&(BindingId::new("binding"),2),&context(),&selection(),&ForgeReadContentClass::Log).is_err());
        for field in ["account","authorization_generation","binding_generation","origin_revision","repository"] {
            let mut changed = serde_json::to_value(context()).unwrap();
            changed[field] = match field { "account" => json!("other"), "repository" => json!({"origin":"https://other.example","id":{"provider":"gitlab","project_id":"42"}}), _ => json!(2) };
            assert!(granted().authorize(&session,&owner,&serde_json::from_value(changed).unwrap(),&selection(),&ForgeReadContentClass::Log).is_err(),"{field}");
        }
    }

    #[test]
    fn exact_content_class_revision_and_page_budget_are_enforced() {
        let session = NativeSessionId::new("session"); let owner = (BindingId::new("binding"),1);
        assert!(granted().authorize(&session,&owner,&context(),&selection(),&ForgeReadContentClass::Report {artifact_id:None}).is_err());
        let mut other = selection(); other.sha = "b".repeat(40);
        assert!(granted().authorize(&session,&owner,&context(),&other,&ForgeReadContentClass::Log).is_err());
        let mut grants = granted();
        for _ in 0..GRANT_PAGES { grants.consume("opaque-grant",&session,&owner,&context(),1).unwrap(); }
        assert!(grants.consume("opaque-grant",&session,&owner,&context(),1).is_err());
        let mut grants = granted();
        assert!(grants.consume("opaque-grant",&session,&owner,&context(),GRANT_BYTES as usize+1).is_err());
        grants.consume("opaque-grant",&session,&owner,&context(),GRANT_BYTES as usize).unwrap();
        assert!(grants.consume("opaque-grant",&session,&owner,&context(),1).is_err());
    }

    #[test]
    fn revocation_reconsent_expiry_and_restart_do_not_revive_inflight_reads() {
        let session = NativeSessionId::new("session"); let owner = (BindingId::new("binding"),1);
        let mut grants = granted();
        let id = grants.authorize(&session,&owner,&context(),&selection(),&ForgeReadContentClass::Log).unwrap();
        grants.entries.clear();
        assert!(grants.consume(&id,&session,&owner,&context(),1).is_err());
        grants = granted(); grants.entries[0].id = "replacement".into();
        assert!(grants.consume(&id,&session,&owner,&context(),1).is_err());
        grants.entries[0].deadline = Instant::now();
        assert!(grants.consume("replacement",&session,&owner,&context(),1).is_err());
    }

    #[test]
    fn a_denial_is_remembered_for_the_grant_lifetime_and_only_for_its_content() {
        let session = NativeSessionId::new("session"); let owner = (BindingId::new("binding"),1);
        let report = ForgeReadContentClass::Report {artifact_id:None};
        let mut grants = ReadGrants::default();
        grants.may_ask(&session,&owner,&context(),&selection(),&report).unwrap();
        grants.answer(PendingConsent {id:"forge-read:1".into(),scope:scope(report.clone())},false).unwrap();
        let error = grants.may_ask(&session,&owner,&context(),&selection(),&report).unwrap_err();
        assert!(matches!(error,Failure::Other {code:"forge_content_consent_denied",..}),"a denied question is not raised again: {error:?}");
        assert!(grants.authorize(&session,&owner,&context(),&selection(),&report).is_err());
        grants.may_ask(&session,&owner,&context(),&selection(),&ForgeReadContentClass::Log).unwrap();
        assert!(grants.may_ask(&NativeSessionId::new("next-session"),&owner,&context(),&selection(),&report).is_ok(),"a new native session asks afresh");
        let mut grants = ReadGrants::default();
        grants.answer(PendingConsent {id:"forge-read:2".into(),scope:scope(report.clone())},false).unwrap();
        grants.denials[0].deadline = Instant::now();
        grants.may_ask(&session,&owner,&context(),&selection(),&report).unwrap();
    }

    #[test]
    fn yolo_grants_are_bounded_yield_to_denials_and_end_with_yolo() {
        let session = NativeSessionId::new("session"); let owner = (BindingId::new("binding"),1);
        let report = ForgeReadContentClass::Report {artifact_id:None};
        let mut grants = ReadGrants::default();
        let id = grants.grant_automatically(scope(report.clone())).unwrap();
        assert_eq!(grants.grant_automatically(scope(report.clone())).unwrap(), id, "repeated reads reuse one grant and its budget");
        assert_eq!(grants.existing(&session,&owner,&context(),&selection(),&report), Some((id.clone(), true)));
        assert!(grants.authorize(&session,&owner,&context(),&selection(),&ForgeReadContentClass::Log).is_err(), "only the exact content class");
        for _ in 0..GRANT_PAGES { grants.consume(&id,&session,&owner,&context(),1).unwrap(); }
        assert!(grants.consume(&id,&session,&owner,&context(),1).is_err(), "a person's page budget applies");
        // Leaving Yolo drops automatic grants and keeps a person's.
        let mut grants = granted();
        let automatic = grants.grant_automatically(scope(report.clone())).unwrap();
        grants.revoke_automatic(&selection(), &report);
        grants.revoke_automatic(&selection(), &ForgeReadContentClass::Log);
        assert!(grants.authorize(&session,&owner,&context(),&selection(),&report).is_err());
        assert!(grants.consume(&automatic,&session,&owner,&context(),1).is_err());
        assert_eq!(grants.existing(&session,&owner,&context(),&selection(),&ForgeReadContentClass::Log), Some(("opaque-grant".into(), false)));
        // A person's standing denial of the same content is not overridden.
        let mut grants = ReadGrants::default();
        grants.answer(PendingConsent {id:"forge-read:3".into(),scope:scope(report.clone())},false).unwrap();
        assert!(matches!(grants.grant_automatically(scope(report)), Err(Failure::Other {code:"forge_content_consent_denied",..})));
        assert!(grants.grant_automatically(scope(ForgeReadContentClass::Log)).is_ok());
    }

    #[test]
    fn a_permission_is_refused_before_it_is_recorded_when_no_grant_fits() {
        let mut grants = ReadGrants::default();
        for index in 0..MAX_GRANTS {
            let mut other = scope(ForgeReadContentClass::Log); other.selection.sha = format!("{index:040x}");
            grants.answer(PendingConsent {id:format!("forge-read:{index}"),scope:other},true).unwrap();
        }
        assert!(!grants.has_room(&scope(ForgeReadContentClass::Log)),"the dock must not say Permitted for a grant that cannot be kept");
        assert!(matches!(grants.answer(PendingConsent {id:"forge-read:full".into(),scope:scope(ForgeReadContentClass::Log)},true),Err(Failure::Other {code:"forge_grants_busy",..})));
        let mut replacement = scope(ForgeReadContentClass::Log); replacement.selection.sha = format!("{:040x}",0);
        assert!(grants.has_room(&replacement),"re-permitting the same content replaces its grant");
    }
}
