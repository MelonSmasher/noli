//! Human-safe policy views over signed, field-level desired settings.
use super::GatewayService;
use crate::runtime::{Failure, Result};
use noli_gateway::{
    accounts::AccountStore,
    policy::{self, settings},
    replica::{self, DesiredValue, PolicyValue},
    store::StoreError,
};
use noli_ui_api::gateway::*;

fn storage(_: StoreError) -> Failure {
    Failure::unavailable("gateway.policy_unavailable")
}
fn invalid() -> Failure {
    Failure::input("gateway.policy_invalid", "Choose a valid routing setting.")
}
fn conflict() -> StoreError {
    StoreError::Corrupt("Policy changed; refresh before saving.".into())
}
/// The UI names machines by transport, so "this machine" resolves to its Gateway identity here.
fn resolve(service: &GatewayService, scope: PolicyScope) -> Result<(PolicyScope, String)> {
    let scope = match scope {
        PolicyScope::ThisMachine => {
            PolicyScope::Machine(service.auth()?.accounts.origin.to_string())
        }
        other => other,
    };
    let profile = match &scope {
        PolicyScope::Machine(machine) => format!("machine:{machine}"),
        PolicyScope::Fleet | PolicyScope::ThisMachine => "fleet".into(),
    };
    Ok((scope, profile))
}
fn scope(profile: &str) -> PolicyScope {
    profile
        .strip_prefix("machine:")
        .map_or(PolicyScope::Fleet, |id| PolicyScope::Machine(id.into()))
}
fn edit_parts(edit: PolicyEdit) -> std::result::Result<(String, DesiredValue), StoreError> {
    let (field, desired) = match edit {
        PolicyEdit::Set { field, value } => (field, DesiredValue::Set(value)),
        PolicyEdit::Inherit { field } => (field, DesiredValue::Inherit),
        PolicyEdit::Default { field } => (field, DesiredValue::Default),
    };
    Ok((settings::canonical_field(&field)?, desired))
}
fn policy_dto(policy: &policy::RoutingPolicy) -> Result<RoutingPolicyDto> {
    let mut value = serde_json::to_value(policy).map_err(|_| invalid())?;
    if let Some(accounts) = value
        .get_mut("accounts")
        .and_then(serde_json::Value::as_object_mut)
    {
        for account in accounts.values_mut() {
            if let Some(rule) = account.as_object_mut() {
                rule.remove("proxy");
                rule.remove("headers");
            }
        }
    }
    serde_json::from_value(value).map_err(|_| invalid())
}
fn label(desired: &DesiredValue, model_label: &impl Fn(&str) -> String) -> String {
    match desired {
        DesiredValue::Default => "Default".into(),
        DesiredValue::Inherit => "Inherited".into(),
        DesiredValue::Set(serde_json::Value::Bool(value)) => {
            if *value { "On" } else { "Off" }.into()
        }
        DesiredValue::Set(serde_json::Value::String(value)) => match value.as_str() {
            "expiring_soonest" => "Expiring soonest".into(),
            "balanced" => "Balanced".into(),
            "take_turns" => "Take turns".into(),
            "one_at_a_time" => "One at a time".into(),
            "subscriptions_first" => "Subscriptions first".into(),
            "save_for_later" => "Save for later".into(),
            "lowest_cost" => "Lowest cost".into(),
            "fastest" => "Fastest".into(),
            "your_order" => "Your order".into(),
            "enabled" => "Images enabled".into(),
            "disabled" => "Images disabled".into(),
            "endpoints_only" => "Image endpoints only".into(),
            "passthrough" => "Explicit image tools only".into(),
            "when_available" => "When available".into(),
            "never" => "Never".into(),
            _ => value.clone(),
        },
        DesiredValue::Set(serde_json::Value::Number(value)) => value.to_string(),
        DesiredValue::Set(serde_json::Value::Object(value)) => {
            if let Some(primary) = value.get("primary").and_then(serde_json::Value::as_str) {
                let mut parts = vec![model_label(primary)];
                if let Some(effort) = value.get("effort").and_then(serde_json::Value::as_str) {
                    parts.push(format!("{} effort", effort.replace('_', " ")));
                }
                if let Some(fallbacks) =
                    value.get("fallbacks").and_then(serde_json::Value::as_array)
                    && !fallbacks.is_empty()
                {
                    parts.push(format!(
                        "then {}",
                        fallbacks
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(model_label)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                return parts.join(" · ");
            }
            if value.is_empty() {
                return "No custom settings".into();
            }
            value
                .iter()
                .map(|(key, value)| {
                    format!(
                        "{}: {}",
                        key.replace('_', " "),
                        label(&DesiredValue::Set(value.clone()), model_label)
                    )
                })
                .collect::<Vec<_>>()
                .join("; ")
        }
        DesiredValue::Set(serde_json::Value::Array(values)) => {
            if values.is_empty() {
                "None".into()
            } else {
                values
                    .iter()
                    .map(|value| label(&DesiredValue::Set(value.clone()), model_label))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
        DesiredValue::Set(serde_json::Value::Null) => "None".into(),
    }
}
async fn view(
    service: &GatewayService,
    snapshot: noli_gateway::ledger::store::PolicySnapshot,
    settings: settings::SettingsSnapshot,
    requested_scope: PolicyScope,
    catalog: &noli_gateway::catalog::Catalog,
) -> Result<PolicyView> {
    let accounts = service.store().map_err(storage)?.list();
    let labels = super::rpc_usage::Labels::load(service).await?;
    let suggested=service.store().map_err(storage)?.read(|db| {
        let mut query=db.prepare("SELECT s.role FROM routing_role_suggestions s JOIN replica_policy_heads h ON h.author=s.author AND h.seq=s.seq WHERE h.profile='fleet'").map_err(|error|StoreError::Database(error.to_string()))?;
        query.query_map([],|row|row.get::<_,String>(0)).map_err(|error|StoreError::Database(error.to_string()))?.collect::<std::result::Result<std::collections::BTreeSet<_>,_>>().map_err(|error|StoreError::Database(error.to_string()))
    }).await.map_err(storage)?;
    let now = crate::reactor::now_ms();
    let token = noli_gateway::caller::TokenScope {
        models: None,
        budget_usd_micros: None,
        expires_ms: i64::MAX,
    };
    let model_label = |selector: &str| {
        catalog
            .resolve(selector, &token, now)
            .ok()
            .and_then(|entries| entries.first())
            .map_or_else(|| selector.to_owned(), |entry| entry.name.clone())
    };
    let roles = policy::MODEL_ROLES.iter().copied().map(policy::RoleName::new).collect::<Vec<_>>();
    let preview = roles
        .into_iter()
        .map(|role| {
            let route = policy::resolve_role(&snapshot.policy, &role, |model| {
                catalog
                    .resolve(model.as_str(), &token, now)
                    .is_ok_and(|entries| !entries.is_empty())
            });
            let unavailable = snapshot.policy.roles.get(&role).is_some_and(|explicit| {
                catalog
                    .resolve(explicit.primary.as_str(), &token, now)
                    .is_err()
            }) || (route.is_none() && !snapshot.policy.roles.is_empty());
            let unavailable_label = || {
                let mut chain = Vec::new();
                policy::resolve_role(&snapshot.policy, &role, |model| {
                    if snapshot
                        .policy
                        .roles
                        .get(&role)
                        .is_none_or(|explicit| &explicit.primary != model)
                    {
                        chain.push(model_label(model.as_str()));
                    }
                    false
                });
                format!(
                    "{} has no available model; falls back to {}",
                    role.as_str().replace('_', " "),
                    if chain.is_empty() {
                        "none configured".into()
                    } else {
                        chain.join(" → ")
                    }
                )
            };
            RolePreview {
                suggested: route.is_some_and(|route| {
                    snapshot.policy.roles.iter().any(|(name, value)| {
                        std::ptr::eq(value, route) && suggested.contains(name.as_str())
                    })
                }),
                role_label: role.as_str().replace('_', " "),
                model_label: if unavailable {
                    unavailable_label()
                } else {
                    route.map_or_else(
                        || "Not available".into(),
                        |route| model_label(route.primary.as_str()),
                    )
                },
                account_label: route
                    .and_then(|route| catalog.resolve(route.primary.as_str(), &token, now).ok())
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| accounts.iter().find(|account| account.id == entry.account))
                    .map(|account| account.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                fallback_labels: route.map_or_else(Vec::new, |route| {
                    route
                        .fallbacks
                        .iter()
                        .map(|model| model_label(model.as_str()))
                        .collect()
                }),
            }
        })
        .collect();
    let conflicts = settings
        .conflicts
        .into_iter()
        .filter(|entry| !settings::private_field(&entry.field).unwrap_or(true))
        .map(|entry| {
            let options = entry
                .candidates
                .into_iter()
                .map(|op| {
                    let value: PolicyValue =
                        serde_json::from_value(op.payload).map_err(|_| invalid())?;
                    Ok(PolicyConflictOption {
                        value_label: label(&value.desired, &model_label),
                        author_label: labels.machine(&op.id.author),
                        author_machine: op.id.author,
                        sequence: op.id.seq,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(PolicyConflict {
                field: entry.field,
                scope: scope(&entry.profile),
                options,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let fleet = service.store().map_err(storage)?.read(|db| {
        settings::snapshot_fleet(db).map(|snapshot| snapshot.policy)
    }).await.map_err(storage)?;
    Ok(PolicyView {
        revision: snapshot.revision,
        policy: policy_dto(&snapshot.policy)?,
        fleet_policy: policy_dto(&fleet)?,
        scope: requested_scope,
        overrides: settings
            .overrides
            .into_iter()
            .filter(|(field, _)| !settings::private_field(field).unwrap_or(true))
            .map(|(field, machine)| PolicyOverride {
                field,
                machine_label: labels.machine(&machine),
            })
            .collect(),
        conflicts,
        preview,
    })
}
fn snapshot(
    db: &rusqlite::Connection,
    machine: &str,
    edit: Option<(&str, &str, &DesiredValue)>,
) -> std::result::Result<
    (
        noli_gateway::ledger::store::PolicySnapshot,
        settings::SettingsSnapshot,
    ),
    StoreError,
> {
    let settings = settings::snapshot_edit(db, machine, edit)?;
    let (id, revision) = db
        .query_row("SELECT id,revision FROM policies", [], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(|error| StoreError::Database(error.to_string()))?;
    let snapshot = noli_gateway::ledger::store::PolicySnapshot {
        id: noli_gateway::ids::PolicyId::new(id),
        revision: u64::try_from(revision).map_err(|_| StoreError::Closed)?,
        policy: settings.policy.clone(),
    };
    Ok((snapshot, settings))
}
pub(super) async fn handle_get(service: &GatewayService) -> Result<PolicyView> {
    handle_get_scoped(service, PolicyScope::ThisMachine).await
}
pub(super) async fn handle_get_scoped(
    service: &GatewayService,
    requested_scope: PolicyScope,
) -> Result<PolicyView> {
    super::routing::refresh(service).await?;
    let (requested_scope, _) = resolve(service, requested_scope)?;
    let machine = match &requested_scope {
        PolicyScope::Fleet => String::new(),
        PolicyScope::Machine(machine) => machine.clone(),
        PolicyScope::ThisMachine => unreachable!("scope was resolved"),
    };
    let deferred = !machine.is_empty() && machine != service.auth()?.accounts.origin.as_str();
    let deferred_machine = machine.clone();
    let store = service.store().map_err(storage)?.clone();
    let catalog_store = service.catalog()?.clone();
    let (snapshot, settings, catalog) = tokio::task::spawn_blocking(move || {
        let (snapshot, settings) =
            store.read_blocking(move |db| snapshot(db, &machine, None))?;
        let catalog = if deferred {
            noli_gateway::catalog::Catalog::default()
        } else {
            catalog_store
                .snapshot_with_policy(&snapshot.policy, crate::reactor::now_ms())
                .map_err(|_| StoreError::Closed)?
        };
        Ok::<_, StoreError>((snapshot, settings, catalog))
    })
    .await
    .map_err(|_| invalid())?
    .map_err(storage)?;
    let mut result = view(service, snapshot, settings, requested_scope, &catalog).await?;
    if deferred {
        let labels = super::rpc_usage::Labels::load(service).await?;
        result.preview.push(RolePreview {
            suggested: false,
            role_label: "Routing settings".into(),
            model_label: format!("Will apply when {} is online", labels.machine(&deferred_machine)),
            account_label: String::new(),
            fallback_labels: Vec::new(),
        });
    }
    Ok(result)
}
/// Policy members, by Gateway author, that have not advertised that they
/// accept gated policy fields (`settings::FLEET_CAPABILITY_FIELDS`). An older
/// member rejects such an operation and would stop receiving this machine's
/// replication, so none is written until every member has answered.
fn missing_policy_capability(
    db: &rusqlite::Connection,
    authority: &replica::Authority,
    known: &std::collections::BTreeMap<String, bool>,
) -> std::result::Result<Vec<String>, StoreError> {
    let mut missing = Vec::new();
    // Appending would install default grants for new members first; count them.
    replica::domains::offer_defaults(db, authority, crate::reactor::now_ms())
        .map_err(|error| StoreError::Database(error.to_string()))?;
    for (transport, member) in &authority.members {
        let receives = replica::domains::has_grant(db, transport, replica::Domain::Policy)
            .map_err(|error| StoreError::Database(error.to_string()))?;
        if receives && known.get(transport) != Some(&true) {
            missing.push(member.author.clone());
        }
    }
    Ok(missing)
}
pub(super) async fn handle_set(
    service: &GatewayService,
    expected: u64,
    requested_scope: PolicyScope,
    edit: PolicyEdit,
) -> Result<PolicyView> {
    let (requested_scope, profile) = resolve(service, requested_scope)?;
    let (field, desired) = edit_parts(edit.clone()).map_err(|_| invalid())?;
    settings::validate_edit(&profile, &field, &desired).map_err(|_| invalid())?;
    // Preview the target scope, not this machine's unchanged document.
    handle_preview(service, requested_scope.clone(), edit.clone()).await?;
    let replica = service.replica()?.clone();
    let capable = if settings::needs_fleet_capability(&field) {
        Some((replica.policy_capable(), super::rpc_usage::Labels::names(service).await?))
    } else {
        None
    };
    tokio::task::spawn_blocking(move ||replica.policy_transaction(move |db,authority,signer| {
        let current:i64=db.query_row("SELECT revision FROM policies",[],|row|row.get(0)).map_err(|error|StoreError::Database(error.to_string()))?;
        if u64::try_from(current).ok()!=Some(expected){return Err(conflict());}
        let target=profile.strip_prefix("machine:").unwrap_or(&authority.local_author);
        settings::snapshot_edit(db,target,Some((&profile,&field,&desired)))?;
        if settings::local_edit(db, &profile, &field, &desired)? {
            if profile!=format!("machine:{}",authority.local_author){return Err(conflict());}
            let tx=db.transaction().map_err(|error|StoreError::Database(error.to_string()))?;
            tx.execute("INSERT INTO routing_machine_fields(profile,field,desired_json) VALUES (?1,?2,?3) ON CONFLICT(profile,field) DO UPDATE SET desired_json=excluded.desired_json",rusqlite::params![profile,field,serde_json::to_string(&desired).map_err(|_|conflict())?]).map_err(|error|StoreError::Database(error.to_string()))?;
            settings::materialize(&tx,&authority.local_author,true)?;
            tx.commit().map_err(|error|StoreError::Database(error.to_string()))?;
        }else{
            if let Some((capable, labels)) = capable {
                let known = capable.lock().clone();
                let missing = missing_policy_capability(db, authority, &known)?;
                if !missing.is_empty() {
                    let names = missing.iter().map(|author| labels.machine(author)).collect::<Vec<_>>().join(", ");
                    return Err(StoreError::Corrupt(format!(
                        "{names} must be online and running the latest Noli before this setting can change. Until then, every machine keeps its current setting."
                    )));
                }
            }
            policy::replicate::append(db,authority,signer,profile,field,desired,crate::reactor::now_ms()).map_err(|_|conflict())?;
        }
        Ok(())
    })).await.map_err(|_|invalid())?.map_err(|error|match error{StoreError::Corrupt(message)=>Failure::input("gateway.policy_conflict",message),other=>storage(other)})?;
    refresh(service).await?;
    handle_get_scoped(service, requested_scope).await
}
pub(super) async fn handle_resolve(
    service: &GatewayService,
    field: String,
    choose: ConflictChoice,
) -> Result<PolicyView> {
    let field = settings::canonical_field(&field).map_err(|_| invalid())?;
    let replica = service.replica()?.clone();
    let capable = settings::needs_fleet_capability(&field).then(|| replica.policy_capable());
    let resolved_scope = tokio::task::spawn_blocking(move || {
        replica.policy_transaction(move |db, authority, signer| {
            if let Some(capable) = capable {
                let known = capable.lock().clone();
                if !missing_policy_capability(db, authority, &known)?.is_empty() {
                    return Err(conflict());
                }
            }
            let id = replica::OpId {
                author: choose.author_machine,
                seq: choose.sequence,
            };
            let op = replica::journal::operation(db, &id)
                .map_err(|_| conflict())?
                .ok_or_else(conflict)?;
            if op.domain != replica::Domain::Policy || op.key != field {
                return Err(conflict());
            }
            let value: PolicyValue = serde_json::from_value(op.payload).map_err(|_| conflict())?;
            let heads =
                replica::journal::candidates(db, &value.profile, &field).map_err(|_| conflict())?;
            if heads.len() < 2 || !heads.iter().any(|head| head.id == id) {
                return Err(conflict());
            }
            let resolved_scope = scope(&value.profile);
            policy::replicate::append(
                db,
                authority,
                signer,
                value.profile,
                field,
                value.desired,
                crate::reactor::now_ms(),
            )
            .map_err(|_| conflict())?;
            Ok(resolved_scope)
        })
    })
    .await
    .map_err(|_| invalid())?
    .map_err(storage)?;
    refresh(service).await?;
    handle_get_scoped(service, resolved_scope).await
}
pub(super) async fn refresh(service: &GatewayService) -> Result<()> {
    super::routing::refresh(service).await?;
    let view = handle_get(service).await?;
    service.publish(GatewayItem::Policy(view));
    Ok(())
}

pub(super) async fn handle_preview(
    service: &GatewayService,
    requested_scope: PolicyScope,
    edit: PolicyEdit,
) -> Result<PolicyView> {
    let (requested_scope, profile) = resolve(service, requested_scope)?;
    let (field, desired) = edit_parts(edit).map_err(|_| invalid())?;
    settings::validate_edit(&profile, &field, &desired).map_err(|_| invalid())?;
    let store = service.store().map_err(storage)?.clone();
    let catalog = service.catalog()?.clone();
    let local = service.auth()?.accounts.origin.clone();
    let machine = match &requested_scope {
        PolicyScope::Machine(machine) => machine.clone(),
        PolicyScope::Fleet => String::new(),
        PolicyScope::ThisMachine => local.to_string(),
    };
    // Discovery is local; another machine's roles are validated on that machine.
    let deferred = !machine.is_empty() && machine != local.as_str();
    let preview_machine = machine.clone();
    let (snapshot, settings, catalog) = tokio::task::spawn_blocking(move || {
        let (snapshot, settings, changed_roles) = store.read_blocking(move |db| {
            let before = settings::snapshot(db, &preview_machine)?.policy;
            let (snapshot, settings) =
                snapshot(db, &preview_machine, Some((&profile, &field, &desired)))?;
            let mut changed_roles = policy::RoutingPolicy::default();
            if let [section, role] = settings::field_parts(&field)?.as_slice()
                && section == "roles"
            {
                let role = policy::RoleName::new(role);
                if let Some(route) = snapshot.policy.roles.get(&role)
                    && before.roles.get(&role) != Some(route)
                {
                    changed_roles.roles.insert(role, route.clone());
                }
            }
            Ok((snapshot, settings, changed_roles))
        })?;
        let catalog = if deferred {
            noli_gateway::catalog::Catalog::default()
        } else {
            let now = crate::reactor::now_ms();
            let catalog = catalog
                .snapshot_with_policy(&snapshot.policy, now)
                .map_err(|_| StoreError::Corrupt("This model or role is unavailable.".into()))?;
            catalog
                .validate_roles(
                    &changed_roles,
                    &noli_gateway::caller::TokenScope {
                        models: None,
                        budget_usd_micros: None,
                        expires_ms: i64::MAX,
                    },
                    now,
                )
                .map_err(|_| StoreError::Corrupt("This model or role is unavailable.".into()))?;
            catalog
        };
        Ok::<_, StoreError>((snapshot, settings, catalog))
    })
    .await
    .map_err(|_| invalid())?
    .map_err(|_| invalid())?;
    let mut result = view(service, snapshot, settings, requested_scope, &catalog).await?;
    if deferred {
        let labels = super::rpc_usage::Labels::load(service).await?;
        result.preview.push(RolePreview {
            suggested: false,
            role_label: "Routing settings".into(),
            model_label: format!("Will apply when {} is online", labels.machine(&machine)),
            account_label: String::new(),
            fallback_labels: Vec::new(),
        });
    }
    Ok(result)
}
