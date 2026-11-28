//! Controlled native TLS regressions. No CLI credentials, runner actions or polling.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "ci_native.rs"]
mod fixture;
use fixture::{Fixture, Reply, Result};
use noli_forge::{ci_actions, ci_caches, ForgeError};
use noli_ui_api::*;
use serde_json::json;
use tokio_util::sync::CancellationToken;

const ROOT: &str = "/api/v3/repos/group/repo";
fn seed(f: &Fixture) {
    f.set(&format!("{ROOT}/actions/caches"), json!({"total_count":1,"actions_caches":[{
        "id":91,"key":"build-linux","ref":"refs/heads/topic","version":"exact-version",
        "created_at":"2026-01-01T00:00:00Z","last_accessed_at":"2026-01-02T00:00:00Z","size_in_bytes":1024
    }]}));
}
fn allow(f: &Fixture) {
    let mut repository = f.replies.lock()[ROOT].body.clone();
    repository["permissions"] = json!({"push":true}); f.set(ROOT, repository);
    f.actions.enabled.store(true, std::sync::atomic::Ordering::SeqCst);
}
fn list() -> ForgeCiCachesRequest { ForgeCiCachesRequest::List { page:1, key:None, git_ref:None } }
async fn selected(f: &Fixture) -> Result<ForgeCiCache> {
    let response = ci_caches::read(&f.client()?, &f.context(), &list(), &CancellationToken::new()).await?;
    let ForgeCiCachesResponse::List { mut caches, next_page:None, incomplete:false, .. } = response else { return Err("Missing exact native cache page".into()); };
    Ok(caches.remove(0))
}

#[tokio::test]
async fn native_cache_detail_and_exact_delete_receipt() -> Result<()> {
    let f = Fixture::start(ForgeKind::Github).await?; seed(&f); allow(&f);
    let cache = selected(&f).await?;
    let cancel = CancellationToken::new(); let client = f.client()?;
    assert_eq!(ci_caches::read(&client, &f.context(), &ForgeCiCachesRequest::Detail { cache:cache.clone() }, &cancel).await?,
        ForgeCiCachesResponse::Detail { cache:cache.clone() });
    let action = ForgeCiAction::DeleteCache { cache:cache.clone() };
    assert_eq!(ForgeWriteClass::of(&ForgeMutationPayload::Ci { action:action.clone() }).tier(), ForgeApprovalTier::Destructive);
    let request = ci_actions::prepare_action(&client, &f.context(), &cache.repository, &action, &ForgeCiInputPolicy::default(), &cancel).await?;
    assert!(request.is_mutation());
    assert_eq!(f.actions.effects.load(std::sync::atomic::Ordering::SeqCst), 0, "preparation is read-only");
    let response = client.request(request, &cancel).await?;
    let evidence = ci_actions::decode_action_receipt(&f.origin, &f.context(), &action, &response)?.unwrap();
    assert!(evidence.matches(&action, &f.context()));
    assert_eq!(evidence, ForgeCiActionEvidence::CacheDeleted { cache:cache.clone() });
    assert_eq!(f.actions.effects.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(f.seen.lock().iter().any(|path| path == &format!("DELETE {ROOT}/actions/caches/91")));
    assert!(ci_actions::prepare_action(&client, &f.context(), &cache.repository, &action, &ForgeCiInputPolicy::default(), &cancel).await.is_err(), "missing cache cannot be sent again");
    assert!(ci_actions::reconcile_action(&client, &f.context(), &action, "19", 0, &cancel).await?.is_none(), "absence does not prove which request deleted a cache");
    Ok(())
}

#[tokio::test]
async fn cache_deletion_rejects_permissions_stale_selection_and_wrong_account() -> Result<()> {
    let f = Fixture::start(ForgeKind::Github).await?; seed(&f);
    let cache = selected(&f).await?; let client = f.client()?; let cancel = CancellationToken::new();
    assert!(matches!(ci_caches::prepare_delete(&client, &f.context(), &cache.repository, &cache, &cancel).await, Err(ForgeError::PermissionDenied(_))));
    allow(&f);
    for field in ["key", "ref", "version", "created_at", "size_in_bytes"] {
        seed(&f);
        let mut value = f.replies.lock()[&format!("{ROOT}/actions/caches")].body.clone();
        value["actions_caches"][0][field] = match field { "size_in_bytes" => json!(2048), "created_at" => json!("2026-02-01T00:00:00Z"), _ => json!("changed") };
        f.set(&format!("{ROOT}/actions/caches"), value);
        assert!(matches!(ci_caches::prepare_delete(&client, &f.context(), &cache.repository, &cache, &cancel).await, Err(ForgeError::Conflict(_))), "must reject stale {field}");
    }
    seed(&f);
    let mut wrong = cache.clone(); wrong.repository.account = ForgeAccountId("0199d3a0-0000-7000-8000-000000000181".into());
    assert!(ci_caches::prepare_delete(&client, &f.context(), &cache.repository, &wrong, &cancel).await.is_err());
    let mut wrong = cache.clone(); wrong.repository.resource = ForgeResourceId::Github { id:"72".into(), node_id:Some("other".into()), number:None };
    assert!(ci_caches::prepare_delete(&client, &f.context(), &cache.repository, &wrong, &cancel).await.is_err());
    assert_eq!(f.actions.effects.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(!f.seen.lock().iter().any(|path| path.starts_with("DELETE ")));
    Ok(())
}

#[tokio::test]
async fn bounded_cache_pages_never_authorize_incomplete_selection() -> Result<()> {
    let f = Fixture::start(ForgeKind::Github).await?; seed(&f); allow(&f);
    let cache = selected(&f).await?; let client = f.client()?; let cancel = CancellationToken::new();
    let mut body = f.replies.lock()[&format!("{ROOT}/actions/caches")].body.clone();
    body["total_count"] = json!(1001);
    f.set(&format!("{ROOT}/actions/caches"), body.clone());
    assert!(matches!(ci_caches::read(&client, &f.context(), &list(), &cancel).await?, ForgeCiCachesResponse::List { incomplete:true, .. }));
    assert!(matches!(ci_caches::prepare_delete(&client, &f.context(), &cache.repository, &cache, &cancel).await, Err(ForgeError::Unsupported(_))));
    body["total_count"] = json!(2);
    f.set(&format!("{ROOT}/actions/caches"), body.clone());
    assert!(ci_caches::read(&client, &f.context(), &list(), &cancel).await.is_err(), "missing native continuation is not a complete collection");
    body.as_object_mut().unwrap().remove("total_count");
    f.set(&format!("{ROOT}/actions/caches"), body);
    assert!(ci_caches::read(&client, &f.context(), &list(), &cancel).await.is_err());
    for page in [0,21,u32::MAX] {
        assert!(ci_caches::read(&client, &f.context(), &ForgeCiCachesRequest::List { page,key:None,git_ref:None }, &cancel).await.is_err());
    }
    seed(&f);
    let original = f.replies.lock()[&format!("{ROOT}/actions/caches")].body.clone();
    f.replies.lock().insert(format!("{ROOT}/actions/caches"), Reply { status:200, body:original,
        link:Some(format!("<{}/{}/actions/caches?page=2&per_page=50>; rel=\"next\"", f.origin.web_base, "api/v3/repos/other/repository")) });
    assert!(matches!(ci_caches::read(&client, &f.context(), &list(), &cancel).await, Err(ForgeError::PermissionDenied(_))));
    assert_eq!(f.actions.effects.load(std::sync::atomic::Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn cache_detail_consumes_only_bounded_native_continuations() -> Result<()> {
    let f = Fixture::start(ForgeKind::Github).await?; seed(&f);
    let mut cache = selected(&f).await?; cache.id = "51".into();
    let template = f.replies.lock()[&format!("{ROOT}/actions/caches")].body["actions_caches"][0].clone();
    let values: Vec<_> = (1..=51).map(|id| { let mut value = template.clone(); value["id"] = json!(id); value }).collect();
    f.replies.lock().insert(format!("{ROOT}/actions/caches?page=1"), Reply { status:200,
        body:json!({"total_count":51,"actions_caches":&values[..50]}),
        link:Some(format!("<{}{ROOT}/actions/caches?page=2&per_page=50>; rel=\"next\"", f.origin.web_base)) });
    f.set(&format!("{ROOT}/actions/caches?page=2"), json!({"total_count":51,"actions_caches":&values[50..]}));
    let client = f.client()?; let cancel = CancellationToken::new();
    let response = ci_caches::read(&client, &f.context(), &ForgeCiCachesRequest::Detail { cache:cache.clone() }, &cancel).await?;
    assert_eq!(response, ForgeCiCachesResponse::Detail { cache:cache.clone() });
    let second = f.seen.lock().iter().find(|path| path.contains("actions/caches") && path.contains("page=2")).cloned().unwrap();
    assert!(second.contains("key=build-linux") && second.contains("ref=refs%2Fheads%2Ftopic"), "continuation preserves selected key/ref filters");
    f.set(&format!("{ROOT}/actions/caches?page=2"), json!({"total_count":51,"actions_caches":[values[0].clone()]}));
    assert!(matches!(ci_caches::read(&client, &f.context(), &ForgeCiCachesRequest::Detail { cache }, &cancel).await, Err(ForgeError::Conflict(_))), "repeated cross-page IDs cannot establish complete detail");
    Ok(())
}

#[tokio::test]
async fn gitlab_cache_objects_are_explicitly_unsupported_without_network_actions() -> Result<()> {
    let github = Fixture::start(ForgeKind::Github).await?; seed(&github);
    let cache = selected(&github).await?;
    let f = Fixture::start(ForgeKind::Gitlab).await?; let client = f.client()?; let cancel = CancellationToken::new();
    let before = f.seen.lock().len();
    assert!(matches!(ci_caches::read(&client, &f.context(), &list(), &cancel).await, Err(ForgeError::Unsupported(_))));
    assert!(matches!(ci_caches::prepare_delete(&client, &f.context(), &cache.repository, &cache, &cancel).await, Err(ForgeError::Unsupported(_))));
    assert_eq!(f.seen.lock().len(), before, "Unsupported must not invoke a runner or artifact endpoint");
    Ok(())
}

#[tokio::test]
async fn blocked_cache_read_does_not_hold_a_provider_lock() -> Result<()> {
    let f = Fixture::start(ForgeKind::Github).await?; seed(&f);
    let gate = f.pause("/actions/caches"); let client = f.client()?; let ctx = f.context();
    let read = tokio::spawn(async move { ci_caches::read(&client, &ctx, &list(), &CancellationToken::new()).await });
    tokio::time::timeout(std::time::Duration::from_secs(10), gate.entered.notified()).await?;
    let other = tokio::time::timeout(std::time::Duration::from_secs(10), selected(&f)).await?;
    gate.release.notify_one();
    other?;
    read.await??;
    Ok(())
}
