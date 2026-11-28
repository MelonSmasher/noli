#![allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "native_mutations.rs"]
mod native;
use noli_forge::{ForgeError, issue_writes, mutations::{self, Reconciliation}, transport::ForgeRequester};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use std::sync::atomic::Ordering;

pub fn operation(fixture: &native::Fixture, mutation: ForgeIssueMutation) -> native::Result<ForgeMutationIdentity> {
    let create = matches!(mutation,ForgeIssueMutation::Create {..});
    let mut op = fixture.identity(if create {6} else {0})?;
    if !create {
        op.target.kind = ForgeResourceKind::Issue;
        op.target.web_url = format!("{}/group/repo/{}issues/17",fixture.origin.web_base,if fixture.origin.provider == ForgeKind::Gitlab {"-/"} else {""});
    }
    op.precondition = match &mutation {
        ForgeIssueMutation::Create {..} => ForgeMutationPrecondition::Create,
        ForgeIssueMutation::AddLabels {..} | ForgeIssueMutation::RemoveLabel {..} => ForgeMutationPrecondition::Labels {values:vec![]},
        ForgeIssueMutation::Assignees {..} => ForgeMutationPrecondition::Assignees {values:vec![]},
        _ => ForgeMutationPrecondition::UpdatedAt {value:"2026-10-11T12:00:00Z".into()},
    };
    op.payload = mutations::canonical_payload(ForgeMutationPayload::Issue {mutation})?;
    op.payload_digest = mutations::payload_digest(&op.payload)?;
    Ok(op)
}

#[tokio::test]
async fn timestamp_preconditions_compare_instants_for_both_providers() -> native::Result<()> {
    let equivalent = ["2026-10-17T11:25:30.590Z", "2026-10-17T11:25:30.590+00:00", "2026-10-17T07:25:30.590-04:00"];
    for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
        let fixture = native::Fixture::start(provider).await?;
        let client = fixture.client()?;
        let cancel = CancellationToken::new();
        for observed in equivalent {
            fixture.state.lock().updated_at = Some(observed.into());
            for expected in equivalent.into_iter().chain(["2026-10-17T11:25:30.590000001Z", "invalid"]) {
                let matches = equivalent.contains(&expected);
                let mut issue = operation(&fixture, ForgeIssueMutation::Edit { title: Some("Changed".into()), body: None })?;
                issue.precondition = ForgeMutationPrecondition::UpdatedAt { value: expected.into() };
                assert_eq!(mutations::prepare(&client, &issue, &cancel).await.is_ok(), matches, "{provider:?} issue: {observed} vs {expected}");
                for index in [0, 8] {
                    let mut generic = fixture.identity(index)?;
                    generic.precondition = issue.precondition.clone();
                    assert_eq!(mutations::prepare(&client, &generic, &cancel).await.is_ok(), matches, "{provider:?} generic {index}: {observed} vs {expected}");
                    if !matches {
                        assert!(matches!(mutations::prepare(&client, &generic, &cancel).await, Err(ForgeError::Conflict(_))));
                    }
                }
                let mut parent = issue.clone();
                parent.payload = ForgeMutationPayload::Decompose { batch: ForgeDecomposition { items: vec![ForgeDecompositionItem { item_id: "child".into(), title: "Child".into(), body: "Body".into() }] } };
                parent.payload_digest = mutations::payload_digest(&parent.payload)?;
                let inspected = noli_forge::decomposition::inspect(&client, &parent, &cancel).await;
                if matches { inspected?; }
                else { assert!(matches!(inspected, Err(ForgeError::Conflict(_)))); }
                if !matches {
                    assert!(matches!(mutations::prepare(&client, &issue, &cancel).await, Err(ForgeError::Conflict(_))));
                }
            }
        }
        assert_eq!(fixture.state.lock().effects, 0, "preparation never sends");
    }
    Ok(())
}

#[tokio::test]
async fn comment_timestamp_preconditions_and_draft_rebase_compare_instants() -> native::Result<()> {
    let equivalent = ["2026-10-17T11:25:30.590Z", "2026-10-17T11:25:30.590+00:00", "2026-10-17T07:25:30.590-04:00"];
    for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
        let fixture = native::Fixture::start(provider).await?;
        let client = fixture.client()?;
        let cancel = CancellationToken::new();
        let parent = operation(&fixture, ForgeIssueMutation::Comment { body: "Original".into() })?;
        mutations::dispatch(&client, mutations::prepare(&client, &parent, &cancel).await?, &cancel).await?;
        let base = issue_writes::observe(&client, &parent.context, &parent.target, &cancel).await?;
        for observed in equivalent {
            fixture.state.lock().comments[0]["updated_at"] = observed.into();
            let comments = issue_writes::comments(&client, &parent.context, &parent.target, &cancel).await?;
            let comment = &comments[0];
            for expected in equivalent.into_iter().chain(["2026-10-17T11:25:30.590000001Z", "invalid"]) {
                let mutation = ForgeIssueMutation::EditOwnComment { comment: comment.handle.clone(), body: "Edited".into(), expected_body: comment.body.clone(), expected_updated_at: expected.into() };
                let op = operation(&fixture, mutation.clone())?;
                let prepared = mutations::prepare(&client, &op, &cancel).await;
                if equivalent.contains(&expected) { prepared?; }
                else { assert!(matches!(prepared, Err(ForgeError::Conflict(_)))); }
                let draft = ForgeIssueDraft { id: "draft".into(), owner: ForgeReadOwner::Thread { thread_id: "fixture".into() }, context: parent.context.clone(), revision: 1, content: ForgeIssueDraftContent { target: parent.target.clone(), mutation, base: Some(base.clone()) }, created_ms: 1, updated_ms: 1 };
                let rebased = issue_writes::rebase(draft, Some(base.clone()), Some(comment))?;
                assert_eq!(rebased.conflicting_fields.is_empty(), equivalent.contains(&expected));
                assert_eq!(rebased.changed_upstream.is_empty(), equivalent.contains(&expected));
            }
        }
        assert_eq!(fixture.state.lock().effects, 1, "only the original comment was sent");
    }
    Ok(())
}

#[tokio::test]
async fn label_deltas_preserve_external_edits_after_prepare() -> native::Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture = native::Fixture::start(provider).await?;
        let client = fixture.client()?;
        let cancel = CancellationToken::new();
        fixture.state.lock().labels = vec!["keep".into()];
        let op = operation(&fixture,ForgeIssueMutation::AddLabels {labels:vec!["ready".into()]})?;
        let prepared = mutations::prepare(&client,&op,&cancel).await?;
        fixture.state.lock().labels.push("external".into());
        mutations::dispatch(&client,prepared,&cancel).await?;
        assert_eq!(fixture.state.lock().labels,vec!["keep","external","ready"]);
        let remove = operation(&fixture,ForgeIssueMutation::RemoveLabel {label:"ready".into()})?;
        let prepared = mutations::prepare(&client,&remove,&cancel).await?;
        fixture.state.lock().labels.push("concurrent".into());
        mutations::dispatch(&client,prepared,&cancel).await?;
        assert_eq!(fixture.state.lock().labels,vec!["keep","external","concurrent"]);
        assert!(matches!(mutations::reconcile(&client,&remove,&cancel).await?,Reconciliation::Acknowledged(_)));
        assert_eq!(fixture.state.lock().effects,2);
    }
    Ok(())
}

#[tokio::test]
async fn comments_reconcile_lost_receipts_without_duplicate_send() -> native::Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        for committed in [false,true] {
            let fixture = native::Fixture::start(provider).await?;
            let client = fixture.client()?;
            let op = operation(&fixture,ForgeIssueMutation::Comment {body:"Exact comment".into()})?;
            let cancel = CancellationToken::new();
            let prepared = mutations::prepare(&client,&op,&cancel).await?;
            if committed { fixture.drop_response.store(true,Ordering::SeqCst); } else { cancel.cancel(); }
            assert!(mutations::dispatch(&client,prepared,&cancel).await.is_err());
            for _ in 0..3 {
                let restarted = fixture.client()?;
                let outcome = mutations::reconcile(&restarted,&op,&CancellationToken::new()).await?;
                assert_eq!(matches!(outcome,Reconciliation::Acknowledged(_)),committed);
                assert_eq!(fixture.state.lock().effects,usize::from(committed));
                assert_eq!(fixture.state.lock().comments.len(),usize::from(committed));
            }
            if committed {
                let duplicate = fixture.state.lock().comments[0].clone();
                fixture.state.lock().comments.push(duplicate);
                assert!(matches!(mutations::reconcile(&client,&op,&CancellationToken::new()).await?,Reconciliation::Unknown(_)));
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn all_issue_fields_and_own_comment_use_native_semantics() -> native::Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture = native::Fixture::start(provider).await?;
        let client = fixture.client()?;
        let cancel = CancellationToken::new();
        let cases = [ForgeIssueMutation::Create {title:"Created".into(),body:"Issue body".into()},ForgeIssueMutation::Edit {title:Some("Edited".into()),body:Some("Updated description".into())},ForgeIssueMutation::Milestone {milestone:Some("8".into()),number:None,title:None},ForgeIssueMutation::Assignees {users:vec![if provider == ForgeKind::Github {"actor"} else {"19"}.into()]},ForgeIssueMutation::State {closed:true},ForgeIssueMutation::State {closed:false},ForgeIssueMutation::Comment {body:"Own comment".into()}];
        for mutation in cases {
            let op = operation(&fixture,mutation)?;
            let prepared = mutations::prepare(&client,&op,&cancel).await?;
            mutations::dispatch(&client,prepared,&cancel).await?;
            let outcome = mutations::reconcile(&client,&op,&cancel).await?;
            assert!(matches!(outcome,Reconciliation::Acknowledged(_)),"{provider:?}: {outcome:?}");
        }
        let parent = operation(&fixture,ForgeIssueMutation::Comment {body:"Unused".into()})?;
        let comments = issue_writes::comments(&client,&parent.context,&parent.target,&cancel).await?;
        let comment = &comments[0];
        let edit = operation(&fixture,ForgeIssueMutation::EditOwnComment {comment:comment.handle.clone(),body:"Edited own comment".into(),expected_body:comment.body.clone(),expected_updated_at:comment.updated_at.clone()})?;
        let prepared = mutations::prepare(&client,&edit,&cancel).await?;
        mutations::dispatch(&client,prepared,&cancel).await?;
        assert!(matches!(mutations::reconcile(&client,&edit,&cancel).await?,Reconciliation::Acknowledged(_)));
        assert!(matches!(mutations::prepare(&client,&edit,&cancel).await,Err(ForgeError::Conflict(_))),"stale comment must not overwrite a newer edit");
    }
    Ok(())
}

#[tokio::test]
async fn milestone_number_or_title_resolves_to_the_native_id() -> native::Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture = native::Fixture::start(provider).await?;
        let client = fixture.client()?;
        let cancel = CancellationToken::new();
        let context = operation(&fixture,ForgeIssueMutation::State {closed:true})?.context;
        let by = |number: Option<&str>, title: Option<&str>| ForgeIssueMutation::Milestone {milestone:None,number:number.map(Into::into),title:title.map(Into::into)};
        let native = |id: &str| ForgeIssueMutation::Milestone {milestone:Some(id.into()),number:None,title:None};
        // Fixture milestones: GitHub #2 "Tasks" (ID 8); GitLab project %2 "Tasks" (ID 8) and group %3 "Group plan" (ID 9).
        let mut cases = vec![(by(Some("2"),None),"8"),(by(None,Some("Tasks")),"8")];
        if provider == ForgeKind::Gitlab { cases.extend([(by(Some("3"),None),"9"),(by(None,Some("Group plan")),"9")]); }
        for (visible,id) in cases {
            let resolved = issue_writes::resolve_milestone(&client,&context,visible.clone(),&cancel).await?;
            assert_eq!(resolved,native(id),"{provider:?}: {visible:?}");
            // Only the resolved native ID is journaled, sent and reconciled.
            assert!(matches!(mutations::prepare(&client,&operation(&fixture,visible)?,&cancel).await,Err(ForgeError::Input(_))));
            let op = operation(&fixture,resolved)?;
            mutations::dispatch(&client,mutations::prepare(&client,&op,&cancel).await?,&cancel).await?;
            assert_eq!(fixture.state.lock().milestone,Some(id.parse()?));
            assert!(matches!(mutations::reconcile(&client,&op,&cancel).await?,Reconciliation::Acknowledged(_)));
        }
        let effects = fixture.state.lock().effects;
        for unknown in [by(Some("11"),None),by(None,Some("Post-build follow-up")),by(Some("2"),Some("Tasks"))] {
            assert!(matches!(issue_writes::resolve_milestone(&client,&context,unknown,&cancel).await,Err(ForgeError::Input(_))));
        }
        // An unknown native ID is an input error before any send, not a silent provider no-op.
        assert!(matches!(mutations::prepare(&client,&operation(&fixture,native("11"))?,&cancel).await,Err(ForgeError::Input(_))));
        assert_eq!(fixture.state.lock().effects,effects);
        // Clearing needs no lookup.
        assert_eq!(issue_writes::resolve_milestone(&client,&context,by(None,None),&cancel).await?,by(None,None));
    }
    Ok(())
}

#[tokio::test]
async fn landed_edit_reconciles_after_provider_whitespace_normalization() -> native::Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture = native::Fixture::start(provider).await?;
        let client = fixture.client()?;
        let cancel = CancellationToken::new();
        let op = operation(&fixture,ForgeIssueMutation::Edit {title:None,body:Some("Updated description\n".into())})?;
        mutations::dispatch(&client,mutations::prepare(&client,&op,&cancel).await?,&cancel).await?;
        assert_eq!(fixture.state.lock().body.as_deref(),Some(if provider == ForgeKind::Github {"Updated description\n"} else {"Updated description"}));
        assert!(matches!(mutations::reconcile(&client,&op,&cancel).await?,Reconciliation::Acknowledged(_)),"{provider:?}");
        fixture.state.lock().body = Some("Changed elsewhere".into());
        assert!(matches!(mutations::reconcile(&client,&op,&cancel).await?,Reconciliation::Unknown(_)),"{provider:?}");
        // Leading description whitespace is significant: an indented code block is not a paragraph.
        let indented = operation(&fixture,ForgeIssueMutation::Edit {title:None,body:Some("    code\n".into())})?;
        fixture.state.lock().body = Some("code".into());
        assert!(matches!(mutations::reconcile(&client,&indented,&cancel).await?,Reconciliation::Unknown(_)),"{provider:?}: lost indentation must not acknowledge");
        mutations::dispatch(&client,mutations::prepare(&client,&indented,&cancel).await?,&cancel).await?;
        assert!(matches!(mutations::reconcile(&client,&indented,&cancel).await?,Reconciliation::Acknowledged(_)),"{provider:?}");
        // A whitespace-only edit that was never sent is not visible upstream.
        fixture.state.lock().body = Some("Before".into());
        let unsent = operation(&fixture,ForgeIssueMutation::Edit {title:None,body:Some("  Before".into())})?;
        assert!(matches!(mutations::reconcile(&client,&unsent,&cancel).await?,Reconciliation::Unknown(_)),"{provider:?}: an unsent indentation edit must not acknowledge");
        // Ruby strip/rstrip keep NBSP, so an unsent NBSP-only title or description edit is not visible upstream.
        assert_eq!(fixture.state.lock().title,None,"fixture title reads as \"Before\"");
        for (title,body) in [(Some("Before\u{00A0}"),None),(None,Some("Before\u{00A0}"))] {
            let unsent = operation(&fixture,ForgeIssueMutation::Edit {title:title.map(Into::into),body:body.map(Into::into)})?;
            assert!(matches!(mutations::reconcile(&client,&unsent,&cancel).await?,Reconciliation::Unknown(_)),"{provider:?}: an unsent NBSP edit must not acknowledge ({title:?}, {body:?})");
        }
    }
    Ok(())
}

#[tokio::test]
async fn denied_foreign_and_changed_intents_never_bypass_authority() -> native::Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture = native::Fixture::start(provider).await?;
        let client = fixture.client()?;
        let cancel = CancellationToken::new();
        let op = operation(&fixture,ForgeIssueMutation::Comment {body:"Permission test".into()})?;
        let prepared = mutations::prepare(&client,&op,&cancel).await?;
        fixture.state.lock().deny_writes = true;
        assert!(matches!(mutations::dispatch(&client,prepared,&cancel).await,Err(ForgeError::PermissionDenied(_))));
        assert_eq!(fixture.state.lock().effects,0);
        fixture.state.lock().deny_writes = false;
        for changed in 0..4 {
            let mut foreign = op.clone();
            match changed { 0 => foreign.target.account.0.push('x'), 1 => foreign.target.origin.0.push('x'), 2 => foreign.context.authorization_generation+=1, _ => foreign.payload_digest.push('0') }
            assert!(mutations::prepare(&client,&foreign,&cancel).await.is_err());
        }
        let prepared = mutations::prepare(&client,&op,&cancel).await?;
        mutations::dispatch(&client,prepared,&cancel).await?;
        let comment = issue_writes::comments(&client,&op.context,&op.target,&cancel).await?.remove(0);
        fixture.state.lock().comments[0][if provider == ForgeKind::Github {"user"} else {"author"}]["id"] = serde_json::json!(20);
        let edit = operation(&fixture,ForgeIssueMutation::EditOwnComment {comment:comment.handle,body:"Not mine".into(),expected_body:comment.body,expected_updated_at:comment.updated_at})?;
        assert!(matches!(mutations::prepare(&client,&edit,&cancel).await,Err(ForgeError::PermissionDenied(_))));
        assert_eq!(fixture.state.lock().effects,1);
    }
    Ok(())
}

#[test]
fn close_is_never_draftable_or_low_impact() {
    for closed in [false,true] {
        let mutation = ForgeIssueMutation::State {closed};
        assert!(!mutation.draftable());
        assert!(!mutation.low_impact());
        assert_eq!(ForgeWriteClass::of(&ForgeMutationPayload::Issue {mutation}).tier(),ForgeApprovalTier::Operation);
    }
}

#[tokio::test]
async fn hierarchy_capability_revoked_after_preview_refuses_before_mutation() -> native::Result<()> {
    for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
        for unknown in [false, true] {
            let fixture = native::Fixture::start(provider).await?;
            let client = fixture.client()?;
            let cancel = CancellationToken::new();
            let parent = operation(&fixture, ForgeIssueMutation::Comment { body: "Unused".into() })?;
            let child = noli_forge::resources::resource_handle(&fixture.origin, &parent.context.account,
                &parent.context.repository.id, ForgeResourceKind::Issue,
                if provider == ForgeKind::Github {
                    ForgeResourceId::Github { id: "180".into(), node_id: Some("child-node".into()), number: Some("18".into()) }
                } else { ForgeResourceId::Gitlab { id: "180".into(), number: Some("18".into()) } },
                format!("{}/group/repo/{}issues/18", fixture.origin.web_base, if provider == ForgeKind::Gitlab { "-/" } else { "" }))?;
            let op = operation(&fixture, ForgeIssueMutation::AddSubIssue { child })?;
            let _preview = mutations::prepare(&client, &op, &cancel).await?;
            {
                let mut state = fixture.state.lock();
                state.deny_hierarchy = !unknown;
                state.unknown_hierarchy = unknown;
            }
            let read = ForgeIssueRead::Relations { handle: op.target.clone(), kind: ForgeIssueRelationKind::Children, page: 1 };
            let ForgeIssueData::Relations(hierarchy) = noli_forge::forge_issues::read(&client, &op.context, &read, &cancel).await? else { panic!("Expected native hierarchy"); };
            assert_eq!(hierarchy.support, ForgeFeatureSupport::Supported);
            assert_eq!(hierarchy.permission, ForgeAccountPermission::Allowed);
            assert_eq!(matches!(hierarchy.write_permission, ForgeAccountPermission::Unknown { .. }), unknown);
            assert!(matches!(mutations::prepare(&client, &op, &cancel).await, Err(ForgeError::PermissionDenied(_))));
            assert_eq!(fixture.state.lock().write_requests, 0, "Revoked capability must refuse before provider mutation");
            assert_eq!(fixture.state.lock().effects, 0);
            {
                let mut state = fixture.state.lock();
                state.deny_hierarchy = false;
                state.unknown_hierarchy = false;
            }
            let fresh = mutations::prepare(&client, &op, &cancel).await?;
            mutations::dispatch(&client, fresh, &cancel).await?;
            assert_eq!(fixture.state.lock().write_requests, 1);
            assert_eq!(fixture.state.lock().effects, 1);
            assert_eq!(fixture.state.lock().children[0]["id"], serde_json::json!(180));
            assert!(matches!(mutations::reconcile(&client, &op, &cancel).await?, Reconciliation::Acknowledged(_)));
        }
    }
    println!("HIERARCHY_CAPABILITY_REVOKED_BEFORE_SEND_OK");
    Ok(())
}

#[tokio::test]
async fn issue_lifecycle_mutations_reconcile_exact_native_state() -> native::Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture = native::Fixture::start(provider).await?;
        let client = fixture.client()?;
        let cancel = CancellationToken::new();
        for mutation in [
            ForgeIssueMutation::Lock {locked:true,reason:if provider==ForgeKind::Github {Some(ForgeIssueLockReason::Resolved)} else {None},expected_locked:false},
            ForgeIssueMutation::Lock {locked:false,reason:None,expected_locked:true},
            ForgeIssueMutation::Subscription {subscribed:true,expected_subscribed:false},
            ForgeIssueMutation::Subscription {subscribed:false,expected_subscribed:true},
        ] {
            let op=operation(&fixture,mutation)?;
            assert!(matches!(mutations::reconcile(&client,&op,&cancel).await?,Reconciliation::Unknown(_)));
            mutations::dispatch(&client,mutations::prepare(&client,&op,&cancel).await?,&cancel).await?;
            assert!(matches!(mutations::reconcile(&client,&op,&cancel).await?,Reconciliation::Acknowledged(_)));
        }
        if provider==ForgeKind::Github {
            for reason in [ForgeIssueCloseReason::Completed,ForgeIssueCloseReason::NotPlanned,ForgeIssueCloseReason::Duplicate] {
                let op=operation(&fixture,ForgeIssueMutation::Close {reason})?;
                mutations::dispatch(&client,mutations::prepare(&client,&op,&cancel).await?,&cancel).await?;
                assert!(matches!(mutations::reconcile(&client,&op,&cancel).await?,Reconciliation::Acknowledged(_)));
            }
        } else {
            for mutation in [ForgeIssueMutation::Close {reason:ForgeIssueCloseReason::Completed},ForgeIssueMutation::Lock {locked:true,reason:Some(ForgeIssueLockReason::Spam),expected_locked:false}] {
                assert!(matches!(mutations::prepare(&client,&operation(&fixture,mutation)?,&cancel).await,Err(ForgeError::Unsupported(_))));
            }
        }
        let op=operation(&fixture,ForgeIssueMutation::Comment {body:"Own comment".into()})?;
        mutations::dispatch(&client,mutations::prepare(&client,&op,&cancel).await?,&cancel).await?;
        let comment=issue_writes::comments(&client,&op.context,&op.target,&cancel).await?.remove(0);
        let delete=operation(&fixture,ForgeIssueMutation::DeleteOwnComment {comment:comment.handle,expected_body:comment.body,expected_updated_at:comment.updated_at})?;
        assert_eq!(ForgeWriteClass::of(&delete.payload).tier(),ForgeApprovalTier::Destructive);
        assert!(matches!(mutations::reconcile(&client,&delete,&cancel).await?,Reconciliation::Unknown(_)));
        mutations::dispatch(&client,mutations::prepare(&client,&delete,&cancel).await?,&cancel).await?;
        assert!(matches!(mutations::reconcile(&client,&delete,&cancel).await?,Reconciliation::Acknowledged(_)));
        fixture.state.lock().offline=true;
        assert!(mutations::reconcile(&client,&delete,&cancel).await.is_err(),"failed collection is not proof of absence");
    }
    Ok(())
}

#[tokio::test]
async fn lifecycle_conflicts_and_denied_writes_have_no_effects() -> native::Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture=native::Fixture::start(provider).await?;
        let client=fixture.client()?;
        let cancel=CancellationToken::new();
        for mutation in [ForgeIssueMutation::Lock {locked:true,reason:None,expected_locked:true},ForgeIssueMutation::Subscription {subscribed:true,expected_subscribed:true}] {
            assert!(matches!(mutations::prepare(&client,&operation(&fixture,mutation)?,&cancel).await,Err(ForgeError::Conflict(_))));
        }
        let op=operation(&fixture,ForgeIssueMutation::Lock {locked:true,reason:None,expected_locked:false})?;
        let prepared=mutations::prepare(&client,&op,&cancel).await?;
        fixture.state.lock().deny_writes=true;
        assert!(matches!(mutations::dispatch(&client,prepared,&cancel).await,Err(ForgeError::PermissionDenied(_))));
        assert_eq!(fixture.state.lock().effects,0);
        fixture.state.lock().deny_writes=false;
        let op=operation(&fixture,ForgeIssueMutation::Comment {body:"Ownership".into()})?;
        mutations::dispatch(&client,mutations::prepare(&client,&op,&cancel).await?,&cancel).await?;
        let comment=issue_writes::comments(&client,&op.context,&op.target,&cancel).await?.remove(0);
        let delete=operation(&fixture,ForgeIssueMutation::DeleteOwnComment {comment:comment.handle,expected_body:comment.body,expected_updated_at:comment.updated_at})?;
        fixture.state.lock().comments[0]["body"]=serde_json::json!("Changed");
        assert!(matches!(mutations::prepare(&client,&delete,&cancel).await,Err(ForgeError::Conflict(_))));
        fixture.state.lock().comments[0][if provider==ForgeKind::Github {"user"} else {"author"}]["id"]=serde_json::json!(20);
        assert!(matches!(mutations::prepare(&client,&delete,&cancel).await,Err(ForgeError::PermissionDenied(_))));
        assert_eq!(fixture.state.lock().effects,1);
    }
    Ok(())
}

#[tokio::test]
async fn lifecycle_reads_use_selected_actor_and_reject_foreign_issue_handles() -> native::Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture=native::Fixture::start(provider).await?;
        let client=fixture.client()?;
        let cancel=CancellationToken::new();
        let op=operation(&fixture,ForgeIssueMutation::Subscription {subscribed:true,expected_subscribed:false})?;
        let read=ForgeIssueRead::Lifecycle {handle:op.target.clone()};
        let data=noli_forge::forge_issues::read(&client,&op.context,&read,&cancel).await?;
        let ForgeIssueData::Lifecycle(observed)=&data else {panic!("Lifecycle read returned another resource");};
        assert!(!observed.locked);
        assert!(!observed.subscribed);
        assert!(observed.handle.same_resource(&op.target));
        noli_forge::forge_issues::validate_data(&op.context,&read,&data)?;
        let mut foreign=op.target.clone();foreign.account.0.push('x');
        assert!(noli_forge::forge_issues::read(&client,&op.context,&ForgeIssueRead::Lifecycle {handle:foreign},&cancel).await.is_err());
        assert_eq!(fixture.state.lock().effects,0);
    }
    Ok(())
}

#[tokio::test]
async fn issue_comments_bind_only_explicit_revision_preconditions()->native::Result<()> {
    for provider in [ForgeKind::Gitlab,ForgeKind::Github] {
        let fixture=native::Fixture::start(provider).await?;let client=fixture.client()?;let cancel=CancellationToken::new();
        for precondition in [ForgeMutationPrecondition::Metadata,ForgeMutationPrecondition::Create] {
            let mut op=operation(&fixture,ForgeIssueMutation::Comment{body:"Unchanged issue feedback".into()})?;
            op.precondition=precondition;
            mutations::prepare(&client,&op,&cancel).await?;
        }
        let op=operation(&fixture,ForgeIssueMutation::Comment{body:"Explicit revision feedback".into()})?;
        mutations::prepare(&client,&op,&cancel).await?;
        fixture.state.lock().updated_at=Some("2026-10-11T12:01:00Z".into());
        assert!(matches!(mutations::prepare(&client,&op,&cancel).await,Err(ForgeError::Conflict(_))));
    }
    Ok(())
}
