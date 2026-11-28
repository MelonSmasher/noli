//! What the server's machine is and has: facts, agents, Git, terminal editors,
//! native forge accounts and the database, probed at startup and on `server.rescan`, and
//! kept in [`Runtime::server_info`].
//!
//! Every watch frame is complete. Full-source changes mint an opaque revision;
//! approval-only publications retain it and replace only canonical approval fields.
//! Publishers acquire the watch before reading Core, catalog or setup snapshots.
//! Callers release mutation guards first; publication closures never await.

use std::sync::Arc;

use noli_ui_api as ui;

use crate::reactor::now_ms;
use crate::runtime::{Failure, Result, Runtime, host_failure};

impl Runtime {
    /// Probes the machine and publishes the result. `fresh` captures the
    /// login environment and revalidates local project observations first:
    /// a rescan answers with them current. That Git work runs outside
    /// `probe_gate`, a few projects at once, each under its own single flight.
    pub(crate) async fn probe_server(&self, fresh: bool) -> Result<ui::ServerInfo> {
        let mut probe = self.probe_gate.lock().await;
        if fresh {
            self.host.refresh_env().await;
            self.reactor.invalidate();
            drop(probe);
            use futures::StreamExt;
            futures::stream::iter(self.core().list_projects()?)
                .for_each_concurrent(4, |project| async move {
                    if let Err(error) = self.reconcile_project(&project.id, true).await {
                        tracing::debug!(project_id = %project.id, %error, "rescan reconciliation failed");
                    }
                })
                .await;
            for thread in self.core().list_threads()? { self.reactor.request(&thread.id); }
            probe = self.probe_gate.lock().await;
        }
        let _probe = probe;
        let facts = self.host.facts().await.map_err(host_failure)?;
        let terminal_editors = self.host.terminal_editors().await.map_err(host_failure)?;
        let (settings, _) = self.core().settings()?;
        let profile = settings.omp.default_profile;
        let omp = async {
            match self.profile_launcher(&profile) {
                Ok(launcher) => match crate::managed_omp::output(&launcher, &self.data_dir, vec!["--version".into()], std::time::Duration::from_secs(30), 64 * 1024).await {
                    Ok(bytes) => {
                        let version = String::from_utf8(bytes).map_err(|_| "Private OMP reported invalid version text".to_owned())?;
                        let version = version.trim().to_owned();
                        Ok((ui::ProviderState::Available, Some(version.clone()), version))
                    },
                    Err(error) => Ok((ui::ProviderState::Error, None, error.to_string())),
                },
                Err(error) => {
                    if self.omp_setup.managed.selection().is_ok() {
                        Ok((ui::ProviderState::Error, None, error.to_string()))
                    } else {
                        Ok((ui::ProviderState::NotInstalled, None, "Dedicated Oh My Pi is not installed; choose Install in Settings > Machines".into()))
                    }
                },
            }
        };
        let omp = omp.await;
        let (state, version, detail): (ui::ProviderState, Option<String>, String) = omp.map_err(|error: String| crate::runtime::Failure::other(ui::ErrorClass::Unavailable, "omp.probe", &error))?;
        let identity = self.identity();
        let mesh_status = self.reference_mesh_status().await.ok();
        let info = ui::ServerInfo {
            server_id: identity.server_id.clone(),
            source_revision: String::new(),
            publication: ui::ServerInfoPublication::Full,
            mesh_machine_id: mesh_status.as_ref().map(|status| status.instance_id.clone()),
            context_reference_api: 1,
            server_version: identity.server_version.clone(),
            wire_version: noli_wire::WIRE_VERSION,
            ui_api_version: ui::UI_API_VERSION,
            agent_protocol_version: noli_protocol::PROTOCOL_VERSION,
            hostname: facts.hostname,
            os: facts.os,
            arch: facts.arch,
            home: facts.home,
            started_ms: identity.started_ms,
            database: self.core().status()?,
            agents: vec![ui::ProviderStatus {
                id: "omp".into(),
                name: "OMP".into(),
                state,
                version,
                detail,
            }],
            git_version: facts.git_version,
            // Publication acquires current forge and approval data under the watch lock.
            forges: Vec::new(),
            forge_approval_inputs: Vec::new(),
            forge_approval_revision: 0,
            terminal_editors,
            checked_ms: now_ms(),
            model_catalogs: Default::default(),
            omp_setup: Default::default(),
        };
        self.publish_server_info(info)
    }

    pub(super) fn mark_server_info_full(info: &mut ui::ServerInfo) {
        info.source_revision = uuid::Uuid::now_v7().to_string();
        info.publication = ui::ServerInfoPublication::Full;
    }

    /// Publish a completed probe, refreshing database, forge, approval, catalog and setup state at commit.
    /// No caller holds Core, model-catalog or setup state while acquiring the watch.
    pub(crate) fn publish_server_info(&self, mut info: ui::ServerInfo) -> Result<ui::ServerInfo> {
        let mut failure = None;
        self.server_info.send_if_modified(|latest| {
            let observed = (|| -> Result<_> {
                let database = self.core().status()?;
                let forges = self.forge_accounts().connections().map_err(crate::runtime::Failure::forge)?;
                let approvals = self.core().forge_pending_approval_snapshot(now_ms())?;
                Ok((database, forges, approvals))
            })();
            let (database, forges, (inputs, revision)) = match observed {
                Ok(value) => value,
                Err(error) => { failure = Some(error); return false; },
            };
            info.database = database;
            info.forges = forges;
            info.forge_approval_inputs = inputs;
            info.forge_approval_revision = revision;
            info.model_catalogs = self.model_catalogs();
            info.omp_setup = self.setup_state();
            if let Some(previous) = latest.as_ref() {
                info.source_revision.clone_from(&previous.source_revision);
                info.publication = previous.publication;
            }
            if !info.source_revision.is_empty() && latest.as_ref() == Some(&info) { return false; }
            Self::mark_server_info_full(&mut info);
            *latest = Some(info.clone());
            true
        });
        if let Some(error) = failure { return Err(error); }
        // A direct snapshot is a full acquisition, even when the watch needed no update.
        info.publication = ui::ServerInfoPublication::Full;
        Ok(info)
    }

    /// The last probe with current database, forge, catalog and setup state. Changed observations become
    /// the authoritative watch snapshot; an unchanged read does not wake other clients.
    /// Core reads and the watch's lock run on the blocking pool, never on an async worker.
    pub(crate) async fn current_server_info(self: &Arc<Self>) -> Result<ui::ServerInfo> {
        let mesh_machine_id = self.reference_mesh_status().await.ok().map(|status| status.instance_id);
        let runtime = Arc::clone(self);
        let current = tokio::task::spawn_blocking(move || runtime.refresh_server_info(mesh_machine_id)).await
            .map_err(|_| Failure::internal("server.info", "Server information could not be read."))??;
        match current {
            Some(info) => Ok(info),
            None => self.probe_server(false).await,
        }
    }

    /// Blocking: reads Core under the watch lock so an older observation cannot replace a newer one.
    fn refresh_server_info(&self, mesh_machine_id: Option<String>) -> Result<Option<ui::ServerInfo>> {
        let mut response = Ok(None);
        self.server_info.send_if_modified(|latest| {
            let Some(info) = latest else { return false; };
            let observed = (|| -> Result<_> {
                let database = self.core().status()?;
                let forges = self.forge_accounts().connections().map_err(Failure::forge)?;
                let approvals = self.core().forge_pending_approval_snapshot(now_ms())?;
                Ok((database, forges, approvals))
            })();
            let (database, forges, (inputs, revision)) = match observed {
                Ok(value) => value,
                Err(error) => { response = Err(error); return false; },
            };
            let catalogs = self.model_catalogs();
            let setup = self.setup_state();
            let changed = info.source_revision.is_empty() || info.database != database
                || info.mesh_machine_id != mesh_machine_id || info.context_reference_api != 1
                || info.forges != forges || info.forge_approval_inputs != inputs || info.forge_approval_revision != revision
                || info.model_catalogs != catalogs || info.omp_setup != setup;
            if changed {
                info.database = database;
                info.mesh_machine_id = mesh_machine_id;
                info.context_reference_api = 1;
                info.forges = forges;
                info.forge_approval_inputs = inputs;
                info.forge_approval_revision = revision;
                info.model_catalogs = catalogs;
                info.omp_setup = setup;
                Self::mark_server_info_full(info);
            }
            let mut snapshot = info.clone();
            snapshot.publication = ui::ServerInfoPublication::Full;
            response = Ok(Some(snapshot));
            changed
        });
        response
    }

    pub(crate) fn publish_forge_accounts(&self) -> Result<()> {
        let mut result = Ok(());
        self.server_info.send_if_modified(|latest| {
            let Some(info) = latest else { return false; };
            match self.forge_accounts().connections().map_err(crate::runtime::Failure::forge) {
                Ok(forges) => {
                    let catalogs = self.model_catalogs();
                    let setup = self.setup_state();
                    if info.forges == forges && info.model_catalogs == catalogs && info.omp_setup == setup
                        && !info.source_revision.is_empty() { return false; }
                    info.forges = forges;
                    info.model_catalogs = catalogs;
                    info.omp_setup = setup;
                    Self::mark_server_info_full(info);
                    true
                },
                Err(error) => { result = Err(error); false },
            }
        });
        result
    }

    pub(crate) fn publish_forge_approvals(&self) -> Result<()> {
        let mut result = Ok(());
        self.server_info.send_if_modified(|latest| {
            let Some(info) = latest else { return false; };
            match self.core().forge_pending_approval_snapshot(now_ms()) {
                Ok((inputs, revision)) => {
                    // Revision is Core's numeric projection head. Expiry may change the
                    // canonical membership without incrementing it, so equality is allowed.
                    if revision < info.forge_approval_revision
                        || (revision == info.forge_approval_revision && inputs == info.forge_approval_inputs) { return false; }
                    info.forge_approval_inputs = inputs;
                    info.forge_approval_revision = revision;
                    info.publication = ui::ServerInfoPublication::ForgeApprovals;
                    true
                },
                Err(error) => { result = Err(error.into()); false },
            }
        });
        // Unconditional: waiters reread Core, so a spurious wake is harmless.
        self.forge_approval_changes.send_modify(|revision| *revision = revision.wrapping_add(1));
        result
    }
}
