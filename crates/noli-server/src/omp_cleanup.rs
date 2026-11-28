//! Offline cleanup: read-only preview; explicit apply quarantines unused owned state.
//! Quarantine is deliberately not purged: credentials remain recoverable by the owner.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use noli_core::{CommandId, Core, DecidedEvent, ServerSettings};
use noli_ui_api::OmpProfileSource;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use serde_json::Value;
use crate::{managed_omp::ManagedRuntime, paths::ServerPaths};

type Result<T, E = String> = std::result::Result<T, E>;
#[derive(Debug, Serialize)]
pub struct CleanupReport {
    pub apply: bool,
    pub active_environment: String,
    pub removable: Vec<String>,
    pub retained: BTreeMap<String, Vec<String>>,
    pub unknown_directories: Vec<PathBuf>,
    pub quarantine: Option<PathBuf>,
    pub quarantined_paths: BTreeMap<PathBuf, PathBuf>,
    pub previous_quarantines: Vec<PathBuf>,
}
fn io(_: std::io::Error) -> String { "Cannot safely inspect or quarantine private OMP state".into() }
fn regular_chain(path: &Path) -> Result<()> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) { return Err("Cleanup requires confined absolute paths".into()); }
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component);
        match std::fs::symlink_metadata(&prefix) {
            Ok(meta) if meta.file_type().is_symlink() => return Err("Cleanup refuses symbolic-link path components".into()),
            Ok(_) => {},
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(io(error)),
        }
    }
    Ok(())
}
fn json_file(path: &Path) -> Result<Option<Value>> {
    regular_chain(path)?;
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= 32 * 1024 * 1024 => {
            serde_json::from_slice(&noli_platform::fs::read(path).map_err(io)?).map(Some).map_err(|_| "Cleanup refuses malformed recovery metadata".into())
        },
        Ok(_) => Err("Cleanup refuses unsafe recovery metadata".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io(error)),
    }
}
fn entries(path: &Path) -> Result<Vec<PathBuf>> {
    regular_chain(path)?;
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io(error)),
    };
    let mut paths = entries.map(|entry| entry.map(|entry| entry.path()).map_err(io)).collect::<Result<Vec<_>>>()?;
    paths.sort(); Ok(paths)
}
fn strings(value: &Value, output: &mut Vec<String>) {
    match value {
        Value::String(value) => output.push(value.clone()),
        Value::Array(values) => for value in values { strings(value, output); },
        Value::Object(values) => for value in values.values() { strings(value, output); },
        _ => {},
    }
}
fn references(value: &Value, output: &mut BTreeSet<String>) {
    match value {
        Value::Array(values) => for value in values { references(value, output); },
        Value::Object(values) => {
            for key in ["profile", "profile_id"] { if let Some(id) = values.get(key).and_then(Value::as_str) { output.insert(id.into()); } }
            if let Some(profiles) = values.get("profiles").and_then(Value::as_object) { output.extend(profiles.keys().cloned()); }
            for value in values.values() { references(value, output); }
        },
        _ => {},
    }
}
// Never follows links, even legitimate plugin links. A rename quarantines the link itself.
fn stopped_tree(path: &Path, depth: usize) -> Result<()> {
    if depth > 128 { return Err("Cleanup refuses excessive state nesting".into()); }
    let meta = std::fs::symlink_metadata(path).map_err(io)?;
    if meta.file_type().is_symlink() { return Ok(()); }
    if meta.is_dir() { for child in entries(path)? { stopped_tree(&child, depth + 1)?; } }
    else if path.extension().is_some_and(|extension| extension == "pid") {
        if meta.len() > 4096 { return Err("Cleanup refuses invalid service ownership metadata".into()); }
        let bytes = noli_platform::fs::read(path).map_err(io)?;
        let pid = serde_json::from_slice::<Value>(&bytes).ok().and_then(|value| value["pid"].as_i64())
            .or_else(|| std::str::from_utf8(&bytes).ok().and_then(|text| text.trim().parse().ok()))
            .and_then(|pid| u32::try_from(pid).ok()).filter(|pid| *pid > 0)
            .ok_or("Cleanup refuses invalid service ownership metadata")?;
        if noli_platform::process::exists(pid) {
            return Err("Stop native Oh My Pi services before cleanup".into());
        }
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            if meta.file_type().is_socket() && std::os::unix::net::UnixStream::connect(path).is_ok() { return Err("Stop native Oh My Pi services before cleanup".into()); }
            if !meta.is_file() && !meta.file_type().is_socket() { return Err("Cleanup refuses special native state files".into()); }
        }
        // Windows services listen on named pipes, never on files here.
        #[cfg(windows)]
        if !meta.is_file() { return Err("Cleanup refuses special native state files".into()); }
    }
    Ok(())
}
/// Uses the same exclusive lock as serve, including preview. No fleet/network access.
/// Preview never opens Core (which migrates/rebuilds); apply appends SettingsChanged.
/// It may create empty lifecycle/data lock markers, never modifies pid or native/database state.
pub fn run(paths: &ServerPaths, apply: bool) -> Result<CleanupReport> {
    // Configured roots may use OS aliases (macOS /var); descendants must not be links.
    // Windows: the plain drive form, since a `\\?\` prefix can't be inspected
    // component by component.
    let canonical = |path: &Path| crate::workspace::canonical_path(path).map_err(io);
    let paths = ServerPaths::new(canonical(&paths.dir)?, canonical(&paths.data)?);
    for path in [paths.lock(), paths.database(), paths.data.join("omp-cleanup.lock")] { regular_chain(&path)?; }
    if !paths.database().is_file() { return Err("Cleanup requires an existing Noli database".into()); }
    let lock = |path: &Path| -> Result<noli_platform::fs::LockedFile> {
        let file = noli_platform::fs::PrivateOpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).map_err(io)?;
        noli_platform::fs::LockedFile::try_lock(file, false).ok().flatten().ok_or_else(|| "Stop the local Noli server before cleanup".into())
    };
    let _server_lock = lock(&paths.lock())?;
    let _data_lock = lock(&paths.data.join("omp-cleanup.lock"))?;
    let managed = ManagedRuntime::with_tool_path(&paths.data, None);
    regular_chain(&managed.directory)?;
    regular_chain(&managed.directory.join("active.json"))?;
    let selection = managed.selection()?;
    if json_file(&managed.directory.join("activation.json"))?.is_some_and(|value| !value.is_null()) { return Err("Complete native activation recovery before cleanup".into()); }
    let conn = Connection::open_with_flags(paths.database(), OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|_| "Cannot read Noli database")?;
    let stored: Option<String> = conn.query_row("SELECT settings FROM app_settings WHERE id = 1", [], |row| row.get(0)).optional().map_err(|_| "Cannot read persisted settings")?;
    let mut settings: ServerSettings = stored.map(|text| serde_json::from_str(&text)).transpose().map_err(|_| "Invalid persisted settings")?.unwrap_or_default();
    let active = settings.omp.default_profile.clone();
    if settings.omp.profiles.iter().any(|profile| profile.id.is_empty() || profile.id.len() > 64 || !profile.id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_'))) {
        return Err("Cleanup refuses unsafe persisted environment identities".into());
    }
    let ids: BTreeSet<_> = settings.omp.profiles.iter().map(|profile| &profile.id).collect();
    if ids.len() != settings.omp.profiles.len() { return Err("Cleanup refuses duplicate environment identities".into()); }
    if !settings.omp.profile(Some(&active)).is_some_and(|p| p.enabled) { return Err("The active environment is missing; restore settings before cleanup".into()); }
    let mut reasons: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    reasons
        .entry(active.clone())
        .or_default()
        .insert("active environment".into());
    let mut statement = conn
        .prepare("SELECT DISTINCT COALESCE(profile, 'default') FROM threads")
        .map_err(|_| "Cannot inspect thread references")?;
    for id in statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|_| "Cannot inspect thread references")?
    {
        reasons
            .entry(id.map_err(|_| "Invalid thread reference")?)
            .or_default()
            .insert("thread (including archived/deleted history)".into());
    }
    drop(statement);
    let mut referenced_paths = Vec::new();
    for query in ["SELECT resume_handle FROM bindings", "SELECT payload FROM operations WHERE state IN ('pending','dispatch_started')"] {
        let mut statement = conn.prepare(query).map_err(|_| "Cannot inspect native references")?;
        for json in statement.query_map([], |row| row.get::<_, String>(0)).map_err(|_| "Cannot inspect native references")? {
            let value: Value = serde_json::from_str(&json.map_err(|_| "Invalid native reference")?).map_err(|_| "Invalid native reference")?;
            strings(&value, &mut referenced_paths);
        }
    }
    for file in [paths.data.join("native-settings/state.json"), paths.data.join("native-settings/content.json"), managed.directory.join("onboarding-complete.json")] {
        if let Some(value) = json_file(&file)? {
            if file.file_name().is_some_and(|name| name != "onboarding-complete.json") && value["format"] != 1 { return Err("Cleanup refuses unsupported native metadata format".into()); }
            match file.file_name().and_then(|name| name.to_str()) {
                Some("state.json") => { let _: crate::native_settings::State = serde_json::from_value(value.clone()).map_err(|_| "Cleanup refuses unrecognized native settings metadata")?; },
                Some("content.json") => { let _: crate::native_content::NativeContentState = serde_json::from_value(value.clone()).map_err(|_| "Cleanup refuses unrecognized native content metadata")?; },
                Some("onboarding-complete.json") if value["profile"].is_string() && value["completed"] == true => {},
                _ => return Err("Cleanup refuses unrecognized setup metadata".into()),
            }
            let mut ids = BTreeSet::new(); references(&value, &mut ids); strings(&value, &mut referenced_paths);
            for id in ids { reasons.entry(id).or_default().insert("native settings/content/import metadata".into()); }
        }
    }
    for directory in ["migrations", "migration-previews"] {
        for file in entries(&managed.directory.join(directory))? {
            if directory == "migrations" && file.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.ends_with("-files")) {
                let name = file.file_name().and_then(|name| name.to_str()).ok_or("Invalid import staging identity")?;
                let id = name.strip_suffix("-files").ok_or("Invalid import staging identity")?;
                if uuid::Uuid::parse_str(id).is_err() || !file.is_dir() || json_file(&managed.directory.join("migrations").join(format!("{id}.json")))?.is_none() { return Err("Cleanup refuses unrecognized import staging state".into()); }
                regular_chain(&file)?; stopped_tree(&file, 0)?;
                continue;
            }
            let value = json_file(&file)?.ok_or("Recovery metadata disappeared during cleanup")?;
            crate::managed_omp::historical_import_profile(&value, directory == "migrations")?;
            let mut ids = BTreeSet::new(); references(&value, &mut ids);
            if ids.is_empty() { return Err("Cleanup refuses unrecognized import metadata".into()); }
            strings(&value, &mut referenced_paths);
            for id in ids { reasons.entry(id).or_default().insert("saved import preview/journal".into()); }
        }
    }
    // Only retained descriptors keep overlay dependencies alive. Unused descriptors
    // may contain self-owned overlay paths; these must not pin themselves forever.
    loop {
        let previous = reasons.len();
        for profile in &settings.omp.profiles {
            if profile.source != OmpProfileSource::Managed { reasons.entry(profile.id.clone()).or_default().insert("external legacy source (not Noli-owned)".into()); }
            if reasons.contains_key(&profile.id) { referenced_paths.extend(profile.config_files.iter().cloned()); }
        }
        for profile in &settings.omp.profiles {
            let folder = ManagedRuntime::native_profile(&profile.id);
            if referenced_paths.iter().any(|path| Path::new(path).components().any(|component| component.as_os_str() == folder.as_str())) {
                reasons.entry(profile.id.clone()).or_default().insert("native handle, pending operation or configuration path".into());
            }
        }
        if reasons.len() == previous { break; }
    }
    let removable: Vec<_> = settings.omp.profiles.iter().filter(|p| !reasons.contains_key(&p.id)).map(|p| p.id.clone()).collect();
    let known: BTreeMap<_, _> = settings.omp.profiles.iter().map(|p| (ManagedRuntime::native_profile(&p.id), p.id.clone())).collect();
    let mut candidates = Vec::new(); let mut unknown = Vec::new();
    for generation in entries(&managed.directory.join("generations"))? {
        regular_chain(&generation)?;
        if !generation.is_dir() { return Err("Cleanup refuses unrecognized generation state".into()); }
        let root = generation.join("root"); regular_chain(&root)?;
        if !root.is_dir() { return Err("Cleanup refuses incomplete generation state".into()); }
        stopped_tree(&root, 0)?;
        for directory in entries(&root.join("profiles"))? {
            regular_chain(&directory)?;
            let name = directory.file_name().and_then(|name| name.to_str()).ok_or("Invalid native directory identity")?;
            if let Some(id) = known.get(name) {
                if removable.contains(id) { candidates.push(directory); }
            } else { unknown.push(directory); }
        }
    }
    // Cache files are Noli-owned only after their embedded identity is validated.
    for id in &removable {
        let cache = paths.data.join(format!("model-catalog-{id}.json"));
        if let Some(value) = json_file(&cache)? {
            if value["profile_id"] != id.as_str() { return Err("Cleanup refuses mismatched catalog metadata".into()); }
            candidates.push(cache);
        }
    }
    let previous_quarantines = entries(&managed.directory.join("cleanup-quarantine"))?;
    let mut report = CleanupReport { apply, active_environment: active, removable: removable.clone(), retained: reasons.into_iter().map(|(id, reasons)| (id, reasons.into_iter().collect())).collect(), unknown_directories: unknown, quarantine: None, quarantined_paths: BTreeMap::new(), previous_quarantines };
    if !apply || removable.is_empty() { return Ok(report); }
    drop(conn);
    let quarantine = managed.directory.join("cleanup-quarantine").join(uuid::Uuid::now_v7().to_string());
    regular_chain(&quarantine)?; crate::paths::create_private_dir(&quarantine).map_err(io)?;
    report.quarantine = Some(quarantine.clone());
    report.quarantined_paths = candidates.iter().enumerate().map(|(index, candidate)| (candidate.clone(), quarantine.join(format!("state-{index}")))).collect();
    crate::paths::write_atomic(&quarantine.join("manifest.json"), &serde_json::to_vec(&report).map_err(|_| "Cannot encode cleanup manifest")?, 0o600).map_err(io)?;
    noli_platform::fs::sync_dir(&quarantine).map_err(io)?;
    // Capability-relative rename prevents symlink races from escaping the data directory.
    let data = cap_std::fs::Dir::open_ambient_dir(&paths.data, cap_std::ambient_authority()).map_err(io)?;
    for (index, candidate) in candidates.iter().enumerate() {
        regular_chain(candidate)?;
        data.rename(candidate.strip_prefix(&paths.data).map_err(|_| "Cleanup path escaped owned data")?, &data, quarantine.join(format!("state-{index}")).strip_prefix(&paths.data).map_err(|_| "Quarantine escaped owned data")?).map_err(io)?;
        noli_platform::fs::sync_dir(candidate.parent().ok_or("Missing owned parent")?).map_err(io)?;
    }
    noli_platform::fs::sync_dir(&quarantine).map_err(io)?;
    settings.omp.profiles.retain(|profile| !removable.contains(&profile.id));
    let core = Core::open(&paths.database()).map_err(|_| "Cannot publish cleanup metadata; quarantined state remains recoverable")?;
    core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], Vec::new()).map_err(|_| "Cannot publish cleanup metadata; quarantined state remains recoverable")?;
    let _ = selection; // Selection and every generation remain intact; only unused profile subtrees move.
    Ok(report)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use crate::instance::InstanceLock;
    use super::*;
    #[test]
    fn historical_import_metadata_retains_references_and_unknown_phase_blocks_cleanup() {
        let (_dir, paths) = fixture();
        let managed = ManagedRuntime::new(&paths.data);
        let directory = managed.directory.join("migrations");
        crate::paths::create_private_dir(&directory).unwrap();
        let path = directory.join("historical.json");
        let value = serde_json::json!({"format":2,"id":uuid::Uuid::now_v7().to_string(),"preview":{"format":1,"profile_id":"unused"},"phase":"published"});
        let bytes = serde_json::to_vec(&value).unwrap();
        crate::paths::write_atomic(&path, &bytes, 0o600).unwrap();
        assert!(run(&paths, true).unwrap().removable.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let mut unknown = value;
        unknown["phase"] = "unrecognized".into();
        crate::paths::write_atomic(&path, &serde_json::to_vec(&unknown).unwrap(), 0o600).unwrap();
        assert!(run(&paths, true).is_err());
        assert!(managed.profile_paths("unused").unwrap().agent_dir.join("config.yml").is_file());
    }
    fn fixture() -> (tempfile::TempDir, ServerPaths) {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::workspace::canonical_path(dir.path()).unwrap();
        let paths = ServerPaths::new(root.clone(), root);
        paths.create().unwrap();
        crate::managed_omp::seed_fixture(&paths.data);
        let core = Core::open(&paths.database()).unwrap();
        let mut settings = core.settings().unwrap().0;
        settings.omp.profiles.push(noli_ui_api::OmpProfile { id: "unused".into(), ..settings.omp.profiles[0].clone() });
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], Vec::new()).unwrap();
        let managed = ManagedRuntime::new(&paths.data);
        for id in ["default", "unused"] {
            let path = managed.profile_paths(id).unwrap().agent_dir;
            crate::paths::create_private_dir(&path).unwrap();
            std::fs::write(path.join("config.yml"), "fixture: retained\n").unwrap();
        }
        (dir, paths)
    }
    #[test]
    fn single_environment_cleanup_preview_apply_restart_rebuild_and_idempotence() {
        let (_dir, paths) = fixture();
        let managed = ManagedRuntime::new(&paths.data);
        let unused = managed.profile_paths("unused").unwrap().config_root;
        let before = std::fs::read(paths.database()).unwrap();
        let preview = run(&paths, false).unwrap();
        assert_eq!(preview.removable, ["unused"]); assert!(unused.is_dir());
        assert_eq!(std::fs::read(paths.database()).unwrap(), before);
        let applied = run(&paths, true).unwrap();
        assert!(!unused.exists()); assert!(applied.quarantine.unwrap().join("state-0/agent/config.yml").is_file());
        let core = Core::open(&paths.database()).unwrap(); core.rebuild_projections().unwrap();
        assert!(core.settings().unwrap().0.omp.profile(Some("unused")).is_none()); drop(core);
        assert!(run(&paths, true).unwrap().removable.is_empty());
        assert!(managed.profile_paths("default").unwrap().agent_dir.join("config.yml").is_file());
    }
    #[test]
    fn single_environment_cleanup_refuses_busy_and_symlink_escape() {
        let (_dir, paths) = fixture();
        let lock = InstanceLock::acquire(&paths).unwrap(); assert!(run(&paths, true).is_err()); drop(lock);
        let managed = ManagedRuntime::new(&paths.data);
        let unused = managed.profile_paths("unused").unwrap().agent_dir;
        std::fs::write(unused.join("worker.pid"), std::process::id().to_string()).unwrap();
        assert!(run(&paths, true).is_err()); std::fs::remove_file(unused.join("worker.pid")).unwrap();
        // Unix only: symbolic links need a privilege on Windows.
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let path = managed.profile_paths("unused").unwrap().config_root;
            std::fs::remove_dir_all(&path).unwrap(); std::os::unix::fs::symlink(outside.path(), &path).unwrap();
            assert!(run(&paths, true).is_err()); assert!(outside.path().is_dir());
        }
    }
    #[test]
    fn single_environment_cleanup_retains_overlay_import_and_sync_references_and_unknown_state() {
        let (_dir, paths) = fixture();
        let managed = ManagedRuntime::new(&paths.data);
        let unused = managed.profile_paths("unused").unwrap().agent_dir;
        let core = Core::open(&paths.database()).unwrap();
        let mut settings = core.settings().unwrap().0;
        settings.omp.profiles[0].config_files.push(unused.join("config.yml").to_string_lossy().into());
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], Vec::new()).unwrap(); drop(core);
        assert!(run(&paths, false).unwrap().removable.is_empty());
        let core = Core::open(&paths.database()).unwrap(); let mut settings = core.settings().unwrap().0;
        settings.omp.profiles[0].config_files.clear();
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], Vec::new()).unwrap(); drop(core);
        let previews = managed.directory.join("migration-previews"); crate::paths::create_private_dir(&previews).unwrap();
        let preview = previews.join("retained.json");
        std::fs::write(&preview, serde_json::to_vec(&serde_json::json!({"format":1,"profile_id":"unused","source_agent":"/original","files":[],"bindings":[],"warning":""})).unwrap()).unwrap();
        assert!(run(&paths, false).unwrap().removable.is_empty());
        let journals = managed.directory.join("migrations"); crate::paths::create_private_dir(&journals).unwrap();
        let journal = journals.join("pending.json");
        let preview_value = json_file(&preview).unwrap().unwrap();
        std::fs::write(&journal, serde_json::to_vec(&serde_json::json!({"format":2,"id":uuid::Uuid::now_v7().to_string(),"preview":preview_value,"imported":[],"trust_code":false,"trust_config":false,"target_agent":unused,"bindings":[],"phase":"prepared"})).unwrap()).unwrap();
        std::fs::remove_file(&preview).unwrap();
        assert!(run(&paths, false).unwrap().removable.is_empty());
        std::fs::remove_file(journal).unwrap();
        std::fs::write(&preview, b"{broken}").unwrap(); assert!(run(&paths, true).is_err());
        assert!(unused.join("config.yml").is_file());
        assert!(run(&paths, false).is_err());
        std::fs::remove_file(preview).unwrap();
        let unknown = managed.state_root(&managed.selection().unwrap()).join("profiles/foreign-state");
        crate::paths::create_private_dir(&unknown).unwrap();
        assert_eq!(run(&paths, false).unwrap().unknown_directories, vec![unknown.clone()]);
        run(&paths, true).unwrap(); assert!(unknown.is_dir());
    }
    #[test]
    fn single_environment_cleanup_retains_cross_environment_native_handle_and_sync_metadata() {
        let (_dir, paths) = fixture();
        let managed = ManagedRuntime::new(&paths.data);
        let core = Core::open(&paths.database()).unwrap();
        let thread = noli_core::ThreadId::new("cross-environment");
        core.decide(&thread, &[
            DecidedEvent::ThreadCreated { project_id: None, title: "Original".into(), workspace: noli_ui_api::Workspace { kind: noli_ui_api::WorkspaceKind::Temporary, path: paths.data.to_string_lossy().into(), branch: None, base: None }, settings: noli_ui_api::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: noli_ui_api::ApprovalMode::AgentDefault, model: None, thinking: None, profile: None } },
            DecidedEvent::BindingActivated { binding_id: noli_core::BindingId::new("original"), session: noli_protocol::NativeSessionId::new("native-original"), handle: noli_protocol::ResumeHandle(serde_json::json!({"sessionId":"native-original","sessionFile":managed.profile_paths("unused").unwrap().agent_dir.join("sessions/original.jsonl")})), parent: None, branched_from: None },
        ]).unwrap(); drop(core);
        assert!(run(&paths, false).unwrap().removable.is_empty());
        let (_sync_dir, sync_paths) = fixture();
        let _store = crate::native_settings::NativeSettingsStore::open(&sync_paths.data, "cleanup-fixture".into()).unwrap();
        let path = sync_paths.data.join("native-settings/state.json");
        let mut value = json_file(&path).unwrap().unwrap();
        value["profiles"]["unused"] = serde_json::json!({"machine":{},"materialized":{},"pending":["retry.enabled"],"errors":{},"fingerprint":""});
        crate::paths::write_atomic(&path, &serde_json::to_vec(&value).unwrap(), 0o600).unwrap();
        assert!(run(&sync_paths, false).unwrap().removable.is_empty());
    }

    #[test]
    fn single_environment_cleanup_recovers_after_interrupted_quarantine_before_metadata_publication() {
        let (_dir, paths) = fixture();
        let managed = ManagedRuntime::new(&paths.data);
        let unused = managed.profile_paths("unused").unwrap().config_root;
        let quarantine = managed.directory.join("cleanup-quarantine/interrupted");
        crate::paths::create_private_dir(&quarantine).unwrap();
        std::fs::rename(&unused, quarantine.join("state-0")).unwrap();
        // A crash after rename cannot affect a referenced environment. The next
        // apply removes stale unused metadata; the prior quarantine remains owned recovery state.
        assert_eq!(run(&paths, false).unwrap().removable, ["unused"]);
        run(&paths, true).unwrap();
        assert!(run(&paths, true).unwrap().removable.is_empty());
        assert!(quarantine.join("state-0/agent/config.yml").is_file());
    }
}
