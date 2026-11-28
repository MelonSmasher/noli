#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The model's number and branch forms resolve owner-side to one exact proposal (#238).
#[path = "native_mutations.rs"]
mod native;
use noli_forge::{ForgeError, mutations, write_tools};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;

fn tool(target: Option<ForgeResourceHandle>, payload: ForgeWriteToolPayload, precondition: Option<ForgeMutationPrecondition>) -> ForgeWriteToolProposal {
    ForgeWriteToolProposal { target, payload, precondition }
}
fn by_number(number: &str, mutation: ForgeIssueMutation) -> ForgeWriteToolPayload { ForgeWriteToolPayload::Issue { mutation, number: Some(number.into()) } }
fn merge(number: &str) -> ForgeWriteToolPayload { ForgeWriteToolPayload::Merge { number: Some(number.into()), method: Some(ForgeMergeMethod::Squash), mode: None, action: None } }
fn review(source: &str, target: &str) -> ForgeWriteToolPayload {
    ForgeWriteToolPayload::CreateReview { title: "Shortcut review".into(), body: "Exact review".into(), source_branch: source.into(), target_branch: target.into(), draft: false, head_repository: None }
}
/// The journaled identity of a resolved proposal, as approval admission builds it.
fn identity(fixture: &native::Fixture, proposal: ForgeWriteProposal) -> native::Result<ForgeMutationIdentity> {
    let mut op = fixture.identity(0)?;
    op.target = proposal.target;
    op.payload = mutations::canonical_payload(proposal.payload)?;
    op.payload_digest = mutations::payload_digest(&op.payload)?;
    op.precondition = proposal.precondition;
    Ok(op)
}

#[tokio::test]
async fn number_and_branch_forms_resolve_to_exact_native_targets() -> native::Result<()> {
    for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
        let github = provider == ForgeKind::Github;
        let fixture = native::Fixture::start(provider).await?;
        let client = fixture.client()?;
        let cancel = CancellationToken::new();
        let context = fixture.identity(0)?.context;
        let repository = context.repository.id.clone();
        let native = |id: &str, number: Option<&str>, node: &str| if github {
            ForgeResourceId::Github { id: id.into(), node_id: Some(node.into()), number: number.map(Into::into) }
        } else { ForgeResourceId::Gitlab { id: id.into(), number: number.map(Into::into) } };
        let web = |path: &str| format!("{}/group/repo{}{path}", fixture.origin.web_base, if github { "/" } else { "/-/" });

        // Issue by number: the exact issue handle, with its precondition captured from the same read.
        let resolved = write_tools::resolve(&client, &context, tool(None, by_number("17", ForgeIssueMutation::State { closed: true }), None), &cancel).await?;
        assert_eq!(resolved.target.kind, ForgeResourceKind::Issue);
        assert_eq!(resolved.target.resource, native("170", Some("17"), "review-node"));
        assert_eq!(resolved.target.web_url, web("issues/17"));
        assert_eq!(resolved.precondition, ForgeMutationPrecondition::UpdatedAt { value: "2026-10-11T12:00:00Z".into() });
        mutations::dispatch(&client, mutations::prepare(&client, &identity(&fixture, resolved)?, &cancel).await?, &cancel).await?;
        assert!(fixture.state.lock().closed);
        fixture.state.lock().labels = vec!["keep".into()];
        let labels = write_tools::resolve(&client, &context, tool(None, by_number("17", ForgeIssueMutation::AddLabels { labels: vec!["ready".into()] }), None), &cancel).await?;
        assert_eq!(labels.precondition, ForgeMutationPrecondition::Labels { values: vec!["keep".into()] });

        // A captured precondition is enforced: an upstream change after resolution rejects the send.
        let edit = write_tools::resolve(&client, &context, tool(None, by_number("17", ForgeIssueMutation::Edit { title: Some("Shortcut title".into()), body: None }), None), &cancel).await?;
        let user = if github { "actor" } else { "19" };
        let assign = write_tools::resolve(&client, &context, tool(None, by_number("17", ForgeIssueMutation::Assignees { users: vec![user.into()] }), None), &cancel).await?;
        assert_eq!(assign.precondition, ForgeMutationPrecondition::Assignees { values: vec![] });
        let effects = fixture.state.lock().effects;
        fixture.state.lock().updated_at = Some("2026-10-11T13:00:00Z".into());
        fixture.state.lock().users = vec![user.into()];
        for stale in [edit, assign] {
            let result = mutations::prepare(&client, &identity(&fixture, stale)?, &cancel).await;
            assert!(matches!(result, Err(ForgeError::Conflict(_))), "{provider:?}: {:?}", result.err());
        }
        { let state = fixture.state.lock(); assert_eq!((state.effects, state.title.as_deref()), (effects, None)); }
        fixture.state.lock().updated_at = None;
        fixture.state.lock().users.clear();

        // Merge by number: Noli reads the current head and target branch.
        let resolved = write_tools::resolve(&client, &context, tool(None, merge("17"), Some(ForgeMutationPrecondition::Ci)), &cancel).await?;
        assert_eq!((resolved.target.kind, &resolved.target.resource), (ForgeResourceKind::Review, &native("170", Some("17"), "review-node")));
        assert_eq!(resolved.payload, ForgeMutationPayload::Merge { action: ForgeMergeAction {
            head_sha: native::SHA.into(), target_ref: "main".into(), method: ForgeMergeMethod::Squash, mode: ForgeMergeMode::Merge } });

        // Review creation from branches: the thread repository is the target and default head.
        let resolved = write_tools::resolve(&client, &context, tool(None, review("topic", "main"), None), &cancel).await?;
        assert_eq!((resolved.target.kind, &resolved.target.resource), (ForgeResourceKind::Repository, &native("71", None, "repo-node")));
        assert_eq!(resolved.target.web_url, format!("{}/group/repo", fixture.origin.web_base));
        assert_eq!(resolved.payload, ForgeMutationPayload::CreateReview { title: "Shortcut review".into(), body: "Exact review".into(),
            head_repository: repository.clone(), head_ref: "topic".into(), base_ref: "main".into(), draft: false });
        assert_eq!(resolved.precondition, ForgeMutationPrecondition::Create);
        mutations::dispatch(&client, mutations::prepare(&client, &identity(&fixture, resolved)?, &cancel).await?, &cancel).await?;
        assert_eq!(fixture.state.lock().reviews.len(), 1);

        // Unknown or ambiguous values are input errors and send nothing.
        let effects = fixture.state.lock().effects;
        let exact = fixture.identity(0)?.target;
        let mut invalid = vec![
            tool(None, by_number("99", ForgeIssueMutation::Comment { body: "Text".into() }), None),
            tool(None, by_number("0", ForgeIssueMutation::Comment { body: "Text".into() }), None),
            tool(Some(exact.clone()), by_number("17", ForgeIssueMutation::Comment { body: "Text".into() }), None),
            tool(None, by_number("17", ForgeIssueMutation::Create { title: "T".into(), body: "B".into() }), None),
            tool(None, merge("99"), None),
            tool(Some(exact.clone()), merge("17"), None),
            tool(None, ForgeWriteToolPayload::Merge { number: Some("17".into()), method: None, mode: None,
                action: Some(ForgeMergeAction { head_sha: native::SHA.into(), target_ref: "main".into(), method: ForgeMergeMethod::Merge, mode: ForgeMergeMode::Merge }) }, None),
            tool(None, ForgeWriteToolPayload::Merge { number: None, method: None, mode: None, action: None }, None),
            tool(None, review("missing", "main"), None),
            tool(None, review("topic", "missing"), None),
            tool(None, ForgeWriteToolPayload::Issue { mutation: ForgeIssueMutation::Comment { body: "Text".into() }, number: None }, None),
            tool(Some(exact), ForgeWriteToolPayload::Issue { mutation: ForgeIssueMutation::Comment { body: "Text".into() }, number: None }, None),
        ];
        // A GitHub pull request number is not an issue.
        if github { invalid.push(tool(None, by_number("21", ForgeIssueMutation::State { closed: true }), None)); }
        for proposal in invalid {
            let result = write_tools::resolve(&client, &context, proposal.clone(), &cancel).await;
            assert!(matches!(result, Err(ForgeError::Input(_))), "{provider:?}: {proposal:?} -> {result:?}");
        }
        assert_eq!(fixture.state.lock().effects, effects);

        // The exact form is unchanged.
        let exact = fixture.identity(0)?;
        let proposal = tool(Some(exact.target.clone()), ForgeWriteToolPayload::Issue { mutation: ForgeIssueMutation::Comment { body: "Text".into() }, number: None },
            Some(exact.precondition.clone()));
        let resolved = write_tools::resolve(&client, &context, proposal, &cancel).await?;
        assert_eq!((resolved.target, resolved.precondition), (exact.target, exact.precondition));
    }
    Ok(())
}

#[tokio::test]
async fn issue_comment_number_form_has_no_volatile_implicit_precondition()->native::Result<()> {
    for provider in [ForgeKind::Gitlab,ForgeKind::Github] {
        let fixture=native::Fixture::start(provider).await?;let client=fixture.client()?;let cancel=CancellationToken::new();
        let context=fixture.identity(0)?.context;
        let resolved=write_tools::resolve(&client,&context,tool(None,by_number("17",ForgeIssueMutation::Comment{body:"Native note".into()}),None),&cancel).await?;
        assert_eq!(resolved.precondition,ForgeMutationPrecondition::Metadata);
        fixture.state.lock().updated_at=Some("2026-10-11T13:00:00Z".into());
        mutations::dispatch(&client,mutations::prepare(&client,&identity(&fixture,resolved)?,&cancel).await?,&cancel).await?;
        assert_eq!(fixture.state.lock().comments.len(),1);
    }
    Ok(())
}
