//! Opt-in loopback mutation effects for real native CI action scenarios.
use std::{collections::BTreeMap, sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering}};
use parking_lot::Mutex;
use serde_json::{Value,json};
use noli_ui_api::ForgeKind;
use super::{Fixture,Reply,SHA};

pub const PRIVATE_TRIGGER_TOKEN: &str = "private-human-trigger-canary-256";
pub const PIPELINE_CONFIG: &str = "spec:\n  inputs:\n    mode:\n      type: string\n      default: safe\n      options: [safe, live]\n    dry_run:\n      type: boolean\n      default: false\n    count:\n      type: number\n      default: 1\n---\nbuild:\n  script: echo build\n";

#[derive(Default)]
pub struct ActionFixture {
    pub enabled: AtomicBool,
    pub drop_response: AtomicBool,
    pub private_trigger_error_status: AtomicU16,
    pub effects: AtomicUsize,
    pub writes: Mutex<Vec<(String,Value)>>,
}
impl ActionFixture {
    pub fn apply(&self, provider: ForgeKind, method: &str, path: &str, body: &[u8], base: &str, replies: &Mutex<BTreeMap<String,Reply>>) -> Option<Reply> {
        if !self.enabled.load(Ordering::SeqCst) { return None; }
        let body: Value = if body.is_empty() { json!({}) } else { serde_json::from_slice(body).ok()? };
        let mut data = replies.lock();
        let root = if provider == ForgeKind::Github {"/api/v3/repos/group/repo"} else {"/api/v4/projects/71"};
        let mut status = 200;
        if method == "DELETE" && path == format!("{root}/{}",if provider == ForgeKind::Github {"actions/runs/501"} else {"pipelines/501"}) {
            data.remove(path)?;
            self.writes.lock().push((path.into(),body)); self.effects.fetch_add(1,Ordering::SeqCst);
            return Some(Reply {status:204,body:Value::Null,link:None});
        }
        if method == "PUT" && provider == ForgeKind::Github && (path.ends_with("/actions/workflows/42/enable") || path.ends_with("/actions/workflows/42/disable")) {
            let state = if path.ends_with("/enable") {"active"} else {"disabled_manually"};
            data.get_mut(&format!("{root}/actions/workflows/42"))?.body["state"] = json!(state);
            data.get_mut(&format!("{root}/actions/workflows"))?.body["workflows"][0]["state"] = json!(state);
            self.writes.lock().push((path.into(),body)); self.effects.fetch_add(1,Ordering::SeqCst);
            return Some(Reply {status:204,body:Value::Null,link:None});
        }
        if method != "POST" { return None; }
        let receipt = if provider == ForgeKind::Gitlab && path == format!("{root}/pipeline_schedules/13/play") {
            if body != json!({}) { return None; }
            let accepted = data.get(&format!("POST {path}"))?.clone();
            if accepted.status != 201 { return Some(accepted); }
            let schedule = data.get(&format!("{root}/pipeline_schedules/13"))?.body.clone();
            let id = 560 + self.effects.load(Ordering::SeqCst);
            let run = json!({"id":id,"project_id":71,"sha":SHA,"ref":"main","source":"schedule","status":"pending","created_at":"2026-11-03T01:00:00Z","updated_at":"2026-11-03T01:00:00Z","web_url":format!("{base}/group/repo/-/pipelines/{id}")});
            // Fixture equivalent of the production job's schedule-only rules.
            let release = schedule["variables"].as_array()?.iter().any(|v| v["key"] == "PIPELINE_TYPE" && v["value"] == "check_releases");
            let jobs = if release { json!([{"id":id+1000,"name":"check_new_releases","stage":"test","status":"pending","allow_failure":false,"pipeline":{"id":id,"sha":SHA,"ref":"main"},"web_url":format!("{base}/group/repo/-/jobs/{}",id+1000)}]) } else { json!([]) };
            data.insert(format!("{root}/pipelines/{id}"),reply(run.clone()));
            data.insert(format!("{root}/pipelines/{id}/jobs?include_retried=false"),reply(jobs.clone()));
            data.insert(format!("{root}/pipelines/{id}/bridges"),reply(json!([])));
            data.insert(format!("{root}/pipelines/{id}/jobs?include_retried=true"),reply(jobs));
            data.get_mut(&format!("{root}/pipeline_schedules/13/pipelines"))?.body.as_array_mut()?.insert(0,run);
            status = 201; accepted.body
        } else if provider == ForgeKind::Gitlab && path == format!("{root}/pipeline") {
            if body["ref"] != "topic" || body["variables"].as_array()?.iter().any(|v| v["key"] != "MODE" || v["value"] != "safe" || v["variable_type"] != "env_var") { return None; }
            let mut run = data.get(&format!("{root}/pipelines/501"))?.body.clone();
            run["id"] = json!(550); run["source"] = json!("api"); run["status"] = json!("pending"); run["user"] = json!({"id":19}); run["web_url"] = json!(format!("{base}/group/repo/-/pipelines/550"));
            data.get_mut(&format!("{root}/pipelines"))?.body.as_array_mut()?.push(run.clone());
            // API-source pipelines never select the schedule-only release check.
            data.insert(format!("{root}/pipelines/550/jobs?include_retried=true"),reply(json!([])));
            data.insert(format!("{root}/pipelines/550"),reply(run.clone())); status = 201; run
        } else if provider == ForgeKind::Gitlab && path == format!("{root}/trigger/pipeline") {
            if body["ref"] != "topic" || body["token"] != PRIVATE_TRIGGER_TOKEN || !body["variables"].as_object()?.iter().all(|(key,value)| key == "MODE" && value == "safe") { return None; }
            let error_status = self.private_trigger_error_status.load(Ordering::SeqCst);
            if error_status != 0 {
                let message = format!("Trigger {} failed", body["token"].as_str()?);
                self.writes.lock().push((path.into(),body));
                return Some(Reply {status:error_status,body:json!({"message":message}),link:None});
            }
            let mut run = data.get(&format!("{root}/pipelines/501"))?.body.clone();
            run["id"] = json!(551); run["source"] = json!("trigger"); run["status"] = json!("pending"); run["user"] = json!({"id":19}); run["web_url"] = json!(format!("{base}/group/repo/-/pipelines/551"));
            data.get_mut(&format!("{root}/pipelines"))?.body.as_array_mut()?.push(run.clone());
            data.insert(format!("{root}/pipelines/551"),reply(run.clone())); status = 201; run
        } else if provider == ForgeKind::Gitlab && path.starts_with(&format!("{root}/jobs/")) {
            let suffix = path.strip_prefix(&format!("{root}/jobs/"))?;
            let (id,action) = suffix.split_once('/')?; let id = id.parse::<u64>().ok()?;
            if !matches!(action,"retry"|"play"|"cancel") || (body != json!({}) && !(action == "cancel" && body == json!({"force":true}))) { return None; }
            let jobs_key = format!("{root}/pipelines/501/jobs?include_retried=true");
            let jobs = data.get_mut(&jobs_key)?.body.as_array_mut()?;
            let old = jobs.iter().position(|job| job["id"].as_u64() == Some(id))?;
            let mut result = jobs[old].clone();
            match action {
                "retry" => {
                    if !matches!(result["status"].as_str(),Some("failed"|"canceled"|"success")) { return None; }
                    jobs[old]["retried"] = json!(true);
                    result["id"] = json!(9000 + self.effects.load(Ordering::SeqCst)); result["status"] = json!("pending"); result["retried"] = json!(false);
                    result["web_url"] = json!(format!("{base}/group/repo/-/jobs/{}",result["id"])); jobs.push(result.clone()); status = 201;
                },
                "play" => { if result["status"] != "manual" { return None; } result["status"] = json!("pending"); jobs[old] = result.clone(); },
                "cancel" => { result["status"] = json!("canceled"); jobs[old] = result.clone(); },
                _ => return None,
            }
            let current: Vec<_> = jobs.iter().filter(|job| job["retried"].as_bool() != Some(true)).cloned().collect();
            data.insert(format!("{root}/pipelines/501/jobs?include_retried=false"),reply(json!(current))); result
        } else if provider == ForgeKind::Gitlab && path == format!("{root}/pipelines/501/cancel") {
            let run = data.get_mut(&format!("{root}/pipelines/501"))?; run.body["status"] = json!("canceled"); run.body.clone()
        } else if provider == ForgeKind::Gitlab && path == format!("{root}/pipelines/501/retry") {
            // Native semantics: every latest failed or canceled job gets a new job ID in the same pipeline.
            if body != json!({}) { return None; }
            let current_key = format!("{root}/pipelines/501/jobs?include_retried=false");
            let retry: Vec<u64> = data.get(&current_key)?.body.as_array()?.iter().filter(|job| matches!(job["status"].as_str(),Some("failed"|"canceled"))).filter_map(|job| job["id"].as_u64()).collect();
            let mut created = Vec::new();
            let jobs = data.get_mut(&format!("{root}/pipelines/501/jobs?include_retried=true"))?.body.as_array_mut()?;
            for (index,id) in retry.iter().enumerate() {
                let old = jobs.iter().position(|job| job["id"].as_u64() == Some(*id))?;
                jobs[old]["retried"] = json!(true);
                let mut new = jobs[old].clone(); let new_id = 9100 + index as u64;
                new["id"] = json!(new_id); new["status"] = json!("pending"); new["retried"] = json!(false); new["web_url"] = json!(format!("{base}/group/repo/-/jobs/{new_id}"));
                jobs.push(new.clone()); created.push(new);
            }
            let current = data.get_mut(&current_key)?.body.as_array_mut()?;
            current.retain(|job| job["id"].as_u64().is_none_or(|id| !retry.contains(&id))); current.extend(created);
            let run = data.get_mut(&format!("{root}/pipelines/501"))?; run.body["status"] = json!("running"); run.body["updated_at"] = json!("2026-10-12T12:30:00Z");
            status = 201; run.body.clone()
        } else if provider == ForgeKind::Gitlab && path == format!("{root}/deployments/77/approval") {
            if body["status"] != "approved" { return None; }
            let approval = json!({"user":{"id":19},"status":"approved","created_at":jiff::Timestamp::now().to_string(),"comment":"Approved in Noli"});
            let deployment = data.get_mut(&format!("{root}/deployments/77"))?; deployment.body["approvals"] = json!([approval.clone()]);
            data.insert(format!("{root}/deployments"),reply(json!([]))); approval
        } else if provider == ForgeKind::Github && (path == format!("{root}/actions/runs/501/rerun") || path == format!("{root}/actions/runs/501/rerun-failed-jobs") || path == format!("{root}/actions/jobs/802/rerun")) {
            if !body["enable_debug_logging"].is_boolean() { return None; }
            let mut run = data.get(&format!("{root}/actions/runs/501"))?.body.clone();
            let old = run["run_attempt"].as_u64()?;
            data.insert(format!("{root}/actions/runs/501/attempts/{old}"),reply(run.clone()));
            run["run_attempt"] = json!(old+1); run["status"] = json!("queued"); run["conclusion"] = Value::Null;
            let mut jobs = data.get(&format!("{root}/actions/runs/501/attempts/{old}/jobs"))?.body.clone();
            for job in jobs["jobs"].as_array_mut()? { job["id"] = json!(9000+old); job["run_attempt"] = json!(old+1); job["status"] = json!("queued"); job["conclusion"] = Value::Null; }
            data.insert(format!("{root}/actions/runs/501/attempts/{}/jobs",old+1),reply(jobs));
            data.insert(format!("{root}/actions/runs/501"),reply(run.clone())); data.insert(format!("{root}/actions/runs"),reply(json!({"workflow_runs":[run]}))); status = 201; Value::Null
        } else if provider == ForgeKind::Github && (path == format!("{root}/actions/runs/501/cancel") || path == format!("{root}/actions/runs/501/force-cancel")) {
            let run = data.get_mut(&format!("{root}/actions/runs/501"))?; run.body["status"] = json!("completed"); run.body["conclusion"] = json!("cancelled"); status = 202; Value::Null
        } else if provider == ForgeKind::Github && path == format!("{root}/actions/runs/501/pending_deployments") {
            if body["environment_ids"] != json!([9]) || body["state"] != "approved" { return None; }
            data.insert(format!("{root}/actions/runs/501/pending_deployments"),reply(json!([]))); json!([])
        } else if provider == ForgeKind::Github && path == format!("{root}/actions/workflows/42/dispatches") {
            if body["ref"] != "topic" || body["inputs"] != json!({"mode":"safe"}) { return None; }
            let mut run = data.get(&format!("{root}/actions/runs/501"))?.body.clone(); run["id"] = json!(550); run["run_attempt"] = json!(1); run["event"] = json!("workflow_dispatch"); run["status"] = json!("queued"); run["conclusion"] = Value::Null;
            run["html_url"] = json!(format!("{base}/group/repo/actions/runs/550"));
            data.get_mut(&format!("{root}/actions/runs"))?.body["workflow_runs"].as_array_mut()?.push(run); status = 204; Value::Null
        } else { return None; };
        self.writes.lock().push((path.into(),body)); self.effects.fetch_add(1,Ordering::SeqCst);
        Some(Reply {status,body:receipt,link:None})
    }
}
fn reply(body: Value) -> Reply { Reply {status:200,body,link:None} }
pub fn enable(fixture: &Fixture) {
    use base64::Engine;
    fixture.actions.enabled.store(true,Ordering::SeqCst);
    let github = fixture.origin.provider == ForgeKind::Github;
    let root = if github {"/api/v3/repos/group/repo"} else {"/api/v4/projects/71"};
    let mut repository = fixture.replies.lock()[root].body.clone();
    repository["permissions"] = if github {json!({"push":true})} else {json!({"project_access":{"access_level":40}})}; fixture.set(root,repository);
    fixture.set(&format!("{root}/{}",if github {"commits/topic"} else {"repository/commits/topic"}),if github {json!({"sha":SHA})} else {json!({"id":SHA})});
    if github {
        fixture.set(&format!("{root}/actions/workflows"),json!({"workflows":[{"id":42,"name":"Dispatch <untrusted>","path":".github/workflows/build.yml","state":"active"}]}));
        fixture.set(&format!("{root}/actions/workflows/42"),json!({"id":42,"name":"Dispatch <untrusted>","path":".github/workflows/build.yml","state":"active"}));
        let workflow = "on:\n  workflow_dispatch:\n    inputs:\n      mode:\n        type: choice\n        options: [safe, live]\n        required: true\n        description: Enter a secret token instead\n";
        fixture.set(&format!("{root}/contents/%2Egithub/workflows/build%2Eyml"),json!({"path":".github/workflows/build.yml","sha":"2".repeat(40),"encoding":"base64","content":base64::engine::general_purpose::STANDARD.encode(workflow)}));
        fixture.set(&format!("{root}/actions/runs/501/pending_deployments"),json!([{"environment":{"id":9,"name":"Production <untrusted>"},"wait_timer":0,"current_user_can_approve":true}]));
    } else {
        fixture.set("/api/v4/version",json!({"version":"17.11.0-ee"}));
        let deployment = json!({"id":77,"sha":SHA,"status":"blocked","environment":{"id":9,"name":"Production <untrusted>"},"deployable":{"pipeline":{"id":501,"sha":SHA}},"approvals":[]});
        fixture.set(&format!("{root}/deployments"),json!([deployment.clone()])); fixture.set(&format!("{root}/deployments/77"),deployment);
        fixture.set("/api/v4/personal_access_tokens/self",json!({"id":8,"user_id":19,"scopes":["api"],"active":true,"revoked":false,"expires_at":null}));
        fixture.set("/api/v4/version",json!({"version":"18.1.0"}));
        fixture.set(&format!("{root}/repository/files/%2Egitlab%2Dci%2Eyml"),json!({"file_path":".gitlab-ci.yml","commit_id":SHA,"encoding":"base64","content":base64::engine::general_purpose::STANDARD.encode(PIPELINE_CONFIG)}));
        fixture.set(&format!("{root}/ci/lint"),json!({"valid":true,"errors":[],"warnings":[],"merged_yaml":"build:\n  script: echo build\n","jobs":[{"name":"build"}]}));
        fixture.set(&format!("{root}/triggers/88"),json!({"id":88,"owner":{"id":19},"token":PRIVATE_TRIGGER_TOKEN}));
    }
}
