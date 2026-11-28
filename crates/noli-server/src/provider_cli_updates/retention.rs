//! Only marked application-owned trees with no live lease may be reclaimed.
//! Unmarked historical releases are retained: their consumers cannot prove leases.
use super::*;
use noli_platform::fs::{LockedFile, PrivateOpenOptions};

pub(super) const OWNER: &[u8] = b"noli-provider-cli-install@1\n";

fn marked(owner: &LockedFile) -> bool {
    let mut file = owner.file();
    if !file.metadata().is_ok_and(|metadata| metadata.is_file() && metadata.len() == OWNER.len() as u64) { return false; }
    let mut bytes = [0u8; OWNER.len()];
    file.read_exact(&mut bytes).is_ok() && bytes.as_slice() == OWNER
}

pub(super) fn stage(root: &Path, kind: Kind, cancel: &CancellationToken) -> Result<(Staging, LockedFile, LockedFile)> {
    create_private_dir(&root.join("releases")).map_err(|_| "Cannot prepare private CLI release directory")?;
    regular_ancestors(root, &root.join("install.lock"))?;
    let path = root.join("install.lock");
    let file = match PrivateOpenOptions::new().read(true).write(true).create_new(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => noli_platform::fs::open_no_follow(&path).map_err(|_| "Cannot inspect native installer admission")?,
        Err(_) => return Err("Cannot create native installer admission".into()),
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) { return Err("Unsafe native installer admission".into()); }
    // Admission only, like the component semaphore: no data lock spans I/O.
    // Holding it through publication prevents another process reclaiming a
    // release using an active-selection snapshot from before that publication.
    let admission = LockedFile::try_lock(file, false).map_err(|_| "Cannot acquire native installer admission")?
        .ok_or("Another native installer is active; retry after it finishes")?;
    // This is explicit-update work only. Discovery/execution never removes files.
    cleanup(root, kind, cancel)?;
    let directory = tempfile::Builder::new().prefix(".preparing-").tempdir_in(root)
        .map_err(|_| "Cannot prepare isolated CLI installation")?;
    let file = PrivateOpenOptions::new().read(true).write(true).create_new(true)
        .open(directory.path().join("owner.lock")).map_err(|_| "Cannot record native installation ownership")?;
    let owner = LockedFile::try_lock(file, false).map_err(|_| "Cannot lock native installation ownership")?
        .ok_or("Native installation ownership is busy")?;
    let mut file = owner.file();
    file.write_all(OWNER).and_then(|()| file.sync_all()).map_err(|_| "Cannot persist native installation ownership")?;
    Ok((Staging { path: directory.keep() }, owner, admission))
}

pub(super) fn lease(release: &Path) -> Result<Option<LockedFile>> {
    let marker = release.join("owner.lock");
    match std::fs::symlink_metadata(&marker) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Cannot examine native release ownership".into()),
        Ok(metadata) if !metadata.is_file() => return Err("Unsafe native release ownership".into()),
        Ok(_) => {}
    }
    regular_ancestors(release, &marker)?;
    let file = noli_platform::fs::open_no_follow(marker).map_err(|_| "Cannot open native release ownership")?;
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) { return Err("Unsafe native release ownership".into()); }
    let owner = LockedFile::try_lock(file, true).map_err(|_| "Cannot retain native release ownership")?
        .ok_or("Native release is being prepared or reclaimed; retry")?;
    if !marked(&owner) { return Err("Native release ownership marker is invalid".into()); }
    Ok(Some(owner))
}

fn reclaim(directory: &Path) -> Result<()> {
    let marker = directory.join("owner.lock");
    // No links, no implicit marker creation, and no age/PID-based guesses.
    if regular_ancestors(directory, &marker).is_err() { return Ok(()); }
    let Ok(file) = noli_platform::fs::open_no_follow(marker) else { return Ok(()); };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) { return Ok(()); }
    let Some(owner) = LockedFile::try_lock(file, false).map_err(|_| "Cannot examine native installation ownership")? else { return Ok(()); };
    if !marked(&owner) { return Ok(()); }
    // Keep the exclusive lease through recursive removal; a concurrent resolver
    // either already owns a shared lease or fails before launching anything.
    let removed = std::fs::remove_dir_all(directory);
    drop(owner);
    match removed {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("Cannot reclaim abandoned native installation".into()),
    }
}

fn cleanup(root: &Path, kind: Kind, cancel: &CancellationToken) -> Result<()> {
    regular_ancestors(root, &root.join("active.json"))?;
    // Malformed authority fails closed, never authorizes release deletion.
    let selected = read_selection(root, kind, cancel)?;
    for entry in std::fs::read_dir(root).map_err(|_| "Cannot examine native staging directories")? {
        cancelled(cancel)?;
        let entry = entry.map_err(|_| "Cannot examine native staging directory")?;
        if entry.file_name().to_str().is_some_and(|name| name.starts_with(".preparing-")) { reclaim(&entry.path())?; }
    }
    for entry in std::fs::read_dir(root.join("releases")).map_err(|_| "Cannot examine native releases")? {
        cancelled(cancel)?;
        let entry = entry.map_err(|_| "Cannot examine native release")?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue; };
        if selected.as_ref().is_some_and(|selected| selected.release == name) { continue; }
        let path = entry.path();
        if regular_ancestors(&path, &path.join("provenance.json")).is_err() { continue; }
        let Ok(value) = read_json(&path.join("provenance.json")) else { continue; };
        let Ok(provenance) = serde_json::from_value::<SelectedCli>(value) else { continue; };
        if provenance.release != name || provenance.wrapper_package != kind.package() { continue; }
        reclaim(&path)?;
    }
    Ok(())
}
