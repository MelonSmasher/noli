//! Canonical field paths and fleet/machine precedence over signed replica heads.
use crate::{
    policy::{AccountRule, ModelRule, RoutingPolicy},
    replica::{
        journal,
        ops::{DesiredValue, Operation, PolicyValue},
    },
    store::StoreError,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::collections::BTreeMap;

/// Field paths whose signed operations an older fleet member rejects outright,
/// so this machine writes one only after every member receiving policy has
/// advertised that it accepts them (see the server's policy capability probe).
pub const FLEET_CAPABILITY_FIELDS: &[&str] = &["/api_key_fallback"];

/// Whether journaling `field` (canonical) needs every policy member's capability.
pub fn needs_fleet_capability(field: &str) -> bool {
    FLEET_CAPABILITY_FIELDS.contains(&field)
}

fn pointer_parts(field: &str) -> Option<Vec<String>> {
    let text = field.strip_prefix('/').unwrap_or(field);
    let parts = text
        .split('/')
        .map(|part| part.replace("~1", "/").replace("~0", "~"))
        .collect::<Vec<_>>();
    (!parts.iter().any(|part| part.is_empty() || part.len() > 512) && parts.len() <= 3).then_some(parts)
}

fn encode_pointer(parts: &[String]) -> String {
    format!(
        "/{}",
        parts
            .iter()
            .map(|part| part.replace('~', "~0").replace('/', "~1"))
            .collect::<Vec<_>>()
            .join("/")
    )
}

/// A well-formed canonical field path this version does not know: a setting
/// added by a newer Noli. Its signed operations are kept and projected, never
/// applied, so an upgrade picks them up and older history never stalls on them.
pub fn unknown_field(field: &str) -> bool {
    field_parts(field).is_err()
        && field.starts_with('/')
        && pointer_parts(field).is_some_and(|parts| encode_pointer(&parts) == field)
}

pub fn field_parts(field: &str) -> Result<Vec<String>, StoreError> {
    let parts = pointer_parts(field).ok_or_else(invalid)?;
    let valid = match parts.as_slice() {
        [name] => matches!(
            name.as_str(),
            "schedule"
                | "default_effort"
                | "keep_conversations_together"
                | "switch_models_when"
                | "switch_back"
                | "patience"
                | "image_generation"
                | "auto_compaction"
                | "extended_context"
                | "background_usage_polling"
                | "api_key_fallback"
        ),
        [name, role] if name == "roles" => super::MODEL_ROLES.contains(&role.as_str()),
        [name, _] if name == "models" => true,
        [name, selector] if name == "favorite_models" => {
            crate::catalog::resolve::valid_id(selector) && !selector.contains('*')
        }
        [name, field] if name == "prewalk" => matches!(field.as_str(), "enabled" | "target"),
        [name, field] if name == "auto_model" => matches!(field.as_str(), "enabled" | "default_for_new_threads"),
        [name, _, field] if name == "accounts" => matches!(
            field.as_str(),
            "enabled"
                | "order"
                | "weight"
                | "prefix"
                | "max_concurrent"
                | "monthly_plan_usd"
                | "proxy"
                | "headers"
        ),
        _ => false,
    };
    if !valid {
        return Err(invalid());
    }
    Ok(parts)
}
pub fn canonical_field(field: &str) -> Result<String, StoreError> {
    Ok(encode_pointer(&field_parts(field)?))
}
pub fn private_field(field: &str) -> Result<bool, StoreError> {
    Ok(
        matches!(field_parts(field)?.as_slice(),[name,_,field] if name=="accounts"&&matches!(field.as_str(),"proxy"|"headers")),
    )
}

/// Network settings and non-portable payloads never enter the signed journal.
pub fn local_only(field: &str, desired: &DesiredValue) -> Result<bool, StoreError> {
    Ok(private_field(field)? || matches!(desired, DesiredValue::Set(value) if !portable(value)))
}

/// Keep subsequent resets/edits of a local field on its existing storage path.
pub fn local_edit(
    db: &Connection,
    profile: &str,
    field: &str,
    desired: &DesiredValue,
) -> Result<bool, StoreError> {
    if local_only(field, desired)? {
        return Ok(true);
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM routing_machine_fields WHERE profile=?1 AND field=?2)",
        params![profile, field],
        |row| row.get(0),
    )
    .map_err(db_error)
}
fn invalid() -> StoreError {
    StoreError::Corrupt("Invalid routing setting.".into())
}
fn db(error: impl std::fmt::Display) -> StoreError {
    StoreError::Database(error.to_string())
}
fn encode(value: &impl serde::Serialize) -> Result<Value, StoreError> {
    serde_json::to_value(value).map_err(|_| invalid())
}

pub fn apply(
    policy: &mut RoutingPolicy,
    field: &str,
    desired: &DesiredValue,
) -> Result<(), StoreError> {
    let parts = field_parts(field)?;
    if matches!(desired, DesiredValue::Inherit) {
        return Ok(());
    }
    let mut document = encode(policy)?;
    let defaults = encode(&RoutingPolicy::default())?;
    let value = match desired {
        DesiredValue::Set(value) => Some(value.clone()),
        DesiredValue::Default => match parts.as_slice() {
            [name] => defaults.get(name).cloned(),
            [name, _] if name == "models" => Some(encode(&ModelRule::default())?),
            [name, _] if name == "favorite_models" => Some(Value::Bool(false)),
            [name, field] if matches!(name.as_str(), "prewalk" | "auto_model") => defaults.get(name).and_then(|value| value.get(field)).cloned(),
            [name, _, field] if name == "accounts" => {
                encode(&AccountRule::default())?.get(field).cloned()
            }
            _ => None,
        },
        DesiredValue::Inherit => return Ok(()),
    };
    let mut target = &mut document;
    for (index, part) in parts.iter().enumerate() {
        if index == parts.len() - 1 {
            let object = target.as_object_mut().ok_or_else(invalid)?;
            if let Some(value) = &value {
                object.insert(part.clone(), value.clone());
            } else {
                object.remove(part);
            }
        } else {
            let object = target.as_object_mut().ok_or_else(invalid)?;
            if !object.contains_key(part) {
                let default = if parts[0] == "accounts" && index == 1 {
                    encode(&AccountRule::default())?
                } else {
                    serde_json::json!({})
                };
                object.insert(part.clone(), default);
            }
            target = object.get_mut(part).ok_or_else(invalid)?;
        }
    }
    *policy = serde_json::from_value(document).map_err(|_| invalid())?;
    validate(policy)
}
/// Shared exposed model IDs or named roles, never fuzzy selectors or fallback lists.
pub fn valid_prewalk_target(target: &str) -> bool {
    if let Some(role) = target.strip_prefix('@') {
        return super::MODEL_ROLES.contains(&role);
    }
    crate::catalog::resolve::valid_id(target) && !target.contains('*') && !target.contains(',')
}

pub fn validate(policy: &RoutingPolicy) -> Result<(), StoreError> {
    if policy.default_effort != "auto"
        && policy.default_effort.parse::<crate::canonical::Effort>().is_err()
    {
        return Err(invalid());
    }
    if !valid_prewalk_target(&policy.prewalk.target) { return Err(invalid()); }
    if policy.patience.accounts_per_round == Some(0) {
        return Err(invalid());
    }
    for (pattern, rule) in &policy.models {
        if !crate::catalog::resolve::valid_id(pattern.as_str())
            || rule.alias.as_deref().is_some_and(|alias| {
                !crate::catalog::resolve::valid_id(alias) || alias.contains('*')
            })
        {
            return Err(invalid());
        }
    }
    if policy.favorite_models.keys().any(|selector| {
        !crate::catalog::resolve::valid_id(selector) || selector.contains('*')
    }) {
        return Err(invalid());
    }
    for route in policy.roles.values() {
        if std::iter::once(&route.primary)
            .chain(&route.fallbacks)
            .any(|model| {
                !crate::catalog::resolve::valid_id(model.as_str()) || model.as_str().contains('*')
            })
        {
            return Err(invalid());
        }
    }
    if policy
        .models
        .values()
        .any(|rule| rule.max_concurrent == Some(0))
    {
        return Err(invalid());
    }
    for rule in policy.accounts.values() {
        if rule.weight == 0
            || rule.max_concurrent == Some(0)
            || rule
                .monthly_plan_usd
                .is_some_and(|value| !value.is_finite() || value < 0.0)
            || rule.prefix.as_ref().is_some_and(|prefix| {
                prefix.is_empty() || prefix.contains('/') || prefix.chars().any(char::is_whitespace)
            })
        {
            return Err(invalid());
        }
        if let Some(crate::provider::ProxySpec::Url(url)) = &rule.proxy
            && (!matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h")
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some())
        {
            return Err(invalid());
        }
        for (name, value) in &rule.headers {
            let name = http::header::HeaderName::try_from(name.as_str()).map_err(|_| invalid())?;
            let lower = name.as_str();
            if [
                "authorization",
                "cookie",
                "token",
                "secret",
                "key",
                "proxy",
                "host",
            ]
            .iter()
            .any(|part| lower.contains(part))
                || http::header::HeaderValue::try_from(value.as_str()).is_err()
            {
                return Err(invalid());
            }
        }
    }
    Ok(())
}
/// Private network endpoints must remain local, even in a machine-scoped policy.
fn portable(value: &Value) -> bool {
    match value {
        Value::String(text) => {
            if let Ok(url) = url::Url::parse(text)
                && matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h")
            {
                return portable_endpoint(&url);
            }
            true
        }
        Value::Array(values) => values.iter().all(portable),
        Value::Object(values) => values.values().all(portable),
        _ => true,
    }
}

/// Whether an endpoint has the same public meaning on another fleet machine.
/// Shared by policy storage and custom-account credential replication.
pub fn portable_endpoint(url: &url::Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || !host.contains('.') && !host.contains(':')
    {
        return false;
    }
    match host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => portable_ipv4(ip),
        Ok(std::net::IpAddr::V6(ip)) => ip.to_ipv4_mapped().map_or_else(
            || {
                !ip.is_loopback()
                    && !ip.is_unique_local()
                    && !ip.is_unicast_link_local()
                    && !ip.is_unspecified()
            },
            portable_ipv4,
        ),
        Err(_) => true,
    }
}

fn portable_ipv4(ip: std::net::Ipv4Addr) -> bool {
    !ip.is_private() && !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified()
}
fn valid_profile(profile: &str) -> bool {
    profile == "fleet"
        || profile.strip_prefix("machine:").is_some_and(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        })
}

pub fn validate_edit(profile: &str, field: &str, desired: &DesiredValue) -> Result<(), StoreError> {
    if !valid_profile(profile) {
        return Err(invalid());
    }
    if profile == "fleet" && local_only(field, desired)? {
        return Err(StoreError::Corrupt(
            "This setting is available on one machine only.".into(),
        ));
    }
    apply(&mut RoutingPolicy::default(), field, desired)
}

/// A newer machine's signed edit of a field this version does not know: only
/// its shape is checked. It is never applied here, and never authored here.
pub fn validate_unknown_edit(profile: &str, field: &str, desired: &DesiredValue) -> Result<(), StoreError> {
    if !valid_profile(profile)
        || !unknown_field(field)
        || matches!(desired, DesiredValue::Set(value) if !portable(value))
    {
        return Err(invalid());
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct SettingsSnapshot {
    pub policy: RoutingPolicy,
    pub overrides: Vec<(String, String)>,
    pub conflicts: Vec<crate::replica::ops::PolicyConflict>,
}
/// Conflicting values do not silently pick a writer. The lower scope remains effective.
fn head_value(heads: &[Operation]) -> Result<Option<DesiredValue>, StoreError> {
    let mut winner = None;
    for head in heads {
        let value: PolicyValue =
            serde_json::from_value(head.payload.clone()).map_err(|_| invalid())?;
        if let Some(prior) = &winner {
            if prior != &value.desired {
                return Ok(None);
            }
        } else {
            winner = Some(value.desired);
        }
    }
    Ok(winner)
}
pub fn snapshot(db: &Connection, machine: &str) -> Result<SettingsSnapshot, StoreError> {
    snapshot_edit(db, machine, None)
}

/// Shared defaults only. An empty machine identity cannot occur in a signed
/// machine profile, so no machine overrides or private fields are selected.
pub fn snapshot_fleet(db: &Connection) -> Result<SettingsSnapshot, StoreError> {
    snapshot(db, "")
}

/// Dry-run the exact layered projection without journal or revision writes.
pub fn snapshot_edit(
    db: &Connection,
    machine: &str,
    edit: Option<(&str, &str, &DesiredValue)>,
) -> Result<SettingsSnapshot, StoreError> {
    let baseline: Option<String> = db
        .query_row(
            "SELECT policy_json FROM routing_policy_baseline WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    let mut policy = baseline
        .map(|json| serde_json::from_str(&json).map_err(|_| invalid()))
        .transpose()?
        .unwrap_or_default();
    let profile = format!("machine:{machine}");
    let mut query=db.prepare("SELECT DISTINCT profile,key FROM replica_policy_heads WHERE profile='fleet' OR profile=?1 ORDER BY (profile!='fleet'),key").map_err(db_error)?;
    let mut fields = query
        .query_map([&profile], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    if let Some((scope, field, desired)) = edit
        && (scope == "fleet" || scope == profile)
        && !local_edit(db, scope, field, desired)?
    {
        if !fields
            .iter()
            .any(|entry| entry.0 == scope && entry.1 == field)
        {
            fields.push((scope.into(), field.into()));
        }
        fields.sort_by(|a, b| (a.0 != "fleet", &a.1).cmp(&(b.0 != "fleet", &b.1)));
    }
    let mut overrides = Vec::new();
    for (scope, field) in fields {
        // A newer machine's setting waits, projected, for this machine to know it.
        if unknown_field(&field) {
            continue;
        }
        if scope == profile && local_edit(db, &scope, &field, &DesiredValue::Inherit)? {
            continue;
        }
        let heads = journal::candidates(db, &scope, &field).map_err(db_error)?;
        let desired = if let Some((target, key, desired)) = edit
            && target == scope
            && key == field
            && !local_edit(db, target, key, desired)?
        {
            Some(desired.clone())
        } else {
            head_value(&heads)?
        };
        if let Some(desired) = desired {
            validate_edit(&scope, &field, &desired)?;
            if scope == profile && !matches!(desired, DesiredValue::Inherit) {
                overrides.push((field.clone(), machine.into()));
            }
            apply(&mut policy, &field, &desired)?;
        }
    }
    let mut query = db
        .prepare(
            "SELECT field,desired_json FROM routing_machine_fields WHERE profile=?1 ORDER BY field",
        )
        .map_err(db_error)?;
    let mut private = query
        .query_map([&profile], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(db_error)?
        .map(|row| {
            let (field, json) = row.map_err(db_error)?;
            Ok((
                field,
                serde_json::from_str::<DesiredValue>(&json).map_err(|_| invalid())?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>, StoreError>>()?;
    if let Some((scope, field, desired)) = edit
        && scope == profile
        && local_edit(db, scope, field, desired)?
    {
        private.insert(field.into(), desired.clone());
    }
    for (field, desired) in private {
        apply(&mut policy, &field, &desired)?;
        if !matches!(desired, DesiredValue::Inherit) {
            overrides.push((field, machine.into()));
        }
    }
    let conflicts = journal::policy_conflicts(db)
        .map_err(db_error)?
        .into_iter()
        .filter(|conflict| (conflict.profile == "fleet" || conflict.profile == profile) && !unknown_field(&conflict.field))
        .collect();
    Ok(SettingsSnapshot {
        policy,
        overrides,
        conflicts,
    })
}
fn db_error(error: impl std::fmt::Display) -> StoreError {
    db(error)
}

/// Materialize one machine's document for existing catalog/AuthService/OMP consumers.
pub fn materialize(
    db: &Connection,
    machine: &str,
    force_revision: bool,
) -> Result<RoutingPolicy, StoreError> {
    let policy = snapshot(db, machine)?.policy;
    let json = serde_json::to_string(&policy).map_err(|_| invalid())?;
    db.execute(
        "UPDATE policies SET policy_json=?1,revision=revision+1 WHERE policy_json!=?1 OR ?2",
        params![json, force_revision],
    )
    .map_err(db_error)?;
    Ok(policy)
}
/// Individual account edits feed the same field-path representation, not a second policy.
pub fn account_fields(
    account: &crate::ids::AccountId,
    rule: &AccountRule,
) -> Result<BTreeMap<String, Value>, StoreError> {
    let Value::Object(fields) = encode(rule)? else {
        return Err(invalid());
    };
    fields
        .into_iter()
        .map(|(field, value)| {
            Ok((
                canonical_field(&format!("/accounts/{}/{field}", account.as_str()))?,
                value,
            ))
        })
        .collect()
}
