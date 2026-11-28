//! Server settings. Secrets stay in the separate secret store.

use std::collections::BTreeSet;
use std::sync::Arc;

use noli_core::{CommandId, DecidedEvent, ServerSettings};
use noli_ui_api::{self as ui, Change};

use crate::runtime::{Failure, Result, Runtime};



/// Applies machine-local `patch` fields without rewriting durable preferences.
fn patched(mut settings: ServerSettings, patch: &ui::SettingsPatch) -> Result<ServerSettings> {
    if let Some(value) = patch.chat_width {
        settings.chat_width = value;
    }
    if let Some(storage) = &patch.storage_cleanup {
        for days in [storage.browser_artifacts_after_days, storage.logs_after_days].into_iter().flatten() {
            if !(1..=3650).contains(&days) {
                return Err(Failure::input("settings.invalid", "Choose retention between 1 and 3650 days, or turn it off."));
            }
        }
        settings.storage_cleanup.browser_artifacts_after_days = storage.browser_artifacts_after_days;
        settings.storage_cleanup.logs_after_days = storage.logs_after_days;
    }
    if let Some(value) = patch.auto_respond_to_advisor {
        settings.auto_respond_to_advisor = value;
    }
    match &patch.project_base_dir {
        Some(Change::Set(dir)) => {
            let dir = dir.trim();
            if dir.is_empty() || !(dir.starts_with('/') || dir.starts_with('~')) {
                return Err(Failure::input(
                    "settings.invalid",
                    "Enter an absolute folder, or one starting with ~.",
                ));
            }
            settings.project_base_dir = Some(dir.to_owned());
        }
        Some(Change::Clear) => settings.project_base_dir = None,
        None => {}
    }
    if let Some(omp) = &patch.omp {
        let next = validated_omp(omp.clone())?;
        immutable_environments(&settings.omp, &next)?;
        settings.omp.model_thinking = next.model_thinking;
    }
    Ok(settings)
}


fn invalid_omp(message: impl Into<String>) -> Failure {
    Failure::input("settings.invalid", message)
}

fn profile_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'))
}

fn configured_path(path: &str) -> Result<String> {
    let path = path.trim();
    if path.is_empty() || path.chars().any(char::is_control)
        || !(path.starts_with('/') || path == "~" || path.starts_with("~/")) {
        return Err(invalid_omp("OMP paths must be absolute or start with ~/ ."));
    }
    Ok(path.to_owned())
}


fn effort(level: &str) -> Result<String> {
    let level = level.trim();
    if !["off", "minimal", "low", "medium", "high", "xhigh", "max", "auto"].contains(&level) {
        return Err(invalid_omp("Choose a supported OMP thinking level."));
    }
    Ok(level.to_owned())
}

fn validated_omp(mut omp: ui::OmpSettings) -> Result<ui::OmpSettings> {
    let mut ids = BTreeSet::new();
    for profile in &mut omp.profiles {
        if !profile_id(&profile.id) || !ids.insert(profile.id.clone()) {
            return Err(invalid_omp("Profile ids must be unique lowercase identifiers of at most 64 characters."));
        }
        profile.name = profile.name.trim().to_owned();
        if profile.name.is_empty() || profile.name.chars().any(char::is_control) {
            return Err(invalid_omp("Enter a display name for every OMP profile."));
        }
        match &mut profile.source {
            ui::OmpProfileSource::Managed | ui::OmpProfileSource::Default => {}
            ui::OmpProfileSource::Named { name } => {
                *name = name.trim().to_owned();
                if name.is_empty() || matches!(name.as_str(), "." | "..")
                    || !name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')) {
                    return Err(invalid_omp("Named OMP profiles must be a single safe folder name."));
                }
            }
            ui::OmpProfileSource::AgentDir { path } => *path = configured_path(path)?,
        }
        for path in &mut profile.config_files {
            *path = configured_path(path)?;
            if path.contains(':') {
                return Err(invalid_omp("OMP overlay paths cannot contain colons."));
            }
        }
    }
    if !omp.profile(Some(&omp.default_profile)).is_some_and(|p| p.enabled) {
        return Err(invalid_omp("The active Oh My Pi environment must exist and remain available."));
    }
    let mut levels = std::collections::BTreeMap::new();
    for (model, level) in omp.model_thinking {
        let model = generation_model(&model, "thinking override")?;
        if model.starts_with('@') || model.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(invalid_omp("Thinking overrides require concrete provider/model ids."));
        }
        if levels.insert(model, effort(&level)?).is_some() {
            return Err(invalid_omp("Thinking overrides must use unique model ids."));
        }
    }
    omp.model_thinking = levels;
    Ok(omp)
}

/// Normal settings may change model effort preferences, never environment identities.
fn immutable_environments(old: &ui::OmpSettings, new: &ui::OmpSettings) -> Result<()> {
    let visible: Vec<_> = old.profiles.iter().filter(|profile| profile.id == old.default_profile).cloned().collect();
    if old.default_profile != new.default_profile || (old.profiles != new.profiles && visible != new.profiles) {
        return Err(Failure::conflict("settings.environment_locked", "Oh My Pi has one active environment per machine. Environment storage identities cannot be edited through settings."));
    }
    Ok(())
}


/// A concrete model selector for an OMP effort override, both parts nonempty
/// and trimmed; `name` identifies the setting in the error.
fn generation_model(model: &str, name: &str) -> Result<String> {
    model
        .split_once('/')
        .map(|(provider, id)| (provider.trim(), id.trim()))
        .filter(|(provider, id)| !provider.is_empty() && !id.is_empty())
        .map(|(provider, id)| format!("{provider}/{id}"))
        .ok_or_else(|| {
            Failure::input(
                "settings.invalid",
                format!("Enter the {name} model as provider/model."),
            )
        })
}


impl Runtime {
    /// Reads Core on the blocking pool.
    pub async fn settings(&self) -> Result<ui::Settings> {
        let core = self.core().clone();
        let (mut settings, revision) = tokio::task::spawn_blocking(move || core.settings()).await
            .map_err(|_| Failure::internal("settings.read", "Settings could not be read."))??;
        settings.omp.profiles.retain(|profile| profile.id == settings.omp.default_profile);
        Ok(ui::Settings {
            revision,
            chat_width: settings.chat_width,
            storage_cleanup: settings.storage_cleanup,
            remote_branch_preferences: settings.remote_branch_preferences,
            task_dismissal: settings.task_dismissal,
            default_workspace: settings.default_workspace,
            submodule_policy: settings.submodule_policy,
            auto_respond_to_advisor: settings.auto_respond_to_advisor,
            auto_settle_on_merge: settings.auto_settle_on_merge,
            auto_settle_on_close: settings.auto_settle_on_close,
            auto_settle_after_days: settings.auto_settle_after_days,
            refresh_interval_secs: settings.refresh_interval_secs,
            project_base_dir: settings.project_base_dir,
            omp: settings.omp,
            secret_store: self.secrets.info(),
        })
    }

    /// Validates the whole patch before recording settings.
    pub(crate) async fn patch_settings(
        self: &Arc<Self>,
        patch: ui::SettingsPatch,
    ) -> Result<ui::Settings> {
        let gate = self.profile_gate.lock().await;
        let (current, _) = self.core().settings()?;
        let previous_omp = current.omp.clone();
        if let Some(omp) = &patch.omp {
            immutable_environments(&previous_omp, omp)?;
        }
        let next = patched(current, &patch)?;
        let next_omp = next.omp.clone();
        let omp_changed = previous_omp != next_omp;
        self.core().apply(
            None,
            &CommandId::generate(),
            vec![DecidedEvent::SettingsChanged { settings: next }],
            Vec::new(),
        )?;
        if omp_changed {
            self.invalidate_model_catalogs(&previous_omp, &next_omp);
        }
        drop(gate);
        self.reactor.wake();
        if patch.storage_cleanup.is_some() {
            self.request_storage_cleanup();
        }
        if omp_changed {
            let runtime = Arc::clone(self);
            tokio::spawn(async move {
                if let Err(e) = runtime.probe_server(false).await {
                    tracing::warn!(error = %e, "the machine could not be probed");
                }
            });
            if omp_changed {
                let runtime = Arc::clone(self);
                tokio::spawn(async move { runtime.refresh_model_catalog().await; });
            }
        }
        self.settings().await
    }

    /// Retry materialization of current native settings without blocking on unchanged profiles.
    pub(crate) async fn recover_pending_native_settings(&self) -> Result<()> {
        // Only the active environment can materialize; the background refresh runs
        // SDK work only when something changed or a failed retry's backoff expired.
        if !self.native_settings.status().await.pending_profiles.is_empty()
            && let Err(error) = self.refresh_native_settings_background().await {
            crate::native_control::warn_limited("settings.native_pending", &error.to_string(), "native defaults pending recovery failed");
        }
        Ok(())
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn storage_retention_rejects_invalid_deadlines_without_resetting_worktree_rules() {
        let mut current = ServerSettings::default();
        current.storage_cleanup.worktree_on_delete = true;
        current.storage_cleanup.worktree_after_days = Some(14);
        for days in [0, 3651, u32::MAX] {
            for slot in 0..2 {
                let policy = ui::LocalStorageCleanup {
                    browser_artifacts_after_days: (slot == 0).then_some(days),
                    logs_after_days: (slot == 1).then_some(days),
                };
                assert!(patched(current.clone(), &ui::SettingsPatch { storage_cleanup: Some(policy), ..Default::default() }).is_err());
            }
        }
        assert_eq!(patched(current.clone(), &ui::SettingsPatch::default()).unwrap(), current);
        for days in [1, 3650] {
            let policy = ui::LocalStorageCleanup { browser_artifacts_after_days: Some(days), logs_after_days: Some(days) };
            let next = patched(current.clone(), &ui::SettingsPatch { storage_cleanup: Some(policy), ..Default::default() }).unwrap();
            assert_eq!(next.storage_cleanup.browser_artifacts_after_days, Some(days));
            assert_eq!(next.storage_cleanup.logs_after_days, Some(days));
            assert_eq!(next.storage_cleanup.worktree_after_days, Some(14));
            assert!(next.storage_cleanup.worktree_on_delete);
        }
    }


    #[test]
    fn profiles_require_safe_unique_ids_paths_and_enabled_default() {
        let base = ui::OmpSettings::default();
        for id in ["", "Upper", "../escape", "-leading", "with space"] {
            let mut omp = base.clone();
            omp.profiles[0].id = id.into();
            omp.default_profile = id.into();
            assert!(validated_omp(omp).is_err(), "{id}");
        }
        let mut duplicate = base.clone();
        duplicate.profiles.push(duplicate.profiles[0].clone());
        assert!(validated_omp(duplicate).is_err());
        let mut disabled = base.clone();
        disabled.profiles[0].enabled = false;
        assert!(validated_omp(disabled).is_err());
        let mut empty = base.clone();
        empty.profiles.clear();
        assert!(validated_omp(empty).is_err());
        let mut singular = base.clone();
        singular.profiles[0].id = "work".into();
        singular.default_profile = "work".into();
        assert!(validated_omp(singular).is_ok());
        for source in [
            ui::OmpProfileSource::Named { name: "../work".into() },
            ui::OmpProfileSource::AgentDir { path: "relative/agent".into() },
        ] {
            let mut omp = base.clone();
            omp.profiles[0].source = source;
            assert!(validated_omp(omp).is_err());
        }
        let mut overlay = base.clone();
        overlay.profiles[0].config_files.push("/tmp/a:/tmp/b".into());
        assert!(validated_omp(overlay).is_err());
        let mut good = base;
        good.profiles[0].source = ui::OmpProfileSource::Managed;
        good.model_thinking.insert(" openai / gpt-5 ".into(), " high ".into());
        let good = validated_omp(good).unwrap();
        assert_eq!(good.model_thinking.get("openai/gpt-5").map(String::as_str), Some("high"));
    }

    #[test]
    fn noli_model_effort_preferences_reject_invalid_selectors_and_levels() {
        for model in ["@", "@bad role", "provider/", "model-only", "p/model with space"] {
            let mut omp = ui::OmpSettings::default();
            omp.model_thinking.insert(model.into(), "high".into());
            assert!(validated_omp(omp).is_err(), "{model}");
        }
        for level in ["extreme", "inherit"] {
            let mut omp = ui::OmpSettings::default();
            omp.model_thinking.insert("provider/model".into(), level.into());
            assert!(validated_omp(omp).is_err());
        }
        let mut omp = ui::OmpSettings::default();
        omp.model_thinking.insert("@smol".into(), "high".into());
        assert!(validated_omp(omp).is_err());
    }

    #[test]
    fn normal_settings_cannot_select_create_enable_or_reconfigure_environments() {
        let old = ui::OmpSettings::default();
        assert!(immutable_environments(&old, &old).is_ok());
        for change in 0..5 {
            let mut next = old.clone();
            match change {
                0 => next.default_profile = "other".into(),
                1 => next.profiles.push(ui::OmpProfile { id: "other".into(), ..old.profiles[0].clone() }),
                2 => next.profiles[0].enabled = false,
                3 => next.profiles[0].source = ui::OmpProfileSource::Default,
                _ => next.profiles[0].config_files.push("/tmp/config.yml".into()),
            }
            assert!(immutable_environments(&old, &next).is_err());
        }
        let mut preferences = old.clone();
        preferences.model_thinking.insert("p/model".into(), "high".into());
        assert!(immutable_environments(&old, &preferences).is_ok());
    }

    #[test]
    fn public_settings_reject_removed_host_default_and_binary_fields() {
        for key in ["binary", "default_model", "default_thinking", "default_approval"] {
            let mut value = serde_json::to_value(ui::OmpSettings::default()).unwrap();
            value.as_object_mut().unwrap().insert(key.into(), serde_json::json!("unsupported"));
            assert!(serde_json::from_value::<ui::OmpSettings>(value).is_err());
        }
    }


    #[test]
    fn single_environment_public_effort_patch_preserves_historical_descriptors() {
        let mut base = ServerSettings::default();
        base.omp.profiles.push(ui::OmpProfile { id: "active-import".into(), ..base.omp.profiles[0].clone() });
        base.omp.default_profile = "active-import".into();
        let mut public = base.omp.clone();
        public.profiles.retain(|profile| profile.id == public.default_profile);
        public.model_thinking.insert("p/model".into(), "high".into());
        let next = patched(base.clone(), &ui::SettingsPatch { omp: Some(public), ..Default::default() }).unwrap();
        assert_eq!(next.omp.profiles, base.omp.profiles);
        assert_eq!(next.omp.default_profile, base.omp.default_profile);
        assert_eq!(next.omp.model_thinking["p/model"], "high");
    }

    #[test]
    fn chat_width_patch_preserves_other_settings_and_omitted_width() {
        let base = ServerSettings::default();
        for width in [ui::ChatWidth::Comfortable, ui::ChatWidth::Wide, ui::ChatWidth::Full] {
            let next = patched(base.clone(), &ui::SettingsPatch { chat_width: Some(width), ..Default::default() }).unwrap();
            assert_eq!(next, ServerSettings { chat_width: width, ..base.clone() });
            assert_eq!(patched(next.clone(), &ui::SettingsPatch::default()).unwrap(), next);
        }
    }

    #[test]
    fn advisor_response_patch_is_opt_in_and_preserves_omp_settings() {
        let base = ServerSettings::default();
        assert!(!base.auto_respond_to_advisor);
        let enabled = patched(base.clone(), &ui::SettingsPatch {
            auto_respond_to_advisor: Some(true),
            ..Default::default()
        }).unwrap();
        assert!(enabled.auto_respond_to_advisor);
        assert_eq!(enabled.omp, base.omp);
        assert_eq!(patched(enabled.clone(), &ui::SettingsPatch::default()).unwrap(), enabled);
        let disabled = patched(enabled, &ui::SettingsPatch {
            auto_respond_to_advisor: Some(false),
            ..Default::default()
        }).unwrap();
        assert_eq!(disabled, base);
    }

    #[test]
    fn invalid_patches_are_refused() {
        let base = ServerSettings::default();
        let bad = [
            ui::SettingsPatch {
                project_base_dir: Some(Change::Set("  ".into())),
                ..Default::default()
            },
            ui::SettingsPatch {
                project_base_dir: Some(Change::Set("Developer".into())),
                ..Default::default()
            },
        ];
        for patch in &bad {
            assert!(patched(base.clone(), patch).is_err(), "{patch:?}");
        }
        let ok = ui::SettingsPatch {
            project_base_dir: Some(Change::Set("~/src".into())),
            ..Default::default()
        };
        let next = patched(base, &ok).expect("valid");
        assert_eq!(next.project_base_dir.as_deref(), Some("~/src"));
    }


}
