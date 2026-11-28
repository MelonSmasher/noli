//! Opt-in variable routes for the native server approval/send canary.
use std::{collections::BTreeMap, sync::atomic::{AtomicBool, AtomicUsize, Ordering}};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use noli_ui_api::ForgeKind;
use parking_lot::Mutex;
use serde_json::{Value, json};
use super::{Fixture, Reply};

#[derive(Default)]
pub struct VariableFixture {
    pub enabled: AtomicBool,
    pub effects: AtomicUsize,
    pub drop_response: AtomicBool,
    pub writes: Mutex<Vec<(String, String, Value)>>,
}
impl VariableFixture {
    pub fn apply(&self, provider: ForgeKind, method: &str, path: &str, bytes: &[u8], replies: &Mutex<BTreeMap<String, Reply>>) -> Option<Reply> {
        if !self.enabled.load(Ordering::SeqCst) { return None; }
        let github = provider == ForgeKind::Github;
        let allowed = if github {
            path.starts_with("/api/v3/repos/group/repo/actions/") || path.starts_with("/api/v3/repos/group/repo/environments/") || path.starts_with("/api/v3/orgs/group/actions/")
        } else {
            ["/api/v4/projects/71/variables", "/api/v4/groups/7/variables", "/api/v4/groups/3/variables", "/api/v4/admin/ci/variables"].iter().any(|base| path == *base || path.starts_with(&format!("{base}/")))
        };
        if !allowed { return None; }
        let body: Value = if bytes.is_empty() {json!({})} else {serde_json::from_slice(bytes).ok()?};
        let (collection, path_key) = if path.ends_with("/variables") { (path.to_owned(), None) } else {
            let (collection, key) = path.rsplit_once('/')?;
            if !collection.ends_with("/variables") && !(github && collection.ends_with("/secrets")) { return None; }
            (collection.to_owned(), Some(key.to_owned()))
        };
        let secret = github && collection.ends_with("/secrets");
        let organization = github && collection.starts_with("/api/v3/orgs/group/actions/");
        let key = path_key.or_else(|| body[if github {"name"} else {"key"}].as_str().map(str::to_owned))?;
        if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') { return None; }
        let detail = format!("{collection}/{key}");
        let mut data = replies.lock();
        let current = data.get(&detail).cloned();
        let exists = current.as_ref().is_some_and(|reply| reply.status == 200);
        let status;
        let receipt;
        if method == "DELETE" {
            if !exists { return None; }
            data.remove(&detail); data.remove(&format!("{detail}/repositories")); status = 204; receipt = Value::Null;
        } else {
            match (github, secret, method) {
                (true, true, "PUT") => {
                    if body["key_id"] != "fixture-key" || STANDARD.decode(body["encrypted_value"].as_str()?).is_err() { return None; }
                    status = if exists {204} else {201};
                },
                (_, false, "POST") if !exists => { status = 201; },
                (true, false, "PATCH") | (false, false, "PUT") if exists => { status = if github {204} else {200}; },
                _ => return None,
            }
            let mut metadata = if github {
                if !secret && !body["value"].is_string() { return None; }
                json!({"name":key,"value":body["value"],"updated_at":"2026-10-17T00:00:00Z"})
            } else {
                if !body["value"].is_string() { return None; }
                json!({"key":key,"value":body["value"],"protected":body["protected"],"masked":body["masked"],"hidden":if method == "POST" {body["masked_and_hidden"].as_bool().unwrap_or(false)} else {current.as_ref().and_then(|reply| reply.body["hidden"].as_bool()).unwrap_or(false)},"raw":body["raw"],"environment_scope":body["environment_scope"],"description":body["description"],"variable_type":"env_var"})
            };
            if organization {
                let visibility = body["visibility"].as_str()?;
                if !matches!(visibility,"all"|"private"|"selected") { return None; }
                metadata["visibility"] = json!(visibility);
                if visibility == "selected" {
                    let ids = body["selected_repository_ids"].as_array()?;
                    let repositories = ids.iter().map(|id|Some(json!({"id":id.as_u64()?,"owner":{"id":44,"login":"group","type":"Organization"}}))).collect::<Option<Vec<_>>>()?;
                    data.insert(format!("{detail}/repositories"),Reply {status:200,body:json!({"total_count":repositories.len(),"repositories":repositories}),link:None});
                } else { data.remove(&format!("{detail}/repositories")); }
            }
            if collection == "/api/v4/admin/ci/variables" { metadata.as_object_mut()?.remove("environment_scope"); }
            data.insert(detail, Reply {status:200,body:metadata.clone(),link:None});
            // GitLab sends plaintext in its success receipt. The adapter must drop it.
            receipt = metadata;
        }
        let items: Vec<Value> = data.iter().filter(|(path, reply)| reply.status == 200 && path.strip_prefix(&format!("{collection}/")).is_some_and(|suffix| !suffix.contains('/') && suffix != "public-key")).map(|(_, reply)| reply.body.clone()).collect();
        let inventory = if !github {json!(items)} else if secret {json!({"total_count":items.len(),"secrets":items})} else {json!({"total_count":items.len(),"variables":items})};
        data.insert(collection,Reply {status:200,body:inventory,link:None});
        self.writes.lock().push((method.into(),path.into(),body));
        self.effects.fetch_add(1,Ordering::SeqCst);
        Some(Reply {status,body:receipt,link:None})
    }
}
pub fn enable(fixture: &Fixture) {
    fixture.variables.enabled.store(true,Ordering::SeqCst);
    let github = fixture.origin.provider == ForgeKind::Github;
    let root = if github {"/api/v3/repos/group/repo"} else {"/api/v4/projects/71"};
    let mut repository = fixture.replies.lock()[root].body.clone();
    repository["permissions"] = if github {json!({"push":true,"admin":true})} else {json!({"project_access":{"access_level":40}})};
    if !github { repository["namespace"] = json!({"id":7,"kind":"group"}); }
    if github { repository["owner"] = json!({"id":44,"login":"group","type":"Organization"}); }
    fixture.set(root,repository.clone());
    fixture.set(if github {"/api/v3/repositories/71"} else {"/api/v4/projects/group%2Frepo"},repository);
    if github {
        for base in ["/api/v3/repos/group/repo/actions", "/api/v3/repos/group/repo/environments/production", "/api/v3/orgs/group/actions"] {
            fixture.set(&format!("{base}/variables"),json!({"total_count":0,"variables":[]}));
            fixture.set(&format!("{base}/secrets"),json!({"total_count":0,"secrets":[]}));
            fixture.set(&format!("{base}/secrets/public-key"),json!({"key_id":"fixture-key","key":STANDARD.encode([9_u8;32])}));
        }
        fixture.set("/api/v3/repositories/72",json!({"id":72,"owner":{"id":44,"login":"group","type":"Organization"}}));
    } else {
        fixture.set("/api/v4/groups/7",json!({"id":7,"parent_id":3}));
        fixture.set("/api/v4/groups/3",json!({"id":3,"parent_id":null}));
        for base in [root,"/api/v4/groups/7","/api/v4/groups/3","/api/v4/admin/ci"] { fixture.set(&format!("{base}/variables"),json!([])); }
        fixture.set("/api/v4/personal_access_tokens/self",json!({"id":8,"user_id":19,"scopes":["api"],"active":true,"revoked":false,"expires_at":null}));
        let mut user = fixture.replies.lock()["/api/v4/user"].body.clone(); user["is_admin"] = json!(true); fixture.set("/api/v4/user",user);
    }
}
