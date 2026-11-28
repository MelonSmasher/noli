//! Schedule-only fixture rows, using the canonical native TLS provider.
use super::reader_fixture::{Fixture,Reply,SHA};
use noli_ui_api::*;
use serde_json::{Value,json};
pub const ROOT: &str = "/api/v4/projects/71/pipeline_schedules";
pub const SECRET: &str = "schedule-private-value-canary-364";
pub fn repository(f: &Fixture) -> ForgeResourceHandle {
    let mut handle = f.run_handle(); handle.kind = ForgeResourceKind::Repository;
    handle.resource = ForgeResourceId::Gitlab {id:"71".into(),number:None};
    handle.web_url = format!("{}/group/repo",f.origin.web_base); handle
}
pub fn schedule() -> Value {
    json!({"id":13,"description":"Configured release","ref":"refs/heads/main","active":false,"cron":"0 1 * * *","cron_timezone":"UTC","owner":{"id":19,"username":"fixture","name":"Fixture owner"},"variables":[{"key":"PIPELINE_TYPE","variable_type":"env_var","value":"check_releases"},{"key":"PRIVATE_CONFIG","variable_type":"file","value":SECRET}],"inputs":[{"name":"dry_run","value":true}],"last_pipeline":{"id":501},"updated_at":"2026-11-03T00:00:00Z"})
}
pub fn seed(f: &Fixture) {
    f.actions.enabled.store(true,std::sync::atomic::Ordering::SeqCst);
    let mut root = f.replies.lock()["/api/v4/projects/71"].body.clone();
    root["permissions"] = json!({"project_access":{"access_level":40}}); f.set("/api/v4/projects/71",root);
    f.set(&format!("{ROOT}/13"),schedule());
    let mut listed = schedule(); listed.as_object_mut().unwrap().remove("variables");
    f.set(ROOT,json!([listed]));
    f.set("/api/v4/projects/71/repository/commits/refs%2Fheads%2Fmain",json!({"id":SHA}));
    f.set(&format!("{ROOT}/13/pipelines"),json!([{"id":501,"source":"schedule","web_url":format!("{}/group/repo/-/pipelines/501",f.origin.web_base)}]));
    f.replies.lock().insert(format!("POST {ROOT}/13/play"),Reply {status:201,body:json!({"message":"201 Created"}),link:None});
}
pub fn sends(f: &Fixture) -> usize { f.seen.lock().iter().filter(|path| path.as_str() == format!("POST {ROOT}/13/play")).count() }
