//! Per-profile Gateway projections, warmed from identity-bound disk caches.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use noli_ui_api as ui;
use serde::{Deserialize, Serialize};

use crate::reactor::now_ms;
use crate::runtime::{Failure, Result, Runtime};

const REFRESH_EVERY: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Identity {
    source: ui::OmpProfileSource,
    config_files: Vec<String>,
    #[serde(default)]
    runtime: Option<String>,
    #[serde(default)]
    gateway: bool,
}

impl Identity {
    fn of(_settings: &ui::OmpSettings, profile: &ui::OmpProfile, runtime: Option<String>) -> Self {
        Self {
            source: profile.source.clone(),
            config_files: profile.config_files.clone(),
            runtime,
            gateway: true,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CachedCatalog {
    profile_id: String,
    identity: Identity,
    catalog: ui::ModelCatalog,
}

fn cached_catalog(bytes: &[u8], id: &str, identity: &Identity) -> Option<ui::ModelCatalog> {
    let cached: CachedCatalog = serde_json::from_slice(bytes).ok()?;
    (cached.profile_id == id && cached.identity == *identity).then_some(ui::ModelCatalog {
        refreshing: false,
        error: None,
        ..cached.catalog
    })
}

impl Runtime {
    fn catalog_path(&self, id: &str) -> PathBuf {
        self.data_dir.join(format!("model-catalog-{id}.json"))
    }

    pub(crate) fn load_model_catalog(&self) {
        let referenced = self.core().referenced_profiles().unwrap_or_default();
        let Ok((settings, _)) = self.core().settings() else { return };
        let mut catalogs = self.model_catalogs.lock();
        for profile in settings.omp.profiles.iter().filter(|p| p.id == settings.omp.default_profile || referenced.contains(&p.id)) {
            let identity = Identity::of(&settings.omp, profile, self.omp_setup.managed.selection().ok().map(|selection| selection.id));
            let path = self.catalog_path(&profile.id);
            let cached = match noli_platform::fs::read(&path) {
                Ok(bytes) => cached_catalog(&bytes, &profile.id, &identity),
                Err(_) => None,
            };
            catalogs.insert(profile.id.clone(), cached.unwrap_or_default());
        }
    }

    pub(crate) fn model_catalogs(&self) -> BTreeMap<String, ui::ModelCatalog> {
        self.model_catalogs.lock().clone()
    }

    /// Removes disabled, removed or reconfigured entries before publishing settings.
    pub(crate) fn invalidate_model_catalogs(&self, old: &ui::OmpSettings, new: &ui::OmpSettings) {
        let referenced = self.core().referenced_profiles().unwrap_or_default();
        let mut catalogs = self.model_catalogs.lock();
        catalogs.retain(|id, _| {
            let Some(profile) = new.profile(Some(id)).filter(|p| p.id == new.default_profile || referenced.contains(&p.id)) else { return false };
            old.profile(Some(id)).is_some_and(|previous| {
                Identity::of(old, previous, None) == Identity::of(new, profile, None)
            })
        });
        for profile in new.profiles.iter().filter(|p| p.id == new.default_profile || referenced.contains(&p.id)) {
            catalogs.entry(profile.id.clone()).or_default();
        }
        drop(catalogs);
        self.publish_catalogs();
    }

    pub(crate) async fn run_model_catalog(runtime: std::sync::Weak<Self>) {
        let Some(mut rt) = runtime.upgrade() else { return };
        // The typed store generation covers committed catalog and effective
        // policy changes, not quota forecasts or policy preview metadata.
        let mut catalog = rt.gateway.store().ok().map(|store| store.subscribe_catalog_generation());
        let cancel = rt.gateway.cancellation();
        loop {
            if let Some(catalog) = &mut catalog {
                catalog.borrow_and_update();
            }
            rt.refresh_model_catalog().await;
            drop(rt);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                changed = async {
                    match &mut catalog {
                        Some(catalog) => catalog.changed().await,
                        None => std::future::pending().await,
                    }
                } => { if changed.is_err() { return; } },
                _ = tokio::time::sleep(REFRESH_EVERY) => {},
            }
            let Some(next) = runtime.upgrade() else { return };
            rt = next;
        }
    }

    /// Serializes refreshes, including refreshes queued by an in-flight config edit.
    pub(crate) async fn refresh_model_catalog(self: &Arc<Self>) {
        let _refresh = self.catalog_gate.lock().await;
        let ids = match self.core().settings() {
            Ok((settings, _)) => {
                let referenced = self.core().referenced_profiles().unwrap_or_default();
                settings.omp.profiles.into_iter().filter(|p| p.id == settings.omp.default_profile || referenced.contains(&p.id)).map(|p| p.id).collect::<Vec<_>>()
            },
            Err(_) => return,
        };
        for id in ids {
            // The first executable verification hashes the binary; keep it off the
            // gate and off async workers. The commit below re-checks the identity.
            let runtime_id = self.omp_setup.managed.selection_async().await.ok().map(|selection| selection.id);
            let identity = {
                let _profile = self.profile_gate.lock().await;
                let Ok((settings, _)) = self.core().settings() else { continue };
                let Some(profile) = settings.omp.profile(Some(&id)) else { continue };
                let identity = Identity::of(&settings.omp, profile, runtime_id);
                self.update_catalog(&id, |catalog| catalog.refreshing = true);
                identity
            };
            let runtime = self.clone();
            let next = tokio::task::spawn_blocking(move || {
                crate::gateway::omp_projection::picker(&runtime.gateway)
            })
            .await
            .unwrap_or_else(|_| ui::ModelCatalog {
                fetched_ms: Some(now_ms()),
                error: Some(
                    "Models are temporarily unavailable while Noli Gateway recovers.".into(),
                ),
                ..Default::default()
            });
            // Projection may finish after the profile was changed or disabled. Neither
            // the visible catalog nor its disk cache may accept that old result.
            let runtime_id = self.omp_setup.managed.selection_async().await.ok().map(|selection| selection.id);
            let _profile = self.profile_gate.lock().await;
            let Ok((settings, _)) = self.core().settings() else { continue };
            let Some(profile) = settings.omp.profile(Some(&id)) else { continue };
            if Identity::of(&settings.omp, profile, runtime_id) != identity { continue; }
            self.save_catalog(&id, identity, &next).await;
            self.update_catalog(&id, |catalog| *catalog = next);
        }
        let _ = self.recover_pending_native_settings().await;
        self.refresh_context_policies();
    }

    /// Rewrites the disk cache only when the projection or its identity changed;
    /// a periodic refresh that differs only in `fetched_ms` keeps the file.
    async fn save_catalog(&self, id: &str, identity: Identity, catalog: &ui::ModelCatalog) {
        let path = self.catalog_path(id);
        let cached = CachedCatalog { profile_id: id.to_owned(), identity, catalog: catalog.clone() };
        let written = tokio::task::spawn_blocking(move || {
            if let Ok(bytes) = noli_platform::fs::read(&path)
                && let Ok(previous) = serde_json::from_slice::<CachedCatalog>(&bytes)
                && previous.profile_id == cached.profile_id && previous.identity == cached.identity
                && (ui::ModelCatalog { fetched_ms: cached.catalog.fetched_ms, ..previous.catalog }) == cached.catalog
            {
                return Ok(());
            }
            let bytes = serde_json::to_vec(&cached).map_err(std::io::Error::other)?;
            crate::paths::write_atomic(&path, &bytes, 0o600)
        }).await;
        if let Ok(Err(error)) | Err(error) = written.map_err(std::io::Error::other) {
            crate::native_control::warn_limited("catalog.cache_write", &error.to_string(), "the model catalog cache could not be written");
        }
    }

    fn update_catalog(&self, id: &str, change: impl FnOnce(&mut ui::ModelCatalog)) {
        change(self.model_catalogs.lock().entry(id.to_owned()).or_default());
        self.publish_catalogs();
    }

    fn publish_catalogs(&self) {
        // Catalog mutation guards are dropped before publication. Read the latest
        // catalog under the watch lock so an older publisher cannot restore old data.
        self.server_info.send_if_modified(|latest| {
            let Some(info) = latest else { return false; };
            let catalogs = self.model_catalogs();
            let setup = self.setup_state();
            if info.model_catalogs == catalogs && info.omp_setup == setup
                && !info.source_revision.is_empty() { return false; }
            info.model_catalogs = catalogs;
            info.omp_setup = setup;
            Self::mark_server_info_full(info);
            true
        });
    }
}

pub(crate) fn start(runtime: &Arc<Runtime>) {
    tokio::spawn(Runtime::run_model_catalog(Arc::downgrade(runtime)));
}

#[cfg(test)]
#[path = "model_catalog_refresh_tests.rs"]
mod refresh_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_rejects_another_profile_or_launch_identity() {
        let settings = ui::OmpSettings::default();
        let identity = Identity::of(&settings, &settings.profiles[0], None);
        let cached = CachedCatalog {
            profile_id: "default".into(), identity: identity.clone(),
            catalog: ui::ModelCatalog { fetched_ms: Some(123), ..Default::default() },
        };
        let bytes = serde_json::to_vec(&cached).unwrap();
        assert_eq!(cached_catalog(&bytes, "default", &identity).unwrap().fetched_ms, Some(123));
        assert!(cached_catalog(&bytes, "work", &identity).is_none());
        for changed in [
            Identity { source: ui::OmpProfileSource::Named { name: "work".into() }, ..identity.clone() },
            Identity { config_files: vec!["/opt/work.yml".into()], ..identity.clone() },
            Identity { runtime: Some("another-state-generation".into()), ..identity.clone() },
            Identity { gateway: false, ..identity.clone() },
        ] {
            assert!(cached_catalog(&bytes, "default", &changed).is_none());
        }
    }
}
