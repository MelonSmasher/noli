use noli_core::Core;
use noli_ui_api::*;

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
fn content() -> (ForgeReadOwner, ForgeCacheContext, ForgeIssueDraftContent) {
    let origin = ForgeOriginId("https://gitlab.example.test".into());
    let account = ForgeAccountId("019a12a0-0000-7000-8000-000000000175".into());
    let repository = ForgeRepositoryRef {origin:origin.clone(),id:StableRepositoryId::Gitlab {project_id:"71".into()}};
    let owner = ForgeReadOwner::Repository {repository:repository.clone(),account:account.clone()};
    let context = ForgeCacheContext {repository,account:account.clone(),authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:None};
    let target = ForgeResourceHandle {origin,account,repository:context.repository.id.clone(),kind:ForgeResourceKind::Issue,resource:ForgeResourceId::Gitlab {id:"170".into(),number:Some("17".into())},web_url:"https://gitlab.example.test/group/repo/-/issues/17".into()};
    let base = ForgeIssueWriteSnapshot {title:"Before".into(),body:"Existing text".into(),labels:vec!["keep".into()],assignees:vec![],milestone:None,updated_at:"2026-10-11T12:00:00Z".into(),closed:false};
    (owner,context,ForgeIssueDraftContent {target,mutation:ForgeIssueMutation::Comment {body:"Offline text".into()},base:Some(base)})
}
#[test]
fn explicit_draft_survives_restart_and_never_enters_send_journal() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let database = directory.path().join("drafts.db");
    let (owner,context,content) = content();
    let id = "019a12a0-0000-7000-8000-000000000001";
    {
        let core = Core::open(&database)?;
        let saved = core.save_forge_issue_draft(&owner,&context,id,None,content.clone(),1)?;
        assert_eq!(saved.revision,0);
        assert!(core.forge_mutations_pending(None)?.operations.is_empty());
    }
    let core = Core::open(&database)?;
    let saved = core.forge_issue_draft(&owner,&context,id)?.ok_or("Draft lost across restart")?;
    assert_eq!(saved.content,content);
    let mut edited = saved.content;
    edited.mutation = ForgeIssueMutation::Comment {body:"Edited offline text".into()};
    let updated = core.save_forge_issue_draft(&owner,&context,id,Some(0),edited,2)?;
    assert_eq!(updated.revision,1);
    assert!(core.save_forge_issue_draft(&owner,&context,id,Some(0),content,3).is_err());
    assert!(core.delete_forge_issue_draft(&owner,&context,id,0).is_err());
    assert!(core.forge_mutations_pending(None)?.operations.is_empty());
    core.delete_forge_issue_draft(&owner,&context,id,1)?;
    assert!(core.forge_issue_draft(&owner,&context,id)?.is_none());
    Ok(())
}
#[test]
fn account_origin_repository_and_owner_partition_all_drafts() -> Result<()> {
    let core = Core::open_in_memory()?;
    let (owner,context,content) = content();
    let id = "019a12a0-0000-7000-8000-000000000002";
    core.save_forge_issue_draft(&owner,&context,id,None,content,1)?;
    for variant in 0..4 {
        let mut foreign = context.clone();
        let mut foreign_owner = owner.clone();
        match variant {0=>foreign.account.0.push('x'),1=>foreign.repository.origin.0.push('x'),2=>foreign.repository.id=StableRepositoryId::Gitlab {project_id:"72".into()},_=>foreign_owner=ForgeReadOwner::Thread {thread_id:"unrelated".into()}}
        assert!(core.forge_issue_draft(&foreign_owner,&foreign,id)?.is_none());
        assert!(core.list_forge_issue_drafts(&foreign_owner,&foreign,None)?.drafts.is_empty());
        assert!(core.delete_forge_issue_draft(&foreign_owner,&foreign,id,0).is_err());
    }
    let mut reconnected = context.clone(); reconnected.authorization_generation+=1; reconnected.binding_generation=Some(2);
    assert!(core.forge_issue_draft(&owner,&reconnected,id)?.is_some(),"Credential renewal must not destroy explicitly saved user text");
    Ok(())
}
#[test]
fn state_hierarchy_and_wrong_target_drafts_are_rejected() -> Result<()> {
    let core = Core::open_in_memory()?;
    let (owner,context,content) = content();
    for mutation in [ForgeIssueMutation::State {closed:true},ForgeIssueMutation::State {closed:false},ForgeIssueMutation::AddSubIssue {child:content.target.clone()}] {
        let mut prohibited = content.clone(); prohibited.mutation=mutation;
        assert!(core.save_forge_issue_draft(&owner,&context,"019a12a0-0000-7000-8000-000000000003",None,prohibited,1).is_err());
    }
    let mut wrong = content; wrong.mutation=ForgeIssueMutation::Create {title:"Wrong target".into(),body:String::new()}; wrong.base=None;
    assert!(core.save_forge_issue_draft(&owner,&context,"019a12a0-0000-7000-8000-000000000004",None,wrong,1).is_err());
    assert!(serde_json::from_str::<ForgeIssueMutation>(r#"{"action":"merge"}"#).is_err());
    assert!(core.list_forge_issue_drafts(&owner,&context,None)?.drafts.is_empty());
    Ok(())
}
#[test]
fn explicit_paging_and_compare_swap_do_not_drop_saved_drafts() -> Result<()> {
    let core=Core::open_in_memory()?;
    let (owner,context,content)=content();
    for index in 0..19 {
        core.save_forge_issue_draft(&owner,&context,&format!("019a12a0-0000-7000-8000-{index:012x}"),None,content.clone(),index)?;
    }
    let mut after=None; let mut ids=Vec::new();
    loop {
        let page=core.list_forge_issue_drafts(&owner,&context,after.as_deref())?;
        ids.extend(page.drafts.into_iter().map(|draft|draft.id));
        after=page.next;
        if after.is_none() {break;}
    }
    assert_eq!(ids.len(),19); ids.sort(); ids.dedup(); assert_eq!(ids.len(),19);
    Ok(())
}
