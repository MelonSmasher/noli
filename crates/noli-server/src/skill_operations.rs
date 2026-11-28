//! Durable Skills effects share native settings' writer, publication and reconciliation lifecycle.
use super::{NativeSettingsStore, State, Result, revision};
use std::collections::BTreeMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const RETAIN: usize = 128;
const PENDING: usize = 8;
const RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SkillOperation {
    pub(crate) id: String,
    pub(crate) workflow: String,
    pub(crate) parameters: BTreeMap<String, Value>,
    pub(crate) state: String,
    accepted_ms: i64,
    finished_ms: Option<i64>,
    error: Option<String>,
}
impl SkillOperation {
    fn projection(&self) -> Value {
        json!({"operation_id":self.id,"workflow":self.workflow,"state":self.state,"error":self.error})
    }
}
/// An interrupted filesystem effect may already have promoted its files. Never
/// blindly replay it: retain an explicit failure for the next Skills inventory.
pub(super) fn recover(state: &mut State) -> bool {
    let mut changed = false;
    for profile in state.profiles.values_mut() {
        for operation in profile.skill_operations.values_mut() {
            if matches!(operation.state.as_str(), "pending" | "running") {
                operation.state = "failed".into();
                operation.error = Some("The server restarted before this operation completed. Inspect the installed skills before retrying.".into());
                operation.parameters.clear();
                operation.finished_ms = Some(crate::reactor::now_ms());
                changed = true;
            }
        }
    }
    if changed { state.revision = revision(); }
    changed
}
impl NativeSettingsStore {
    pub(crate) async fn accept_skill_operation(&self, profile: &str, workflow: &str, parameters: BTreeMap<String, Value>) -> Result<Value> {
        let _writer = self.writer().await;
        let guard = self.state.clone().lock_owned().await;
        let mut next = guard.clone();
        let operations = &mut next.profiles.entry(profile.into()).or_default().skill_operations;
        if let Some(operation) = operations.values().find(|operation| matches!(operation.state.as_str(), "pending" | "running") && operation.workflow == workflow && operation.parameters == parameters) { return Ok(operation.projection()); }
        if operations.values().filter(|operation| matches!(operation.state.as_str(), "pending" | "running")).count() >= PENDING {
            return Err("Too many pending skill operations. Wait for an accepted operation to finish.".into());
        }
        let now = crate::reactor::now_ms();
        operations.retain(|_, operation| operation.finished_ms.is_none_or(|time| time >= now.saturating_sub(RETENTION_MS)));
        while operations.len() >= RETAIN {
            let Some(id) = operations.iter().find(|(_, operation)| operation.finished_ms.is_some()).map(|(id, _)| id.clone()) else { return Err("Too many retained skill operations".into()); };
            operations.remove(&id);
        }
        let id = uuid::Uuid::now_v7().to_string();
        let operation = SkillOperation { id: id.clone(), workflow: workflow.into(), parameters, state: "pending".into(), accepted_ms: now, finished_ms: None, error: None };
        let response = operation.projection();
        operations.insert(id, operation);
        next.revision = revision();
        drop(self.publish_async(guard, next).await?);
        Ok(response)
    }
    pub(crate) async fn skill_operations(&self, profile: &str) -> Value {
        let state = self.state.lock().await;
        let operations = state.profiles.get(profile).map(|profile| profile.skill_operations.values().map(SkillOperation::projection).collect::<Vec<_>>()).unwrap_or_default();
        json!({"operations":operations})
    }
    pub(crate) async fn has_pending_skill_operations(&self) -> bool {
        self.state.lock().await.profiles.values().any(|profile| profile.skill_operations.values().any(|operation| operation.state == "pending"))
    }
    pub(crate) async fn next_skill_operation(&self) -> Result<Option<(String, SkillOperation)>> {
        let _writer = self.writer().await;
        let guard = self.state.clone().lock_owned().await;
        let pending = guard.profiles.iter().flat_map(|(profile, state)| state.skill_operations.values().filter(|operation| operation.state == "pending").map(move |operation| (profile, operation))).min_by_key(|(_, operation)| &operation.id);
        let Some((profile, operation)) = pending else { return Ok(None); };
        let (profile, mut operation) = (profile.clone(), operation.clone());
        operation.state = "running".into();
        let mut next = guard.clone();
        next.profiles.get_mut(&profile).ok_or("Missing skill operation profile")?.skill_operations.insert(operation.id.clone(), operation.clone());
        next.revision = revision();
        drop(self.publish_async(guard, next).await?);
        Ok(Some((profile, operation)))
    }
    pub(crate) async fn finish_skill_operation(&self, profile: &str, id: &str, error: Option<String>) -> Result<()> {
        let _writer = self.writer().await;
        let guard = self.state.clone().lock_owned().await;
        let mut next = guard.clone();
        let operation = next.profiles.get_mut(profile).and_then(|profile| profile.skill_operations.get_mut(id)).ok_or("Missing skill operation")?;
        operation.state = if error.is_some() { "failed" } else { "applied" }.into();
        operation.error = error.map(|error| error.chars().take(2048).collect());
        operation.parameters.clear(); // Source URLs/paths are needed only while pending.
        operation.finished_ms = Some(crate::reactor::now_ms());
        next.revision = revision();
        drop(self.publish_async(guard, next).await?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn accepted_skill_operations_are_durable_ordered_bounded_and_recovered_visibly() {
        let root = tempfile::tempdir().unwrap();
        let store = NativeSettingsStore::open(root.path(), "skill-operations".into()).unwrap();
        for index in 0..PENDING { store.accept_skill_operation("default", "skills.disable", BTreeMap::from([("id".into(), json!(index))])).await.unwrap(); }
        assert!(store.accept_skill_operation("default", "skills.disable", BTreeMap::new()).await.is_err());
        let (_, first) = store.next_skill_operation().await.unwrap().unwrap();
        store.finish_skill_operation("default", &first.id, None).await.unwrap();
        let (_, second) = store.next_skill_operation().await.unwrap().unwrap();
        assert!(first.id < second.id);
        drop(store);
        let recovered = NativeSettingsStore::open(root.path(), "skill-operations".into()).unwrap();
        let status = recovered.skill_operations("default").await;
        assert_eq!(status["operations"].as_array().unwrap().iter().filter(|operation| operation["state"] == "failed").count(), PENDING - 1);
        assert_eq!(status["operations"][0]["state"], "applied");
        assert!(!recovered.has_pending_skill_operations().await);
    }
}
