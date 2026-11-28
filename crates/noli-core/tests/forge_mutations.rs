#![allow(clippy::unwrap_used, clippy::expect_used)]
#[path="../examples/forge_mutations_smoke.rs"]
mod smoke;
use noli_core::{Core, OperationId};
use noli_ui_api::*;
use sha2::{Digest,Sha256};
#[test]
fn durable_consumer_restart_and_transition_contract() { smoke::qualify().unwrap(); }
#[test]
fn canonical_sets_and_payload_bytes_are_not_interchangeable() {
    let core=Core::open_in_memory().unwrap(); let mut identity=smoke::identity(&core);
    identity.payload=ForgeMutationPayload::SetLabels {labels:vec!["z".into(),"a".into(),"a".into()]};
    identity.payload_digest=format!("{:x}",Sha256::digest(serde_json::to_vec(&identity.payload).unwrap()));
    assert!(core.forge_mutation_prepare(&identity,1).is_err());
    identity.payload=ForgeMutationPayload::SetLabels {labels:vec!["a".into(),"z".into()]};
    identity.payload_digest=format!("{:x}",Sha256::digest(serde_json::to_vec(&identity.payload).unwrap()));
    identity.precondition=ForgeMutationPrecondition::Labels {values:vec![]};
    let prepared=core.forge_mutation_prepare(&identity,1).unwrap();
    let dispatched=smoke::approved_claim(&core, &prepared, 2).unwrap();
    let wrong=ForgeMutationEvidence::Labels {values:vec!["a".into()]};
    assert!(core.forge_mutation_transition(&dispatched,ForgeMutationState::Acknowledged,Some(&wrong),None,3).is_err());
}
#[test]
fn concurrent_senders_get_exactly_one_durable_claim() {
    let core=std::sync::Arc::new(Core::open_in_memory().unwrap());
    let prepared=core.forge_mutation_prepare(&smoke::identity(&core),1).unwrap();
    let joins:Vec<_>=(0..8).map(|_| {let core=core.clone();let prepared=prepared.clone();std::thread::spawn(move ||smoke::approved_claim(&core, &prepared, 2).is_ok())}).collect();
    assert_eq!(joins.into_iter().map(|join| usize::from(join.join().unwrap())).sum::<usize>(),1);
}
#[test]
fn reobserving_the_same_uncertain_outcome_writes_nothing() {
    let core=Core::open_in_memory().unwrap();
    let prepared=core.forge_mutation_prepare(&smoke::identity(&core),1).unwrap();
    let dispatched=smoke::approved_claim(&core, &prepared, 2).unwrap();
    let unknown=core.forge_mutation_transition(&dispatched,ForgeMutationState::Unknown,None,Some("Not visible"),3).unwrap();
    // Every status read and restart reconciles again; the same answer keeps revision and time.
    for at in 4..7 {
        assert_eq!(core.forge_mutation_transition(&unknown,ForgeMutationState::Unknown,None,Some("Not visible"),at).unwrap(),unknown);
    }
    assert_eq!(core.forge_mutation(&unknown.identity.operation_id).unwrap(),Some(unknown.clone()));
    let changed=core.forge_mutation_transition(&unknown,ForgeMutationState::Unknown,None,Some("Different detail"),8).unwrap();
    assert_eq!((changed.revision,changed.updated_ms),(unknown.revision+1,8));
    assert!(core.forge_mutation_transition(&unknown,ForgeMutationState::Unknown,None,Some("Not visible"),9).is_err(),"a stale record still conflicts");
}
#[test]
fn actor_target_and_session_cannot_be_rebound() {
    let core=Core::open_in_memory().unwrap();let identity=smoke::identity(&core);
    core.forge_mutation_prepare(&identity,1).unwrap();
    for variant in 0..5 {
        let mut different=identity.clone();different.operation_id=OperationId::generate().to_string();
        match variant {
            0 => different.owner = ForgeMutationOwner::Rpc { session_id: "different-session".into() },
            1 => different.subject = ForgeApprovalSubject::Thread { thread_id: "different-thread".into() },
            2 => different.actor.user_id.push('1'), 3 => different.context.origin_revision += 1,
            _ => different.target.resource = ForgeResourceId::Gitlab { id: "171".into(), number: Some("18".into()) },
        }
        assert!(core.forge_mutation_prepare(&different,2).is_err());
    }
}

#[test]
fn newest_first_pages_and_ascending_recovery_never_lose_records() {
    let core=Core::open_in_memory().unwrap();
    let mut identities=Vec::new();
    let source = smoke::identity(&core);
    for index in 0..70 {
        let mut identity=source.clone();identity.operation_id=OperationId::generate().to_string();identity.command_id=format!("page-{index}");
        let record=core.forge_mutation_prepare(&identity,index/2).unwrap();
        smoke::approved_claim(&core, &record, 100).unwrap();
        identities.push((record.created_ms,identity.operation_id));
    }
    identities.sort();
    let mut cursor=None;let mut browsed=Vec::new();
    loop {
        let page=core.forge_mutations_for_thread(source.subject.thread_id().unwrap(),None,cursor.as_ref()).unwrap();
        assert!(page.operations.len()<=32);assert!(serde_json::to_vec(&page).unwrap().len()<=1024*1024);
        browsed.extend(page.operations.into_iter().map(|r|(r.created_ms,r.identity.operation_id)));
        let Some(next)=page.next else{break;};cursor=Some(next);
    }
    assert_eq!(browsed,identities.iter().rev().cloned().collect::<Vec<_>>());
    let mut cursor=None;let mut recovered=Vec::new();
    loop {
        let page=core.forge_mutations_pending(cursor.as_ref()).unwrap();
        for record in page.operations {
            recovered.push((record.created_ms,record.identity.operation_id.clone()));
            core.forge_mutation_transition(&record,ForgeMutationState::Unknown,None,Some("still unknown"),101).unwrap();
        }
        let Some(next)=page.next else{break;};cursor=Some(next);
    }
    assert_eq!(recovered,identities);
}

#[test]
fn byte_bound_returns_complete_large_payloads_and_explicit_continuation() {
    let core=Core::open_in_memory().unwrap();let mut identities=Vec::new();
    let source = smoke::identity(&core);
    for index in 0..8 {
        let mut identity=source.clone();identity.operation_id=OperationId::generate().to_string();identity.command_id=format!("large-{index}");
        identity.payload=ForgeMutationPayload::Comment {body:"x".repeat(250*1024)};
        identity.payload_digest=format!("{:x}",Sha256::digest(serde_json::to_vec(&identity.payload).unwrap()));
        core.forge_mutation_prepare(&identity,index).unwrap();identities.push(identity);
    }
    let mut cursor=None;let mut count=0;
    loop {
        let page=core.forge_mutations_for_thread(source.subject.thread_id().unwrap(),Some(&identities[0].target),cursor.as_ref()).unwrap();
        assert!(!page.operations.is_empty());assert!(page.operations.len()<8);
        assert!(serde_json::to_vec(&page).unwrap().len()<=1024*1024);
        for record in page.operations {assert!(identities.contains(&record.identity));count+=1;}
        let Some(next)=page.next else{break;};cursor=Some(next);
    }
    assert_eq!(count,8);
    let mut absent=identities[0].target.clone();absent.resource=ForgeResourceId::Gitlab {id:"999".into(),number:Some("99".into())};
    assert!(core.forge_mutations_for_thread(source.subject.thread_id().unwrap(),Some(&absent),None).unwrap().operations.is_empty());
}

#[test]
fn zero_native_text_ids_cannot_acknowledge() {
    let core = Core::open_in_memory().unwrap();
    let identity = smoke::identity(&core);
    let prepared = core.forge_mutation_prepare(&identity, 1).unwrap();
    let dispatched = smoke::approved_claim(&core, &prepared, 2).unwrap();
    let evidence = ForgeMutationEvidence::Text {
        native_id: "0".into(),
        author_id: identity.actor.user_id.clone(),
        marker: format!(
            "<!-- noli-op:{}:{} -->",
            identity.operation_id, identity.payload_digest
        ),
        result: None,
    };
    assert!(
        core.forge_mutation_transition(
            &dispatched,
            ForgeMutationState::Acknowledged,
            Some(&evidence),
            None,
            3
        )
        .is_err()
    );
}

#[test]
fn unrepresentable_expected_revisions_do_not_mutate_the_record() {
    let core=Core::open_in_memory().unwrap();
    let prepared=core.forge_mutation_prepare(&smoke::identity(&core),1).unwrap();
    for revision in [i64::MAX as u64+1,u64::MAX] {
        let mut expected=prepared.clone();expected.revision=revision;
        assert!(matches!(core.forge_mutation_transition(&expected,ForgeMutationState::Dispatched,None,None,2),Err(noli_core::CoreError::InvalidInput(_))));
        assert_eq!(core.forge_mutation(&prepared.identity.operation_id).unwrap(),Some(prepared.clone()));
    }
    assert_eq!(smoke::approved_claim(&core,&prepared,2).unwrap().revision,1);
}

#[test]
fn sqlite_revision_limit_preserves_integer_storage_and_cas() {
    let directory=tempfile::tempdir().unwrap();let path=directory.path().join("state.db");
    let core=Core::open(&path).unwrap();
    let prepared=core.forge_mutation_prepare(&smoke::identity(&core),1).unwrap();
    let raw=rusqlite::Connection::open(&path).unwrap();
    raw.execute("UPDATE forge_mutations SET revision=?1 WHERE operation_id=?2",rusqlite::params![i64::MAX-1,prepared.identity.operation_id]).unwrap();
    let expected=core.forge_mutation(&prepared.identity.operation_id).unwrap().unwrap();
    assert_eq!(expected.revision,(i64::MAX-1) as u64);
    let dispatched=smoke::approved_claim(&core, &expected, 2).unwrap();
    assert_eq!(dispatched.revision,i64::MAX as u64);
    assert!(core.forge_mutation_transition(&expected,ForgeMutationState::Dispatched,None,None,3).is_err());
    assert!(matches!(core.forge_mutation_transition(&dispatched,ForgeMutationState::Unknown,None,Some("Lost response"),3),Err(noli_core::CoreError::InvalidInput(_))));
    let stored:(i64,String)=raw.query_row("SELECT revision,typeof(revision) FROM forge_mutations",[],|row|Ok((row.get(0)?,row.get(1)?))).unwrap();
    assert_eq!(stored,(i64::MAX,"integer".into()));
    drop(raw);drop(core);
    let core=Core::open(&path).unwrap();
    assert_eq!(core.forge_mutation(&prepared.identity.operation_id).unwrap(),Some(dispatched.clone()));
    assert_eq!(core.forge_mutations_pending(None).unwrap().operations,vec![dispatched]);
}

#[test]
fn corrupt_negative_revision_is_not_exposed_as_unsigned() {
    let directory=tempfile::tempdir().unwrap();let path=directory.path().join("state.db");
    let core=Core::open(&path).unwrap();
    let prepared=core.forge_mutation_prepare(&smoke::identity(&core),1).unwrap();
    let raw=rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch("PRAGMA ignore_check_constraints=ON; UPDATE forge_mutations SET revision=-1;").unwrap();
    assert!(matches!(core.forge_mutation(&prepared.identity.operation_id),Err(noli_core::CoreError::Storage(rusqlite::Error::FromSqlConversionFailure(2,rusqlite::types::Type::Integer,_)))));
    assert!(core.forge_mutations_for_thread(prepared.identity.subject.thread_id().unwrap(),None,None).is_err());
}

#[test]
fn metadata_and_board_lifecycle_receipts_bind_the_approved_values() {
    for metadata in [true, false] {
        let core = Core::open_in_memory().unwrap();
        let mut identity = smoke::identity(&core);
        identity.target.kind = ForgeResourceKind::Repository;
        let StableRepositoryId::Gitlab { project_id } = &identity.target.repository else { panic!("GitLab fixture") };
        identity.target.resource = ForgeResourceId::Gitlab { id: project_id.clone(), number: None };
        let (payload, precondition, evidence, wrong) = if metadata {
            let fields = ForgeLabelFields { name: "Ready".into(), color: "abcdef".into(), description: "Exact label".into(), priority: None };
            let snapshot = ForgeLabelSnapshot { scope: ForgeMetadataScope::Repository, id: "31".into(), fields: fields.clone(), archived: None };
            let mut changed = snapshot.clone(); changed.fields.description = "Other value".into();
            (ForgeMutationPayload::Metadata { mutation: ForgeMetadataMutation::CreateLabel { scope: ForgeMetadataScope::Repository, fields } },
                ForgeMutationPrecondition::Metadata,
                ForgeMutationEvidence::Metadata { evidence: ForgeMetadataEvidence::Label { snapshot } },
                ForgeMutationEvidence::Metadata { evidence: ForgeMetadataEvidence::Label { snapshot: changed } })
        } else {
            let settings = ForgeIssueBoardSettings { name: "Release board".into(), scope: ForgeGitlabBoardScope { labels: vec![], milestone_id: None, assignee_id: None, iteration_id: None, weight: None }, hide_backlog_list: false, hide_closed_list: false };
            let snapshot = ForgeIssueBoardSnapshot { id: "41".into(), settings: settings.clone() };
            let mut changed = snapshot.clone(); changed.settings.name = "Another board".into();
            (ForgeMutationPayload::Projects { operation: ForgeProjectMutation::BoardCreate { settings } },
                ForgeMutationPrecondition::Projects,
                ForgeMutationEvidence::Projects { evidence: ForgeProjectEvidence::Board { snapshot } },
                ForgeMutationEvidence::Projects { evidence: ForgeProjectEvidence::Board { snapshot: changed } })
        };
        identity.payload = payload;
        identity.precondition = precondition;
        identity.payload_digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&identity.payload).unwrap()));
        let prepared = core.forge_mutation_prepare(&identity, 1).unwrap();
        let dispatched = smoke::approved_claim(&core, &prepared, 2).unwrap();
        assert!(core.forge_mutation_transition(&dispatched, ForgeMutationState::Acknowledged, Some(&wrong), None, 3).is_err());
        let observed = core.forge_mutation_transition(&dispatched, ForgeMutationState::Acknowledged, Some(&evidence), None, 3).unwrap();
        assert_eq!(observed.evidence, Some(evidence));
        assert_eq!(core.forge_mutation(&identity.operation_id).unwrap(), Some(observed));
    }
}

#[test]
fn review_lifecycle_and_comment_writes_claim_once_and_require_exact_append_receipts() {
    for change in [
        ForgeReviewAction::Lifecycle { change: ForgeReviewLifecycleAction::SetState { closed: true } },
        ForgeReviewAction::Comment { change: ForgeReviewCommentAction::Create { body: "Exact comment".into(), position: None } },
        ForgeReviewAction::Comment { change: ForgeReviewCommentAction::CreateDraftReview { body: "Draft".into() } },
        ForgeReviewAction::Comment { change: ForgeReviewCommentAction::CreateDraftNote { review: None, body: "Draft".into(), position: None } },
    ] {
        let append = matches!(&change, ForgeReviewAction::Comment { change } if change.requires_native_id());
        let core = Core::open_in_memory().unwrap();
        let mut identity = smoke::identity(&core);
        identity.target.kind = ForgeResourceKind::Review;
        identity.payload = ForgeMutationPayload::Review { action: change };
        identity.payload_digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&identity.payload).unwrap()));
        identity.precondition = ForgeMutationPrecondition::Review { head_sha: "1".repeat(40), base_sha: "2".repeat(40), updated_at: "2026-10-17T00:00:00Z".into() };
        let prepared = core.forge_mutation_prepare(&identity, 1).unwrap();
        assert_eq!(core.forge_mutation_prepare(&identity, 2).unwrap(), prepared);
        let dispatched = smoke::approved_claim(&core, &prepared, 2).unwrap();
        assert!(smoke::approved_claim(&core, &prepared, 3).is_err());
        let receipt = ForgeReviewReceipt { head_sha: "1".repeat(40), native_id: None, actor_id: identity.actor.user_id.clone() };
        if append {
            let evidence = ForgeMutationEvidence::Review { receipt: receipt.clone() };
            assert!(core.forge_mutation_transition(&dispatched, ForgeMutationState::Acknowledged, Some(&evidence), None, 3).is_err());
        }
        for (actor_id, head_sha) in [("other".to_owned(), "1".repeat(40)), (identity.actor.user_id.clone(), "3".repeat(40))] {
            let evidence = ForgeMutationEvidence::Review { receipt: ForgeReviewReceipt { actor_id, head_sha, native_id: Some("301".into()) } };
            assert!(core.forge_mutation_transition(&dispatched, ForgeMutationState::Acknowledged, Some(&evidence), None, 3).is_err());
        }
        let evidence = ForgeMutationEvidence::Review { receipt: ForgeReviewReceipt { native_id: append.then(|| "301".into()), ..receipt } };
        assert_eq!(core.forge_mutation_transition(&dispatched, ForgeMutationState::Acknowledged, Some(&evidence), None, 3).unwrap().evidence, Some(evidence));
    }
}
