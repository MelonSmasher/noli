//! Owner-only files and directories, executability, file identity and
//! advisory file locks.
//!
//! "Private" means only the current user can open the object:
//!
//! - Unix: mode `0600` for files and `0700` for directories (`0700` for
//!   private executables), applied at creation like `OpenOptionsExt::mode`.
//! - Windows: a protected DACL with one full-access grant to the current
//!   user's SID. Directories mark the grant inheritable, so anything created
//!   inside starts private too. A file is created with its DACL in the same
//!   `CreateFileW` call, so it never exists with a wider inherited one.
//!
//! [`is_private`] accepts grants to SYSTEM and Administrators on Windows,
//! which can take any file anyway, like root on Unix.

use std::fs::{File, Metadata};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

/// Options for opening a file that, if this call creates it, only the
/// current user can access. An existing file keeps its permissions, as with
/// Unix `open(2)`.
#[derive(Debug, Clone, Copy, Default)]
pub struct PrivateOpenOptions {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
    executable: bool,
}

impl PrivateOpenOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn read(&mut self, read: bool) -> &mut Self {
        self.read = read;
        self
    }

    pub fn write(&mut self, write: bool) -> &mut Self {
        self.write = write;
        self
    }

    pub fn append(&mut self, append: bool) -> &mut Self {
        self.append = append;
        self
    }

    pub fn truncate(&mut self, truncate: bool) -> &mut Self {
        self.truncate = truncate;
        self
    }

    pub fn create(&mut self, create: bool) -> &mut Self {
        self.create = create;
        self
    }

    pub fn create_new(&mut self, create_new: bool) -> &mut Self {
        self.create_new = create_new;
        self
    }

    /// The owner may also execute the file (Unix `0700`). On Windows the
    /// owner's grant already includes execute.
    pub fn executable(&mut self, executable: bool) -> &mut Self {
        self.executable = executable;
        self
    }

    #[cfg(unix)]
    pub fn open(&self, path: impl AsRef<Path>) -> io::Result<File> {
        std::fs::OpenOptions::new()
            .read(self.read)
            .write(self.write)
            .append(self.append)
            .truncate(self.truncate)
            .create(self.create)
            .create_new(self.create_new)
            .mode(if self.executable { 0o700 } else { 0o600 })
            .open(path)
    }

    #[cfg(windows)]
    pub fn open(&self, path: impl AsRef<Path>) -> io::Result<File> {
        let flags = crate::windows::OpenFlags {
            read: self.read,
            write: self.write,
            append: self.append,
            truncate: self.truncate,
            create: self.create,
            create_new: self.create_new,
        };
        crate::windows::create_file(path.as_ref(), flags, &crate::windows::SecurityDescriptor::owner_only(false)?)
    }
}

/// Creates one private directory; fails if it exists, like
/// [`std::fs::create_dir`].
pub fn create_private_dir(path: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(windows)]
    {
        crate::windows::create_directory(path.as_ref(), &crate::windows::SecurityDescriptor::owner_only(true)?)
    }
}

/// Creates `path` and any missing parents as private directories, like
/// `DirBuilder::new().recursive(true).mode(0o700)`. Existing directories are
/// left as they are.
pub fn create_private_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
    }
    #[cfg(windows)]
    {
        let path = path.as_ref();
        let descriptor = crate::windows::SecurityDescriptor::owner_only(true)?;
        let mut missing: Vec<&Path> = Vec::new();
        let mut cursor = Some(path);
        while let Some(current) = cursor {
            if current.as_os_str().is_empty() || current.is_dir() {
                break;
            }
            missing.push(current);
            cursor = current.parent();
        }
        for directory in missing.into_iter().rev() {
            match crate::windows::create_directory(directory, &descriptor) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && directory.is_dir() => {}
                other => other?,
            }
        }
        Ok(())
    }
}

/// Makes an existing file (`0600`) or directory (`0700`) private. On
/// Windows a directory's grant is inheritable.
pub fn set_private(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    #[cfg(unix)]
    {
        let mode = if std::fs::metadata(path)?.is_dir() { 0o700 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(windows)]
    {
        let directory = std::fs::metadata(path)?.is_dir();
        crate::windows::set_dacl(path, &crate::windows::SecurityDescriptor::owner_only(directory)?)
    }
}

/// Whether only the current user (and, on Windows, SYSTEM and
/// Administrators) can access `path`. Unix: no group or other permission
/// bits. Follows symbolic links.
pub fn is_private(path: impl AsRef<Path>) -> io::Result<bool> {
    #[cfg(unix)]
    {
        Ok(std::fs::metadata(path)?.mode() & 0o077 == 0)
    }
    #[cfg(windows)]
    {
        crate::windows::path_grants(path.as_ref())?.owner_only()
    }
}

/// Whether folder `path` is [`is_private`] and everything later created in
/// it starts private too: what [`set_private`] leaves on a folder. Unix: the
/// mode bits (new entries take their mode from their creator). Windows: every
/// grant, including inherit-only ones that only flow to new entries, is the
/// current user's (or SYSTEM's or Administrators'), and the DACL is
/// protected from its parent's inheritable grants.
pub fn is_private_dir(path: impl AsRef<Path>) -> io::Result<bool> {
    #[cfg(unix)]
    {
        is_private(path)
    }
    #[cfg(windows)]
    {
        crate::windows::path_grants(path.as_ref())?.owner_only_inherited()
    }
}

/// [`is_private`] for `path` whose metadata the caller already read: free on
/// Unix (its mode bits), the DACL of `path` on Windows.
pub fn is_private_with_metadata(path: impl AsRef<Path>, metadata: &Metadata) -> io::Result<bool> {
    #[cfg(unix)]
    {
        let _ = path;
        Ok(metadata.mode() & 0o077 == 0)
    }
    #[cfg(windows)]
    {
        let _ = metadata;
        crate::windows::path_grants(path.as_ref())?.owner_only()
    }
}

/// Whether `path` is owned by this process's user: its effective UID on
/// Unix; on Windows the user's SID or this process's default owner (an
/// elevated administrator creates objects owned by Administrators).
pub fn is_owned_by_current_user(path: impl AsRef<Path>) -> io::Result<bool> {
    #[cfg(unix)]
    {
        Ok(std::fs::metadata(path)?.uid() == nix::unistd::geteuid().as_raw())
    }
    #[cfg(windows)]
    {
        let owner = crate::windows::path_owner(path.as_ref())?;
        Ok(owner == crate::windows::current_user_sid()? || owner == crate::windows::current_owner_sid()?)
    }
}

/// [`is_owned_by_current_user`] for `path` whose metadata the caller already
/// read: free on Unix (its owner), the owner of `path` on Windows.
pub fn is_owned_by_current_user_with_metadata(path: impl AsRef<Path>, metadata: &Metadata) -> io::Result<bool> {
    #[cfg(unix)]
    {
        let _ = path;
        Ok(metadata.uid() == nix::unistd::geteuid().as_raw())
    }
    #[cfg(windows)]
    {
        let _ = metadata;
        is_owned_by_current_user(path)
    }
}

/// Whether `metadata` describes a file the OS would run directly. Unix: a
/// regular file with any execute bit. Windows: a regular file whose
/// extension is in `PATHEXT` (default `.COM;.EXE;.BAT;.CMD`).
pub fn is_executable(path: &Path, metadata: &Metadata) -> bool {
    #[cfg(unix)]
    {
        let _ = path;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        metadata.is_file()
            && path
                .extension()
                .is_some_and(|extension| executable_extensions().iter().any(|known| known.eq_ignore_ascii_case(extension)))
    }
}

/// The executable named `name` in `directory`: `directory/name` on Unix;
/// on Windows `name` itself when it has an executable extension, otherwise
/// `name` plus each `PATHEXT` extension in order, as `cmd.exe` searches.
pub fn executable_in(directory: &Path, name: &str) -> Option<PathBuf> {
    let candidate = |path: PathBuf| path.metadata().is_ok_and(|metadata| is_executable(&path, &metadata)).then_some(path);
    #[cfg(unix)]
    {
        candidate(directory.join(name))
    }
    #[cfg(windows)]
    {
        if Path::new(name).extension().is_some()
            && let Some(found) = candidate(directory.join(name))
        {
            return Some(found);
        }
        executable_extensions().iter().find_map(|extension| {
            let mut file = std::ffi::OsString::from(name);
            file.push(".");
            file.push(extension);
            candidate(directory.join(file))
        })
    }
}

#[cfg(windows)]
fn executable_extensions() -> Vec<std::ffi::OsString> {
    let pathext = std::env::var_os("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    pathext
        .to_string_lossy()
        .split(';')
        .filter_map(|extension| extension.strip_prefix('.'))
        .filter(|extension| !extension.is_empty())
        .map(std::ffi::OsString::from)
        .collect()
}

/// A file's identity on its volume: `(st_dev, st_ino)` on Unix, the volume
/// serial number and file index on Windows. Two paths with the same
/// identity name the same file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId {
    pub device: u64,
    pub inode: u64,
}

impl FileId {
    /// The identity of an open file.
    pub fn of(file: &File) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self::from_metadata(&file.metadata()?))
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            let (device, inode, _) = crate::windows::file_index(file.as_raw_handle())?;
            Ok(Self { device, inode })
        }
    }

    /// The identity of the file at `path`, following symbolic links.
    pub fn of_path(path: impl AsRef<Path>) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self::from_metadata(&std::fs::metadata(path)?))
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // No data access, and backup semantics so directories open too.
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            let file = crate::windows::open_options()
                .access_mode(0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)?;
            Self::of(&file)
        }
    }

    /// The identity of `path` whose metadata the caller already read
    /// (`follow` as for that read): free on Unix, one handle open on Windows.
    pub fn with_metadata(path: impl AsRef<Path>, metadata: &Metadata, follow: bool) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let _ = (path, follow);
            Ok(Self::from_metadata(metadata))
        }
        #[cfg(windows)]
        {
            let _ = metadata;
            if follow { Self::of_path(path) } else { Ok(LinkInfo::of_path(path)?.id) }
        }
    }

    /// The identity recorded in Unix metadata.
    #[cfg(unix)]
    pub fn from_metadata(metadata: &Metadata) -> Self {
        Self { device: metadata.dev(), inode: metadata.ino() }
    }
}

/// Opens `path` for reading without following a final symbolic link and
/// without waiting: `O_NOFOLLOW | O_NONBLOCK` on Unix (a FIFO with no writer
/// doesn't block; a link fails with `ELOOP`), the reparse point itself on
/// Windows (it has no FIFOs; a link opens as a non-file the caller rejects).
/// Callers check `metadata().is_file()` on the result.
pub fn open_no_follow(path: impl AsRef<Path>) -> io::Result<File> {
    #[cfg(unix)]
    {
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(path)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        crate::windows::open_options().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path)
    }
}

/// `std::fs::OpenOptions` for opening any path. On Windows a named pipe
/// server reached through the path (a link to `\\.\pipe\x`, a UNC path) can
/// only identify this process, never impersonate it; std's own options let
/// it impersonate fully. Plain `OpenOptions::new()` on Unix.
///
/// Every open by path in the workspace goes through this module (see the
/// `opens_by_path` guard in `tests/opens_by_path.rs`).
pub fn open_options() -> std::fs::OpenOptions {
    #[cfg(unix)]
    {
        std::fs::OpenOptions::new()
    }
    #[cfg(windows)]
    {
        crate::windows::open_options()
    }
}

/// [`std::fs::File::open`] through [`open_options`].
pub fn open(path: impl AsRef<Path>) -> io::Result<File> {
    open_options().read(true).open(path)
}

/// [`std::fs::read`] through [`open_options`].
pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    #[cfg(unix)]
    {
        std::fs::read(path)
    }
    #[cfg(windows)]
    {
        use std::io::Read;
        let mut file = open(path)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size_hint(&file))?;
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

/// [`std::fs::read_to_string`] through [`open_options`].
pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    #[cfg(unix)]
    {
        std::fs::read_to_string(path)
    }
    #[cfg(windows)]
    {
        use std::io::Read;
        let mut file = open(path)?;
        let mut text = String::new();
        text.try_reserve_exact(size_hint(&file))?;
        file.read_to_string(&mut text)?;
        Ok(text)
    }
}

/// How much to reserve for reading `file` whole, as std does.
#[cfg(windows)]
fn size_hint(file: &File) -> usize {
    file.metadata().map(|metadata| usize::try_from(metadata.len()).unwrap_or(usize::MAX)).unwrap_or(0)
}

/// [`tokio::fs::File::open`] through [`open_options`].
pub async fn open_async(path: impl AsRef<Path>) -> io::Result<tokio::fs::File> {
    let path = path.as_ref().to_owned();
    blocking(move || open(path)).await.map(tokio::fs::File::from_std)
}

/// [`tokio::fs::read`] through [`open_options`].
pub async fn read_async(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    let path = path.as_ref().to_owned();
    blocking(move || read(path)).await
}

/// [`tokio::fs::read_to_string`] through [`open_options`].
pub async fn read_to_string_async(path: impl AsRef<Path>) -> io::Result<String> {
    let path = path.as_ref().to_owned();
    blocking(move || read_to_string(path)).await
}

/// Runs `work` on Tokio's blocking pool, as `tokio::fs` does.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|_| io::Error::other("background task failed"))?
}

/// Makes a directory's entries (a rename or new file inside it) durable:
/// `fsync` on the directory (Unix), or `FlushFileBuffers` on a directory
/// handle opened with backup semantics (Windows).
pub fn sync_dir(path: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(path)?.sync_all()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        crate::windows::open_options()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?
            .sync_all()
    }
}

/// What a file's identity and change times were at one moment, to tell
/// whether it changed since: identity, size, modification time and status
/// change time (`st_ctime`; the NTFS change time on Windows), each time as
/// seconds and nanoseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Stamp {
    pub id: FileId,
    pub size: u64,
    pub modified: (i64, i64),
    pub changed: (i64, i64),
}

impl Stamp {
    /// The stamp of `path`; `follow` resolves a final symbolic link (`stat`)
    /// rather than describing the link itself (`lstat`).
    pub fn of_path(path: impl AsRef<Path>, follow: bool) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let metadata = if follow { std::fs::metadata(path)? } else { std::fs::symlink_metadata(path)? };
            Ok(Self::from_metadata(&metadata))
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            let flags = FILE_FLAG_BACKUP_SEMANTICS | if follow { 0 } else { FILE_FLAG_OPEN_REPARSE_POINT };
            let file = crate::windows::open_options().access_mode(0).custom_flags(flags).open(path)?;
            Self::of(&file)
        }
    }

    /// The stamp of an open file.
    pub fn of(file: &File) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self::from_metadata(&file.metadata()?))
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            let (device, inode, _) = crate::windows::file_index(file.as_raw_handle())?;
            let (modified, changed) = crate::windows::file_times(file.as_raw_handle())?;
            Ok(Self { id: FileId { device, inode }, size: file.metadata()?.len(), modified, changed })
        }
    }

    /// The stamp of an open file whose metadata the caller already read:
    /// free on Unix, one query of the handle on Windows.
    pub fn of_with_metadata(file: &File, metadata: &Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let _ = file;
            Ok(Self::from_metadata(metadata))
        }
        #[cfg(windows)]
        {
            let _ = metadata;
            Self::of(file)
        }
    }

    /// The stamp of `path` whose metadata the caller already read (`follow`
    /// as for that read): free on Unix, one handle open on Windows.
    pub fn with_metadata(path: impl AsRef<Path>, metadata: &Metadata, follow: bool) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let _ = (path, follow);
            Ok(Self::from_metadata(metadata))
        }
        #[cfg(windows)]
        {
            let _ = metadata;
            Self::of_path(path, follow)
        }
    }

    #[cfg(unix)]
    pub fn from_metadata(metadata: &Metadata) -> Self {
        Self {
            id: FileId::from_metadata(metadata),
            size: metadata.size(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

/// The hard link count of an open file whose metadata the caller already
/// read: `st_nlink` on Unix (free), the file index record on Windows.
pub fn link_count(file: &File, metadata: &Metadata) -> io::Result<u64> {
    #[cfg(unix)]
    {
        let _ = file;
        Ok(metadata.nlink())
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        let _ = metadata;
        Ok(crate::windows::file_index(file.as_raw_handle())?.2)
    }
}

/// [`sync_dir`] for a directory already open (a cap-std `Dir`, for one),
/// without resolving its path again (Windows). Directory handles are
/// usually read-only, and `FlushFileBuffers` needs write access, so the
/// directory is reopened for writing through the handle.
#[cfg(windows)]
pub fn sync_dir_handle(directory: std::os::windows::io::BorrowedHandle<'_>) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    crate::windows::flush_directory(directory.as_raw_handle())
}

/// A path's own identity and hard link count, not following a final
/// symbolic link (`lstat`; on Windows the reparse point itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LinkInfo {
    pub id: FileId,
    pub links: u64,
}

impl LinkInfo {
    pub fn of_path(path: impl AsRef<Path>) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let metadata = std::fs::symlink_metadata(path)?;
            Ok(Self { id: FileId::from_metadata(&metadata), links: metadata.nlink() })
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use std::os::windows::io::AsRawHandle;
            // No data access; directories open too; a reparse point itself.
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            let file = crate::windows::open_options()
                .access_mode(0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)?;
            let (device, inode, links) = crate::windows::file_index(file.as_raw_handle())?;
            Ok(Self { id: FileId { device, inode }, links })
        }
    }

    /// The link info of `path` whose `symlink_metadata` the caller already
    /// read: free on Unix, one handle open on Windows.
    pub fn with_metadata(path: impl AsRef<Path>, metadata: &Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let _ = path;
            Ok(Self { id: FileId::from_metadata(metadata), links: metadata.nlink() })
        }
        #[cfg(windows)]
        {
            let _ = metadata;
            Self::of_path(path)
        }
    }
}

/// Makes `link`, a link to the directory `target`. Unix: a symbolic link
/// spelled as given, so a relative target stays relative. Windows: a
/// junction, as Node and Bun make for directory links there; it needs no
/// privilege or Developer Mode, but holds only an absolute path, so a
/// relative `target` is resolved against `link`'s folder first.
pub fn link_dir(target: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        let folder = link.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a link needs a parent folder"))?;
        // `absolute` also resolves `..` the way Windows itself would.
        let target = std::path::absolute(folder.join(target))?;
        crate::windows::create_junction(link, &target)
    }
}

/// `FILE_FLAG_BACKUP_SEMANTICS` (directories open too) and
/// `FILE_FLAG_OPEN_REPARSE_POINT` (a link opens as itself).
#[cfg(windows)]
const NO_FOLLOW_FLAGS: u32 = 0x0200_0000 | 0x0020_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
#[cfg(windows)]
const FILE_READ_ATTRIBUTES: u32 = 0x80;

/// What a path is and who may use it, all read through one handle that
/// doesn't follow a link (Windows). A junction or link swapped in between
/// separate path-based checks would redirect each of them.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoFollowSecurity {
    /// A reparse point: a symbolic link, junction or other redirection.
    pub link: bool,
    pub directory: bool,
    /// As [`is_owned_by_current_user`].
    pub owned: bool,
    /// As [`is_private`].
    pub private: bool,
}

/// Opens `path` once without following a final link and reads its type,
/// owner and DACL from that handle.
#[cfg(windows)]
pub fn security_no_follow(path: impl AsRef<Path>) -> io::Result<NoFollowSecurity> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    const READ_CONTROL: u32 = 0x0002_0000;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    let file = crate::windows::open_options()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(NO_FOLLOW_FLAGS)
        .open(path)?;
    let attributes = file.metadata()?.file_attributes();
    let (owner, grants) = crate::windows::handle_file_security(file.as_raw_handle())?;
    Ok(NoFollowSecurity {
        link: attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0,
        directory: attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
        owned: owner == crate::windows::current_user_sid()? || owner == crate::windows::current_owner_sid()?,
        private: grants.owner_only()?,
    })
}

/// Opens `relative`, plain names only, for reading beneath the trusted
/// directory `root` without following a link or reparse point anywhere on
/// the way (Windows). For paths that repository content chooses: a link to
/// a UNC share or a named pipe is refused before anything connects to it.
/// Each directory on the way stays open without delete sharing until the
/// file is open, so none can be renamed or replaced meanwhile; Windows has
/// no `openat`. The caller checks the result's type.
#[cfg(windows)]
pub fn open_beneath_without_links(root: &Path, relative: &Path) -> io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Component;
    const GENERIC_READ: u32 = 0x8000_0000;
    // FILE_SHARE_READ | FILE_SHARE_WRITE, not FILE_SHARE_DELETE.
    const SHARE_NO_DELETE: u32 = 0x1 | 0x2;
    let open = |path: &Path, access: u32, link_allowed: bool| -> io::Result<File> {
        let file = crate::windows::open_options()
            .access_mode(access)
            .share_mode(SHARE_NO_DELETE)
            .custom_flags(NO_FOLLOW_FLAGS)
            .open(path)?;
        if !link_allowed && file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is a link", path.display())));
        }
        Ok(file)
    };
    let mut path = root.to_path_buf();
    // The root is trusted (the caller resolved it); it is only held.
    let mut held = vec![open(&path, FILE_READ_ATTRIBUTES, true)?];
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "only plain names may follow the root"));
        };
        if reserved_device_name(name) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} names a device", name.display())));
        }
        path.push(name);
        if components.peek().is_none() {
            return open(&path, GENERIC_READ, false);
        }
        let directory = open(&path, FILE_READ_ATTRIBUTES, false)?;
        if !directory.metadata()?.is_dir() {
            return Err(io::Error::new(io::ErrorKind::NotADirectory, format!("{} is not a directory", path.display())));
        }
        held.push(directory);
    }
    Err(io::Error::new(io::ErrorKind::InvalidInput, "no file named beneath the root"))
}

/// Whether Win32 opens `name` as a device (`CON`, `NUL`, `COM1` and so on)
/// in any directory. Before Windows 11 that includes a name with an
/// extension (`con.svg`) or trailing spaces (`aux .png`): Win32 compares only
/// what precedes the first `.` or `:`.
#[cfg(windows)]
fn reserved_device_name(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else { return false };
    let stem = name.split(['.', ':']).next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    let mut chars = upper.chars();
    let port: String = chars.by_ref().take(3).collect();
    let (Some(digit), None) = (chars.next(), chars.next()) else { return false };
    matches!(port.as_str(), "COM" | "LPT") && matches!(digit, '1'..='9' | '¹' | '²' | '³')
}

/// A file holding an advisory lock (`flock` on Unix, `LockFileEx` on
/// Windows), unlocked explicitly when dropped. Closing alone isn't enough on
/// Unix: a child forked meanwhile shares the open file description until it
/// execs, and the lock stays held as long as any copy is open.
#[derive(Debug)]
pub struct LockedFile(File);

impl LockedFile {
    /// Waits for an exclusive lock on `file`. Blocks; keep it off async workers.
    pub fn lock(file: File) -> io::Result<Self> {
        file.lock()?;
        Ok(Self(file))
    }

    /// Takes an exclusive (or `shared`) lock on `file` without waiting;
    /// `None` when another holder has a conflicting one.
    pub fn try_lock(file: File, shared: bool) -> io::Result<Option<Self>> {
        let locked = if shared { file.try_lock_shared() } else { file.try_lock() };
        match locked {
            Ok(()) => Ok(Some(Self(file))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
        }
    }

    /// The locked file.
    pub fn file(&self) -> &File {
        &self.0
    }
}

impl Drop for LockedFile {
    fn drop(&mut self) {
        // Best effort: closing the last copy of the file releases it anyway.
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// Makes `path` readable by everyone, the negative control for
    /// [`is_private`].
    fn share_with_everyone(path: &Path) {
        #[cfg(unix)]
        {
            let mode = if path.is_dir() { 0o755 } else { 0o644 };
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(windows)]
        {
            let user = crate::windows::current_user_sid().unwrap();
            let shared = crate::windows::SecurityDescriptor::from_sddl(&format!("D:P(A;;FA;;;{user})(A;;FR;;;WD)")).unwrap();
            crate::windows::set_dacl(path, &shared).unwrap();
        }
    }

    #[test]
    fn private_files_start_private_and_keep_their_contents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");
        let mut file = PrivateOpenOptions::new().write(true).create_new(true).open(&path).unwrap();
        file.write_all(b"token").unwrap();
        drop(file);
        assert!(is_private(&path).unwrap());
        assert!(is_owned_by_current_user(&path).unwrap());
        let mut read = String::new();
        PrivateOpenOptions::new().read(true).open(&path).unwrap().read_to_string(&mut read).unwrap();
        assert_eq!(read, "token");
        let error = PrivateOpenOptions::new().write(true).create_new(true).open(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn opening_an_existing_file_keeps_its_permissions_like_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared");
        std::fs::write(&path, b"old").unwrap();
        share_with_everyone(&path);
        let mut file = PrivateOpenOptions::new().write(true).create(true).truncate(true).open(&path).unwrap();
        file.write_all(b"new").unwrap();
        drop(file);
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert!(!is_private(&path).unwrap(), "only creation applies the private permissions");
    }

    #[test]
    fn appending_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        // With and without `write`, as callers pass both.
        PrivateOpenOptions::new().append(true).create(true).open(&path).unwrap().write_all(b"one\n").unwrap();
        PrivateOpenOptions::new().write(true).append(true).create(true).open(&path).unwrap().write_all(b"two\n").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"one\ntwo\n");
        assert!(is_private(&path).unwrap());
    }

    #[test]
    fn set_private_restricts_a_shared_file_and_directory() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("file");
        std::fs::write(&file, b"x").unwrap();
        share_with_everyone(&folder);
        share_with_everyone(&file);
        assert!(!is_private(&folder).unwrap());
        assert!(!is_private(&file).unwrap());
        set_private(&folder).unwrap();
        set_private(&file).unwrap();
        assert!(is_private(&folder).unwrap());
        assert!(is_private(&file).unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), b"x");
    }

    #[test]
    fn private_directories_are_private_at_every_created_level() {
        let dir = tempfile::tempdir().unwrap();
        let leaf = dir.path().join("a").join("b").join("c");
        create_private_dir_all(&leaf).unwrap();
        create_private_dir_all(&leaf).unwrap();
        for level in [dir.path().join("a"), dir.path().join("a/b"), leaf.clone()] {
            assert!(level.is_dir());
            assert!(is_private(&level).unwrap(), "{} is private", level.display());
        }
        let error = create_private_dir(&leaf).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        create_private_dir(leaf.join("d")).unwrap();
        assert!(is_private(leaf.join("d")).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn files_created_inside_a_private_directory_inherit_privacy() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("private");
        create_private_dir(&folder).unwrap();
        let file = folder.join("plain");
        std::fs::write(&file, b"x").unwrap();
        assert!(is_private(&file).unwrap());
    }

    /// A folder only its owner may open can still hand Everyone access to
    /// what is created in it (an inherit-only grant), or take grants from its
    /// parent (an unprotected DACL): neither is a private folder.
    #[cfg(windows)]
    #[test]
    fn private_dirs_also_pass_only_private_grants_on() {
        let dir = tempfile::tempdir().unwrap();
        // What the unprotected case inherits: the user's grant only.
        set_private(dir.path()).unwrap();
        let user = crate::windows::current_user_sid().unwrap();
        for (index, (sddl, private_dir)) in [
            (format!("D:P(A;OICI;FA;;;{user})"), true),
            (format!("D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"), true),
            (format!("D:P(A;;FA;;;{user})(A;OICIIO;FA;;;WD)"), false),
            (format!("D:P(A;OICI;FA;;;{user})(A;CIIO;FR;;;WD)"), false),
            (format!("D:(A;OICI;FA;;;{user})"), false),
        ].into_iter().enumerate() {
            let folder = dir.path().join(index.to_string());
            std::fs::create_dir(&folder).unwrap();
            let descriptor = crate::windows::SecurityDescriptor::from_sddl(&sddl).unwrap();
            crate::windows::set_dacl_for_test(&folder, &descriptor, sddl.starts_with("D:P")).unwrap();
            assert!(is_private(&folder).unwrap(), "{sddl}: only the user may open it");
            assert_eq!(is_private_dir(&folder).unwrap(), private_dir, "{sddl}");
            set_private(&folder).unwrap();
            assert!(is_private_dir(&folder).unwrap(), "{sddl}: set_private repairs it");
            let file = folder.join("plain");
            std::fs::write(&file, b"x").unwrap();
            assert!(is_private(&file).unwrap(), "{sddl}: a new file inherits privacy");
        }
    }

    #[test]
    fn executables_are_found_and_plain_files_are_not() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        let (tool, plain) = {
            let tool = dir.path().join("tool");
            std::fs::write(&tool, b"#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
            let plain = dir.path().join("plain");
            std::fs::write(&plain, b"").unwrap();
            std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
            (tool, plain)
        };
        #[cfg(windows)]
        let (tool, plain) = {
            let tool = dir.path().join("tool.exe");
            std::fs::write(&tool, b"MZ").unwrap();
            let plain = dir.path().join("plain.txt");
            std::fs::write(&plain, b"").unwrap();
            (tool, plain)
        };
        // Windows may spell the extension as PATHEXT does; it names the same file.
        let found = executable_in(dir.path(), "tool").unwrap();
        assert_eq!(FileId::of_path(&found).unwrap(), FileId::of_path(&tool).unwrap());
        assert!(is_executable(&tool, &tool.metadata().unwrap()));
        assert!(!is_executable(&plain, &plain.metadata().unwrap()));
        assert_eq!(executable_in(dir.path(), "plain"), None);
        assert_eq!(executable_in(dir.path(), "missing"), None);
        assert!(!is_executable(dir.path(), &dir.path().metadata().unwrap()), "a directory never runs");
    }

    #[test]
    fn file_identity_survives_renames_and_differs_between_files() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        std::fs::write(&first, b"1").unwrap();
        std::fs::write(&second, b"2").unwrap();
        let id = FileId::of_path(&first).unwrap();
        assert_eq!(FileId::of(&File::open(&first).unwrap()).unwrap(), id);
        assert_ne!(FileId::of_path(&second).unwrap(), id);
        let renamed = dir.path().join("renamed");
        std::fs::rename(&first, &renamed).unwrap();
        assert_eq!(FileId::of_path(&renamed).unwrap(), id);
        assert_eq!(FileId::of_path(dir.path()).unwrap(), FileId::of_path(dir.path()).unwrap());
        assert_eq!(FileId::of_path(dir.path().join("missing")).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn link_info_counts_hard_links_of_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        let single = LinkInfo::of_path(&file).unwrap();
        assert_eq!(single.links, 1);
        assert_eq!(single.id, FileId::of_path(&file).unwrap());
        let link = dir.path().join("link");
        std::fs::hard_link(&file, &link).unwrap();
        let linked = LinkInfo::of_path(&link).unwrap();
        assert_eq!(linked.links, 2);
        assert_eq!(linked.id, single.id);
        let open = File::open(&link).unwrap();
        assert_eq!(link_count(&open, &open.metadata().unwrap()).unwrap(), 2);
        drop(open);
        std::fs::remove_file(&link).unwrap();
        assert_eq!(LinkInfo::of_path(&file).unwrap().links, 1);
        let open = File::open(&file).unwrap();
        assert_eq!(link_count(&open, &open.metadata().unwrap()).unwrap(), 1);
    }

    #[test]
    fn stamps_change_with_content_and_times_but_not_on_rereading() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"one").unwrap();
        let first = Stamp::of_path(&file, true).unwrap();
        assert_eq!(first, Stamp::of_path(&file, false).unwrap());
        assert_eq!(first, Stamp::of(&File::open(&file).unwrap()).unwrap());
        assert_eq!(first.size, 3);
        assert_eq!(first.id, FileId::of_path(&file).unwrap());
        let modified = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 123_456_700);
        std::fs::File::options().write(true).open(&file).unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
        let touched = Stamp::of_path(&file, true).unwrap();
        assert_eq!(touched.modified, (1_700_000_000, 123_456_700));
        assert_ne!(touched, first);
        std::fs::write(&file, b"three").unwrap();
        assert_eq!(Stamp::of_path(&file, true).unwrap().size, 5);
    }

    #[test]
    fn a_dropped_lock_is_released_even_while_a_copy_of_the_file_stays_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let open = || PrivateOpenOptions::new().read(true).write(true).create(true).open(&path).unwrap();
        let held = LockedFile::try_lock(open(), false).unwrap().unwrap();
        assert!(LockedFile::try_lock(open(), false).unwrap().is_none());
        assert!(LockedFile::try_lock(open(), true).unwrap().is_none());
        // What a child forked while the lock was held keeps until it execs.
        let inherited = held.file().try_clone().unwrap();
        drop(held);
        let shared = LockedFile::try_lock(open(), true).unwrap().unwrap();
        let also_shared = LockedFile::try_lock(open(), true).unwrap().unwrap();
        assert!(LockedFile::try_lock(open(), false).unwrap().is_none());
        drop((shared, also_shared));
        let exclusive = LockedFile::lock(open()).unwrap();
        drop((exclusive, inherited));
    }

    /// The path helpers read what std and Tokio read, with the same errors.
    #[tokio::test]
    async fn the_path_helpers_read_as_std_does() {
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("text");
        std::fs::write(&text, "héllo\r\n").unwrap();
        let binary = dir.path().join("binary");
        std::fs::write(&binary, [0xff, 0xfe, 0]).unwrap();
        let missing = dir.path().join("missing");
        assert_eq!(read(&text).unwrap(), b"h\xc3\xa9llo\r\n");
        assert_eq!(read(&binary).unwrap(), [0xff, 0xfe, 0]);
        assert_eq!(read_to_string(&text).unwrap(), "héllo\r\n");
        assert_eq!(read_to_string(&binary).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(read(&missing).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(open(&missing).unwrap_err().kind(), io::ErrorKind::NotFound);
        let mut opened = String::new();
        open(&text).unwrap().read_to_string(&mut opened).unwrap();
        assert_eq!(opened, "héllo\r\n");
        assert_eq!(read_async(&binary).await.unwrap(), [0xff, 0xfe, 0]);
        assert_eq!(read_to_string_async(&text).await.unwrap(), "héllo\r\n");
        assert_eq!(read_to_string_async(&binary).await.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(read_async(&missing).await.unwrap_err().kind(), io::ErrorKind::NotFound);
        let mut opened = Vec::new();
        open_async(&binary).await.unwrap().read_to_end(&mut opened).await.unwrap();
        assert_eq!(opened, [0xff, 0xfe, 0]);
        assert!(open_options().write(true).open(&text).is_ok());
    }

    /// A path that names a pipe (a link to `\\.\pipe\x` in a repository,
    /// say) lets that pipe's server identify Noli, never impersonate it.
    /// Plain std options are the negative control.
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_path_opens_only_let_a_pipe_server_identify_the_client() {
        use std::os::windows::io::AsRawHandle;
        use tokio::io::AsyncReadExt;
        use windows_sys::Win32::Security::{SecurityIdentification, SecurityImpersonation};
        let descriptor = crate::windows::SecurityDescriptor::kernel_owner_only().unwrap();
        for (options, expected) in [
            (crate::windows::open_options(), SecurityIdentification),
            (super::open_options(), SecurityIdentification),
            (std::fs::OpenOptions::new(), SecurityImpersonation),
        ] {
            let mut key = [0u8; 16];
            crate::windows::random(&mut key).unwrap();
            let name = format!(r"\\.\pipe\noli-test-{}", key.iter().map(|byte| format!("{byte:02x}")).collect::<String>());
            let mut server = crate::windows::create_pipe_instance(std::ffi::OsStr::new(&name), &descriptor, true).unwrap();
            let mut options = options;
            let mut client = options.read(true).write(true).open(&name).unwrap();
            client.write_all(b"x").unwrap();
            server.connect().await.unwrap();
            let mut byte = [0u8; 1];
            server.read_exact(&mut byte).await.unwrap();
            assert_eq!(crate::windows::client_impersonation_level(server.as_raw_handle()).unwrap(), expected);
        }
    }

    /// Creates a directory junction (no privilege needed) at `link` to `target`.
    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        link_dir(target, link).unwrap();
    }

    /// A relative directory link reaches its sibling, reads back as a link
    /// (on Windows a junction holding the resolved absolute path) and is
    /// removed without touching what it points at.
    #[test]
    fn directory_links_resolve_relative_targets_and_remove_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::path::absolute(dir.path()).unwrap();
        std::fs::create_dir_all(root.join("store").join("package")).unwrap();
        std::fs::write(root.join("store").join("package").join("index.js"), "x").unwrap();
        std::fs::create_dir(root.join("modules")).unwrap();
        let link = root.join("modules").join("package");
        link_dir(Path::new("../store/package"), &link).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(link.join("index.js")).unwrap(), b"x");
        let target = std::fs::read_link(&link).unwrap();
        if cfg!(windows) {
            assert_eq!(target, root.join("store").join("package"));
        } else {
            assert_eq!(target, Path::new("../store/package"));
        }
        assert_eq!(
            std::fs::canonicalize(&link).unwrap(),
            std::fs::canonicalize(root.join("store").join("package")).unwrap()
        );
        assert!(link_dir(Path::new("elsewhere"), &link).is_err(), "an existing link is never replaced");
        #[cfg(windows)]
        assert!(link_dir(Path::new(r"\\server\share\x"), &root.join("modules").join("unc")).is_err());
        #[cfg(windows)]
        std::fs::remove_dir(&link).unwrap();
        #[cfg(unix)]
        std::fs::remove_file(&link).unwrap();
        assert!(root.join("store").join("package").join("index.js").exists());
    }

    /// The type, owner and DACL all come from the one object the handle
    /// opened, the link itself, never what it points at.
    #[cfg(windows)]
    #[test]
    fn security_no_follow_describes_a_junction_not_its_target() {
        let dir = tempfile::tempdir().unwrap();
        // A shared temporary folder: what's created in it inherits a grant
        // to Everyone.
        let user = crate::windows::current_user_sid().unwrap();
        let shared = crate::windows::SecurityDescriptor::from_sddl(&format!("D:P(A;OICI;FA;;;{user})(A;OICI;FR;;;WD)")).unwrap();
        crate::windows::set_dacl(dir.path(), &shared).unwrap();
        let private = dir.path().join("private");
        create_private_dir(&private).unwrap();
        let link = dir.path().join("link");
        junction(&link, &private);
        let seen = security_no_follow(&link).unwrap();
        assert!(seen.link && seen.directory, "{seen:?}");
        assert!(!seen.private, "the junction itself inherits the shared folder's DACL: {seen:?}");
        assert_eq!(
            security_no_follow(&private).unwrap(),
            NoFollowSecurity { link: false, directory: true, owned: true, private: true }
        );
        share_with_everyone(&private);
        assert!(!security_no_follow(&private).unwrap().private);
    }

    /// Repository paths are opened name by name and refuse any link on the
    /// way, including one to a pipe, and anything but plain names.
    #[cfg(windows)]
    #[test]
    fn opening_beneath_a_root_refuses_links_and_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir_all(root.join("public")).unwrap();
        std::fs::write(root.join("public").join("icon.svg"), b"inside").unwrap();
        std::fs::write(dir.path().join("outside.svg"), b"outside").unwrap();
        let mut read = String::new();
        open_beneath_without_links(&root, Path::new("public/icon.svg")).unwrap().read_to_string(&mut read).unwrap();
        assert_eq!(read, "inside");
        junction(&root.join("assets"), dir.path());
        assert_eq!(open_beneath_without_links(&root, Path::new("assets/outside.svg")).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(open_beneath_without_links(&root, Path::new("../outside.svg")).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(open_beneath_without_links(&root, Path::new("public/icon.svg/x")).unwrap_err().kind(), io::ErrorKind::NotADirectory);
        // File symbolic links need a privilege or developer mode.
        match std::os::windows::fs::symlink_file(r"\\.\pipe\noli-test-absent", root.join("favicon.svg")) {
            Ok(()) => assert_eq!(open_beneath_without_links(&root, Path::new("favicon.svg")).unwrap_err().kind(), io::ErrorKind::InvalidInput),
            Err(error) => eprintln!("no symbolic link privilege ({error}); checked junctions only"),
        }
    }

    /// A repository path can't make Noli open a console or a serial port:
    /// Win32 device names are refused anywhere on the way, with or without
    /// an extension, before anything is opened.
    #[cfg(windows)]
    #[test]
    fn opening_beneath_a_root_refuses_device_names() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("public")).unwrap();
        for name in ["CON", "con.svg", "nul", "Aux .png", "PRN.x.y", "COM1", "lpt9.ico", "com¹", "CONIN$", "conout$.svg", "nul:stream", "public/NUL"] {
            let error = open_beneath_without_links(dir.path(), Path::new(name)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{name}: {error}");
            assert!(error.to_string().contains("names a device"), "{name}: {error}");
        }
        for name in ["console.svg", "com0.svg", "com10", "lpt.png", "icon.svg", "nullable.png", "auxiliary"] {
            assert!(!reserved_device_name(std::ffi::OsStr::new(name)), "{name}");
        }
    }

    /// A rename or a removal inside a directory can be made durable on every
    /// platform, including Windows, which has no directory `fsync`.
    #[test]
    fn directory_entries_can_be_made_durable_after_renames_and_removals() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join(".staged");
        let mut file = File::create(&staged).unwrap();
        file.write_all(b"content").unwrap();
        file.sync_all().unwrap();
        drop(file);
        std::fs::rename(&staged, dir.path().join("final")).unwrap();
        sync_dir(dir.path()).unwrap();
        std::fs::remove_file(dir.path().join("final")).unwrap();
        sync_dir(dir.path()).unwrap();
        assert_eq!(sync_dir(dir.path().join("missing")).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    /// A read-only directory handle, as cap-std opens one, can still have
    /// its entries flushed: the reopened handle is writable.
    #[cfg(windows)]
    #[test]
    fn a_read_only_directory_handle_can_be_synced() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsHandle;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let dir = tempfile::tempdir().unwrap();
        let handle = std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(dir.path()).unwrap();
        assert!(handle.sync_all().is_err(), "the negative control: a read-only directory handle can't be flushed");
        std::fs::write(dir.path().join("entry"), b"x").unwrap();
        sync_dir_handle(handle.as_handle()).unwrap();
    }
}
