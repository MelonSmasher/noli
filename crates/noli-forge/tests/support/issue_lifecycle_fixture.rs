//! Native lifecycle routes for the shared TLS provider fixture.
use std::collections::BTreeMap;
use serde_json::{Value,json};
use super::{State as ProviderState,SHA};
#[derive(Default)]
pub struct State {
    pub deleted:bool,
    pub pinned:bool,
    pub transferred:bool,
    pub branches:BTreeMap<String,String>,
    pub duplicate:Option<bool>,
    pub denied:bool,
    pub paginate:bool,
    pub incomplete:bool,
    pub locked:bool,
    pub lock_reason:Value,
    pub subscribed:bool,
    pub close_reason:Value,
}
fn issue(base:&str,transferred:bool)->Value {
    json!({"id":"review-node","databaseId":170,"number":if transferred {27} else {17},"url":format!("{base}/group/{}/issues/{}",if transferred {"destination"} else {"repo"},if transferred {27} else {17}),"updatedAt":"2026-10-11T12:00:00Z","repository":{"id":if transferred {"dest-node"} else {"repo-node"},"databaseId":if transferred {72} else {71}}})
}
pub fn route(state:&mut ProviderState,gh:bool,method:&str,path:&str,body:&Value,base:&str)->Option<(u16,Value)> {
    let query=body["query"].as_str().unwrap_or("");
    if path.ends_with("/repositories/72") || path.ends_with("/projects/72") || path.ends_with("/repos/group/destination") {
        return Some((200,if gh {json!({"id":72,"node_id":"dest-node","full_name":"group/destination","html_url":format!("{base}/group/destination"),"default_branch":"main","fork":false,"archived":false,"private":false,"visibility":"public"})} else {json!({"id":72,"path_with_namespace":"group/destination","web_url":format!("{base}/group/destination"),"default_branch":"main","forked_from_project":null})}));
    }
    if gh && path=="/api/graphql" {
        if query.contains("query NoliIssueLifecycle(") {
            if state.lifecycle.deleted {return Some((200,json!({"data":{"node":null}})));}
            let mut issue=issue(base,false);
            issue["viewerCanDelete"]=json!(!state.lifecycle.denied);
            issue["viewerCanUpdate"]=json!(!state.lifecycle.denied);
            issue["isPinned"]=json!(state.lifecycle.pinned);
            return Some((200,json!({"data":{"node":issue}})));
        }
        if query.contains("query NoliTransferredIssue(") { return Some((200,json!({"data":{"node":issue(base,state.lifecycle.transferred)}}))); }
        if query.contains("query NoliLinkedBranches(") || query.contains("query NoliDuplicateEvents(") {
            let first=body["variables"]["after"].is_null();
            let more=state.lifecycle.incomplete || (state.lifecycle.paginate && first);
            let nodes=if more {vec![]} else if query.contains("NoliLinkedBranches") {state.lifecycle.branches.iter().map(|(name,sha)|json!({"ref":{"name":name,"target":{"oid":sha},"repository":{"id":"repo-node","databaseId":71}}})).collect::<Vec<_>>()} else {state.lifecycle.duplicate.map(|marked|json!({"__typename":if marked {"MarkedAsDuplicateEvent"} else {"UnmarkedAsDuplicateEvent"},"canonical":{"id":"child-node"},"duplicate":{"id":"review-node"}})).into_iter().collect()};
            let collection=if query.contains("NoliLinkedBranches") {"linkedBranches"} else {"timelineItems"};
            return Some((200,json!({"data":{"node":{"id":"review-node",(collection):{"nodes":nodes,"pageInfo":{"hasNextPage":more,"endCursor":if more {Some("page-two")} else {None}}}}}})));
        }
        if query.contains("mutation Noli") {
            let input=&body["variables"]["input"];
            let correlation=input["clientMutationId"].clone();
            if query.contains("NoliCloseIssue(") {
                assert_eq!(input["issueId"],"review-node");assert_eq!(input["stateReason"],"DUPLICATE");state.closed=true;state.lifecycle.close_reason=json!("duplicate");state.effects+=1;
                return Some((200,json!({"data":{"closeIssue":{"clientMutationId":correlation,"issue":{"id":"review-node","state":"CLOSED","stateReason":"DUPLICATE"}}}})));
            }
            if query.contains("NoliDeleteIssue(") {
                assert_eq!(input["issueId"],"review-node");state.lifecycle.deleted=true;state.effects+=1;
                return Some((200,json!({"data":{"deleteIssue":{"clientMutationId":correlation,"repository":{"id":"repo-node","databaseId":71}}}})));
            }
            if query.contains("NoliPinIssue(") || query.contains("NoliUnpinIssue(") {
                assert_eq!(input["issueId"],"review-node");state.lifecycle.pinned=query.contains("NoliPinIssue(");state.effects+=1;
                return Some((200,json!({"data":{(if state.lifecycle.pinned {"pinIssue"} else {"unpinIssue"}):{"clientMutationId":correlation,"issue":{"id":"review-node","isPinned":state.lifecycle.pinned}}}})));
            }
            if query.contains("NoliTransferIssue(") {
                assert_eq!(input["repositoryId"],"dest-node");assert_eq!(input["issueId"],"review-node");state.lifecycle.transferred=true;state.effects+=1;
                return Some((200,json!({"data":{"transferIssue":{"clientMutationId":correlation,"issue":issue(base,true)}}})));
            }
            if query.contains("NoliCreateLinkedBranch(") {
                assert_eq!(input["issueId"],"review-node");assert_eq!(input["oid"],SHA);
                state.lifecycle.branches.insert(input["name"].as_str().unwrap().into(),input["oid"].as_str().unwrap().into());state.effects+=1;
                return Some((200,json!({"data":{"createLinkedBranch":{"clientMutationId":correlation,"issue":{"id":"review-node"},"linkedBranch":{"ref":{"name":input["name"],"target":{"oid":input["oid"]}}}}}})));
            }
            if query.contains("NoliUnmarkDuplicate(") {
                assert_eq!(input["canonicalId"],"child-node");assert_eq!(input["duplicateId"],"review-node");state.lifecycle.duplicate=Some(false);state.effects+=1;
                return Some((200,json!({"data":{"unmarkIssueAsDuplicate":{"clientMutationId":correlation,"duplicate":{"id":"review-node"}}}})));
            }
        }
    }
    if method=="GET" && (path.ends_with(&format!("/git/commits/{SHA}")) || path.ends_with(&format!("/repository/commits/{SHA}"))) {return Some((200,if gh {json!({"sha":SHA})} else {json!({"id":SHA})}));}
    if method=="GET" && (path.ends_with("/issues/17")) && state.lifecycle.deleted {return Some((404,json!({"message":"not found or visibility revoked"})));}
    if !gh && path=="/api/v4/projects/71/issues/17" {
        if method=="DELETE" {state.lifecycle.deleted=true;state.effects+=1;return Some((204,Value::Null));}
        if method=="GET" && state.lifecycle.transferred {return Some((200,json!({"id":170,"iid":17,"project_id":71,"moved_to_id":270})));}
    }
    if !gh && path=="/api/v4/projects/71/issues/17/move" && method=="POST" {
        assert_eq!(body["to_project_id"],72);state.lifecycle.transferred=true;state.effects+=1;
        return Some((200,json!({"id":270,"iid":27,"project_id":72,"web_url":format!("{base}/group/destination/-/issues/27")})));
    }
    if !gh && path=="/api/v4/projects/72/issues" && method=="GET" {return Some((200,json!([{"id":270,"iid":27,"project_id":72,"web_url":format!("{base}/group/destination/-/issues/27") }])));}
    let branch_root=if gh {"/api/v3/repos/group/repo/branches/"} else {"/api/v4/projects/71/repository/branches/"};
    if method=="GET" && let Some(name)=path.strip_prefix(branch_root) {
        let name=percent_encoding::percent_decode_str(name).decode_utf8_lossy();
        if let Some(sha)=state.lifecycle.branches.get(name.as_ref()) {return Some((200,if gh {json!({"name":name,"commit":{"sha":sha}})} else {json!({"name":name,"commit":{"id":sha}})}));}
    }
    if !gh && path=="/api/v4/projects/71/repository/branches" && method=="POST" {
        assert_eq!(body["ref"],SHA);let name=body["branch"].as_str().unwrap();assert!(name.starts_with("17-"));
        state.lifecycle.branches.insert(name.into(),SHA.into());state.effects+=1;return Some((201,json!({"name":name,"commit":{"id":SHA}})));
    }
    if gh && path=="/api/v3/repos/group/repo/issues/17/comments" && method=="POST" && body["body"].as_str().is_some_and(|body|body.starts_with("Duplicate of group/repo#18\n\n")) {
        state.lifecycle.duplicate=Some(true);state.effects+=1;
        let comment=json!({"id":1000+state.effects,"node_id":"duplicate-comment","html_url":format!("{base}/group/repo/issues/17#issuecomment-{}",1000+state.effects),"body":body["body"],"user":{"id":19,"login":"actor"},"updated_at":"2026-10-11T12:00:00Z"});
        state.comments.push(comment.clone());return Some((201,comment));
    }
    None
}
