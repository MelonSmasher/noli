//! Noli's private overrides and signed fleet preferences share the native store.
//! Desired state is durable before Core projection; the acknowledgement follows it.
use std::collections::{BTreeMap, BTreeSet};
use base64::Engine;
use noli_core::{CommandId, Core, DecidedEvent, ServerSettings};
use noli_ui_api::{PreferenceCandidate, PreferenceChange, PreferenceDesired, PreferenceEntry, PreferenceKey as Key, PreferenceScope, PreferenceSource, PreferenceValue as Val, PreferencesApply, PreferencesSnapshot};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use crate::native_settings::{NativeSettingsStore, State};
use crate::native_sync::DesiredValue;

type Result<T, E = String> = std::result::Result<T, E>;
pub(crate) const PROFILE: &str = "noli.preferences";
const REMOTE_PREFIX: &str = "remote_branch.";
const REGISTRATION_PREFIX: &str = "forge_registration.";
const DISPATCHER_PREFIX: &str = "task_dispatcher.";
const COORDINATOR_PREFIX: &str = "task_coordinator.";
const CI_INPUT_PREFIX: &str = "ci_input_policy.";
const MACHINE_ICON_PREFIX: &str = "machine_icon.";
pub(crate) const PUBLIC_GITHUB_ORIGIN: &str = "https://github.com";
pub(crate) const NOLI_GITHUB_CLIENT_ID: &str = "Iv23linMoFlGrb6yib4T";
/// Public slug of the bundled GitHub App registration ("Noli Tasks", developed by
/// MelonSmasher). Evidence, 2026-10-17: `https://github.com/login/oauth/authorize?client_id=Iv23linMoFlGrb6yib4T`
/// shows "Sign in to GitHub to continue to Noli Tasks", and `https://github.com/apps/noli-tasks`
/// is "About Noli Tasks"; GitHub App names are unique and the slug derives from the name.
/// (`gh api /user/installations` needs a GitHub App user token, so it could not list it.)
pub(crate) const NOLI_GITHUB_APP_SLUG: &str = "noli-tasks";
const PUBLIC_GITLAB_ORIGIN: &str = "https://gitlab.com";
const NOLI_GITLAB_CLIENT_ID: &str = "4c8d9694c5e88b08e0f795ce008c385cb7a277bc4841dfdc9837830a3afc1735";
const NOLI_GITLAB_REDIRECT_URI: &str = "http://127.0.0.1:48901/oauth/gitlab/callback";

#[derive(Debug, thiserror::Error)]
pub(crate) enum PreferenceApplyError {
    #[error("Preferences changed elsewhere; reload before saving.")]
    Stale,
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Storage(String),
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct PreferencesState {
    // None retains a managed repository key without overriding its fleet value.
    local: BTreeMap<String, Option<PreferenceDesired>>,
    migrated: bool,
    #[serde(default)]
    ci_input_policies_migrated: bool,
    revision: u64,
    projected: Option<u64>,
}

pub(crate) fn fixed_keys() -> [Key; 12] {
    [Key::DefaultWorkspace, Key::SubmodulePolicy, Key::AutoSettleOnMerge,
        Key::AutoSettleOnClose, Key::AutoSettleAfterDays, Key::RefreshIntervalSecs,
        Key::WorktreeOnDelete, Key::WorktreeAfterDays, Key::WorktreeOnMerge,
        Key::WorktreeUnchanged, Key::TaskDismissal, Key::IssueFilters]
}

pub(crate) fn encode_key(key: &Key) -> Result<String> {
    Ok(match key {
        Key::DefaultWorkspace => "default_workspace".into(),
        Key::SubmodulePolicy => "submodule_policy".into(),
        Key::AutoSettleOnMerge => "auto_settle_on_merge".into(),
        Key::AutoSettleOnClose => "auto_settle_on_close".into(),
        Key::AutoSettleAfterDays => "auto_settle_after_days".into(),
        Key::RefreshIntervalSecs => "refresh_interval_secs".into(),
        Key::WorktreeOnDelete => "worktree_on_delete".into(),
        Key::WorktreeAfterDays => "worktree_after_days".into(),
        Key::WorktreeOnMerge => "worktree_on_merge".into(),
        Key::WorktreeUnchanged => "worktree_unchanged".into(),
        Key::TaskDismissal => "task_dismissal".into(),
        Key::IssueFilters => "issue_filters".into(),
        Key::MachineIcon { machine } => {
            if machine.is_empty() || machine.len() > 256
                || !machine.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            { return Err("Choose a bounded persistent server identity for the machine icon.".into()); }
            format!("{MACHINE_ICON_PREFIX}{machine}")
        },
        Key::TaskDispatcher { repository } => format!("{DISPATCHER_PREFIX}{}", encode_repository(repository)?.strip_prefix(REMOTE_PREFIX).ok_or("Invalid repository key.")?),
        Key::RemoteBranch { repository } => encode_repository(repository)?,
        Key::TaskCoordinator { repository } => {
            noli_core::task_coordination::repository_key(repository).map_err(|error| error.to_string())?;
            let mut repository = repository.clone();
            if let noli_ui_api::StableRepositoryId::Github { node_id, .. } = &mut repository.id { node_id.clear(); }
            let json = serde_json::to_vec(&repository).map_err(|error| error.to_string())?;
            format!("{COORDINATOR_PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json))
        },
        Key::CiInputPolicy { repository, account } => {
            validate_ci_input_key(repository, account)?;
            let json = serde_json::to_vec(&(repository, account)).map_err(|error| error.to_string())?;
            let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json);
            if encoded.len() > 12_000 { return Err("CI input preference key is too long.".into()); }
            format!("{CI_INPUT_PREFIX}{encoded}")
        },
        Key::ForgeRegistration { origin } => {
            if origin.0.len() > 4096 || !origin.0.starts_with("https://")
                || !noli_forge::origins::default_origin(noli_ui_api::ForgeKind::Gitlab, &origin.0)
                    .is_ok_and(|canonical| canonical.id == *origin)
            { return Err("Choose a canonical HTTPS forge deployment for public registration.".into()); }
            format!("{REGISTRATION_PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&origin.0))
        },
    })
}

fn encode_repository(repository: &str) -> Result<String> {
    // Match RemoteLocation::key's Unicode lowercase without allocating another key.
    // These are logical keys: explicit ports and .git suffixes can be legitimate.
    if repository.is_empty() || repository.len() > 2048 || repository.trim() != repository
        || repository.starts_with('/') || repository.starts_with('~')
        || repository.contains("://") || repository.contains('@')
        || !repository.contains('/') || repository.contains(['?', '#'])
        || repository.as_bytes().get(1..3) == Some(b":/")
        || !repository.chars().eq(repository.chars().flat_map(char::to_lowercase))
        || repository.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        || repository.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
        return Err("Choose a normalized, credential-free repository identity.".into());
    }
    Ok(format!("{REMOTE_PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(repository)))
}

pub(crate) fn is_machine_icon_key(key: &str) -> bool { key.starts_with(MACHINE_ICON_PREFIX) }

/// Fleet machine icons ride Gateway pairing; every other fleet preference needs
/// the explicit settings-sync group. Legacy icon operations in the settings
/// journal stay verifiable history but no longer decide an icon.
fn fleet_journal<'a>(state: &'a State, key: &Key) -> Option<&'a crate::native_sync::NativeSyncState> {
    if matches!(key, Key::MachineIcon { .. }) { state.machine_icon_journal() } else { Some(&state.sync) }
}

pub(crate) fn decode_key(key: &str) -> Result<Key> {
    if let Some(machine) = key.strip_prefix(MACHINE_ICON_PREFIX) {
        let value = Key::MachineIcon { machine: machine.into() };
        if encode_key(&value)? != key { return Err("Noncanonical machine icon key.".into()); }
        return Ok(value);
    }
    if let Some(encoded) = key.strip_prefix(CI_INPUT_PREFIX) {
        if encoded.len() > 12_000 { return Err("CI input preference key is too long.".into()); }
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded)
            .map_err(|_| "Invalid CI input preference key.")?;
        let (repository, account) = serde_json::from_slice(&bytes).map_err(|_| "Invalid CI input binding.")?;
        let value = Key::CiInputPolicy { repository, account };
        if encode_key(&value)? != key { return Err("Noncanonical CI input preference key.".into()); }
        return Ok(value);
    }
    if let Some(encoded) = key.strip_prefix(COORDINATOR_PREFIX) {
        if encoded.len() > 8192 { return Err("Coordinator preference key is too long.".into()); }
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded)
            .map_err(|_| "Invalid coordinator preference key.")?;
        let repository = serde_json::from_slice(&bytes).map_err(|_| "Invalid coordinator repository.")?;
        let value = Key::TaskCoordinator { repository };
        if encode_key(&value)? != key { return Err("Noncanonical coordinator preference key.".into()); }
        return Ok(value);
    }
    if let Some(encoded) = key.strip_prefix(DISPATCHER_PREFIX) {
        let decoded = decode_key(&format!("{REMOTE_PREFIX}{encoded}"))?;
        let Key::RemoteBranch { repository } = decoded else { return Err("Invalid dispatcher repository key.".into()); };
        return Ok(Key::TaskDispatcher { repository });
    }
    if let Some(encoded) = key.strip_prefix(REGISTRATION_PREFIX) {
        if encoded.len() > 5462 { return Err("Forge registration preference key is too long.".into()); }
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded)
            .map_err(|_| "Invalid forge registration preference key.")?;
        let key_value = Key::ForgeRegistration { origin: noli_ui_api::ForgeOriginId(String::from_utf8(bytes)
            .map_err(|_| "Invalid forge registration preference key.")?) };
        if encode_key(&key_value)? != key { return Err("Noncanonical forge registration preference key.".into()); }
        return Ok(key_value);
    }
    if let Some(encoded) = key.strip_prefix(REMOTE_PREFIX) {
        if encoded.len() > 2731 { return Err("Repository preference key is too long.".into()); }
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded)
            .map_err(|_| "Invalid repository preference key.")?;
        let key_value = Key::RemoteBranch { repository: String::from_utf8(bytes).map_err(|_| "Invalid repository preference key.")? };
        if encode_key(&key_value)? != key { return Err("Noncanonical repository preference key.".into()); }
        return Ok(key_value);
    }
    Ok(match key {
        "default_workspace" => Key::DefaultWorkspace,
        "submodule_policy" => Key::SubmodulePolicy,
        "auto_settle_on_merge" => Key::AutoSettleOnMerge,
        "auto_settle_on_close" => Key::AutoSettleOnClose,
        "auto_settle_after_days" => Key::AutoSettleAfterDays,
        "refresh_interval_secs" => Key::RefreshIntervalSecs,
        "worktree_on_delete" => Key::WorktreeOnDelete,
        "worktree_after_days" => Key::WorktreeAfterDays,
        "worktree_on_merge" => Key::WorktreeOnMerge,
        "worktree_unchanged" => Key::WorktreeUnchanged,
        "task_dismissal" => Key::TaskDismissal,
        "issue_filters" => Key::IssueFilters,
        _ => return Err("Unknown Noli preference.".into()),
    })
}

fn default_value(key: &Key) -> Val {
    match key {
        Key::DefaultWorkspace => Val::DefaultWorkspace(noli_ui_api::default_workspace()),
        Key::SubmodulePolicy => Val::SubmodulePolicy(noli_ui_api::SubmodulePolicy::default()),
        Key::AutoSettleOnMerge => Val::AutoSettleOnMerge(true),
        Key::AutoSettleOnClose => Val::AutoSettleOnClose(true),
        Key::AutoSettleAfterDays => Val::AutoSettleAfterDays(None),
        Key::RefreshIntervalSecs => Val::RefreshIntervalSecs(60),
        Key::WorktreeOnDelete => Val::WorktreeOnDelete(false),
        Key::WorktreeAfterDays => Val::WorktreeAfterDays(None),
        Key::WorktreeOnMerge => Val::WorktreeOnMerge(false),
        Key::WorktreeUnchanged => Val::WorktreeUnchanged(false),
        Key::TaskDismissal => Val::TaskDismissal(120),
        Key::IssueFilters => Val::IssueFilters(Vec::new()),
        Key::MachineIcon { .. } => Val::MachineIcon(None),
        Key::TaskDispatcher { .. } => Val::TaskDispatcher(noli_ui_api::TaskDispatcherPolicy::default()),
        Key::RemoteBranch { .. } => Val::RemoteBranch(None),
        Key::TaskCoordinator { .. } => Val::TaskCoordinator(None),
        Key::CiInputPolicy { .. } => Val::CiInputPolicy(noli_ui_api::ForgeCiInputPolicy::default()),
        Key::ForgeRegistration { origin } if origin.0 == PUBLIC_GITHUB_ORIGIN => Val::ForgeRegistration(Some(noli_ui_api::ForgePublicRegistration::Github {
            client_id: NOLI_GITHUB_CLIENT_ID.into(),
        })),
        Key::ForgeRegistration { origin } if origin.0 == PUBLIC_GITLAB_ORIGIN => Val::ForgeRegistration(Some(noli_ui_api::ForgePublicRegistration::Gitlab {
            client_id: NOLI_GITLAB_CLIENT_ID.into(), redirect_uri: NOLI_GITLAB_REDIRECT_URI.into(),
        })),
        Key::ForgeRegistration { .. } => Val::ForgeRegistration(None),
    }
}

fn remote_ref(reference: &str) -> bool {
    reference.len() <= 4096 && reference.strip_prefix("refs/remotes/").is_some_and(|rest| rest.split_once('/').is_some())
        && !reference.ends_with('.') && !reference.contains("..") && !reference.contains("@{")
        && !reference.chars().any(|c| c.is_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
        && reference.split('/').all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

fn validate_value(key: &Key, value: &Val) -> Result<()> {
    let expected = if matches!(key, Key::ForgeRegistration { .. }) {
        std::mem::discriminant(&Val::ForgeRegistration(None))
    } else { std::mem::discriminant(&default_value(key)) };
    if expected != std::mem::discriminant(value) {
        return Err("Preference value does not match its field.".into());
    }
    let valid = match value {
        Val::DefaultWorkspace(value) => *value != noli_ui_api::WorkspaceKind::Temporary,
        Val::AutoSettleAfterDays(Some(days)) => *days > 0,
        Val::WorktreeAfterDays(Some(days)) => (1..=3650).contains(days),
        Val::RefreshIntervalSecs(seconds) => *seconds <= 86_400,
        Val::TaskDismissal(seconds) => [0, 30, 120, 300, 900, 3600].contains(seconds),
        Val::RemoteBranch(Some(reference)) => remote_ref(reference),
        Val::ForgeRegistration(Some(registration)) => valid_registration(registration),
        Val::TaskDispatcher(policy) => policy.validate().is_ok(),
        Val::TaskCoordinator(Some(selection)) => noli_core::task_coordination::validate_selection(selection).is_ok(),
        Val::CiInputPolicy(policy) => noli_forge::ci_actions::validate_policy(policy).is_ok(),
        Val::IssueFilters(filters) => filters.len() <= 30 && filters.iter().all(|filter| !filter.name.trim().is_empty()
            && filter.name.len() <= 80 && !filter.name.chars().any(char::is_control) && filter.query.validate().is_ok())
            && filters.iter().enumerate().all(|(i, filter)| filters[..i].iter().all(|previous| previous.name != filter.name)),
        _ => true,
    };
    if valid { Ok(()) } else { Err("Preference value is outside the supported range.".into()) }
}

fn validate_ci_input_key(repository: &noli_ui_api::ForgeRepositoryRef, account: &noli_ui_api::ForgeAccountId) -> Result<()> {
    let id = repository.id.provider_id();
    let account_bytes = account.0.as_bytes();
    // Match the native handle's canonical decimal IDs and account UUID grammar.
    let native_id = !id.is_empty() && id.len() <= 40 && id.bytes().all(|byte| byte.is_ascii_digit())
        && !id.starts_with('0');
    let native_account = account_bytes.len() == 36 && account_bytes.iter().enumerate().all(|(index, byte)| match index {
        8 | 13 | 18 | 23 => *byte == b'-', _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(byte),
    });
    let node = match &repository.id {
        noli_ui_api::StableRepositoryId::Github { node_id, .. } => !node_id.is_empty() && node_id.len() <= 2048 && !node_id.chars().any(char::is_control),
        noli_ui_api::StableRepositoryId::Gitlab { .. } => true,
    };
    if !native_id || !native_account || !node || repository.origin.0.len() > 4096
        || !repository.origin.0.starts_with("https://")
        || !noli_forge::origins::default_origin(repository.id.provider(), &repository.origin.0)
            .is_ok_and(|origin| origin.id == repository.origin)
    { return Err("Choose an exact native repository and canonical acting account for CI inputs.".into()); }
    Ok(())
}

fn valid_registration(registration: &noli_ui_api::ForgePublicRegistration) -> bool {
    use noli_ui_api::ForgePublicRegistration;
    let client_id = match registration {
        ForgePublicRegistration::Github { client_id } => {
            return !client_id.is_empty() && client_id.len() <= 256
                && client_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'));
        },
        ForgePublicRegistration::Gitlab { client_id, redirect_uri } => {
            // This native controlling client binds an exact IPv4 loopback port.
            // It never advertises the credential owner's remote localhost.
            let Ok(url) = reqwest::Url::parse(redirect_uri) else { return false; };
            if redirect_uri.len() > 4096 || redirect_uri.contains('\\')
                || url.as_str() != redirect_uri || url.scheme() != "http"
                || url.host_str() != Some("127.0.0.1") || !url.port().is_some_and(|port| port != 0)
                || !url.username().is_empty() || url.password().is_some()
                || url.query().is_some() || url.fragment().is_some()
                || redirect_uri.bytes().any(|byte| byte.is_ascii_control())
            { return false; }
            client_id
        },
    };
    !client_id.is_empty() && client_id.len() <= 4096 && client_id.bytes().all(|byte| byte.is_ascii_graphic())
}

pub(crate) fn validate_operation(key: &str, desired: &DesiredValue) -> Result<()> {
    let key = decode_key(key)?;
    if matches!(key, Key::IssueFilters) { return Err("Saved issue filters are local preferences, not fleet operations.".into()); }
    match desired {
        DesiredValue::Set(value) => validate_value(&key, &serde_json::from_value::<Val>(value.clone()).map_err(|_| "Invalid typed Noli preference.")?),
        DesiredValue::Default => Ok(()),
        DesiredValue::Inherit => Err("Fleet inheritance must use a Default operation.".into()),
    }
}

fn desired(value: &DesiredValue) -> Result<PreferenceDesired> {
    match value {
        DesiredValue::Set(value) => Ok(PreferenceDesired::Set(serde_json::from_value(value.clone()).map_err(|_| "Invalid persisted preference value.")?)),
        DesiredValue::Default => Ok(PreferenceDesired::Default),
        DesiredValue::Inherit => Err("Invalid persisted fleet inheritance.".into()),
    }
}

fn resolve(key: &Key, desired: PreferenceDesired) -> Val {
    match desired {
        PreferenceDesired::Set(Val::ForgeRegistration(Some(registration))) if !valid_registration(&registration) => Val::ForgeRegistration(None),
        PreferenceDesired::Set(value) => value,
        PreferenceDesired::Default => default_value(key),
    }
}

fn effective_value(key: &Key, local: Option<PreferenceDesired>, fleet: Option<PreferenceDesired>, conflict: bool) -> (Val, PreferenceSource) {
    if let Some(local) = local { (resolve(key, local), PreferenceSource::ThisMachine) }
    else if conflict {
        let value = if matches!(key, Key::ForgeRegistration { .. }) { Val::ForgeRegistration(None) } else { default_value(key) };
        (value, PreferenceSource::Conflict)
    }
    else if let Some(fleet) = fleet { (resolve(key, fleet), PreferenceSource::Fleet) }
    else { (default_value(key), PreferenceSource::Default) }
}

fn entry(state: &State, key: Key) -> Result<PreferenceEntry> {
    let encoded = encode_key(&key)?;
    let candidates: Vec<_> = fleet_journal(state, &key).map(|journal| journal.candidates(PROFILE, &encoded)).unwrap_or_default().into_iter().map(|op| {
        Ok(PreferenceCandidate { author: op.id.author.clone(), sequence: op.id.sequence, desired: desired(&op.desired)? })
    }).collect::<Result<_>>()?;
    let conflict = candidates.first().is_some_and(|first| candidates.iter().any(|candidate| candidate.desired != first.desired));
    let fleet = if conflict { None } else { candidates.first().map(|candidate| candidate.desired.clone()) };
    let local = state.preferences.local.get(&encoded).cloned().flatten();
    let (effective, source) = effective_value(&key, local.clone(), fleet.clone(), conflict);
    Ok(PreferenceEntry { default_value: default_value(&key), key, effective, source, local, fleet, candidates, conflict })
}

fn entries(state: &State) -> Result<Vec<PreferenceEntry>> {
    let mut keys: BTreeSet<_> = fixed_keys().into_iter().collect();
    for origin in [PUBLIC_GITHUB_ORIGIN, PUBLIC_GITLAB_ORIGIN] {
        keys.insert(Key::ForgeRegistration { origin: noli_ui_api::ForgeOriginId(origin.into()) });
    }
    let settings = state.sync.operations.values().filter(|op| op.profile_id == PROFILE && !is_machine_icon_key(&op.key)).map(|op| &op.key);
    let icons = state.machine_icon_journal().into_iter().flat_map(|journal| journal.operations.values()).filter(|op| op.profile_id == PROFILE && is_machine_icon_key(&op.key)).map(|op| &op.key);
    for encoded in state.preferences.local.keys().chain(settings).chain(icons) {
        keys.insert(decode_key(encoded)?);
    }
    keys.into_iter().map(|key| entry(state, key)).collect()
}

fn snapshot(state: &State) -> Result<PreferencesSnapshot> {
    Ok(PreferencesSnapshot {
        revision: state.preferences.revision.to_string(),
        entries: entries(state)?,
        // Includes native application status so a background materialization
        // result reaches the UI through this existing change stream.
        sync: crate::native_settings::sync_status(state),
        machine_icon_sync: crate::native_settings::machine_icon_sync_status(state),
        pending: state.preferences.projected != Some(state.preferences.revision),
    })
}

pub(crate) fn received(state: &mut State) {
    state.preferences.revision = state.preferences.revision.wrapping_add(1);
}

fn project_value<T: PartialEq>(current: &mut T, next: T) -> bool {
    if *current == next { return false; }
    *current = next;
    true
}

fn project(settings: &mut ServerSettings, entry: &PreferenceEntry) -> bool {
    match &entry.effective {
        Val::DefaultWorkspace(value) => project_value(&mut settings.default_workspace, *value),
        Val::SubmodulePolicy(value) => project_value(&mut settings.submodule_policy, *value),
        Val::AutoSettleOnMerge(value) => project_value(&mut settings.auto_settle_on_merge, *value),
        Val::AutoSettleOnClose(value) => project_value(&mut settings.auto_settle_on_close, *value),
        Val::AutoSettleAfterDays(value) => project_value(&mut settings.auto_settle_after_days, *value),
        Val::RefreshIntervalSecs(value) => project_value(&mut settings.refresh_interval_secs, *value),
        Val::WorktreeOnDelete(value) => project_value(&mut settings.storage_cleanup.worktree_on_delete, *value),
        Val::WorktreeAfterDays(value) => project_value(&mut settings.storage_cleanup.worktree_after_days, *value),
        Val::WorktreeOnMerge(value) => project_value(&mut settings.storage_cleanup.worktree_on_merge, *value),
        Val::WorktreeUnchanged(value) => project_value(&mut settings.storage_cleanup.worktree_unchanged, *value),
        Val::TaskDismissal(seconds) => {
            if settings.task_dismissal.as_ref().map_or(120, |value| value.seconds) == *seconds { return false; }
            settings.task_dismissal = Some(noli_ui_api::TaskDismissalPreference { seconds: *seconds });
            true
        }
        Val::RemoteBranch(reference) => {
            let Key::RemoteBranch { repository } = &entry.key else { return false; };
            if let Some(reference) = reference {
                if settings.remote_branch_preferences.get(repository).is_some_and(|current| current.reference == *reference) { return false; }
                settings.remote_branch_preferences.insert(repository.clone(), noli_ui_api::RemoteBranchPreference { reference: reference.clone() });
                true
            } else { settings.remote_branch_preferences.remove(repository).is_some() }
        }
        // Registration is read from this causal store, never an unsynced Core field.
        Val::ForgeRegistration(_) | Val::IssueFilters(_) | Val::TaskDispatcher(_) | Val::TaskCoordinator(_) | Val::CiInputPolicy(_) | Val::MachineIcon(_) => false,
    }
}

fn migrate_ci_input_policies(state: &mut State, persisted: Option<&Value>) {
    if state.preferences.ci_input_policies_migrated { return; }
    let mut seen = BTreeSet::new();
    let mut skipped = 0;
    if let Some(rows) = persisted.and_then(|saved| saved.get("ci_input_policies")).and_then(Value::as_array) {
        for row in rows {
            let Ok(binding) = serde_json::from_value::<noli_ui_api::ForgeCiPolicyBinding>(row.clone()) else {
                skipped += 1;
                continue;
            };
            let key = Key::CiInputPolicy { repository: binding.repository, account: binding.account };
            let Ok(encoded) = encode_key(&key) else { skipped += 1; continue; };
            // The old lookup selected the first exact binding. Never let a later
            // duplicate expand that choice, or replace restored causal desired state.
            if !seen.insert(encoded.clone()) || state.preferences.local.contains_key(&encoded)
                || state.sync.operations.values().any(|op| op.profile_id == PROFILE && op.key == encoded) { continue; }
            let value = Val::CiInputPolicy(binding.policy);
            if validate_value(&key, &value).is_err() { skipped += 1; continue; }
            state.preferences.local.insert(encoded, Some(PreferenceDesired::Set(value)));
        }
    }
    if skipped != 0 { tracing::warn!(count = skipped, "Skipped invalid legacy CI input policies"); }
    // Persist even an empty import. Core is a projection after this boundary and
    // cannot become a new source of machine-local choices on a later restart.
    state.preferences.ci_input_policies_migrated = true;
}

impl NativeSettingsStore {
    pub(crate) async fn task_coordinator_preference(&self, repository: &noli_ui_api::ForgeRepositoryRef) -> Result<PreferenceEntry> {
        let state = self.state.lock().await;
        entry(&state, Key::TaskCoordinator { repository: repository.clone() })
    }
    pub(crate) async fn task_dispatcher_policy(&self, repository: &str) -> Result<noli_ui_api::TaskDispatcherPolicy> {
        let state = self.state.lock().await;
        let value = entry(&state, Key::TaskDispatcher { repository: repository.into() })?;
        let Val::TaskDispatcher(policy) = value.effective else { return Err("Invalid dispatcher preference.".into()); };
        Ok(policy)
    }

    /// CI authority comes from adopted native desired state, not its Core projection.
    pub(crate) fn ci_input_policy(&self, repository: &noli_ui_api::ForgeRepositoryRef,
        account: &noli_ui_api::ForgeAccountId) -> Result<noli_ui_api::ForgeCiInputPolicy> {
        self.with_ci_input_policy(repository, account, |policy| policy)
    }

    /// The callback is synchronous. Hold the existing state lock through a final
    /// policy comparison and Core approval claim, then release it before transport.
    /// Busy state fails closed rather than waiting while another owner holds Core.
    pub(crate) fn with_ci_input_policy<T>(&self, repository: &noli_ui_api::ForgeRepositoryRef,
        account: &noli_ui_api::ForgeAccountId, use_policy: impl FnOnce(noli_ui_api::ForgeCiInputPolicy) -> T) -> Result<T> {
        let key = Key::CiInputPolicy { repository: repository.clone(), account: account.clone() };
        let encoded = encode_key(&key)?;
        let state = self.state.try_lock().map_err(|_| "CI input preferences are busy; refresh before continuing.")?;
        let local = state.preferences.local.get(&encoded).cloned().flatten();
        let (fleet, conflict) = if local.is_some() { (None, false) } else {
            let heads = state.sync.candidates(PROFILE, &encoded);
            let first = heads.first().map(|head| desired(&head.desired)).transpose()?;
            let mut conflict = false;
            if let Some(first) = &first {
                for head in heads.iter().skip(1) {
                    if desired(&head.desired)? != *first { conflict = true; break; }
                }
            }
            (first, conflict)
        };
        let (effective, _) = effective_value(&key, local, fleet, conflict);
        let Val::CiInputPolicy(policy) = effective else { return Err("Invalid CI input preference.".into()); };
        Ok(use_policy(policy))
    }

    pub(crate) async fn forge_login_configuration(&self, origin: &noli_ui_api::ForgeOrigin) -> Result<noli_ui_api::ForgeLoginConfiguration> {
        let state = self.state.lock().await;
        let entry = entry(&state, Key::ForgeRegistration { origin: origin.id.clone() })?;
        let Val::ForgeRegistration(registration) = entry.effective else { return Err("Invalid public registration preference.".into()); };
        Ok(noli_ui_api::ForgeLoginConfiguration {
            origin: origin.id.clone(), provider: origin.provider,
            revision: format!("{}:{}", origin.revision, state.preferences.revision),
            registration, source: entry.source, conflict: entry.conflict,
        })
    }

    pub(crate) async fn preferences_pending(&self) -> bool {
        let state = self.state.lock().await;
        state.preferences.migrated && state.preferences.projected != Some(state.preferences.revision)
    }
    /// Runtime construction owns this store before workers can receive changes.
    pub(crate) fn preferences_initialize(&self, core: &Core, persisted: Option<&Value>) -> Result<()> {
        let _writer = self.writer.try_lock().map_err(|_| "Preferences are busy during startup.")?;
        let mut guard = self.state.try_lock().map_err(|_| "Preferences are busy during startup.")?;
        self.migrate_preferences_locked(&mut guard, persisted)?;
        self.project_preferences_locked(&mut guard, core, true, &mut |_| {})?;
        Ok(())
    }
    pub(crate) async fn preferences_snapshot(&self) -> Result<PreferencesSnapshot> {
        let guard = self.state.lock().await;
        snapshot(&guard)
    }

    /// Callers hold the runtime's profile gate through desired write and projection.
    pub(crate) async fn preferences_apply(&self, request: PreferencesApply) -> Result<(), PreferenceApplyError> {
        if request.edits.is_empty() || request.edits.len() > 256 { return Err(PreferenceApplyError::Invalid("Submit between 1 and 256 preference edits.".into())); }
        let _writer = self.writer().await;
        let guard = self.state.clone().lock_owned().await;
        if request.expected != guard.preferences.revision.to_string() { return Err(PreferenceApplyError::Stale); }
        if !guard.preferences.migrated { return Err(PreferenceApplyError::Storage("Preference migration has not completed.".into())); }
        if request.scope == PreferenceScope::Fleet {
            for edit in &request.edits {
                if matches!(edit.key, Key::MachineIcon { .. }) {
                    if guard.machine_icon_journal().is_none() {
                        return Err(PreferenceApplyError::Invalid("Pair this machine with another Noli server before sharing machine icons.".into()));
                    }
                } else if guard.sync.group_id.is_none() {
                    return Err(PreferenceApplyError::Invalid("Authorize a settings-sync group before editing fleet preferences.".into()));
                }
            }
        }
        let mut next = guard.clone();
        let mut keys = BTreeSet::new();
        for edit in request.edits {
            if matches!(edit.key, Key::IssueFilters) && request.scope != PreferenceScope::ThisMachine {
                return Err(PreferenceApplyError::Invalid("Save issue filters on this machine only.".into()));
            }
            let key = encode_key(&edit.key).map_err(PreferenceApplyError::Invalid)?;
            if !keys.insert(key.clone()) { return Err(PreferenceApplyError::Invalid("A preference may be edited only once per request.".into())); }
            let value = match edit.change {
                PreferenceChange::Set(value) => { validate_value(&edit.key, &value).map_err(PreferenceApplyError::Invalid)?; Some(PreferenceDesired::Set(value)) }
                PreferenceChange::Default => Some(PreferenceDesired::Default),
                PreferenceChange::Inherit if request.scope == PreferenceScope::Fleet => Some(PreferenceDesired::Default),
                PreferenceChange::Inherit => None,
            };
            match request.scope {
                PreferenceScope::ThisMachine => {
                    if value.is_some() || matches!(&edit.key, Key::RemoteBranch { .. } | Key::TaskDispatcher { .. } | Key::CiInputPolicy { .. }) {
                        next.preferences.local.insert(key, value);
                    } else {
                        next.preferences.local.remove(&key);
                    }
                }
                PreferenceScope::Fleet => {
                    let desired = match value {
                        Some(PreferenceDesired::Set(value)) => DesiredValue::Set(serde_json::to_value(value).map_err(|_| PreferenceApplyError::Storage("Cannot encode preference.".into()))?),
                        _ => DesiredValue::Default,
                    };
                    // Repeated saves need no operation unless they resolve competing heads.
                    let icon = matches!(edit.key, Key::MachineIcon { .. });
                    let journal = if icon { next.machine_icon_journal_mut().ok_or_else(|| PreferenceApplyError::Invalid("This machine is not paired.".into()))? } else { &mut next.sync };
                    let heads = journal.candidates(PROFILE, &key);
                    if heads.is_empty() || heads.iter().any(|op| op.desired != desired) {
                        journal.append(PROFILE, &key, desired).map_err(PreferenceApplyError::Storage)?;
                        // Icons have no projection; this machine has applied its own choice.
                        if icon { journal.acknowledge_all(); }
                    }
                }
            }
        }
        let icons_changed = next.machine_icon_journal().map(|journal| journal.replication_revision) != guard.machine_icon_journal().map(|journal| journal.replication_revision);
        if next.preferences.local != guard.preferences.local || next.sync.replication_revision != guard.sync.replication_revision || icons_changed {
            received(&mut next);
        }
        // Serialization, atomic replacement and fsync run on the blocking pool.
        self.publish_async(guard, next).await.map(drop).map_err(PreferenceApplyError::Storage)
    }

    /// Import only fields present in the saved Core JSON, never deserializer defaults.
    pub(crate) async fn preferences_migrate(&self, persisted: Option<&Value>) -> Result<()> {
        let _writer = self.writer().await;
        let mut guard = self.state.lock().await;
        self.migrate_preferences_locked(&mut guard, persisted)
    }

    fn migrate_preferences_locked(&self, guard: &mut State, persisted: Option<&Value>) -> Result<()> {
        if guard.preferences.migrated {
            if guard.preferences.ci_input_policies_migrated { return Ok(()); }
            let mut next = guard.clone();
            migrate_ci_input_policies(&mut next, persisted);
            received(&mut next);
            return self.publish(guard, next);
        }
        let mut next = guard.clone();
        if let Some(saved) = persisted {
            for key in fixed_keys() {
                let encoded = encode_key(&key)?;
                let raw = match key {
                    Key::WorktreeOnDelete | Key::WorktreeAfterDays | Key::WorktreeOnMerge | Key::WorktreeUnchanged => saved.get("storage_cleanup").and_then(|storage| storage.get(&encoded)),
                    Key::TaskDismissal => saved.get("task_dismissal").and_then(|value| value.get("seconds")),
                    _ => saved.get(&encoded),
                };
                if let Some(raw) = raw {
                    let value: Val = serde_json::from_value(serde_json::json!({"field": encoded, "value": raw})).map_err(|_| "Cannot migrate a persisted preference.")?;
                    validate_value(&key, &value)?;
                    next.preferences.local.insert(encoded, Some(PreferenceDesired::Set(value)));
                }
            }
            if let Some(repositories) = saved.get("remote_branch_preferences").and_then(Value::as_object) {
                let mut skipped = 0;
                for (repository, preference) in repositories {
                    let Some(reference) = preference.get("reference").and_then(Value::as_str).filter(|reference| remote_ref(reference)) else {
                        skipped += 1;
                        continue;
                    };
                    let Ok(encoded) = encode_repository(repository) else {
                        skipped += 1;
                        continue;
                    };
                    // Old consumers looked up the canonical key exactly. Never promote an
                    // unused alias over that selection or choose among conflicting aliases.
                    next.preferences.local.insert(encoded, Some(PreferenceDesired::Set(Val::RemoteBranch(Some(reference.into())))));
                }
                if skipped != 0 {
                    tracing::warn!(count = skipped, "Skipped invalid or noncanonical legacy remote-branch preferences");
                }
            }
        }
        migrate_ci_input_policies(&mut next, persisted);
        next.preferences.migrated = true;
        received(&mut next);
        self.publish(guard, next)
    }

    /// Holding the store lock prevents a receive from overtaking its projection.
    /// Core equality repairs a crash after commit without a second settings event.
    #[cfg(test)]
    pub(crate) async fn preferences_project(&self, core: &noli_core::Core) -> Result<bool> {
        let _writer = self.writer().await;
        let mut guard = self.state.lock().await;
        self.project_preferences_locked(&mut guard, core, false, &mut |_| {})
    }

    fn project_preferences_locked(&self, guard: &mut State, core: &Core, startup: bool,
        policy_changed: &mut impl FnMut(&str)) -> Result<bool> {
        if !guard.preferences.migrated { return Err("Preference migration has not completed.".into()); }
        // A new binary can change compiled defaults without a new desired operation.
        if !startup && guard.preferences.projected == Some(guard.preferences.revision) { return Ok(false); }
        let entries = entries(guard)?;
        let (mut settings, _) = core.settings().map_err(|_| "Cannot read effective settings.")?;
        #[cfg(test)]
        if let Some((entered, release)) = self.projection_hold.lock().take() {
            let _ = entered.send(());
            let _ = release.recv_timeout(std::time::Duration::from_secs(5));
        }
        // Project only owner-managed keys. Skipped historical rows stay untouched.
        let mut changed = false;
        for entry in &entries {
            if let (Key::TaskCoordinator { repository }, Val::TaskCoordinator(Some(selection))) = (&entry.key, &entry.effective) {
                core.task_coordination_remember(repository, selection).map_err(|error| error.to_string())?;
            }
            changed |= project(&mut settings, entry);
        }
        // Core retains only an effective projection. Replace the whole vector so a
        // reset, restored desired state or startup repair cannot revive stale rows.
        let ci_input_policies = entries.iter().filter_map(|entry| {
            match (&entry.key, &entry.effective) {
                (Key::CiInputPolicy { repository, account }, Val::CiInputPolicy(policy))
                    if *policy != noli_ui_api::ForgeCiInputPolicy::default() => Some(noli_ui_api::ForgeCiPolicyBinding {
                        repository: repository.clone(), account: account.clone(), policy: policy.clone(),
                    }),
                _ => None,
            }
        }).collect();
        changed |= project_value(&mut settings.ci_input_policies, ci_input_policies);
        if changed {
            core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], vec![])
                .map_err(|_| "Preferences are saved; effective settings projection needs repair.")?;
        }
        // Project signed automatic-Start policy under the same profile gate used by
        // canonical admission. A saved disable invalidates permits before its receipt.
        for project in core.list_projects().map_err(|_| "Cannot project automatic Start settings.")? {
            let Some(repository) = &project.repository else { continue; };
            let effective = entry(guard, Key::TaskDispatcher { repository: repository.key.clone() })?;
            let Val::TaskDispatcher(policy) = effective.effective else { return Err("Invalid dispatcher preference.".into()); };
            let previous = core.task_dispatcher_control(&project.id).map_err(|_| "Cannot read automatic Start policy.")?;
            // Record the cause before projection makes stored and effective policies equal.
            // A failed receipt retains this cause; startup reconciles every project.
            if previous.policy != policy { policy_changed(&project.id); }
            core.task_dispatcher_configure(&project.id, &policy).map_err(|_| "Automatic Start policy projection needs repair.")?;
            if previous.policy.enabled && !policy.enabled {
                core.task_dispatcher_stop(&project.id).map_err(|_| "Automatic Start stop projection needs repair.")?;
            }
        }
        let mut next = guard.clone();
        next.preferences.projected = Some(next.preferences.revision);
        // Receipt means the effective decision was projected, including conflict fallback
        // and a deliberate local override. It does not claim all machines chose that value.
        let ids: Vec<_> = next.sync.operations.values().filter(|op| op.profile_id == PROFILE).map(|op| op.id.clone()).collect();
        for id in ids { next.sync.acknowledge(id, true); }
        self.publish(guard, next)?;
        Ok(changed)
    }
}

impl crate::runtime::Runtime {
    pub(crate) async fn reconcile_preferences(&self) -> crate::runtime::Result<()> {
        let gate = self.profile_gate.clone().lock_owned().await;
        if self.project_preferences_blocking(gate).await? {
            self.reactor.wake();
            self.request_storage_cleanup();
        }
        Ok(())
    }

    pub(crate) async fn get_preferences(&self) -> crate::runtime::Result<PreferencesSnapshot> {
        self.native_settings.preferences_snapshot().await.map_err(preference_failure)
    }

    pub(crate) async fn apply_preferences(&self, request: PreferencesApply) -> crate::runtime::Result<PreferencesSnapshot> {
        let gate = self.profile_gate.clone().lock_owned().await;
        self.native_settings.preferences_apply(request).await.map_err(|error| match error {
            PreferenceApplyError::Stale => crate::runtime::Failure::conflict("preferences.stale", error.to_string()),
            PreferenceApplyError::Invalid(message) => crate::runtime::Failure::input("preferences.invalid", message),
            PreferenceApplyError::Storage(message) => preference_failure(message),
        })?;
        if self.project_preferences_blocking(gate).await? {
            self.reactor.wake();
            self.request_storage_cleanup();
        }
        self.native_settings.preferences_snapshot().await.map_err(preference_failure)
    }

    /// Core writes and the state fsync run on the blocking pool. The profile gate
    /// and the owned store guard both move into the job: a cancelled caller cannot
    /// release admission while the projection's read-modify-write of Core settings
    /// is still running, nor let a receive overtake it.
    async fn project_preferences_blocking(&self, gate: tokio::sync::OwnedMutexGuard<()>) -> crate::runtime::Result<bool> {
        let runtime = self.shared().ok_or_else(|| preference_failure("The server is shutting down.".into()))?;
        let writer = self.native_settings.writer().await;
        let mut guard = self.native_settings.state.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || {
            let (_gate, _writer) = (gate, writer);
            runtime.native_settings.project_preferences_locked(&mut guard, runtime.core(), false, &mut |project| runtime.task_dispatcher.policy_changed(project))
        }).await.map_err(|_| preference_failure("Preference projection worker stopped.".into()))?.map_err(preference_failure)
    }
}

fn preference_failure(message: String) -> crate::runtime::Failure {
    crate::runtime::Failure::other(noli_ui_api::ErrorClass::Storage, "preferences.storage", message)
}

#[cfg(test)]
mod registration_tests {
    use super::*;
    use noli_ui_api::{ForgeKind, ForgePublicRegistration, PreferenceEdit};

    async fn set(store: &NativeSettingsStore, scope: PreferenceScope, key: Key, change: PreferenceChange) {
        let expected = store.preferences_snapshot().await.unwrap().revision;
        store.preferences_apply(PreferencesApply { expected, scope, edits: vec![PreferenceEdit { key, change }] }).await.unwrap();
    }

    #[tokio::test]
    async fn public_apps_respect_disable_reset_inherit_and_origin_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let store = NativeSettingsStore::open(dir.path(), "local".into()).unwrap();
        store.preferences_migrate(None).await.unwrap();
        let peer_dir = tempfile::tempdir().unwrap();
        let peer = NativeSettingsStore::open(peer_dir.path(), "peer".into()).unwrap();
        store.authorize("mesh-peer".into(), peer.identity().await.unwrap(), "fleet".into(), "Peer".into(), true).await.unwrap();
        for (provider, url) in [(ForgeKind::Github, PUBLIC_GITHUB_ORIGIN), (ForgeKind::Gitlab, PUBLIC_GITLAB_ORIGIN)] {
            let origin = noli_forge::origins::default_origin(provider, url).unwrap();
            let key = Key::ForgeRegistration { origin: origin.id.clone() };
            let default = store.forge_login_configuration(&origin).await.unwrap();
            assert_eq!(default.source, PreferenceSource::Default);
            let registration = default.registration.as_ref().expect("public cloud sign-in is available without setup");
            assert!(valid_registration(registration));
            assert!(matches!((provider, registration), (ForgeKind::Github, ForgePublicRegistration::Github { .. }) | (ForgeKind::Gitlab, ForgePublicRegistration::Gitlab { .. })));
            set(&store, PreferenceScope::Fleet, key.clone(), PreferenceChange::Set(Val::ForgeRegistration(None))).await;
            assert!(store.forge_login_configuration(&origin).await.unwrap().registration.is_none());
            set(&store, PreferenceScope::ThisMachine, key.clone(), PreferenceChange::Default).await;
            assert_eq!(store.forge_login_configuration(&origin).await.unwrap().registration, default.registration);
            set(&store, PreferenceScope::ThisMachine, key.clone(), PreferenceChange::Inherit).await;
            assert!(store.forge_login_configuration(&origin).await.unwrap().registration.is_none());
            set(&store, PreferenceScope::Fleet, key.clone(), PreferenceChange::Default).await;
            assert_eq!(store.forge_login_configuration(&origin).await.unwrap().registration, default.registration);
            set(&store, PreferenceScope::ThisMachine, key.clone(), PreferenceChange::Set(Val::ForgeRegistration(None))).await;
            assert!(store.forge_login_configuration(&origin).await.unwrap().registration.is_none());
            set(&store, PreferenceScope::ThisMachine, key, PreferenceChange::Inherit).await;
            assert_eq!(store.forge_login_configuration(&origin).await.unwrap().registration, default.registration);
        }
        for (provider, url) in [(ForgeKind::Github, "https://github.example"), (ForgeKind::Gitlab, "https://gitlab.example/team")] {
            let origin = noli_forge::origins::default_origin(provider, url).unwrap();
            assert!(store.forge_login_configuration(&origin).await.unwrap().registration.is_none(), "public registrations must not cross deployments");
        }
    }

    #[tokio::test]
    async fn public_app_fleet_conflicts_disable_sign_in_until_resolved() {
        for (provider, url) in [(ForgeKind::Github, PUBLIC_GITHUB_ORIGIN), (ForgeKind::Gitlab, PUBLIC_GITLAB_ORIGIN)] {
            let da = tempfile::tempdir().unwrap(); let db = tempfile::tempdir().unwrap();
            let a = NativeSettingsStore::open(da.path(), "a".into()).unwrap();
            let b = NativeSettingsStore::open(db.path(), "b".into()).unwrap();
            a.preferences_migrate(None).await.unwrap(); b.preferences_migrate(None).await.unwrap();
            a.authorize("mesh-b".into(), b.identity().await.unwrap(), "fleet".into(), "B".into(), true).await.unwrap();
            b.authorize("mesh-a".into(), a.identity().await.unwrap(), "fleet".into(), "A".into(), true).await.unwrap();
            let origin = noli_forge::origins::default_origin(provider, url).unwrap();
            let key = Key::ForgeRegistration { origin: origin.id.clone() };
            let default = a.forge_login_configuration(&origin).await.unwrap().registration;
            set(&a, PreferenceScope::Fleet, key.clone(), PreferenceChange::Default).await;
            set(&b, PreferenceScope::Fleet, key.clone(), PreferenceChange::Set(Val::ForgeRegistration(None))).await;
            let ea = a.encode_for("mesh-b").await.unwrap(); let eb = b.encode_for("mesh-a").await.unwrap();
            a.merge_from("mesh-b", eb).await.unwrap(); b.merge_from("mesh-a", ea).await.unwrap();
            for store in [&a, &b] {
                let configuration = store.forge_login_configuration(&origin).await.unwrap();
                assert!(configuration.conflict);
                assert_eq!(configuration.source, PreferenceSource::Conflict);
                assert!(configuration.registration.is_none(), "a built-in app must not conceal competing Fleet choices");
            }
            set(&a, PreferenceScope::ThisMachine, key.clone(), PreferenceChange::Default).await;
            let local = a.forge_login_configuration(&origin).await.unwrap();
            assert!(local.conflict);
            assert_eq!(local.source, PreferenceSource::ThisMachine);
            assert_eq!(local.registration, default);
            set(&a, PreferenceScope::ThisMachine, key.clone(), PreferenceChange::Inherit).await;
            assert!(a.forge_login_configuration(&origin).await.unwrap().registration.is_none());
            set(&a, PreferenceScope::Fleet, key, PreferenceChange::Default).await;
            b.merge_from("mesh-a", a.encode_for("mesh-b").await.unwrap()).await.unwrap();
            let resolved = b.forge_login_configuration(&origin).await.unwrap();
            assert!(!resolved.conflict);
            assert_eq!(resolved.registration, default);
        }
    }

    #[tokio::test]
    async fn public_registration_is_causal_per_origin_with_private_overrides() {
        let da = tempfile::tempdir().unwrap(); let db = tempfile::tempdir().unwrap();
        let a = NativeSettingsStore::open(da.path(), "a".into()).unwrap();
        let b = NativeSettingsStore::open(db.path(), "b".into()).unwrap();
        a.preferences_migrate(None).await.unwrap(); b.preferences_migrate(None).await.unwrap();
        a.authorize("mesh-b".into(), b.identity().await.unwrap(), "fleet".into(), "B".into(), true).await.unwrap();
        b.authorize("mesh-a".into(), a.identity().await.unwrap(), "fleet".into(), "A".into(), true).await.unwrap();
        let origin = noli_forge::origins::default_origin(ForgeKind::Gitlab, "https://configured.example/team").unwrap();
        let key = Key::ForgeRegistration { origin: origin.id.clone() };
        assert_eq!(decode_key(&encode_key(&key).unwrap()).unwrap(), key);
        let registration = |id: &str| ForgePublicRegistration::Gitlab { client_id: id.into(), redirect_uri: "http://127.0.0.1:48901/oauth/gitlab/callback".into() };
        let change = |id: &str| PreferenceChange::Set(Val::ForgeRegistration(Some(registration(id))));
        assert!(a.forge_login_configuration(&origin).await.unwrap().registration.is_none());
        set(&a, PreferenceScope::Fleet, key.clone(), change("public-a")).await;
        set(&b, PreferenceScope::Fleet, key.clone(), change("public-b")).await;
        let ea = a.encode_for("mesh-b").await.unwrap(); let eb = b.encode_for("mesh-a").await.unwrap();
        a.merge_from("mesh-b", eb).await.unwrap(); b.merge_from("mesh-a", ea).await.unwrap();
        for store in [&a, &b] {
            let configuration = store.forge_login_configuration(&origin).await.unwrap();
            assert!(configuration.conflict); assert_eq!(configuration.source, PreferenceSource::Conflict);
            assert!(configuration.registration.is_none());
        }
        set(&a, PreferenceScope::ThisMachine, key.clone(), change("local-public")).await;
        let local = a.forge_login_configuration(&origin).await.unwrap();
        assert_eq!(local.registration, Some(registration("local-public")));
        assert_eq!(local.source, PreferenceSource::ThisMachine); assert!(local.conflict);
        b.merge_from("mesh-a", a.encode_for("mesh-b").await.unwrap()).await.unwrap();
        assert!(b.forge_login_configuration(&origin).await.unwrap().registration.is_none());
        set(&a, PreferenceScope::Fleet, key.clone(), change("resolved-public")).await;
        b.merge_from("mesh-a", a.encode_for("mesh-b").await.unwrap()).await.unwrap();
        let resolved = b.forge_login_configuration(&origin).await.unwrap();
        assert!(!resolved.conflict); assert_eq!(resolved.source, PreferenceSource::Fleet);
        assert_eq!(resolved.registration, Some(registration("resolved-public")));
        set(&a, PreferenceScope::ThisMachine, key.clone(), PreferenceChange::Default).await;
        assert!(a.forge_login_configuration(&origin).await.unwrap().registration.is_none());
        set(&a, PreferenceScope::ThisMachine, key, PreferenceChange::Inherit).await;
        let inherited = a.forge_login_configuration(&origin).await.unwrap();
        assert_eq!(inherited.registration, resolved.registration);
        drop(a);
        let reopened = NativeSettingsStore::open(da.path(), "a".into()).unwrap();
        assert_eq!(reopened.forge_login_configuration(&origin).await.unwrap(), inherited);
    }

    #[tokio::test]
    async fn github_registration_rejects_unusable_client_ids_before_saving() {
        let dir = tempfile::tempdir().unwrap();
        let store = NativeSettingsStore::open(dir.path(), "local".into()).unwrap();
        store.preferences_migrate(None).await.unwrap();
        let origin = noli_forge::origins::default_origin(ForgeKind::Github, "https://github.com").unwrap();
        let key = Key::ForgeRegistration { origin: origin.id.clone() };
        let before = store.preferences_snapshot().await.unwrap();
        let before_configuration = store.forge_login_configuration(&origin).await.unwrap();
        for client_id in ["public+client".to_owned(), "a".repeat(257)] {
            let registration = ForgePublicRegistration::Github { client_id };
            let result = store.preferences_apply(PreferencesApply {
                expected: before.revision.clone(), scope: PreferenceScope::ThisMachine,
                edits: vec![PreferenceEdit { key: key.clone(), change: PreferenceChange::Set(Val::ForgeRegistration(Some(registration))) }],
            }).await;
            assert!(matches!(result, Err(PreferenceApplyError::Invalid(_))));
            assert_eq!(store.preferences_snapshot().await.unwrap().revision, before.revision);
            assert_eq!(store.forge_login_configuration(&origin).await.unwrap(), before_configuration);
        }
        let registration = ForgePublicRegistration::Github { client_id: "a".repeat(256) };
        set(&store, PreferenceScope::ThisMachine, key, PreferenceChange::Set(Val::ForgeRegistration(Some(registration.clone())))).await;
        assert_eq!(store.forge_login_configuration(&origin).await.unwrap().registration, Some(registration));
    }

    #[tokio::test]
    async fn old_invalid_registrations_fail_closed_after_reopen_and_remain_repairable() {
        use ed25519_dalek::Signer;
        for scope in [PreferenceScope::ThisMachine, PreferenceScope::Fleet] {
            for client_id in ["public+client".to_owned(), "a".repeat(257)] {
                let dir = tempfile::tempdir().unwrap();
                let store = NativeSettingsStore::open(dir.path(), "local".into()).unwrap();
                store.preferences_migrate(None).await.unwrap();
                let peer_dir = tempfile::tempdir().unwrap();
                let peer = NativeSettingsStore::open(peer_dir.path(), "peer".into()).unwrap();
                store.authorize("mesh-peer".into(), peer.identity().await.unwrap(), "fleet".into(), "Peer".into(), true).await.unwrap();
                let origin = noli_forge::origins::default_origin(ForgeKind::Github, PUBLIC_GITHUB_ORIGIN).unwrap();
                let key = Key::ForgeRegistration { origin: origin.id.clone() };
                let default = store.forge_login_configuration(&origin).await.unwrap().registration;
                let invalid = Val::ForgeRegistration(Some(ForgePublicRegistration::Github { client_id }));
                {
                    // Recreate a durable receipt admitted by the older, broader grammar.
                    let mut guard = store.state.lock().await;
                    let mut next = guard.clone();
                    let encoded = encode_key(&key).unwrap();
                    match scope {
                        PreferenceScope::ThisMachine => { next.preferences.local.insert(encoded, Some(PreferenceDesired::Set(invalid.clone()))); }
                        PreferenceScope::Fleet => {
                            let id = next.sync.append(PROFILE, &encoded, DesiredValue::Default).unwrap();
                            let signer = next.sync.signer().unwrap();
                            let op = next.sync.operations.values_mut().find(|op| op.id == id).unwrap();
                            op.desired = DesiredValue::Set(serde_json::to_value(&invalid).unwrap());
                            let bytes = serde_json::to_vec(&(&op.id, &op.group_id, &op.profile_id, &op.key, &op.desired, &op.context)).unwrap();
                            op.signature = base64::engine::general_purpose::STANDARD.encode(signer.sign(&bytes).to_bytes());
                        }
                    }
                    received(&mut next);
                    store.publish(&mut guard, next).unwrap();
                }
                drop(store);
                let reopened = NativeSettingsStore::open(dir.path(), "local".into()).unwrap();
                let configuration = reopened.forge_login_configuration(&origin).await.unwrap();
                assert!(configuration.registration.is_none(), "an invalid explicit choice must not enable the built-in app");
                let snapshot = reopened.preferences_snapshot().await.unwrap();
                let entry = snapshot.entries.iter().find(|entry| entry.key == key).unwrap();
                assert_eq!(entry.effective, Val::ForgeRegistration(None));
                let selected = if scope == PreferenceScope::Fleet { entry.fleet.as_ref() } else { entry.local.as_ref() };
                assert_eq!(selected, Some(&PreferenceDesired::Set(invalid.clone())), "retain the original choice for repair");
                let before = snapshot.revision;
                assert!(matches!(reopened.preferences_apply(PreferencesApply {
                    expected: before.clone(), scope, edits: vec![PreferenceEdit { key: key.clone(), change: PreferenceChange::Set(invalid) }],
                }).await, Err(PreferenceApplyError::Invalid(_))));
                assert_eq!(reopened.preferences_snapshot().await.unwrap().revision, before);
                let repaired = ForgePublicRegistration::Github { client_id: "repaired-public-app".into() };
                set(&reopened, scope, key.clone(), PreferenceChange::Set(Val::ForgeRegistration(Some(repaired.clone())))).await;
                assert_eq!(reopened.forge_login_configuration(&origin).await.unwrap().registration, Some(repaired));
                set(&reopened, scope, key, PreferenceChange::Default).await;
                assert_eq!(reopened.forge_login_configuration(&origin).await.unwrap().registration, default);
            }
        }
    }

    #[tokio::test]
    async fn known_legacy_registration_history_allows_fleet_repair_but_not_new_invalid_receipts() {
        fn append_legacy(sync: &mut crate::native_sync::NativeSyncState, key: &Key, invalid: &Val) -> crate::native_sync::NativeSyncOperation {
            use ed25519_dalek::Signer;
            let id = sync.append(PROFILE, &encode_key(key).unwrap(), DesiredValue::Default).unwrap();
            let signer = sync.signer().unwrap();
            let op = sync.operations.values_mut().find(|op| op.id == id).unwrap();
            op.desired = DesiredValue::Set(serde_json::to_value(invalid).unwrap());
            let bytes = serde_json::to_vec(&(&op.id, &op.group_id, &op.profile_id, &op.key, &op.desired, &op.context)).unwrap();
            op.signature = base64::engine::general_purpose::STANDARD.encode(signer.sign(&bytes).to_bytes());
            op.clone()
        }
        // Exchanges omit operations the peer already holds; inspect retained history
        // and send complete snapshots directly where the test needs every receipt.
        async fn history(store: &NativeSettingsStore) -> Vec<crate::native_sync::NativeSyncOperation> {
            store.state.lock().await.sync.operations.values().cloned().collect()
        }
        async fn full(store: &NativeSettingsStore) -> crate::native_sync::NativeSyncEnvelope {
            let state = store.state.lock().await;
            crate::native_sync::NativeSyncEnvelope { protocol: 1, group_id: state.sync.group_id.clone().unwrap(), sender: state.sync.identity().unwrap(), operations: state.sync.operations.values().cloned().collect(), applied: state.sync.applied.clone() }
        }
        for client_id in ["public+client".to_owned(), "a".repeat(257)] {
            let da = tempfile::tempdir().unwrap(); let db = tempfile::tempdir().unwrap();
            let a = NativeSettingsStore::open(da.path(), "a".into()).unwrap();
            let b = NativeSettingsStore::open(db.path(), "b".into()).unwrap();
            a.preferences_migrate(None).await.unwrap(); b.preferences_migrate(None).await.unwrap();
            a.authorize("mesh-b".into(), b.identity().await.unwrap(), "fleet".into(), "B".into(), true).await.unwrap();
            b.authorize("mesh-a".into(), a.identity().await.unwrap(), "fleet".into(), "A".into(), true).await.unwrap();
            let origin = noli_forge::origins::default_origin(ForgeKind::Github, PUBLIC_GITHUB_ORIGIN).unwrap();
            let key = Key::ForgeRegistration { origin: origin.id.clone() };
            let default = a.forge_login_configuration(&origin).await.unwrap().registration;
            let invalid = Val::ForgeRegistration(Some(ForgePublicRegistration::Github { client_id }));
            // Both previously paired stores already admitted the same signed historical receipt.
            let legacy = {
                let mut guard = a.state.lock().await; let mut next = guard.clone();
                let op = append_legacy(&mut next.sync, &key, &invalid);
                received(&mut next); a.publish(&mut guard, next).unwrap(); op
            };
            {
                let mut guard = b.state.lock().await; let mut next = guard.clone();
                next.sync.operations.insert(format!("{}:{}", legacy.id.author, legacy.id.sequence), legacy.clone());
                received(&mut next); b.publish(&mut guard, next).unwrap();
            }
            drop(a); drop(b);
            let a = NativeSettingsStore::open(da.path(), "a".into()).unwrap();
            let b = NativeSettingsStore::open(db.path(), "b".into()).unwrap();
            assert!(a.forge_login_configuration(&origin).await.unwrap().registration.is_none());
            assert!(b.forge_login_configuration(&origin).await.unwrap().registration.is_none());
            let repaired = ForgePublicRegistration::Github { client_id: "repaired-public-app".into() };
            set(&a, PreferenceScope::Fleet, key.clone(), PreferenceChange::Set(Val::ForgeRegistration(Some(repaired.clone())))).await;
            set(&a, PreferenceScope::Fleet, Key::TaskDismissal, PreferenceChange::Set(Val::TaskDismissal(300))).await;
            let repaired_envelope = a.encode_for("mesh-b").await.unwrap();
            b.merge_from("mesh-a", repaired_envelope.clone()).await.expect("known immutable history must not block a valid Fleet repair");
            assert_eq!(b.forge_login_configuration(&origin).await.unwrap().registration, Some(repaired));
            assert_eq!(b.preferences_snapshot().await.unwrap().entries.iter().find(|entry| entry.key == Key::TaskDismissal).unwrap().effective, Val::TaskDismissal(300));
            assert_eq!(history(&b).await.iter().find(|op| op.id == legacy.id), Some(&legacy));

            set(&a, PreferenceScope::Fleet, key.clone(), PreferenceChange::Default).await;
            b.merge_from("mesh-a", a.encode_for("mesh-b").await.unwrap()).await.unwrap();
            assert_eq!(b.forge_login_configuration(&origin).await.unwrap().registration, default);

            let before = b.preferences_snapshot().await.unwrap();
            let before_history = history(&b).await;
            let mut altered = full(&a).await;
            altered.operations.iter_mut().find(|op| op.id == legacy.id).unwrap().desired = DesiredValue::Default;
            assert!(b.merge_from("mesh-a", altered).await.is_err(), "known operation identity cannot excuse changed receipt bytes");
            assert_eq!(b.preferences_snapshot().await.unwrap().revision, before.revision);
            assert_eq!(history(&b).await, before_history);

            let unknown_invalid = {
                let guard = a.state.lock().await; let mut sync = guard.sync.clone();
                append_legacy(&mut sync, &key, &invalid);
                sync.encode_for("mesh-b").unwrap()
            };
            assert!(b.merge_from("mesh-a", unknown_invalid).await.is_err(), "new signed choices still require current validation");
            assert_eq!(b.preferences_snapshot().await.unwrap().revision, before.revision);
            assert_eq!(b.preferences_snapshot().await.unwrap().entries, before.entries);
            assert_eq!(history(&b).await, before_history);
            drop(b);
            let reopened = NativeSettingsStore::open(db.path(), "b".into()).unwrap();
            assert_eq!(reopened.forge_login_configuration(&origin).await.unwrap().registration, default);
            assert_eq!(history(&reopened).await, before_history);
        }
    }

    #[test]
    fn public_registration_rejects_noncanonical_callback_and_secret_fields() {
        for redirect in ["https://127.0.0.1:48901/callback", "http://localhost:48901/callback",
            "http://127.0.0.1/callback", "http://127.0.0.1:48901/callback?state=x", "http://user@127.0.0.1:48901/callback"] {
            assert!(!valid_registration(&ForgePublicRegistration::Gitlab { client_id: "dedicated".into(), redirect_uri: redirect.into() }));
        }
        assert!(serde_json::from_value::<ForgePublicRegistration>(serde_json::json!({"provider":"github","client_id":"public","client_secret":"canary"})).is_err());
    }
}

#[cfg(test)]
mod ci_input_policy_tests {
    use super::*;
    use noli_ui_api::{ForgeAccountId, ForgeCiInputPolicy, ForgeCiPolicyBinding, ForgeOriginId,
        ForgeRepositoryRef, PreferenceEdit, StableRepositoryId};
    use crate::runtime::{Runtime, RuntimeConfig, ServerIdentity};
    use std::{path::Path, sync::Arc};

    fn repository(id: &str) -> ForgeRepositoryRef {
        ForgeRepositoryRef { origin: ForgeOriginId("https://gitlab.example/team".into()),
            id: StableRepositoryId::Gitlab { project_id: id.into() } }
    }
    fn account(id: u8) -> ForgeAccountId {
        ForgeAccountId(format!("019a12a0-0000-7000-8000-{id:012}"))
    }
    fn key(repository: &ForgeRepositoryRef, account: &ForgeAccountId) -> Key {
        Key::CiInputPolicy { repository: repository.clone(), account: account.clone() }
    }
    fn policy(value: &str) -> ForgeCiInputPolicy {
        ForgeCiInputPolicy { workflow_inputs: BTreeMap::new(),
            pipeline_variables: BTreeMap::from([("MODE".into(), vec![value.into()])]) }
    }
    fn binding(repository: &ForgeRepositoryRef, account: &ForgeAccountId, policy: ForgeCiInputPolicy) -> ForgeCiPolicyBinding {
        ForgeCiPolicyBinding { repository: repository.clone(), account: account.clone(), policy }
    }
    async fn set(store: &NativeSettingsStore, scope: PreferenceScope, key: Key, change: PreferenceChange) {
        store.preferences_apply(PreferencesApply { expected: store.preferences_snapshot().await.unwrap().revision,
            scope, edits: vec![PreferenceEdit { key, change }] }).await.unwrap();
    }
    async fn selected(store: &NativeSettingsStore, key: &Key) -> PreferenceEntry {
        entry(&*store.state.lock().await, key.clone()).unwrap()
    }
    async fn pair(a: &NativeSettingsStore, b: &NativeSettingsStore) {
        a.authorize("mesh-b".into(), b.identity().await.unwrap(), "fleet".into(), "B".into(), true).await.unwrap();
        b.authorize("mesh-a".into(), a.identity().await.unwrap(), "fleet".into(), "A".into(), true).await.unwrap();
    }

    fn policy_runtime(root: &Path, core: Arc<Core>) -> Arc<Runtime> {
        Runtime::new(core, RuntimeConfig {
            identity: ServerIdentity { server_id: "ci-policy".into(), server_version: "private-ci-policy-control".into(), started_ms: 0 },
            data_dir: root.into(), host: noli_host::Host::local(), launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: None,
            secrets: Arc::new(crate::secrets::FileStore::new(root.join("secrets.json"))), live: Arc::new(|_, _| {}),
        }).unwrap()
    }

    fn context(repository: &ForgeRepositoryRef, account: &ForgeAccountId) -> noli_ui_api::ForgeCacheContext {
        noli_ui_api::ForgeCacheContext { repository: repository.clone(), account: account.clone(),
            authorization_generation: 1, binding_generation: None, origin_revision: 1, ca_policy: None }
    }

    async fn runtime_set(runtime: &Arc<Runtime>, key: Key, change: PreferenceChange) -> crate::runtime::Result<PreferencesSnapshot> {
        runtime.apply_preferences(PreferencesApply { expected: runtime.get_preferences().await.unwrap().revision,
            scope: PreferenceScope::ThisMachine, edits: vec![PreferenceEdit { key, change }] }).await
    }

    #[tokio::test]
    async fn ci_input_policy_adopted_durability_error_denies_actual_runtime_reader_before_projection() {
        let dir = tempfile::tempdir().unwrap();
        let core = Arc::new(Core::open_in_memory().unwrap());
        let runtime = policy_runtime(dir.path(), core.clone());
        let repository = repository("71"); let account = account(1);
        let key = key(&repository, &account); let context = context(&repository, &account);
        let allow = policy("safe"); let empty = ForgeCiInputPolicy::default();
        runtime_set(&runtime, key.clone(), PreferenceChange::Set(Val::CiInputPolicy(allow.clone()))).await.unwrap();
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), allow);
        let projected = core.settings().unwrap().0.ci_input_policies;
        runtime.native_settings.persist_fault.store(2, std::sync::atomic::Ordering::SeqCst);
        let error = runtime_set(&runtime, key, PreferenceChange::Set(Val::CiInputPolicy(empty.clone()))).await.unwrap_err();
        assert_eq!(error.to_ui("ci-policy").class, noli_ui_api::ErrorClass::Storage);
        assert!(runtime.get_preferences().await.unwrap().pending);
        assert_eq!(core.settings().unwrap().0.ci_input_policies, projected, "Core still has the obsolete allowlist");
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), empty, "actual CI reader must use adopted deny before repair");
        let reopened = NativeSettingsStore::open(dir.path(), "ci-policy".into()).unwrap();
        assert_eq!(reopened.ci_input_policy(&repository, &account).unwrap(), empty, "the restriction was adopted from committed native state");
        runtime.reconcile_preferences().await.unwrap();
        assert!(!runtime.get_preferences().await.unwrap().pending);
        assert!(core.settings().unwrap().0.ci_input_policies.is_empty());
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), empty);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn ci_input_policy_failed_core_projection_keeps_native_deny_and_repairs_without_resurrection() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("core.db");
        let core = Arc::new(Core::open(&database).unwrap());
        let runtime = policy_runtime(dir.path(), core.clone());
        let repository = repository("71"); let account = account(1);
        let key = key(&repository, &account); let context = context(&repository, &account);
        let allow = policy("safe"); let empty = ForgeCiInputPolicy::default();
        runtime_set(&runtime, key.clone(), PreferenceChange::Set(Val::CiInputPolicy(allow.clone()))).await.unwrap();
        let projected = core.settings().unwrap().0.ci_input_policies;
        // This trigger belongs only to the disposable database. It fails the real
        // SettingsChanged projection transaction, not a replacement Core implementation.
        let fixture_db = rusqlite::Connection::open(&database).unwrap();
        fixture_db.execute_batch("CREATE TRIGGER ci_policy_projection_failure BEFORE UPDATE ON app_settings BEGIN SELECT RAISE(ABORT,'private CI projection failure'); END;").unwrap();
        let error = runtime_set(&runtime, key.clone(), PreferenceChange::Set(Val::CiInputPolicy(empty.clone()))).await.unwrap_err();
        assert_eq!(error.to_ui("ci-policy").class, noli_ui_api::ErrorClass::Storage);
        assert!(runtime.get_preferences().await.unwrap().pending);
        assert_eq!(core.settings().unwrap().0.ci_input_policies, projected);
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), empty, "projection failure cannot preserve CI send permission");
        fixture_db.execute_batch("DROP TRIGGER ci_policy_projection_failure;").unwrap();
        runtime.reconcile_preferences().await.unwrap();
        assert!(core.settings().unwrap().0.ci_input_policies.is_empty());
        assert!(!runtime.get_preferences().await.unwrap().pending);
        runtime_set(&runtime, key, PreferenceChange::Set(Val::CiInputPolicy(allow.clone()))).await.unwrap();
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), allow, "a new explicit authoritative choice remains usable after repair");
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn ci_input_policy_received_restriction_is_authoritative_before_projection_and_busy_claim_fails_closed() {
        let da = tempfile::tempdir().unwrap(); let db = tempfile::tempdir().unwrap();
        let a = NativeSettingsStore::open(da.path(), "a".into()).unwrap();
        a.preferences_migrate(None).await.unwrap();
        let core = Arc::new(Core::open_in_memory().unwrap());
        let runtime = policy_runtime(db.path(), core.clone());
        pair(&a, &runtime.native_settings).await;
        let repository = repository("71"); let account = account(1);
        let key = key(&repository, &account); let context = context(&repository, &account);
        let allow = policy("safe"); let empty = ForgeCiInputPolicy::default();
        set(&a, PreferenceScope::Fleet, key.clone(), PreferenceChange::Set(Val::CiInputPolicy(allow.clone()))).await;
        runtime.native_settings.merge_from("mesh-a", a.encode_for("mesh-b").await.unwrap()).await.unwrap();
        runtime.reconcile_preferences().await.unwrap();
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), allow);
        let projected = core.settings().unwrap().0.ci_input_policies;
        set(&a, PreferenceScope::Fleet, key, PreferenceChange::Set(Val::CiInputPolicy(empty.clone()))).await;
        runtime.native_settings.merge_from("mesh-a", a.encode_for("mesh-b").await.unwrap()).await.unwrap();
        assert!(runtime.get_preferences().await.unwrap().pending);
        assert_eq!(core.settings().unwrap().0.ci_input_policies, projected);
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), empty, "received restriction is not delayed by Core projection");
        {
            let guard = runtime.native_settings.state.lock().await;
            let mut invoked = false;
            assert!(runtime.native_settings.with_ci_input_policy(&repository, &account, |_| { invoked = true; }).is_err());
            assert!(!invoked, "busy native authority must never invoke a send-claim callback");
            assert!(runtime.forge_ci_input_policy(&context).is_err(), "busy authority has no Core fallback");
            drop(guard);
        }
        runtime.native_settings.with_ci_input_policy(&repository, &account, |effective| {
            assert_eq!(effective, empty);
            assert!(runtime.native_settings.state.try_lock().is_err(), "native desired commit stays serialized through the callback");
            assert_eq!(core.settings().unwrap().0.ci_input_policies, projected, "callback follows existing native-state then Core order");
        }).unwrap();
        assert!(runtime.native_settings.state.try_lock().is_ok(), "guard releases before any caller can await network");
        runtime.reconcile_preferences().await.unwrap();
        assert!(core.settings().unwrap().0.ci_input_policies.is_empty());
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), empty);
        runtime.shutdown().await;
    }

    #[test]
    fn ci_input_policy_key_roundtrip_preserves_exact_repository_and_account() {
        let first = account(1); let second = account(2);
        let repository = ForgeRepositoryRef { origin: ForgeOriginId("https://github.example".into()),
            id: StableRepositoryId::Github { repository_id: "71".into(), node_id: "R_71".into() } };
        let exact = key(&repository, &first);
        let encoded = encode_key(&exact).unwrap();
        assert_eq!(decode_key(&encoded).unwrap(), exact);
        let alias = ForgeRepositoryRef { origin: repository.origin.clone(),
            id: StableRepositoryId::Github { repository_id: "71".into(), node_id: "R_OTHER".into() } };
        assert_ne!(encode_key(&key(&alias, &first)).unwrap(), encoded);
        assert_ne!(encode_key(&key(&repository, &second)).unwrap(), encoded);
        assert!(encode_key(&key(&repository, &ForgeAccountId(first.0.to_uppercase()))).is_err());
    }

    #[tokio::test]
    async fn ci_input_policy_invalid_first_legacy_binding_cannot_promote_later_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
        let repository = repository("71"); let account = account(1);
        let mut invalid = policy("safe"); invalid.pipeline_variables.insert("EMPTY".into(), vec![]);
        let saved = serde_json::json!({"ci_input_policies": [
            binding(&repository, &account, invalid), binding(&repository, &account, policy("later"))
        ]});
        store.preferences_migrate(Some(&saved)).await.unwrap();
        let choice = selected(&store, &key(&repository, &account)).await;
        assert_eq!(choice.effective, Val::CiInputPolicy(ForgeCiInputPolicy::default()));
        assert!(choice.local.is_none() && choice.fleet.is_none());
        let core = Core::open_in_memory().unwrap();
        store.preferences_project(&core).await.unwrap();
        assert!(core.settings().unwrap().0.ci_input_policies.is_empty());
        assert!(store.state.lock().await.preferences.ci_input_policies_migrated);
    }

    #[tokio::test]
    async fn ci_input_policy_migration_imports_explicit_local_once_and_never_resurrects_projection() {
        let dir = tempfile::tempdir().unwrap();
        let store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
        store.preferences_migrate(None).await.unwrap();
        // Recreate an older native state whose general preference migration already
        // completed, but which predates the separate CI migration marker.
        {
            let mut guard = store.state.lock().await;
            let mut saved = serde_json::to_value(&*guard).unwrap();
            saved["preferences"].as_object_mut().unwrap().remove("ci_input_policies_migrated");
            let older: State = serde_json::from_value(saved).unwrap();
            store.publish(&mut guard, older).unwrap();
        }
        let repository = repository("71"); let account = account(1);
        let empty_repository = self::repository("72");
        let allow = binding(&repository, &account, policy("safe"));
        let empty = binding(&empty_repository, &account, ForgeCiInputPolicy::default());
        let legacy = serde_json::json!({"ci_input_policies": [allow.clone(), binding(&repository, &account, policy("broader")), empty.clone()]});
        store.preferences_migrate(Some(&legacy)).await.unwrap();
        let choice = selected(&store, &key(&repository, &account)).await;
        assert_eq!(choice.source, PreferenceSource::ThisMachine);
        assert_eq!(choice.local, Some(PreferenceDesired::Set(Val::CiInputPolicy(allow.policy.clone()))));
        assert!(choice.fleet.is_none());
        assert_eq!(selected(&store, &key(&empty_repository, &account)).await.local,
            Some(PreferenceDesired::Set(Val::CiInputPolicy(ForgeCiInputPolicy::default()))));
        assert!(store.state.lock().await.sync.operations.values().all(|op| op.profile_id != PROFILE), "migration must not mint fleet choices");
        let core = Core::open_in_memory().unwrap();
        store.preferences_project(&core).await.unwrap();
        assert_eq!(core.settings().unwrap().0.ci_input_policies, vec![allow.clone()]);
        set(&store, PreferenceScope::ThisMachine, key(&repository, &account), PreferenceChange::Inherit).await;
        store.preferences_project(&core).await.unwrap();
        assert!(core.settings().unwrap().0.ci_input_policies.is_empty());
        let inherited = selected(&store, &key(&repository, &account)).await;
        assert!(inherited.local.is_none());
        assert_eq!(inherited.source, PreferenceSource::Default);
        // Simulate a stale pre-cutover Core projection restored alongside the newer
        // desired store. Startup must repair Core, not re-import its old allowlist.
        let mut stale = core.settings().unwrap().0;
        stale.ci_input_policies = vec![allow];
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings: stale }], vec![]).unwrap();
        drop(store);
        let reopened = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
        reopened.preferences_initialize(&core, core.persisted_settings().unwrap().as_ref()).unwrap();
        assert_eq!(selected(&reopened, &key(&repository, &account)).await, inherited);
        assert!(core.settings().unwrap().0.ci_input_policies.is_empty());
        let revision = reopened.preferences_snapshot().await.unwrap().revision;
        reopened.preferences_migrate(Some(&legacy)).await.unwrap();
        assert_eq!(reopened.preferences_snapshot().await.unwrap().revision, revision);
        let core_revision = core.settings().unwrap().1;
        reopened.preferences_initialize(&core, Some(&legacy)).unwrap();
        assert_eq!(core.settings().unwrap().1, core_revision, "unchanged startup repair must not rewrite Core");
    }

    #[tokio::test]
    async fn ci_input_policy_migration_preserves_restored_empty_inherit_and_fleet_choices() {
        let da = tempfile::tempdir().unwrap(); let db = tempfile::tempdir().unwrap();
        let a = NativeSettingsStore::open(da.path(), "a".into()).unwrap();
        let b = NativeSettingsStore::open(db.path(), "b".into()).unwrap();
        a.preferences_migrate(None).await.unwrap(); b.preferences_migrate(None).await.unwrap();
        pair(&a, &b).await;
        let repository = repository("71"); let account = account(1);
        let empty_key = key(&repository, &account);
        let inherit_key = key(&self::repository("72"), &account);
        let fleet_key = key(&self::repository("73"), &account);
        set(&a, PreferenceScope::ThisMachine, empty_key.clone(), PreferenceChange::Set(Val::CiInputPolicy(ForgeCiInputPolicy::default()))).await;
        set(&a, PreferenceScope::ThisMachine, inherit_key.clone(), PreferenceChange::Inherit).await;
        set(&a, PreferenceScope::Fleet, fleet_key.clone(), PreferenceChange::Set(Val::CiInputPolicy(policy("fleet")))).await;
        let before = a.preferences_snapshot().await.unwrap().entries;
        {
            let mut guard = a.state.lock().await; let mut restored = guard.clone();
            restored.preferences.ci_input_policies_migrated = false;
            a.publish(&mut guard, restored).unwrap();
        }
        let legacy = serde_json::json!({"ci_input_policies": [
            binding(&repository, &account, policy("old-empty")),
            binding(&self::repository("72"), &account, policy("old-inherit")),
            binding(&self::repository("73"), &account, policy("old-fleet"))
        ]});
        a.preferences_migrate(Some(&legacy)).await.unwrap();
        assert_eq!(a.preferences_snapshot().await.unwrap().entries, before, "restored desired state beats stale projection");
        assert_eq!(selected(&a, &empty_key).await.effective, Val::CiInputPolicy(ForgeCiInputPolicy::default()));
        assert_eq!(selected(&a, &inherit_key).await.source, PreferenceSource::Default);
        assert_eq!(selected(&a, &fleet_key).await.source, PreferenceSource::Fleet);
    }

    #[tokio::test]
    async fn ci_input_policy_fleet_merge_local_empty_default_inherit_and_restart_are_exact() {
        let da = tempfile::tempdir().unwrap(); let db = tempfile::tempdir().unwrap();
        let a = NativeSettingsStore::open(da.path(), "a".into()).unwrap();
        let b = NativeSettingsStore::open(db.path(), "b".into()).unwrap();
        a.preferences_migrate(None).await.unwrap(); b.preferences_migrate(None).await.unwrap();
        pair(&a, &b).await;
        let repository = repository("71"); let account = account(1); let key = key(&repository, &account);
        let allow = policy("fleet-safe");
        set(&a, PreferenceScope::Fleet, key.clone(), PreferenceChange::Set(Val::CiInputPolicy(allow.clone()))).await;
        b.merge_from("mesh-a", a.encode_for("mesh-b").await.unwrap()).await.unwrap();
        let ca = Core::open_in_memory().unwrap(); let cb = Core::open_in_memory().unwrap();
        a.preferences_project(&ca).await.unwrap(); b.preferences_project(&cb).await.unwrap();
        assert_eq!(ca.settings().unwrap().0.ci_input_policies, vec![binding(&repository, &account, allow.clone())]);
        assert_eq!(ca.settings().unwrap().0.ci_input_policies, cb.settings().unwrap().0.ci_input_policies);
        set(&b, PreferenceScope::ThisMachine, key.clone(), PreferenceChange::Set(Val::CiInputPolicy(ForgeCiInputPolicy::default()))).await;
        b.preferences_project(&cb).await.unwrap();
        assert!(cb.settings().unwrap().0.ci_input_policies.is_empty(), "explicit local empty blocks the fleet allowlist");
        assert_eq!(selected(&b, &key).await.source, PreferenceSource::ThisMachine);
        a.merge_from("mesh-b", b.encode_for("mesh-a").await.unwrap()).await.unwrap();
        assert_eq!(selected(&a, &key).await.effective, Val::CiInputPolicy(allow.clone()), "local override is never replicated");
        set(&b, PreferenceScope::ThisMachine, key.clone(), PreferenceChange::Default).await;
        assert_eq!(selected(&b, &key).await.local, Some(PreferenceDesired::Default));
        assert_eq!(selected(&b, &key).await.effective, Val::CiInputPolicy(ForgeCiInputPolicy::default()));
        set(&b, PreferenceScope::ThisMachine, key.clone(), PreferenceChange::Inherit).await;
        b.preferences_project(&cb).await.unwrap();
        let inherited = selected(&b, &key).await;
        assert_eq!(inherited.source, PreferenceSource::Fleet);
        assert_eq!(inherited.effective, Val::CiInputPolicy(allow));
        assert!(!b.preferences_project(&cb).await.unwrap(), "acknowledgement-only projection is not a Core change");
        drop(b);
        let reopened = NativeSettingsStore::open(db.path(), "b".into()).unwrap();
        reopened.preferences_initialize(&cb, cb.persisted_settings().unwrap().as_ref()).unwrap();
        assert_eq!(selected(&reopened, &key).await, inherited);
        set(&a, PreferenceScope::Fleet, key.clone(), PreferenceChange::Inherit).await;
        reopened.merge_from("mesh-a", a.encode_for("mesh-b").await.unwrap()).await.unwrap();
        reopened.preferences_project(&cb).await.unwrap();
        assert_eq!(selected(&reopened, &key).await.effective, Val::CiInputPolicy(ForgeCiInputPolicy::default()));
        assert!(cb.settings().unwrap().0.ci_input_policies.is_empty());
    }

    #[tokio::test]
    async fn ci_input_policy_invalid_keys_values_and_stale_cas_do_not_publish() {
        let dir = tempfile::tempdir().unwrap();
        let store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
        store.preferences_migrate(None).await.unwrap();
        let repository = repository("71"); let account = account(1); let valid_key = key(&repository, &account);
        let encoded = encode_key(&valid_key).unwrap();
        assert_eq!(decode_key(&encoded).unwrap(), valid_key);
        let before = store.preferences_snapshot().await.unwrap();
        let mut invalid_policy = policy("safe"); invalid_policy.pipeline_variables.insert("EMPTY".into(), vec![]);
        let mut invalid_control = policy("safe"); invalid_control.pipeline_variables.insert("MODE".into(), vec!["unsafe\nvalue".into()]);
        let edits = [
            (valid_key.clone(), Val::CiInputPolicy(invalid_policy.clone())),
            (valid_key.clone(), Val::CiInputPolicy(invalid_control)),
            (valid_key.clone(), Val::TaskDismissal(30)),
            (key(&self::repository("071"), &account), Val::CiInputPolicy(policy("safe"))),
            (key(&repository, &ForgeAccountId("not-an-account".into())), Val::CiInputPolicy(policy("safe"))),
            (key(&ForgeRepositoryRef { origin: ForgeOriginId("https://gitlab.example/team/".into()), id: repository.id.clone() }, &account), Val::CiInputPolicy(policy("safe"))),
        ];
        for (key, value) in edits {
            assert!(matches!(store.preferences_apply(PreferencesApply { expected: before.revision.clone(), scope: PreferenceScope::ThisMachine,
                edits: vec![PreferenceEdit { key, change: PreferenceChange::Set(value) }] }).await, Err(PreferenceApplyError::Invalid(_))));
            assert_eq!(store.preferences_snapshot().await.unwrap(), before);
        }
        assert!(validate_operation(&encoded, &DesiredValue::Set(serde_json::to_value(Val::CiInputPolicy(invalid_policy)).unwrap())).is_err(), "signed incoming operations use the same policy validation");
        assert!(decode_key(&format!("{encoded}=")).is_err(), "base64 aliases cannot create another key");
        set(&store, PreferenceScope::ThisMachine, valid_key.clone(), PreferenceChange::Set(Val::CiInputPolicy(policy("safe")))).await;
        let current = store.preferences_snapshot().await.unwrap();
        assert!(matches!(store.preferences_apply(PreferencesApply { expected: before.revision, scope: PreferenceScope::ThisMachine,
            edits: vec![PreferenceEdit { key: valid_key, change: PreferenceChange::Default }] }).await, Err(PreferenceApplyError::Stale)));
        assert_eq!(store.preferences_snapshot().await.unwrap(), current);
    }

    #[tokio::test]
    async fn ci_input_policy_competing_fleet_heads_fail_closed_until_resolved() {
        let da = tempfile::tempdir().unwrap(); let db = tempfile::tempdir().unwrap();
        let a = NativeSettingsStore::open(da.path(), "a".into()).unwrap();
        let b = NativeSettingsStore::open(db.path(), "b".into()).unwrap();
        a.preferences_migrate(None).await.unwrap(); b.preferences_migrate(None).await.unwrap();
        pair(&a, &b).await;
        let repository = repository("71"); let account = account(1); let key = key(&repository, &account);
        set(&a, PreferenceScope::Fleet, key.clone(), PreferenceChange::Set(Val::CiInputPolicy(policy("a")))).await;
        set(&b, PreferenceScope::Fleet, key.clone(), PreferenceChange::Set(Val::CiInputPolicy(policy("b")))).await;
        let ea = a.encode_for("mesh-b").await.unwrap(); let eb = b.encode_for("mesh-a").await.unwrap();
        a.merge_from("mesh-b", eb).await.unwrap(); b.merge_from("mesh-a", ea).await.unwrap();
        for store in [&a, &b] {
            let choice = selected(store, &key).await;
            assert!(choice.conflict);
            assert_eq!(choice.source, PreferenceSource::Conflict);
            assert_eq!(choice.effective, Val::CiInputPolicy(ForgeCiInputPolicy::default()));
            let core = Core::open_in_memory().unwrap();
            store.preferences_project(&core).await.unwrap();
            assert!(core.settings().unwrap().0.ci_input_policies.is_empty());
        }
        set(&a, PreferenceScope::Fleet, key.clone(), PreferenceChange::Set(Val::CiInputPolicy(policy("resolved")))).await;
        b.merge_from("mesh-a", a.encode_for("mesh-b").await.unwrap()).await.unwrap();
        let resolved = selected(&b, &key).await;
        assert!(!resolved.conflict);
        assert_eq!(resolved.source, PreferenceSource::Fleet);
        assert_eq!(resolved.effective, Val::CiInputPolicy(policy("resolved")));
    }

    #[tokio::test]
    async fn ci_input_policy_real_actor_rebinding_separates_account_repository_and_origin() {
        use noli_ui_api::{ForgeAccountState, ForgeAuthMethod, ForgeCacheContext, ForgeCredentialScope, NativeForgeAccount};
        let dir = tempfile::tempdir().unwrap();
        let store = NativeSettingsStore::open(dir.path(), "ci-policy".into()).unwrap();
        store.preferences_migrate(None).await.unwrap();
        let repository = repository("71"); let first = account(1); let second = account(2);
        set(&store, PreferenceScope::ThisMachine, key(&repository, &first), PreferenceChange::Set(Val::CiInputPolicy(policy("first")))).await;
        let core = std::sync::Arc::new(Core::open_in_memory().unwrap());
        store.preferences_project(&core).await.unwrap();
        let origin = noli_ui_api::ForgeOrigin {
            artifact_registry_base: None,
            id: repository.origin.clone(), provider: noli_ui_api::ForgeKind::Gitlab,
            web_base: repository.origin.0.clone(), rest_base: format!("{}/api/v4", repository.origin.0),
            graphql_base: None, ca_policy: None, revision: 1,
        };
        core.put_forge_origin(&origin).unwrap();
        core.put_forge_repository(&noli_ui_api::ForgeRepository {
            repository: repository.clone(), path: "group/repo".into(),
            web_url: format!("{}/group/repo", origin.web_base), default_branch: Some("main".into()),
            upstream: None, fetched_ms: 1,
        }, None, origin.revision).unwrap();
        for id in [&first, &second] {
            assert!(core.compare_exchange_forge_account(None, &NativeForgeAccount {
                id: id.clone(), origin: repository.origin.clone(), user_id: "same-native-user".into(), login: "same-login".into(),
                method: ForgeAuthMethod::ScopedToken, scopes: vec![], installations: vec![], installation_access: vec![], app_install_url: None, verified_ms: 1,
                scope: ForgeCredentialScope::Fleet, state: ForgeAccountState::Ready, source_machine: Some("ci-policy".into()), authorization_generation: 1,
            }).unwrap());
        }
        let initial = core.bind_forge_actor(&repository, &first).unwrap();
        drop(store);
        let runtime = policy_runtime(dir.path(), core.clone());
        let mut context = ForgeCacheContext { repository: repository.clone(), account: first.clone(), authorization_generation: 1,
            binding_generation: Some(initial.generation), origin_revision: 1, ca_policy: None };
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), policy("first"));
        let rebound = core.bind_forge_actor(&repository, &second).unwrap();
        assert!(rebound.generation > initial.generation);
        context.account = second.clone(); context.binding_generation = Some(rebound.generation);
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), ForgeCiInputPolicy::default());
        runtime.apply_preferences(PreferencesApply { expected: runtime.get_preferences().await.unwrap().revision, scope: PreferenceScope::ThisMachine,
            edits: vec![PreferenceEdit { key: key(&repository, &second), change: PreferenceChange::Set(Val::CiInputPolicy(policy("second"))) }] }).await.unwrap();
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), policy("second"));
        context.repository = self::repository("72");
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), ForgeCiInputPolicy::default());
        context.repository = repository.clone(); context.repository.origin = ForgeOriginId("https://other.example/team".into());
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), ForgeCiInputPolicy::default());
        context.repository = repository; context.account = first;
        assert_eq!(runtime.forge_ci_input_policy(&context).unwrap(), policy("first"));
        runtime.shutdown().await;
    }
}
