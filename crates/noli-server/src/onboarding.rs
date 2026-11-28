//! Prepare Noli's private Oh My Pi environment without importing system data.
use std::{collections::BTreeMap, sync::Arc};
use noli_core::{CommandId, DecidedEvent};
use noli_ui_api as ui;
use serde_json::{Value, json};
use crate::runtime::{Failure, Result, Runtime};

const COMPLETION_MARKER: &str = "onboarding-complete.json";
fn unavailable() -> Failure {
    Failure::other(ui::ErrorClass::Unavailable, "onboarding.runtime", "The private Oh My Pi environment needs attention. Retry after runtime preparation; existing configuration is unchanged.")
}
impl Runtime {
    pub(crate) async fn ensure_automatic_onboarding(self: &Arc<Self>) -> Result<Value> {
        let profile = self.core().settings()?.0.omp.default_profile;
        self.onboarding_control(&profile, "onboarding.prepare", &BTreeMap::new(), false).await
    }
    pub(crate) async fn onboarding_control(self: &Arc<Self>, profile: &str, workflow: &str, parameters: &BTreeMap<String, Value>, _confirmation: bool) -> Result<Value> {
        if !matches!(workflow, "onboarding.status" | "onboarding.prepare") {
            return Err(Failure::input("onboarding.workflow", "Unknown onboarding workflow."));
        }
        if !parameters.is_empty() {
            return Err(Failure::input("onboarding.parameters", "Environment preparation accepts no selections or secret values."));
        }
        let _gate = self.profile_gate.lock().await;
        let (settings, _) = self.core().settings()?;
        if profile != settings.omp.default_profile {
            return Err(Failure::conflict("native.environment_locked", "Setup targets this machine's active Oh My Pi environment only."));
        }
        let ready = self.omp_setup.managed.selection().is_ok();
        let completed = noli_platform::fs::read(self.omp_setup.managed.directory.join(COMPLETION_MARKER)).ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|marker| marker["completed"] == true && marker["profile"].as_str() == Some(profile));
        if completed || workflow == "onboarding.status" || !ready {
            return Ok(json!({"profile":profile,"completion":completed,"runtime_ready":ready,"warnings":[]}));
        }
        // Keep an existing managed environment; never overwrite its configuration.
        let managed = settings.omp.profile(Some(profile)).is_some_and(|entry| entry.source == ui::OmpProfileSource::Managed);
        let target = if managed { profile.to_owned() } else { format!("managed-{}", uuid::Uuid::now_v7().simple()) };
        self.onboarding_register_bridge(&target).await?;
        self.onboarding_publish(&target)?;
        self.onboarding_complete(&target)?;
        Ok(json!({"profile":target,"completion":true,"runtime_ready":true,"warnings":[]}))
    }
    async fn onboarding_register_bridge(&self, target: &str) -> Result<()> {
        let selected = self.omp_setup.managed.selection().map_err(|_| unavailable())?;
        let bridge = crate::bridge_updates::Active { version: selected.bridge_version, commit: selected.bridge_commit };
        let directory = bridge.directory(&self.data_dir).map_err(|_| unavailable())?;
        let (_, _, launcher) = self.omp_setup.managed.snapshot_launcher(target, self.launcher.clone(), Vec::new(), false).await.map_err(|_| unavailable())?;
        self.register_bridge_using(&launcher, &directory).await
    }
    fn onboarding_complete(&self, profile: &str) -> Result<()> {
        let bytes = serde_json::to_vec(&json!({"profile":profile,"completed":true})).map_err(|_| unavailable())?;
        crate::paths::write_atomic(&self.omp_setup.managed.directory.join(COMPLETION_MARKER), &bytes, 0o600).map_err(|_| unavailable())
    }
    fn onboarding_publish(&self, id: &str) -> Result<()> {
        let (mut settings, _) = self.core().settings()?;
        if !settings.omp.profiles.iter().any(|profile| profile.id == id) {
            settings.omp.profiles.push(ui::OmpProfile { id: id.into(), name: "Oh My Pi".into(), source: ui::OmpProfileSource::Managed, config_files: Vec::new(), enabled: true });
        }
        settings.omp.default_profile = id.into();
        self.core().apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], Vec::new())?;
        self.model_catalogs.lock().clear();
        self.reactor.wake();
        Ok(())
    }
}
