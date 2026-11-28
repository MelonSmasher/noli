//! Automatic project-to-repository connection.
//!
//! A project's Git remotes already name its repository. When a remote's host is
//! a configured GitHub or GitLab deployment and an account is ready, Noli
//! resolves the native repository with that account and selects the account
//! for the repository. An existing selection is kept unless its account was
//! disconnected. With several ready accounts, accounts are tried in login
//! order; the first that can open the repository is selected, and the user can
//! change it in Tasks.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use noli_core::ForgeRemoteDirection;
use noli_ui_api::{
    self as ui, ForgeAccountId, ForgeAccountState, ForgeProjectConnection, ForgeProjectConnectionStatus,
    NativeForgeAccount, RepositoryIdentity,
};
use futures::StreamExt;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use crate::runtime::{Failure, Result, Runtime};

/// Unchanged projects are re-checked after this long: push destinations and
/// provider permissions can change without changing any stored input.
const RECHECK_AFTER: Duration = Duration::from_secs(600);
/// Projects connected concurrently within one sweep.
const CONNECT_CONCURRENCY: usize = 4;

/// Failed (account, direction, remote key) attempts within one sweep. Several
/// checkouts of one repository do not repeat a provider request that just failed.
type FailedAttempts = Mutex<HashMap<(ForgeAccountId, bool, String), String>>;

#[derive(Default)]
pub(crate) struct AutoConnect {
    /// Per-project claims prevent duplicate work without locking across Git or HTTP.
    running: Mutex<HashSet<String>>,
    /// Coalesces scheduled sweeps that arrive while one is already queued.
    queued: AtomicBool,
    unsettled_retries: AtomicU32,
    observed: Mutex<HashMap<String, Observed>>,
}

struct Observed {
    inputs: u64,
    at: Instant,
    connection: ForgeProjectConnection,
}

/// A cancelled sweep must release its claim too.
struct ProjectClaim<'a> {
    state: &'a AutoConnect,
    project: &'a str,
}

impl Drop for ProjectClaim<'_> {
    fn drop(&mut self) { self.state.running.lock().remove(self.project); }
}

impl AutoConnect {
    fn retry_delay(&self) -> Duration {
        let retry = self.unsettled_retries.try_update(Ordering::AcqRel, Ordering::Acquire, |n| Some(n.saturating_add(1))).unwrap_or(0);
        Duration::from_millis((250u64 << retry.min(7)).min(30_000))
    }
}

/// One remote destination that needs a repository and an acting account.
struct Destination {
    direction: ForgeRemoteDirection,
    identity: RepositoryIdentity,
}

fn message(error: &Failure) -> String { error.to_ui("forge-auto-connect").message }

impl Runtime {
    /// Starts a background sweep of every project. Requests made while a sweep
    /// is queued coalesce; a request during a running sweep queues one more.
    pub(crate) fn schedule_forge_auto_connect(&self) {
        self.schedule_forge_auto_connect_after(Duration::ZERO);
    }

    fn schedule_forge_auto_connect_after(&self, delay: Duration) {
        let Some(runtime) = self.shared() else { return; };
        if self.reactor.auto_connect.queued.swap(true, Ordering::AcqRel) { return; }
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            runtime.reactor.auto_connect.queued.store(false, Ordering::Release);
            if let Err(error) = runtime.forge_project_connections(false).await {
                tracing::debug!(%error, "automatic forge connection sweep failed");
            }
        });
    }

    /// Waits until no background sweep is queued or holds a project claim.
    /// A direct call made while a sweep runs reports that sweep's last
    /// observed connection, so tests that assert a fresh result wait here.
    #[cfg(test)]
    pub(crate) async fn forge_auto_connect_settled(&self) {
        let state = &self.reactor.auto_connect;
        tokio::time::timeout(Duration::from_secs(120), async {
            while state.queued.load(Ordering::Acquire) || !state.running.lock().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("background forge auto-connect sweeps must settle");
    }

    /// Connects every project that can be connected and reports each project.
    /// `refresh` re-checks projects whose inputs are unchanged since a recent check.
    pub(crate) async fn forge_project_connections(&self, refresh: bool) -> Result<Vec<ForgeProjectConnection>> {
        let state = &self.reactor.auto_connect;
        // Snapshot shared inputs once. No sweep lock is held during Git or provider I/O.
        let projects = self.core().list_projects()?;
        let accounts = self.core().forge_accounts()?;
        let origins = self.forge_origins()?;
        let mut threads_by_project: HashMap<String, Vec<String>> = HashMap::new();
        for thread in self.core().list_threads()? {
            if let Some(project) = thread.project_id {
                threads_by_project.entry(project).or_default().push(thread.id);
            }
        }
        let mut unsettled = false;
        let mut connections = Vec::with_capacity(projects.len());
        let mut pending = Vec::new();
        let mut connecting = Vec::new();
        for project in &projects {
            let claimed = state.running.lock().insert(project.id.clone());
            if !claimed {
                let connection = state.observed.lock().get(&project.id).map(|cached| cached.connection.clone())
                    .unwrap_or_else(|| ForgeProjectConnection {
                        project_id: project.id.clone(), host: None, origin: None, path: None,
                        status: ForgeProjectConnectionStatus::Unavailable { message: "Repository connection is in progress.".into() },
                    });
                connections.push(connection);
                continue;
            }
            let claim = ProjectClaim { state, project: &project.id };
            let inputs = self.connection_inputs(project, &accounts, &origins)?;
            let previous = state.observed.lock().get(&project.id).map(|cached| {
                let reusable = !refresh && cached.inputs == inputs && cached.at.elapsed() < RECHECK_AFTER;
                (reusable, cached.connection.clone())
            });
            if let Some((true, connection)) = previous {
                connections.push(connection);
                continue;
            }
            let was_connected = previous.is_some_and(|(_, old)| matches!(old.status, ForgeProjectConnectionStatus::Connected { .. }));
            connecting.push((project, claim, connections.len(), was_connected));
            // Replaced below once this project's connection attempt finishes.
            connections.push(ForgeProjectConnection { project_id: project.id.clone(), host: None, origin: None, path: None, status: ForgeProjectConnectionStatus::NoRemote });
        }
        // Projects are independent: connect a bounded number at once.
        let failed = FailedAttempts::default();
        let mut claims: Vec<Option<ProjectClaim<'_>>> = Vec::with_capacity(connecting.len());
        let mut queue = Vec::with_capacity(connecting.len());
        for (project, claim, index, was_connected) in connecting {
            queue.push((claims.len(), project, index, was_connected));
            claims.push(Some(claim));
        }
        let mut queue = queue.into_iter();
        let mut running = futures::stream::FuturesUnordered::new();
        loop {
            while running.len() < CONNECT_CONCURRENCY {
                let Some((slot, project, index, was_connected)) = queue.next() else { break; };
                let (accounts, origins, failed) = (&accounts, &origins, &failed);
                running.push(async move {
                    let (connection, remotes) = self.connect_project(project, accounts, origins, failed).await;
                    (slot, project, index, was_connected, connection, remotes)
                });
            }
            let Some((slot, project, index, was_connected, connection, remotes)) = running.next().await else { break; };
            if !was_connected && matches!(connection.status, ForgeProjectConnectionStatus::Connected { .. }) {
                // Newly connected threads can discover their reviews now, not at the next interval.
                if let Some(threads) = threads_by_project.get(&project.id) {
                    for thread in threads { self.reactor.request_fresh(thread); }
                }
            }
            connections[index] = connection;
            pending.push((project, claims[slot].take(), index, remotes, false));
        }
        drop(running);
        for (project, _, _, remotes, settled) in &mut pending {
            *settled = match remotes {
                Some(before) => self.remote_signature(&project.path, &origins).await == Some(*before),
                None => true,
            };
        }
        // Recheck shared inputs once, after the last Git/provider await. Cache commits below are synchronous.
        let accounts_after = self.core().forge_accounts()?;
        let origins_after = self.forge_origins()?;
        let external_settled = external_inputs(&accounts, &origins) == external_inputs(&accounts_after, &origins_after);
        for (project, _claim, index, _, remotes_settled) in pending {
            let current = self.project(&project.id).ok();
            let settled = remotes_settled && external_settled
                && current.as_ref().is_some_and(|current| current.path == project.path && current.is_git == project.is_git && current.clone.is_some() == project.clone.is_some());
            if settled {
                // Resolution itself changes stored inputs; record what the next sweep will compare.
                let inputs = self.connection_inputs(current.as_ref().unwrap_or(project), &accounts_after, &origins_after)?;
                state.observed.lock().insert(project.id.clone(), Observed { inputs, at: Instant::now(), connection: connections[index].clone() });
            } else {
                state.observed.lock().remove(&project.id);
                unsettled = true;
            }
        }
        let known: HashSet<&str> = projects.iter().map(|project| project.id.as_str()).collect();
        state.observed.lock().retain(|id, _| known.contains(id.as_str()));
        if unsettled {
            self.schedule_forge_auto_connect_after(state.retry_delay());
        } else if state.running.lock().is_empty() {
            state.unsettled_retries.store(0, Ordering::Release);
        }
        Ok(connections)
    }

    /// Every stored fact that can change the outcome without a provider request.
    fn connection_inputs(&self, project: &ui::Project, accounts: &[NativeForgeAccount], origins: &[ui::ForgeOrigin]) -> Result<u64> {
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        (&project.path, project.is_git, project.clone.is_some()).hash(&mut hash);
        serde_json::to_string(&project.repository).unwrap_or_default().hash(&mut hash);
        if let Some(reference) = project.repository.as_ref().and_then(RepositoryIdentity::repository_ref) {
            self.core().forge_actor_binding(&reference)?.map(|binding| (binding.account.0, binding.generation)).hash(&mut hash);
        }
        for account in accounts {
            (&account.id.0, &account.origin.0, account.authorization_generation, account.state == ForgeAccountState::Ready).hash(&mut hash);
        }
        for origin in origins { (&origin.id.0, origin.revision).hash(&mut hash); }
        Ok(hash.finish())
    }

    /// Also returns the signature of the remotes it read, so the caller can tell whether they changed meanwhile.
    async fn connect_project(&self, project: &ui::Project, accounts: &[NativeForgeAccount], origins: &[ui::ForgeOrigin], failed: &FailedAttempts) -> (ForgeProjectConnection, Option<u64>) {
        let mut connection = ForgeProjectConnection {
            project_id: project.id.clone(), host: None, origin: None, path: None, status: ForgeProjectConnectionStatus::NoRemote,
        };
        if !project.is_git || project.clone.is_some() { return (connection, None); }
        let unavailable = |error: &Failure| ForgeProjectConnectionStatus::Unavailable { message: message(error) };
        let (fetches, pushes) = match noli_forge::remote_identities(&self.runner(), &project.path, origins).await {
            Ok(remotes) => remotes,
            Err(error) => { connection.status = unavailable(&Failure::forge(error)); return (connection, None); }
        };
        let signature = Some(remotes_signature(&fetches, &pushes));
        // Same preference as the project's repository: upstream, then origin, then the first remote.
        let Some(primary) = ["upstream", "origin"].iter()
            .find_map(|name| fetches.iter().position(|remote| remote.remote == *name))
            .or_else(|| (!fetches.is_empty()).then_some(0)) else { return (connection, signature); };
        connection.host = Some(fetches[primary].host.clone());
        connection.path = Some(fetches[primary].path.clone());
        let mut ordered = fetches;
        ordered.swap(0, primary);
        let mut destinations: Vec<Destination> = ordered.into_iter()
            .map(|identity| Destination { direction: ForgeRemoteDirection::Fetch, identity })
            .chain(pushes.into_iter().map(|identity| Destination { direction: ForgeRemoteDirection::Push, identity }))
            .collect();

        let mut chosen: Option<ForgeAccountId> = None;
        for (index, destination) in destinations.iter_mut().enumerate() {
            let primary = index == 0;
            // The primary remote's outcome is the project's status; other remotes only add destinations.
            let outcome = 'destination: {
                if destination.identity.forge.is_none() { break 'destination Some(ForgeProjectConnectionStatus::UnknownHost); }
                // Local association only: establishes the origin and any stored stable identity.
                if let Err(error) = self.observe_forge_identity(&project.id, destination.direction, &mut destination.identity) {
                    break 'destination Some(unavailable(&error));
                }
                let Some(origin) = destination.identity.origin.clone() else { break 'destination Some(ForgeProjectConnectionStatus::UnknownHost); };
                if primary { connection.origin = Some(origin.clone()); }
                match self.current_actor(&destination.identity, accounts) {
                    Ok(Some(account)) if primary && account.state == ForgeAccountState::NeedsSignIn => {
                        // Keep the user's selection; it works again after signing in.
                        break 'destination Some(ForgeProjectConnectionStatus::Unavailable { message: format!("Sign in to {} again to use this repository.", account.login) });
                    }
                    Ok(Some(account)) => { if primary { chosen = Some(account.id.clone()); } break 'destination None; }
                    Ok(None) => {}
                    Err(error) => break 'destination Some(unavailable(&error)),
                }
                let mut candidates: Vec<&NativeForgeAccount> = accounts.iter()
                    .filter(|account| account.origin == origin && account.state == ForgeAccountState::Ready).collect();
                candidates.sort_by(|left, right| left.login.cmp(&right.login).then_with(|| left.id.0.cmp(&right.id.0)));
                // A fork or second remote uses the project repository's account when it can.
                if let Some(preferred) = chosen.as_ref()
                    && let Some(position) = candidates.iter().position(|account| account.id == *preferred) {
                    let account = candidates.remove(position);
                    candidates.insert(0, account);
                }
                if candidates.is_empty() { break 'destination Some(ForgeProjectConnectionStatus::NeedsAccount); }
                let mut failure = None;
                for account in candidates {
                    let attempt = (account.id.clone(), destination.direction == ForgeRemoteDirection::Push, destination.identity.key.clone());
                    if let Some(message) = failed.lock().get(&attempt) {
                        failure.get_or_insert_with(|| message.clone());
                        continue;
                    }
                    match self.connect_destination(&project.path, &project.id, destination, &account.id).await {
                        Ok(()) => { if primary { chosen = Some(account.id.clone()); } break 'destination None; }
                        Err(error) => {
                            tracing::debug!(project_id = %project.id, account = %account.id.0, %error, "automatic forge connection attempt failed");
                            let text = message(&error);
                            failed.lock().insert(attempt, text.clone());
                            failure.get_or_insert(text);
                        }
                    }
                }
                Some(ForgeProjectConnectionStatus::Unavailable { message: failure.unwrap_or_default() })
            };
            if primary && let Some(status) = outcome {
                // Without the project's repository there is no account to prefer for its other remotes.
                connection.status = status;
                return (connection, signature);
            }
        }
        let primary = &destinations[0].identity;
        if let (Some(account), Some(repository)) = (chosen, primary.repository_ref()) {
            connection.path = Some(primary.path.clone());
            connection.status = ForgeProjectConnectionStatus::Connected { repository, account };
        }
        (connection, signature)
    }

    /// The remotes a project has now; `None` when Git cannot be read.
    async fn remote_signature(&self, path: &str, origins: &[ui::ForgeOrigin]) -> Option<u64> {
        noli_forge::remote_identities(&self.runner(), path, origins).await.ok().map(|(fetches, pushes)| remotes_signature(&fetches, &pushes))
    }

    /// The selected account for an already resolved destination, unless that account was disconnected.
    fn current_actor<'a>(&self, identity: &RepositoryIdentity, accounts: &'a [NativeForgeAccount]) -> Result<Option<&'a NativeForgeAccount>> {
        let Some(reference) = identity.repository_ref() else { return Ok(None); };
        let Some(binding) = self.core().forge_actor_binding(&reference)? else { return Ok(None); };
        Ok(accounts.iter().find(|account| account.id == binding.account && account.state != ForgeAccountState::Revoked))
    }

    async fn connect_destination(&self, path: &str, project: &str, destination: &mut Destination, account: &ForgeAccountId) -> Result<()> {
        let cancel = CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let (remote, key) = (destination.identity.remote.clone(), destination.identity.key.clone());
        let resolved = self.resolve_forge_identity_for_account(project, destination.direction, &mut destination.identity, account, &cancel).await?;
        let service = self.forge_accounts();
        // Repository admission, not just account validity: a GitHub App user token can read
        // public repositories its installations do not grant.
        service.client_for_origin(&resolved.repository.origin, account).await.map_err(Failure::forge)?
            .cache_context(&resolved.repository).await.map_err(Failure::forge)?;
        let live = noli_forge::identity_for_remote(&self.runner(), path, &remote, destination.direction == ForgeRemoteDirection::Push, &self.forge_origins()?)
            .await.map_err(Failure::forge)?;
        if live.remote != remote || live.key != key {
            return Err(Failure::conflict("forge_remote_changed", "The Git remote changed while connecting. Noli will try again."));
        }
        // Never replaces an account someone selected while this attempt ran.
        if service.bind_repository_if_unselected(&resolved.repository, account).map_err(Failure::forge)?.is_some()
            && let Some(runtime) = self.shared() {
            runtime.refresh_forge_contexts();
        }
        Ok(())
    }
}

fn remotes_signature(fetches: &[RepositoryIdentity], pushes: &[RepositoryIdentity]) -> u64 {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    for (direction, identity) in fetches.iter().map(|identity| (0u8, identity)).chain(pushes.iter().map(|identity| (1u8, identity))) {
        (direction, &identity.remote, &identity.key, identity.forge.map(|forge| forge as u8)).hash(&mut hash);
    }
    hash.finish()
}

fn external_inputs(accounts: &[NativeForgeAccount], origins: &[ui::ForgeOrigin]) -> u64 {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    for account in accounts { (&account.id.0, &account.origin.0, account.authorization_generation, account.state as u8).hash(&mut hash); }
    for origin in origins { (&origin.id.0, origin.revision, &origin.ca_policy).hash(&mut hash); }
    hash.finish()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn forge_auto_connect_unsettled_reschedule_backs_off_and_is_bounded() {
        let state = AutoConnect::default();
        let delays: Vec<_> = (0..10).map(|_| state.retry_delay().as_millis()).collect();
        assert_eq!(delays, [250, 500, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000]);
        state.unsettled_retries.store(0, Ordering::Release);
        assert_eq!(state.retry_delay(), Duration::from_millis(250));
    }

    #[test]
    fn forge_auto_connect_cancelled_claim_releases_project() {
        let state = AutoConnect::default();
        assert!(state.running.lock().insert("project".into()));
        let claim = ProjectClaim { state: &state, project: "project" };
        assert!(state.running.try_lock().is_some());
        drop(claim);
        assert!(state.running.lock().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn forge_auto_connect_reschedule_waits_for_backoff_deadline() {
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::with_factory(Arc::new(noli_core::Core::open(&dir.path().join("core.db")).unwrap()), crate::runtime::RuntimeConfig {
            identity: crate::runtime::ServerIdentity { server_id: "backoff-fixture".into(), server_version: "test".into(), started_ms: 0 },
            data_dir: dir.path().into(), host: noli_host::Host::local(),
            launcher: Arc::new(noli_adapter_omp::LocalLauncher { binary: Some("/nonexistent/backoff-fixture".into()), path: None }),
            omp_path: None, secrets: Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json"))), live: Arc::new(|_, _| {}),
        }, Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new()))).unwrap();
        let state = &runtime.reactor.auto_connect;
        let delays = [state.retry_delay(), state.retry_delay()];
        for delay in delays {
            runtime.schedule_forge_auto_connect_after(delay);
            tokio::task::yield_now().await;
            tokio::time::advance(delay - Duration::from_millis(1)).await;
            tokio::task::yield_now().await;
            assert!(state.queued.load(Ordering::Acquire), "an unsettled sweep must not retry before its deadline");
            tokio::time::advance(Duration::from_millis(1)).await;
            tokio::task::yield_now().await;
            assert!(!state.queued.load(Ordering::Acquire));
        }
    }
}
