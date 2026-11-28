//! The shared role inheritance chain for execution, internal callers and OMP projection.
use super::{ModelRef, RoleName, RoleRoute, RoutingPolicy};

/// Try an explicit role first, then its fixed ancestors, without inferring vendor models.
/// Readiness is caller-scoped: excluded and unavailable models do not win the chain.
pub fn resolve_role<'a>(
    policy: &'a RoutingPolicy,
    role: &RoleName,
    mut ready: impl FnMut(&ModelRef) -> bool,
) -> Option<&'a RoleRoute> {
    if !super::MODEL_ROLES.contains(&role.as_str()) { return None; }
    let names = match role.as_str() {
        "title" | "commit" => [role.as_str(), "smol", "default"],
        "review" => ["review", "slow", "default"],
        "council-1" | "council-2" | "council-3" => [role.as_str(); 3],
        "default" => ["default", "default", "default"],
        _ => [role.as_str(), "default", "default"],
    };
    let mut previous = None;
    for name in names {
        if previous == Some(name) {
            continue;
        }
        previous = Some(name);
        if let Some(route) = policy
            .roles
            .iter()
            .find_map(|(key, route)| (key.as_str() == name).then_some(route))
            && ready(&route.primary)
        {
            return Some(route);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    fn route(model: &str) -> RoleRoute {
        RoleRoute {
            primary: ModelRef::new(model),
            effort: None,
            fallbacks: Vec::new(),
        }
    }
    #[test]
    fn fixed_chain_skips_unready_roles_and_never_escapes_scope() {
        let policy = RoutingPolicy {
            roles: [
                ("title", "title-model"),
                ("commit", "commit-model"),
                ("smol", "small-model"),
                ("default", "default-model"),
            ]
            .into_iter()
            .map(|(name, model)| (RoleName::new(name), route(model)))
            .collect(),
            ..Default::default()
        };
        let pick = |role: &str, allowed: &[&str]| {
            resolve_role(&policy, &RoleName::new(role), |model| {
                allowed.contains(&model.as_str())
            })
            .map(|route| route.primary.as_str())
        };
        assert_eq!(
            pick("title", &["title-model", "small-model", "default-model"]),
            Some("title-model")
        );
        for role in ["title", "commit"] {
            assert_eq!(
                pick(role, &["small-model", "default-model"]),
                Some("small-model")
            );
            assert_eq!(pick(role, &["default-model"]), Some("default-model"));
            assert_eq!(pick(role, &[]), None);
        }
        assert_eq!(
            pick("judge", &["small-model", "default-model"]),
            Some("default-model")
        );
        assert_eq!(pick("other", &["small-model", "default-model"]), None);
        assert_eq!(pick("default", &["small-model"]), None);
    }

    #[test]
    fn review_uses_slow_but_council_never_inherits_another_role() {
        let mut policy = RoutingPolicy::default();
        for (name, model) in [("default", "main"), ("slow", "deep"), ("review", "reviewer")] {
            policy.roles.insert(RoleName::new(name), route(model));
        }
        for (allowed, expected) in [
            (vec!["reviewer", "deep", "main"], Some("reviewer")),
            (vec!["deep", "main"], Some("deep")),
            (vec!["main"], Some("main")),
            (vec![], None),
        ] {
            assert_eq!(resolve_role(&policy, &RoleName::new("review"), |model| allowed.contains(&model.as_str())).map(|route| route.primary.as_str()), expected);
        }
        for role in ["council-1", "council-2", "council-3"] {
            assert!(resolve_role(&policy, &RoleName::new(role), |_| true).is_none());
            policy.roles.insert(RoleName::new(role), route(role));
            assert_eq!(resolve_role(&policy, &RoleName::new(role), |_| true).unwrap().primary.as_str(), role);
            assert!(resolve_role(&policy, &RoleName::new(role), |_| false).is_none());
        }
    }
}
