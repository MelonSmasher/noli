//! Exact cache-object effects, separate from runner cache resets and artifacts.
use std::{collections::BTreeMap, sync::atomic::Ordering};
use parking_lot::Mutex;
use serde_json::{json, Value};
use noli_ui_api::ForgeKind;
use super::{actions::ActionFixture, Reply};

pub fn delete(provider: ForgeKind, path: &str, actions: &ActionFixture, replies: &Mutex<BTreeMap<String, Reply>>) -> bool {
    if provider != ForgeKind::Github || !actions.enabled.load(Ordering::SeqCst) { return false; }
    let Some(id) = path.strip_prefix("/api/v3/repos/group/repo/actions/caches/").and_then(|id| id.parse::<u64>().ok()) else { return false; };
    let mut data = replies.lock();
    if data.get("/api/v3/repos/group/repo").is_none_or(|reply| reply.body["permissions"]["push"] != true) { return false; }
    let Some(reply) = data.get_mut("/api/v3/repos/group/repo/actions/caches") else { return false; };
    let Some(items) = reply.body["actions_caches"].as_array_mut() else { return false; };
    let Some(index) = items.iter().position(|cache| cache["id"].as_u64() == Some(id)) else { return false; };
    items.remove(index);
    let remaining = items.len();
    reply.body["total_count"] = json!(remaining);
    actions.writes.lock().push((path.into(), Value::Null));
    actions.effects.fetch_add(1, Ordering::SeqCst);
    true
}
