//! Model applicability of the window identities emitted by provider parsers.
use crate::provider::ProviderFamily;

/// Whether a reported window can constrain this upstream model. Shared windows
/// always apply. Unknown labels remain applicable: absence of scope evidence is
/// not evidence of spare capacity. This only filters routing inputs; observations
/// and their account-level display/metrics remain intact.
///
/// Uses borrowed slices/iterators only, with no allocation or catalog access.
pub fn applies_to_model(family: ProviderFamily, model: &str, window: &str) -> bool {
    match family {
        ProviderFamily::Anthropic => {
            // Claude Code 2.1.317 calls the native 7d_oi bucket "Fable limit".
            // The usage endpoint also emits legacy family buckets and scoped
            // display names, e.g. `weekly_scoped Fable`.
            let Some(scope) = claude_scope(window) else { return true };
            claude_applies(model, scope)
        }
        ProviderFamily::Gemini => {
            // `model:` can also precede an opaque bucketId or a fallback index.
            // Only an actual Gemini identity proves model-specific scope. Do
            // not invent version/family sharing between distinct modelIds.
            match window.strip_prefix("model:") {
                Some(scope) if scope.starts_with("gemini-") && model.starts_with("gemini-") => scope == model,
                _ => true,
            }
        }
        ProviderFamily::OpenAi => {
            if let Some(scope) = native_codex_model(window) { return model == scope; }
            if window.starts_with("model:") { return true; }
            // Native usage keys use '/', periodic probes historically used '_',
            // and x-codex-* response header names use '-'. Unqualified primary
            // and secondary windows describe the shared subscription allowance.
            let scope = ["/primary", "/secondary", "_primary", "_secondary", "-primary", "-secondary"]
                .into_iter().find_map(|suffix| window.strip_suffix(suffix));
            match scope {
                Some(scope) if openai_model(scope) && openai_model(model) => model_prefix(model, scope),
                Some(scope) if scope.eq_ignore_ascii_case("spark") && openai_model(model) => {
                    model.split('-').any(|part| part == "spark")
                }
                // Other limit_name/metered_feature values describe features or
                // pools, not necessarily models (e.g. code-review, spark-feature).
                _ => true,
            }
        }
        _ => true,
    }
}

/// Explicit native association keeps the bucket identity independent of its model.
/// Malformed/ambiguous labels are conservatively shared, never guessed as scopes.
fn native_codex_model(window: &str) -> Option<&str> {
    let rest = window.strip_prefix("model:")?;
    let (model, rest) = rest.split_once("/limit:")?;
    let (limit, window) = rest.split_once('/')?;
    if model.is_empty() || limit.is_empty()
        || model.contains(['/', ':']) || limit.contains(['/', ':'])
        || !matches!(window, "primary" | "secondary" | "spend-control") {
        return None;
    }
    Some(model)
}

fn claude_scope(window: &str) -> Option<&str> {
    match window {
        "7d_oi" => Some("Fable"),
        "7d_opus" => Some("Opus"),
        "7d_sonnet" => Some("Sonnet"),
        _ => window.strip_prefix("weekly_scoped "),
    }
}

/// Probe display names and response-header names can describe one allowance.
pub(crate) fn window_key(family: ProviderFamily, window: &str) -> &str {
    if family == ProviderFamily::Anthropic && let Some(scope) = claude_scope(window) {
        if scope.eq_ignore_ascii_case("Fable") { return "weekly_scoped Fable"; }
        if scope.eq_ignore_ascii_case("Opus") { return "weekly_scoped Opus"; }
        if scope.eq_ignore_ascii_case("Sonnet") { return "weekly_scoped Sonnet"; }
    }
    window
}

/// Aggregate admission cannot establish that a separate model allowance reset.
pub(crate) fn model_specific(family: ProviderFamily, window: &str) -> bool {
    match family {
        ProviderFamily::Anthropic => claude_scope(window).is_some(),
        ProviderFamily::Gemini => window.starts_with("model:gemini-"),
        ProviderFamily::OpenAi => native_codex_model(window).is_some()
            || (!window.starts_with("model:") && ["/primary", "/secondary", "_primary", "_secondary", "-primary", "-secondary"]
                .into_iter().filter_map(|suffix| window.strip_suffix(suffix))
                .any(|scope| openai_model(scope) || scope.eq_ignore_ascii_case("spark"))),
        _ => false,
    }
}

fn openai_model(value: &str) -> bool {
    value.strip_prefix("gpt-").is_some_and(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit))
        || value.strip_prefix('o').is_some_and(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit))
}

fn model_prefix(model: &str, scope: &str) -> bool {
    model == scope || model.strip_prefix(scope).is_some_and(|suffix| suffix.starts_with('-'))
}

fn tokens(value: &str) -> impl Iterator<Item = &str> + Clone {
    value.split(|c: char| c == '-' || c == '.' || c == '_' || c.is_ascii_whitespace())
        .filter(|part| !part.is_empty())
}

fn number(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn claude_family(value: &str) -> Option<&str> {
    // Covers current claude-sonnet-4-6 and historical claude-3-5-sonnet
    // identities without substring matches (Fable is not Fablet).
    tokens(value).find(|part| !part.eq_ignore_ascii_case("claude") && !number(part))
}

fn claude_applies(model: &str, scope: &str) -> bool {
    let (Some(model_family), Some(scope_family)) = (claude_family(model), claude_family(scope)) else {
        return true;
    };
    if !["opus", "sonnet", "haiku", "fable", "mythos"].into_iter()
        .any(|known| scope_family.eq_ignore_ascii_case(known)) {
        return true;
    }
    // Unrecognized display qualifiers do not establish a scope mapping.
    if tokens(scope).any(|part| !part.eq_ignore_ascii_case("claude")
        && !part.eq_ignore_ascii_case(scope_family) && !number(part)) {
        return true;
    }
    if !model_family.eq_ignore_ascii_case(scope_family) {
        return false;
    }
    // Display names may include a version (Sonnet 4.6). Compare complete numeric
    // components, not string prefixes: 4.6 must not match 4.60. Date/latest
    // aliases keep the same leading version components, as in the catalog.
    let mut version = tokens(model).filter(|part| number(part));
    tokens(scope).filter(|part| number(part)).all(|part| version.next() == Some(part))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_codex_scope_keeps_model_identity_and_limit_identity_independent() {
        let family=ProviderFamily::OpenAi;
        let first="model:gpt-6.1-sol/limit:pool-a/primary";
        let second="model:gpt-6.1-sol/limit:pool-b/primary";
        assert_ne!(window_key(family,first),window_key(family,second));
        for key in [first,second,"model:gpt-6.1-sol/limit:paid/spend-control"] {
            assert!(model_specific(family,key));
            assert!(applies_to_model(family,"gpt-6.1-sol",key));
            assert!(!applies_to_model(family,"gpt-6.1-sol-preview",key));
            assert_eq!(window_key(family,key),key);
        }
        for key in ["model:gpt-6.1-sol/limit:/primary","model:gpt-6.1-sol/limit:a/forged/primary"] {
            assert!(!model_specific(family,key));
            assert!(applies_to_model(family,"gpt-6-astra",key));
        }
    }
}
