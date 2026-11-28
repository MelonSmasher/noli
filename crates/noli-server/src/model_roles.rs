//! Read-only, session-fenced view of this machine's effective gateway role routes.
use super::*;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

pub(super) const TOOL: &str = "noli_model_roles";

fn role_view(policy: &noli_gateway::policy::RoutingPolicy, catalog: &noli_gateway::catalog::CatalogProjection) -> Value {
    let overlay = crate::gateway::omp_projection::overlay(policy, catalog, &Default::default());
    let labels = [("default", "Main"), ("smol", "Fast"), ("slow", "Deep thinking"), ("review", "Review"),
        ("council-1", "Council 1"), ("council-2", "Council 2"), ("council-3", "Council 3")];
    let split = |selector: &str| {
        // Prefer exact catalog IDs; ':' can occur inside an ID.
        let exact = catalog.providers.iter().any(|(provider, config)| {
            selector.strip_prefix(provider).and_then(|tail| tail.strip_prefix('/'))
                .is_some_and(|id| config.models.iter().any(|model| model.id == id))
        });
        let (model, thinking) = if exact { (selector, None) } else {
            selector.rsplit_once(':').map_or((selector, None), |(model, effort)| (model, Some(effort)))
        };
        let (provider, model) = model.split_once('/').unwrap_or(("", model));
        (provider.to_owned(), model.to_owned(), thinking.map(str::to_owned))
    };
    let roles = noli_gateway::policy::MODEL_ROLES.iter().map(|name| {
        let selector = overlay["modelRoles"][name].as_str().filter(|value| !value.is_empty());
        let (provider, model, thinking) = selector.map(split).unwrap_or_default();
        let fallbacks = overlay["retry"]["fallbackChains"][name].as_array().into_iter().flatten()
            .filter_map(Value::as_str).map(|value| { let (provider, model, _) = split(value); json!({"provider":provider,"model":model}) }).collect::<Vec<_>>();
        json!({"name":name,"label":labels.iter().find_map(|(key,label)| (*key == *name).then_some(*label)).unwrap_or(name),
            "configured":selector.is_some(),"selector":selector,"provider":if provider.is_empty(){None}else{Some(provider)},
            "model":if model.is_empty(){None}else{Some(model)},"thinking":thinking,"fallbacks":fallbacks})
    }).collect::<Vec<_>>();
    json!({"roles":roles})
}

impl Runtime {
    pub(super) fn consume_model_roles(self: &Arc<Self>, thread: &str, sup: &Supervisor, request: &p::ThreadControlRequest) {
        let cancellation = CancellationToken::new();
        let reserved = {
            let mut state = sup.state.lock();
            if state.reference_calls.len() >= 16 || state.reference_calls.contains_key(&request.id) {
                Err(Failure::conflict("model_roles_busy", "Too many pending scoped reads."))
            } else {
                let generation = state.generation;
                state.reference_calls.insert(request.id.clone(), (request.session.clone(), generation, cancellation.clone()));
                Ok(generation)
            }
        };
        let generation = reserved.as_ref().ok().copied();
        let runtime = self.clone(); let supervisor = self.supervisor(thread);
        let thread = thread.to_owned(); let request = request.clone();
        tokio::spawn(async move {
            let runtime_read = runtime.clone(); let supervisor_read = supervisor.clone();
            let thread_read = thread.clone(); let request_read = request.clone();
            let result = tokio::task::spawn_blocking(move || {
                let generation = reserved?;
                let owner = runtime_read.attachment_owner(&thread_read, &supervisor_read, &request_read.session)?;
                if owner.1 != generation { return Err(Failure::conflict("session_changed", "The requesting session changed.")); }
                if request_read.arguments.as_object().is_none_or(|args| !args.is_empty()) {
                    return Err(Failure::input("model_roles_arguments", "noli_model_roles takes no arguments."));
                }
                let policy = runtime_read.gateway.effective_policy().map_err(|_| Failure::unavailable("gateway.policy_unavailable"))?.policy;
                let now = crate::reactor::now_ms();
                let catalog = runtime_read.gateway.catalog()?.snapshot_with_policy(&policy, now)
                    .map_err(|_| Failure::unavailable("gateway.catalog_unavailable"))?;
                let token = noli_gateway::caller::TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX };
                let projection = catalog.projection(&token, now).map_err(|_| Failure::unavailable("gateway.catalog_unavailable"))?;
                let value = role_view(&policy, &projection);
                if cancellation.is_cancelled() || runtime_read.attachment_owner(&thread_read, &supervisor_read, &request_read.session)? != owner {
                    return Err(Failure::conflict("session_changed", "The requesting session changed while reading roles."));
                }
                Ok(value)
            }).await.unwrap_or_else(|_| Err(Failure::internal("model_roles_read", "Model roles could not be read.")));
            {
                let mut state = supervisor.state.lock();
                if state.reference_calls.get(&request.id).is_some_and(|(session, accepted, _)| session == &request.session && Some(*accepted) == generation) {
                    state.reference_calls.remove(&request.id);
                }
            }
            let (result, is_error) = match result { Ok(value) => (value, false), Err(error) => (json!({"status":"error","error":error.to_ui(&request.id)}), true) };
            let _ = supervisor.agent.execute(p::Operation::ThreadControlReply { request_id: request.id, session: request.session, result, is_error }).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noli_gateway::policy::{ModelRef, RoleName, RoleRoute, RoutingPolicy};

    #[test]
    fn response_uses_machine_routes_and_preserves_unconfigured_councils() {
        let policy = RoutingPolicy {
            roles: [(RoleName::new("slow"), RoleRoute { primary: ModelRef::new("primary:version"), effort: None,
                fallbacks: vec![ModelRef::new("secondary:version")] })].into(),
            ..Default::default()
        };
        let catalog: noli_gateway::catalog::CatalogProjection = serde_json::from_value(json!({"providers":{"noli-test":{
            "api":"openai-completions","protocol":"open_ai_chat","models":[
                {"id":"primary:version","name":"Primary","reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":8192,"maxTokens":512},
                {"id":"secondary:version","name":"Secondary","reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":8192,"maxTokens":512}
            ],"capabilities":{}}},"unavailable":{}})).unwrap();
        let view = role_view(&policy, &catalog);
        let role = |name: &str| view["roles"].as_array().unwrap().iter().find(|role| role["name"] == name).unwrap();
        assert_eq!(role("review")["configured"], true);
        assert_eq!(role("review")["provider"], "noli-test");
        assert_eq!(role("review")["model"], "primary:version");
        assert_eq!(role("review")["fallbacks"], json!([{"provider":"noli-test","model":"secondary:version"}]));
        for name in ["council-1", "council-2", "council-3"] {
            assert_eq!(role(name)["configured"], false);
            assert_eq!(role(name)["selector"], Value::Null);
            assert_eq!(role(name)["fallbacks"], json!([]));
        }
    }
}