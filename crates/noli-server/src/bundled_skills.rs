//! Immutable bundled generations, activated through OMP's customDirectories.
use std::{collections::BTreeSet, path::{Component, Path}, sync::LazyLock, time::{Duration, SystemTime}};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
include!(concat!(env!("OUT_DIR"), "/bundled_skills.rs"));

/// A previous generation stays this long after the last launch that published
/// it: sessions started before one or more switches may still read its files.
const GENERATION_RETENTION: Duration = Duration::from_secs(7 * 86_400);
/// A launch refreshes its generation's in-use mark at most this often.
const MARK_INTERVAL: Duration = Duration::from_secs(86_400);

/// Test hook: bytes written to a config file just before the compare-and-write.
#[cfg(test)]
static CONFIG_RACES: std::sync::Mutex<std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>> = std::sync::Mutex::new(std::collections::BTreeMap::new());
/// Callers must not fail a launch on `Err`: the previously published
/// generation stays active. The error is a sanitized identity for logging.
/// `generations` holds every managed state generation when `agent` is a
/// managed profile in one of them.
pub(crate) fn ensure_bundled_skills(agent: &Path, generations: Option<&Path>) -> Result<(), String> {
    // Every caller is in this server process; serialize so concurrent launches
    // never race their config compare-and-write or prune each other's generation.
    static PREPARE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _serial = PREPARE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // OMP serializes its own config writes with a private native lease; detect
    // a concurrent change instead, then re-read and recompute.
    for _ in 0..3 {
        if prepare(agent, generations).map_err(|error| describe(error.as_ref()))? { return Ok(()); }
    }
    Err("native config kept changing".into())
}
/// `path` below its state generation: `<generations>/<generation>/<this>`.
fn below_generation<'a>(path: &'a Path, generations: &Path) -> Option<&'a Path> {
    let mut components = path.strip_prefix(generations).ok()?.components();
    matches!(components.next(), Some(Component::Normal(_))).then(|| components.as_path())
}
/// Log identity only: never echo configuration values from parser errors.
fn describe(error: &(dyn std::error::Error + 'static)) -> String {
    if let Some(error) = error.downcast_ref::<std::io::Error>() { format!("io: {:?}", error.kind()) }
    else if error.is::<serde_yaml_ng::Error>() || error.is::<serde_json::Error>() { "unparseable native config".into() }
    else { error.to_string() }
}
pub(crate) const NOT_DELETABLE: &str = "Bundled skills can be disabled but not deleted";
/// Cheap admission check for a native Skills `local:` id. The SDK derives it
/// from SHA-256 of the canonical skill directory, so compare against every
/// skill directory in this profile's bundled generations (at most nine each).
pub(crate) fn is_bundled_skill_id(agent: &Path, id: &str) -> bool {
    let Some(hash) = id.strip_prefix("local:").filter(|hash| hash.len() == 24) else { return false; };
    let Ok(generations) = std::fs::read_dir(agent.join("noli-bundled-skills")) else { return false; };
    generations.flatten()
        .filter(|generation| !generation.file_name().as_encoded_bytes().starts_with(b".") && generation.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|generation| std::fs::canonicalize(generation.path()).ok())
        .any(|generation| std::fs::read_dir(&generation).into_iter().flatten().flatten().any(|skill| {
            generation.join(skill.file_name()).to_str().is_some_and(|directory| format!("{:x}", Sha256::digest(directory.as_bytes())).starts_with(hash))
        }))
}
/// OMP lists each skill in the system prompt under a short routing hint. The
/// first time it sees a description it asks the `smol` model to write that
/// hint and caches the answer in the profile's `skill-descriptions.db`
/// (`extensibility/skill-descriptions.ts`). Noli ships the hints instead, so
/// installing the bundled skills never costs a model request. Each has the
/// shape OMP accepts from the model: one line, at most 12 words and 160 characters.
const ROUTING_HINTS: [(&str, &str); 9] = [
    ("babysit-pr", "Monitor, watch, or babysit a PR through review and CI."),
    ("council", "Use when the user says 'council'."),
    ("file-pr", "File, open, or create a concise pull request."),
    ("full-send", "Use when the user says 'full send'."),
    ("full-stop", "Use when the user says 'full stop'."),
    ("leaving-pr-comments", "Use whenever leaving comments on GitHub or GitLab."),
    ("modernize", "Rebase or \"modernize\" old PRs to bring them up to date."),
    ("review-loop", "Use when the user says \"review loop\" or \"sol loop\"."),
    ("takeover", "Use when asked to take over a PR, branch, or agent thread."),
];
/// `(name, frontmatter description, hint)` of every bundled skill, parsed once.
static HINTED: LazyLock<Vec<(&'static str, String, &'static str)>> = LazyLock::new(|| {
    ROUTING_HINTS.iter().filter_map(|&(name, hint)| {
        let (_, bytes) = FILES.iter().find(|(path, _)| path.strip_suffix("/SKILL.md") == Some(name))?;
        let frontmatter = std::str::from_utf8(bytes).ok()?.strip_prefix("---\n")?.split_once("\n---")?.0;
        let value = serde_yaml_ng::from_str::<Value>(frontmatter).ok()?;
        if value["name"] != name { return None; }
        Some((name, value["description"].as_str()?.to_owned(), hint))
    }).collect()
});
/// Seeds OMP's skill-description cache with the bundled hints. Rows already
/// present, OMP's own answers included, are kept, and nothing is written once
/// every hint is there. Callers must not fail a launch on `Err`: OMP then asks
/// its model for the missing hints itself, once. The error is a sanitized
/// identity for logging.
pub(crate) fn seed_routing_hints(agent: &Path, sdk_package: &Path) -> Result<(), String> {
    let prompt = match noli_platform::fs::read(sdk_package.join("src/prompts/skills/compress-description.md")) {
        Ok(prompt) => prompt,
        // A release without this prompt has no compression to pre-empt. One that
        // moved it fails the managed smoke, whose model rejects compression requests.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(describe(&error)),
    };
    // OMP keys a row by SHA-256 over its compression prompt, NUL, the skill
    // name, NUL and the description, exactly as it renders them.
    let rows: Vec<_> = HINTED.iter().map(|(name, description, hint)| {
        let mut key = Sha256::new();
        key.update(&prompt); key.update(b"\0"); key.update(name.as_bytes()); key.update(b"\0"); key.update(description.as_bytes());
        (format!("{:x}", key.finalize()), *hint)
    }).collect();
    // A Noli profile keeps the database in its agent directory: OMP moves a
    // named profile's data under XDG only when `$XDG_DATA_HOME/omp/profiles/<name>`
    // exists, and Noli never creates it.
    seed_description_cache(&agent.join("skill-descriptions.db"), &rows).map_err(|error| describe(error.as_ref()))
}
/// OMP's database, opened with OMP's own settings (`SkillDescriptionStore.open`):
/// WAL, `synchronous=NORMAL`, a short busy wait and the same table.
fn seed_description_cache(path: &Path, rows: &[(String, &str)]) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(unix)]
    let created = !path.exists();
    let mut db = rusqlite::Connection::open(path)?;
    db.busy_timeout(Duration::from_millis(250))?;
    #[cfg(unix)]
    if created {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    let missing: Vec<_> = {
        let table: bool = db.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'skill_descriptions')", [], |row| row.get(0))?;
        if table {
            let mut present = db.prepare("SELECT 1 FROM skill_descriptions WHERE key = ?1")?;
            let mut missing = Vec::new();
            for row in rows { if !present.exists([&row.0])? { missing.push(row); } }
            missing
        } else { rows.iter().collect() }
    };
    if missing.is_empty() { return Ok(()); }
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
    let transaction = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    transaction.execute("CREATE TABLE IF NOT EXISTS skill_descriptions (key TEXT PRIMARY KEY, description TEXT NOT NULL)", [])?;
    {
        let mut insert = transaction.prepare("INSERT OR IGNORE INTO skill_descriptions (key, description) VALUES (?1, ?2)")?;
        for (key, hint) in missing { insert.execute([key.as_str(), *hint])?; }
    }
    Ok(transaction.commit()?)
}
/// `Ok(false)` when the native config changed underneath; the caller retries.
fn prepare(agent: &Path, generations: Option<&Path>) -> Result<bool, Box<dyn std::error::Error>> {
    let root = agent.join("noli-bundled-skills");
    if let Ok(meta) = std::fs::symlink_metadata(&root) && (!meta.is_dir() || meta.file_type().is_symlink()) { return Err("Unsafe bundled root".into()); }
    crate::paths::create_private_dir(&root)?;
    let config = if agent.join("config.yml").exists() || !agent.join("config.yaml").exists() { agent.join("config.yml") } else { agent.join("config.yaml") };
    let mut original = None;
    let mut settings: Value = match std::fs::symlink_metadata(&config) {
        Ok(meta) => {
            if !meta.is_file() || meta.len() > 1024 * 1024 { return Err("Unsafe native config".into()); }
            let bytes = noli_platform::fs::read(&config)?;
            let settings = serde_yaml_ng::from_slice(&bytes)?;
            original = Some(bytes);
            settings
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e.into()),
    };
    if !settings.is_object() { return Err("Invalid native config".into()); }
    // Activating a state generation copies the profile, native config
    // included, so the config can still name this profile's bundled
    // directories in earlier generations. Those are Noli's as much as the
    // current one: never custom skill sources, and replaced by the generation
    // published below. A path counts only when it stays lexically inside the
    // bundled root it names.
    let earlier = generations.and_then(|generations| Some((generations, below_generation(agent, generations)?.join("noli-bundled-skills"))));
    let inside = |rest: &Path| !rest.components().any(|part| part == Component::ParentDir);
    let owned = |directory: &Path| directory.strip_prefix(&root).is_ok_and(inside)
        || earlier.as_ref().is_some_and(|(generations, bundled)| below_generation(directory, generations).and_then(|path| path.strip_prefix(bundled).ok()).is_some_and(inside));
    let mut conflicts = BTreeSet::new();
    let mut custom_roots = vec![agent.join("skills")];
    let mut kept = Vec::new();
    if let Some(directories) = settings["skills"]["customDirectories"].as_array() {
        for entry in directories {
            let directory = Path::new(entry.as_str().ok_or("Invalid skill directory")?);
            let directory = if directory.is_absolute() { directory.to_owned() } else { agent.parent().ok_or("Invalid agent directory")?.join(directory) };
            if !owned(&directory) { custom_roots.push(directory); kept.push(entry.clone()); }
        }
    }
    // A user's skill folder must never block launches: unreadable, oversized,
    // linked or unparseable custom entries still claim their directory name.
    for custom in custom_roots {
        let Ok(entries) = std::fs::read_dir(&custom) else { continue; };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) { continue; }
            let file = entry.path().join("SKILL.md");
            let Ok(meta) = std::fs::symlink_metadata(&file) else { continue; };
            conflicts.insert(entry.file_name().to_string_lossy().into_owned());
            if !meta.is_file() || meta.len() > 1024 * 1024 { continue; }
            let Ok(text) = noli_platform::fs::read_to_string(file) else { continue; };
            if let Some(frontmatter) = text.strip_prefix("---\n").and_then(|s| s.split_once("\n---").map(|v| v.0))
                && let Ok(value) = serde_yaml_ng::from_str::<Value>(frontmatter)
                && let Some(name) = value["name"].as_str() { conflicts.insert(name.to_owned()); }
        }
    }
    let conflicts: BTreeSet<_> = conflicts.into_iter().filter(|name| FILES.iter().any(|(path, _)| path.split('/').next() == Some(name.as_str()))).collect();
    let conflict_file = root.join("conflicts.json");
    let conflict_bytes = serde_json::to_vec(&conflicts)?;
    if noli_platform::fs::read(&conflict_file).ok().as_deref() != Some(conflict_bytes.as_slice()) {
        crate::paths::write_atomic(&conflict_file, &conflict_bytes, 0o600)?;
    }
    let mut digest = Sha256::new();
    for (name, bytes) in FILES { digest.update(name.as_bytes()); digest.update(bytes); }
    for name in &conflicts { digest.update(name.as_bytes()); }
    let generation = root.join(format!("{:x}", digest.finalize()));
    if let Ok(meta) = std::fs::symlink_metadata(&generation) && (!meta.is_dir() || meta.file_type().is_symlink()) { return Err("Unsafe bundled generation".into()); }
    if generation.exists() { mark_in_use(&generation, SystemTime::now())?; } else {
        let staging = tempfile::Builder::new().prefix(".stage-").tempdir_in(&root)?;
        for (name, bytes) in FILES {
            if conflicts.contains(name.split('/').next().ok_or("Invalid bundled path")?) { continue; }
            let file = staging.path().join(name);
            crate::paths::create_private_dir(file.parent().ok_or("Invalid bundled file")?)?;
            crate::paths::write_atomic(&file, bytes, 0o600)?;
        }
        match std::fs::rename(staging.path(), &generation) {
            Ok(()) => {},
            Err(e) if generation.is_dir() => { let _ = e; },
            Err(e) => return Err(e.into()),
        }
    }
    let skills = settings.as_object_mut().ok_or("Invalid native config")?.entry("skills").or_insert_with(|| json!({}));
    let skills = skills.as_object_mut().ok_or("Invalid skill settings")?;
    let directories = skills.entry("customDirectories").or_insert_with(|| json!([])).as_array_mut().ok_or("Invalid custom skill directories")?;
    kept.push(json!(generation));
    if *directories != kept {
        *directories = kept;
        #[cfg(test)]
        if let Some(raced) = CONFIG_RACES.lock().unwrap().remove(&config) { std::fs::write(&config, raced)?; }
        let current = match noli_platform::fs::read(&config) { Ok(bytes) => Some(bytes), Err(e) if e.kind() == std::io::ErrorKind::NotFound => None, Err(e) => return Err(e.into()) };
        if current != original { return Ok(false); }
        // JSON is a valid native YAML configuration too. Preserve that format
        // when the profile already uses it (or has not written a config yet).
        let bytes = if original.as_ref().is_none_or(|bytes| serde_json::from_slice::<Value>(bytes).is_ok()) {
            serde_json::to_vec_pretty(&settings)?
        } else { serde_yaml_ng::to_string(&settings)?.into_bytes() };
        crate::paths::write_atomic(&config, &bytes, 0o600)?;
    }
    prune(&root, &generation, SystemTime::now());
    Ok(true)
}
/// Marker file whose modification time records a generation's last launch. A
/// file (not the directory's own time) keeps this portable: Windows cannot
/// set a directory's times through an ordinary file open.
const LAUNCH_MARK: &str = ".noli-launched";
/// When a generation was last launched: its marker, or the directory's
/// creation-era time for a generation written before the marker existed.
fn last_launch(generation: &Path) -> std::io::Result<SystemTime> {
    std::fs::metadata(generation.join(LAUNCH_MARK)).or_else(|_| std::fs::metadata(generation))?.modified()
}
/// Records a launch. A new generation was just written; an existing one is
/// refreshed at most once per `MARK_INTERVAL`.
fn mark_in_use(generation: &Path, now: SystemTime) -> std::io::Result<()> {
    if generation.join(LAUNCH_MARK).exists() && now.duration_since(last_launch(generation)?).is_ok_and(|age| age < MARK_INTERVAL) { return Ok(()); }
    noli_platform::fs::open_options().write(true).create(true).truncate(false).open(generation.join(LAUNCH_MARK))?.set_modified(now)
}
/// Removes generations the published config no longer references once their
/// last launch is older than `GENERATION_RETENTION`. Noli does not track which
/// generation each live session reads, so age bounds it instead.
fn prune(root: &Path, current: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(root) else { return; };
    for entry in entries.flatten() {
        if entry.file_name().as_encoded_bytes().starts_with(b".") || entry.path() == current || !entry.file_type().is_ok_and(|kind| kind.is_dir()) { continue; }
        let Ok(modified) = last_launch(&entry.path()) else { continue; };
        if now.duration_since(modified).is_ok_and(|age| age > GENERATION_RETENTION) { let _ = std::fs::remove_dir_all(entry.path()); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_nine_real_skills_are_embedded_and_installed() {
        let temp = tempfile::tempdir().unwrap();
        ensure_bundled_skills(temp.path(), None).unwrap();
        let settings: Value = serde_yaml_ng::from_slice(&std::fs::read(temp.path().join("config.yml")).unwrap()).unwrap();
        let generation = Path::new(settings["skills"]["customDirectories"][0].as_str().unwrap());
        let mut names = std::fs::read_dir(generation).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, ["babysit-pr", "council", "file-pr", "full-send", "full-stop", "leaving-pr-comments", "modernize", "review-loop", "takeover"]);
        for name in names { assert!(std::fs::read_to_string(generation.join(name).join("SKILL.md")).unwrap().starts_with("---")); }
    }
    #[test]
    fn bundled_skill_ids_match_sdk_directory_identities() {
        let temp = tempfile::tempdir().unwrap();
        ensure_bundled_skills(temp.path(), None).unwrap();
        let settings: Value = serde_yaml_ng::from_slice(&std::fs::read(temp.path().join("config.yml")).unwrap()).unwrap();
        let generation = std::fs::canonicalize(settings["skills"]["customDirectories"][0].as_str().unwrap()).unwrap();
        let id = |directory: &Path| format!("local:{}", &format!("{:x}", Sha256::digest(directory.to_str().unwrap().as_bytes()))[..24]);
        assert!(is_bundled_skill_id(temp.path(), &id(&generation.join("council"))));
        std::fs::create_dir_all(temp.path().join("skills/mine")).unwrap();
        assert!(!is_bundled_skill_id(temp.path(), &id(&std::fs::canonicalize(temp.path().join("skills/mine")).unwrap())));
        assert!(!is_bundled_skill_id(temp.path(), "registry:@scope/council"));
        assert!(!is_bundled_skill_id(temp.path(), "local:"));
    }
    #[test]
    fn bundled_updates_preserve_disabled_and_custom_skills_and_are_noop() {
        let temp = tempfile::tempdir().unwrap();
        let agent = temp.path();
        std::fs::create_dir_all(agent.join("skills/council")).unwrap();
        std::fs::write(agent.join("skills/council/SKILL.md"), "---\nname: council\ndescription: custom\n---\nCustom").unwrap();
        std::fs::write(agent.join("config.yml"), "disabledExtensions:\n  - skill:full-send\n").unwrap();
        ensure_bundled_skills(agent, None).unwrap();
        let original = std::fs::read(agent.join("config.yml")).unwrap();
        let settings: Value = serde_yaml_ng::from_slice(&original).unwrap();
        let generation = Path::new(settings["skills"]["customDirectories"][0].as_str().unwrap());
        assert!(!generation.join("council").exists());
        assert_eq!(std::fs::read_to_string(agent.join("noli-bundled-skills/conflicts.json")).unwrap(), "[\"council\"]");
        for (name, bytes) in FILES { if !name.starts_with("council/") { assert_eq!(std::fs::read(generation.join(name)).unwrap(), *bytes); } }
        assert_eq!(settings["disabledExtensions"][0], "skill:full-send");
        ensure_bundled_skills(agent, None).unwrap();
        assert_eq!(std::fs::read(agent.join("config.yml")).unwrap(), original);
        assert!(std::fs::read_to_string(agent.join("skills/council/SKILL.md")).unwrap().ends_with("Custom"));
    }
    /// Only this profile's own bundled root in an earlier generation is Noli's.
    /// Anything else the copied config names there stays a custom source.
    #[test]
    fn earlier_generation_references_are_owned_only_for_this_profiles_bundled_root() {
        let temp = tempfile::tempdir().unwrap();
        let generations = temp.path().join("generations");
        let agent = generations.join("new/root/profiles/mine/agent");
        std::fs::create_dir_all(&agent).unwrap();
        let earlier = generations.join("old/root/profiles");
        let sources = [
            (earlier.join("mine/agent/noli-bundled-skills").join("0".repeat(64)), "council"),
            (earlier.join("mine/agent/my-skills"), "modernize"),
            (earlier.join("other/agent/noli-bundled-skills").join("0".repeat(64)), "takeover"),
            (earlier.join("mine/agent/noli-bundled-skills/../linked-skills"), "file-pr"),
        ];
        for (directory, name) in &sources {
            std::fs::create_dir_all(directory.join(name)).unwrap();
            std::fs::write(directory.join(name).join("SKILL.md"), format!("---\nname: {name}\n---\n")).unwrap();
        }
        std::fs::write(agent.join("config.yml"), serde_json::to_vec(&json!({"skills": {"customDirectories": sources.iter().map(|(directory, _)| directory).collect::<Vec<_>>()}})).unwrap()).unwrap();
        ensure_bundled_skills(&agent, Some(&generations)).unwrap();
        assert_eq!(conflicts(&agent), r#"["file-pr","modernize","takeover"]"#);
        let settings: Value = serde_yaml_ng::from_slice(&std::fs::read(agent.join("config.yml")).unwrap()).unwrap();
        let directories = settings["skills"]["customDirectories"].as_array().unwrap();
        assert_eq!(directories[..3], sources[1..].iter().map(|(directory, _)| json!(directory)).collect::<Vec<_>>());
        assert_eq!(Path::new(directories[3].as_str().unwrap()).parent(), Some(agent.join("noli-bundled-skills").as_path()));
    }
    #[test]
    fn every_bundled_skill_has_a_routing_hint_omp_would_accept() {
        let mut skills = FILES.iter().filter_map(|(path, _)| path.strip_suffix("/SKILL.md")).collect::<Vec<_>>();
        skills.sort_unstable();
        assert_eq!(ROUTING_HINTS.map(|(name, _)| name), skills.as_slice());
        assert_eq!(HINTED.len(), ROUTING_HINTS.len(), "every bundled frontmatter parses with its name and description");
        // `validCompression` in OMP's `extensibility/skill-descriptions.ts`.
        for (name, hint) in ROUTING_HINTS {
            assert!(!hint.is_empty() && !hint.contains(['\r', '\n']) && hint.chars().count() <= 160, "{name}");
            assert!(hint.split_whitespace().count() <= 12, "{name}");
        }
    }
    fn description_cache(agent: &Path) -> rusqlite::Connection { rusqlite::Connection::open(agent.join("skill-descriptions.db")).unwrap() }
    #[test]
    fn bundled_routing_hints_seed_omp_keys_once_and_keep_existing_rows() {
        let temp = tempfile::tempdir().unwrap();
        let (agent, sdk) = (temp.path().join("agent"), temp.path().join("sdk"));
        std::fs::create_dir_all(sdk.join("src/prompts/skills")).unwrap();
        std::fs::create_dir(&agent).unwrap();
        std::fs::write(sdk.join("src/prompts/skills/compress-description.md"), "Compress {{name}}: {{description}}\n").unwrap();
        let key = |name: &str, description: &str| format!("{:x}", Sha256::digest(format!("Compress {{{{name}}}}: {{{{description}}}}\n\0{name}\0{description}")));
        // OMP's own answer for one skill is already cached.
        let council = key("council", "Trigger this if the user says 'council'.");
        let db = description_cache(&agent);
        db.execute_batch("CREATE TABLE skill_descriptions (key TEXT PRIMARY KEY, description TEXT NOT NULL)").unwrap();
        db.execute("INSERT INTO skill_descriptions VALUES (?1, 'model answer')", [&council]).unwrap();
        seed_routing_hints(&agent, &sdk).unwrap();
        let hint = |key: &str| db.query_row("SELECT description FROM skill_descriptions WHERE key = ?1", [key], |row| row.get::<_, String>(0)).unwrap();
        assert_eq!(hint(&key("babysit-pr", "Monitor a pull request through review and CI. Use when the user asks to monitor, watch, or babysit a PR.")), ROUTING_HINTS[0].1);
        // A folded YAML description is keyed by its parsed text.
        assert_eq!(hint(&key("modernize", "For getting old prs up to date. Use when asked to rebase a pr or \"modernize\".")), ROUTING_HINTS[6].1);
        assert_eq!(hint(&council), "model answer");
        assert_eq!(db.query_row("SELECT count(*) FROM skill_descriptions", [], |row| row.get::<_, i64>(0)).unwrap(), 9);
        let version = |db: &rusqlite::Connection| db.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0)).unwrap();
        let before = version(&db);
        seed_routing_hints(&agent, &sdk).unwrap();
        assert_eq!(version(&db), before, "a seeded cache is not written again");
    }
    #[test]
    fn bundled_routing_hints_create_the_cache_privately_and_skip_releases_without_compression() {
        let temp = tempfile::tempdir().unwrap();
        let (agent, sdk) = (temp.path().join("agent"), temp.path().join("sdk"));
        std::fs::create_dir(&agent).unwrap();
        seed_routing_hints(&agent, &sdk).unwrap();
        assert!(!agent.join("skill-descriptions.db").exists(), "no prompt, nothing to pre-empt");
        std::fs::create_dir_all(sdk.join("src/prompts/skills")).unwrap();
        std::fs::write(sdk.join("src/prompts/skills/compress-description.md"), "prompt").unwrap();
        seed_routing_hints(&agent, &sdk).unwrap();
        let db = description_cache(&agent);
        assert_eq!(db.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0)).unwrap(), "wal");
        assert_eq!(db.query_row("SELECT count(*) FROM skill_descriptions", [], |row| row.get::<_, i64>(0)).unwrap(), 9);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(agent.join("skill-descriptions.db")).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
    fn conflicts(agent: &Path) -> String { std::fs::read_to_string(agent.join("noli-bundled-skills/conflicts.json")).unwrap() }
    #[test]
    fn malformed_custom_skills_and_concurrent_config_changes_do_not_fail_preparation() {
        let temp = tempfile::tempdir().unwrap();
        let agent = temp.path();
        std::fs::create_dir_all(agent.join("skills/council")).unwrap();
        std::fs::write(agent.join("skills/council/SKILL.md"), "---\nname: [unterminated\n---\nBroken").unwrap();
        std::fs::create_dir_all(agent.join("skills/modernize")).unwrap();
        std::fs::write(agent.join("elsewhere.md"), "---\nname: modernize\n---\n").unwrap();
        // Unix covers an unsafe (symlinked) SKILL.md; elsewhere a same-name custom skill conflicts the same way.
        #[cfg(unix)]
        std::os::unix::fs::symlink(agent.join("elsewhere.md"), agent.join("skills/modernize/SKILL.md")).unwrap();
        #[cfg(not(unix))]
        std::fs::copy(agent.join("elsewhere.md"), agent.join("skills/modernize/SKILL.md")).unwrap();
        std::fs::create_dir_all(agent.join("skills/takeover")).unwrap();
        std::fs::write(agent.join("skills/takeover/SKILL.md"), vec![b'x'; 1024 * 1024 + 1]).unwrap();
        std::fs::write(agent.join("config.yml"), "theme: dark\n").unwrap();
        CONFIG_RACES.lock().unwrap().insert(agent.join("config.yml"), b"theme: light\n".to_vec());
        ensure_bundled_skills(agent, None).unwrap();
        assert!(!CONFIG_RACES.lock().unwrap().contains_key(&agent.join("config.yml")), "the race fired");
        assert_eq!(conflicts(agent), "[\"council\",\"modernize\",\"takeover\"]");
        let settings: Value = serde_yaml_ng::from_slice(&std::fs::read(agent.join("config.yml")).unwrap()).unwrap();
        assert_eq!(settings["theme"], "light", "the concurrent change was re-read, not overwritten");
        assert!(Path::new(settings["skills"]["customDirectories"][0].as_str().unwrap()).join("review-loop/SKILL.md").exists());
    }
    #[test]
    fn preparation_errors_keep_the_previous_generation() {
        let temp = tempfile::tempdir().unwrap();
        let agent = temp.path();
        ensure_bundled_skills(agent, None).unwrap();
        let published = std::fs::read(agent.join("config.yml")).unwrap();
        let generation: Value = serde_yaml_ng::from_slice(&published).unwrap();
        let generation = Path::new(generation["skills"]["customDirectories"][0].as_str().unwrap()).to_owned();
        std::fs::create_dir_all(agent.join("skills/council")).unwrap();
        std::fs::write(agent.join("skills/council/SKILL.md"), "---\nname: council\n---\n").unwrap();
        let mut broken = published.clone(); broken.extend_from_slice(b"\n: [secret-value");
        std::fs::write(agent.join("config.yml"), &broken).unwrap();
        assert_eq!(ensure_bundled_skills(agent, None).unwrap_err(), "unparseable native config");
        assert_eq!(std::fs::read(agent.join("config.yml")).unwrap(), broken);
        assert!(generation.join("council/SKILL.md").exists(), "previous generation retained");
    }
    #[test]
    fn previous_generations_stay_for_a_week_after_their_last_launch() {
        let temp = tempfile::tempdir().unwrap();
        let agent = temp.path();
        let current = || { let settings: Value = serde_yaml_ng::from_slice(&std::fs::read(agent.join("config.yml")).unwrap()).unwrap(); Path::new(settings["skills"]["customDirectories"][0].as_str().unwrap()).to_owned() };
        let launched = |generation: &Path, days: u64| noli_platform::fs::open_options().write(true).create(true).truncate(false).open(generation.join(LAUNCH_MARK)).unwrap().set_modified(SystemTime::now() - Duration::from_secs(days * 86_400)).unwrap();
        // Three switches (each custom skill claims a bundled name), then the current generation.
        ensure_bundled_skills(agent, None).unwrap();
        let mut previous = vec![current()];
        for name in ["council", "modernize", "takeover"] {
            std::fs::create_dir_all(agent.join("skills").join(name)).unwrap();
            std::fs::write(agent.join("skills").join(name).join("SKILL.md"), format!("---\nname: {name}\n---\n")).unwrap();
            if name == "takeover" {
                // Last launched eight days, three days and one day ago.
                for (generation, days) in previous.iter().zip([8, 3, 1]) { launched(generation, days); }
            }
            ensure_bundled_skills(agent, None).unwrap();
            previous.push(current());
        }
        let newest = previous.pop().unwrap();
        assert!(!previous[0].exists(), "a generation last launched over a week ago is pruned");
        assert!(previous[1].exists() && previous[2].exists(), "every generation launched within the week stays, not only the latest previous");
        assert!(newest.exists());
        // A launch refreshes the mark on the generation it publishes, so it outlives its retention.
        launched(&newest, 10);
        ensure_bundled_skills(agent, None).unwrap();
        let modified = last_launch(&newest).unwrap();
        assert!(SystemTime::now().duration_since(modified).unwrap() < MARK_INTERVAL);
        launched(&newest, 0);
        let before = last_launch(&newest).unwrap();
        ensure_bundled_skills(agent, None).unwrap();
        assert_eq!(last_launch(&newest).unwrap(), before, "refreshed at most once a day");
    }
}
