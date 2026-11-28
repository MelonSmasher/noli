//! Main-session files are copied before a durable metadata-only decision.
use super::*;
use base64::Engine;
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::Dir;
#[cfg(unix)]
use cap_std::fs::OpenOptionsExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path};

const MAX_BYTES: u64 = 100 * 1024 * 1024;
const CHUNK_BYTES: usize = 256 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    path: String,
    caption: Option<String>,
}

/// Unpublished owned bytes are removed even when publication or session checks fail.
struct Copied {
    directory: Dir,
    id: String,
    name: String,
    size: u64,
    published: bool,
}
impl Drop for Copied {
    fn drop(&mut self) {
        if !self.published { let _ = self.directory.remove_file(&self.id); }
    }
}

fn io_failure(_: std::io::Error) -> Failure {
    Failure::input("attachment_file", "Cannot access a regular attachment file without symbolic links.")
}
fn too_large() -> Failure {
    Failure::input("attachment_limit", "Attachments must not exceed 100 MiB.")
}
fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Pin every directory component; neither parent nor final symlink races are followed.
/// Windows paths start at a drive's root (`C:\`); network shares are not local.
fn absolute_parent(path: &Path) -> Result<(Dir, std::ffi::OsString)> {
    if !path.is_absolute() { return Err(Failure::input("attachment_path", "Attachment path must resolve to an absolute local path.")); }
    let name = path.file_name().ok_or_else(|| Failure::input("attachment_path", "Choose a regular file."))?.to_owned();
    #[cfg(unix)]
    let root = Path::new("/");
    #[cfg(windows)]
    let root = match path.components().next() {
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)) => {
            path.ancestors().last().ok_or_else(|| Failure::input("attachment_path", "Invalid file path."))?
        },
        _ => return Err(Failure::input("attachment_path", "Unsupported local file path.")),
    };
    let root = Dir::open_ambient_dir(root, cap_std::ambient_authority()).map_err(io_failure)?;
    let mut directories = vec![root];
    if let Some(parent) = path.parent() {
        for part in parent.components() {
            match part {
                Component::RootDir | Component::CurDir => {},
                Component::ParentDir => { if directories.len() > 1 { directories.pop(); } },
                Component::Normal(name) => {
                    let current = directories.last().ok_or_else(|| Failure::input("attachment_path", "Invalid file path."))?;
                    directories.push(current.open_dir_nofollow(name).map_err(io_failure)?);
                },
                // The drive the root above opened.
                #[cfg(windows)]
                Component::Prefix(_) => {},
                #[cfg(unix)]
                Component::Prefix(_) => return Err(Failure::input("attachment_path", "Unsupported local file path.")),
            }
        }
    }
    let directory = directories.pop().ok_or_else(|| Failure::input("attachment_path", "Invalid file path."))?;
    Ok((directory, name))
}

fn owned_directory(data: &Path) -> Result<Dir> {
    let path = data.join("attachments");
    let (parent, name) = absolute_parent(&path)?;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = cap_std::fs::DirBuilder::new();
    #[cfg(unix)]
    { use cap_std::fs::DirBuilderExt; builder.mode(0o700); }
    match parent.create_dir_with(&name, &builder) {
        Ok(()) => {},
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {},
        Err(error) => return Err(io_failure(error)),
    }
    let directory = parent.open_dir_nofollow(&name).map_err(io_failure)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        directory.set_permissions(".", cap_std::fs::Permissions::from_std(std::fs::Permissions::from_mode(0o700))).map_err(io_failure)?;
        parent.open(".").and_then(|file| file.sync_all()).map_err(io_failure)?;
    }
    // Owner-only and inheritable, so every attachment inside starts private.
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle;
        noli_platform::fs::set_private(&path).map_err(io_failure)?;
        noli_platform::fs::sync_dir_handle(parent.as_handle()).map_err(io_failure)?;
    }
    Ok(directory)
}

fn copy_file(data: &Path, source: &Path, cancellation: &tokio_util::sync::CancellationToken) -> Result<Copied> {
    if cancellation.is_cancelled() { return Err(Failure::conflict("attachment_cancelled", "Attachment request was cancelled.")); }
    let (parent, name) = absolute_parent(source)?;
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    // A FIFO/device must not block before we can inspect the opened descriptor.
    // Pin the descriptor even if the original pathname is renamed later.
    #[cfg(unix)]
    options.custom_flags(nix::libc::O_NONBLOCK);
    let mut source = parent.open_with(&name, &options).map_err(io_failure)?;
    let before = source.metadata().map_err(io_failure)?;
    if !before.is_file() { return Err(Failure::input("attachment_file", "Attachments must be regular files.")); }
    if before.len() > MAX_BYTES { return Err(too_large()); }
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| Failure::internal("attachment_random", "Cannot allocate a secure attachment identifier."))?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut id = String::with_capacity(64);
    for byte in random { id.push(HEX[(byte >> 4) as usize] as char); id.push(HEX[(byte & 15) as usize] as char); }
    let directory = owned_directory(data)?;
    let mut options = cap_std::fs::OpenOptions::new();
    options.write(true).create_new(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    options.mode(0o600);
    let mut destination = directory.open_with(&id, &options).map_err(io_failure)?;
    let mut copied = Copied { directory, id, name: name.to_string_lossy().into_owned(), size: 0, published: false };
    let mut buffer = [0u8; 64 * 1024];
    loop {
        if cancellation.is_cancelled() { return Err(Failure::conflict("attachment_cancelled", "Attachment request was cancelled.")); }
        let count = source.read(&mut buffer).map_err(io_failure)?;
        if count == 0 { break; }
        copied.size += count as u64;
        if copied.size > MAX_BYTES { return Err(too_large()); }
        destination.write_all(&buffer[..count]).map_err(io_failure)?;
    }
    let after = source.metadata().map_err(io_failure)?;
    if before.len() != copied.size || before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return Err(Failure::conflict("attachment_changed", "The source file changed while being attached. Try again after writing finishes."));
    }
    // Read-only for the owner on Unix. Not on Windows: the read-only
    // attribute would also block the deletion that reclaims an attachment,
    // which Unix allows through the directory.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        destination.set_permissions(cap_std::fs::Permissions::from_std(std::fs::Permissions::from_mode(0o400))).map_err(io_failure)?;
    }
    destination.sync_all().map_err(io_failure)?;
    #[cfg(unix)]
    copied.directory.open(".").and_then(|file| file.sync_all()).map_err(io_failure)?;
    #[cfg(windows)]
    noli_platform::fs::sync_dir_handle(std::os::windows::io::AsHandle::as_handle(&copied.directory)).map_err(io_failure)?;
    Ok(copied)
}

impl Runtime {
    pub(super) fn attachment_owner(&self, thread: &str, sup: &Supervisor, session: &p::NativeSessionId) -> Result<(BindingId, i64)> {
        self.core.thread(&ThreadId::new(thread))?;
        let state = sup.state.lock();
        let binding = self.core.active_binding(&ThreadId::new(thread))?
            .ok_or_else(|| Failure::conflict("no_binding", "No active Noli session."))?;
        if state.live.process != ui::ProcessState::Live || state.starting || state.branching
            || state.binding.as_ref() != Some(&binding.id) || binding.session != *session {
            return Err(Failure::conflict("session_changed", "The requesting session no longer owns this thread."));
        }
        Ok((binding.id, state.generation))
    }

    pub(super) fn consume_attachment(self: &Arc<Self>, thread: &str, sup: &Supervisor, request: &p::ThreadControlRequest) {
        // Authenticate before parsing a path or scheduling any file work.
        let mut owner = self.attachment_owner(thread, sup, &request.session);
        let cancellation = tokio_util::sync::CancellationToken::new();
        let mut call_generation = None;
        if let Ok((_, generation)) = &owner {
            let mut state = sup.state.lock();
            if state.attachment_calls.contains_key(&request.id) { return; }
            if state.attachment_calls.len() >= 16 {
                owner = Err(Failure::conflict("attachment_busy", "Too many pending attachment requests."));
            } else {
                call_generation = Some(*generation);
                state.attachment_calls.insert(request.id.clone(), (request.session.clone(), *generation, cancellation.clone()));
            }
        }
        let runtime = self.clone();
        let supervisor = self.supervisor(thread);
        let thread = thread.to_owned();
        let request = request.clone();
        tokio::spawn(async move {
            let result = match owner {
                Ok(owner) => runtime.attach_file(&thread, &supervisor, &request, owner, cancellation).await,
                Err(error) => Err(error),
            };
            {
                let mut state = supervisor.state.lock();
                if state.attachment_calls.get(&request.id).is_some_and(|(session, generation, _)|
                    session == &request.session && Some(*generation) == call_generation) {
                    state.attachment_calls.remove(&request.id);
                }
            }
            let (result, is_error) = match result {
                Ok(value) => (value, false),
                Err(error) => (json!({"status":"error","message":error.to_string()}), true),
            };
            let _ = supervisor.agent.execute(Operation::ThreadControlReply {
                request_id: request.id, session: request.session, result, is_error,
            }).await;
        });
    }

    async fn attach_file(&self, thread: &str, sup: &Supervisor, request: &p::ThreadControlRequest, owner: (BindingId, i64), cancellation: tokio_util::sync::CancellationToken) -> Result<Value> {
        let arguments: Arguments = serde_json::from_value(request.arguments.clone())
            .map_err(|_| Failure::input("invalid_arguments", "Provide path and an optional caption."))?;
        if arguments.path.is_empty() { return Err(Failure::input("attachment_path", "Choose a regular file.")); }
        let _action = sup.action.lock().await;
        if cancellation.is_cancelled() { return Err(Failure::conflict("attachment_cancelled", "Attachment request was cancelled.")); }
        if self.attachment_owner(thread, sup, &request.session)? != owner {
            return Err(Failure::conflict("session_changed", "The requesting process changed before attaching."));
        }
        let summary = self.core.thread(&ThreadId::new(thread))?;
        let path = PathBuf::from(arguments.path);
        let path = if path.is_absolute() { path } else { PathBuf::from(summary.workspace.path).join(path) };
        let data = self.data_dir.clone();
        let copy_cancellation = cancellation.clone();
        let mut copied = tokio::task::spawn_blocking(move || copy_file(&data, &path, &copy_cancellation)).await
            .map_err(|_| Failure::internal("attachment_task", "Attachment copy failed."))??;
        // Cancellation and process termination use this same lock. The durable
        // commit is the boundary: cancellation before it prevents publication;
        // cancellation afterward may lose the acknowledgement, not the file.
        let state = sup.state.lock();
        if cancellation.is_cancelled() { return Err(Failure::conflict("attachment_cancelled", "Attachment request was cancelled.")); }
        let current = self.core.active_binding(&ThreadId::new(thread))?;
        if state.generation != owner.1 || state.binding.as_ref() != Some(&owner.0)
            || state.live.process != ui::ProcessState::Live || state.starting || state.branching
            || current.as_ref().is_none_or(|binding| binding.id != owner.0 || binding.session != request.session) {
            return Err(Failure::conflict("session_changed", "The requesting session changed during attachment copy."));
        }
        self.core.decide(&ThreadId::new(thread), &[DecidedEvent::AttachmentAdded {
            binding_id: owner.0, attachment_id: copied.id.clone(), name: copied.name.clone(),
            size: copied.size, caption: arguments.caption.clone(),
        }])?;
        copied.published = true;
        Ok(json!({"status":"attached","attachmentId":copied.id,"name":copied.name,
            "size":copied.size,"caption":arguments.caption}))
    }

    pub(crate) async fn read_attachment(&self, thread: &str, attachment_id: &str, offset: u64) -> Result<ui::AttachmentChunk> {
        if !valid_id(attachment_id) { return Err(Failure::input("attachment_id", "Invalid attachment identifier.")); }
        let item = self.core.timeline_item(&ThreadId::new(thread), &format!("attachment:{attachment_id}"))?
            .ok_or_else(|| Failure::input("attachment_missing", "This attachment does not belong to this thread."))?;
        let ui::TimelineBody::Attachment { size, attachment_id: stored_id, .. } = item.body else {
            return Err(Failure::input("attachment_missing", "This attachment does not belong to this thread."));
        };
        if stored_id != attachment_id || size > MAX_BYTES || offset > size {
            return Err(Failure::input("attachment_offset", "Invalid attachment read offset."));
        }
        let data = self.data_dir.clone();
        let id = attachment_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let directory = owned_directory(&data)?;
            let mut options = cap_std::fs::OpenOptions::new();
            options.read(true).follow(FollowSymlinks::No);
            #[cfg(unix)]
            options.custom_flags(nix::libc::O_NONBLOCK);
            let mut file = directory.open_with(&id, &options).map_err(io_failure)?;
            let metadata = file.metadata().map_err(io_failure)?;
            if !metadata.is_file() || metadata.len() != size {
                return Err(Failure::internal("attachment_storage", "Retained attachment bytes are unavailable."));
            }
            file.seek(SeekFrom::Start(offset)).map_err(io_failure)?;
            let mut bytes = vec![0u8; (size - offset).min(CHUNK_BYTES as u64) as usize];
            file.read_exact(&mut bytes).map_err(io_failure)?;
            Ok(ui::AttachmentChunk { data: base64::engine::general_purpose::STANDARD.encode(bytes), offset, total: size })
        }).await.map_err(|_| Failure::internal("attachment_task", "Attachment read failed."))?
    }
}
