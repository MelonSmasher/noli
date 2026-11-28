//! Safe wrappers around the Win32 calls the public modules need. This is the
//! only module allowed to use `unsafe`; each block states why it is sound.
//! Handles are owned by [`OwnedHandle`], and buffers returned by the system
//! allocator are released by [`LocalBox`].
#![allow(unsafe_code)]

use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::sync::LazyLock;

use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL,
    INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
    SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce,
    GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetTokenInformation, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TokenOwner, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CREATE_ALWAYS, CREATE_NEW, CreateDirectoryW, CreateFileW,
    FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_WRITE_DATA, GetFileInformationByHandle, OPEN_ALWAYS, OPEN_EXISTING,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, TRUNCATE_EXISTING,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, ResumeThread, THREAD_SUSPEND_RESUME, TerminateProcess,
    WaitForSingleObject,
};

/// `ACCESS_ALLOWED_ACE_TYPE`; the other allowed types carry object GUIDs or
/// conditions and are treated as grants to someone else.
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_ALLOWED_OBJECT_ACE_TYPE: u8 = 5;
const ACCESS_ALLOWED_CALLBACK_ACE_TYPE: u8 = 9;
const ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE: u8 = 11;
/// The ACE only flows to children; it grants nothing on this object.
const INHERIT_ONLY_ACE: u8 = 0x08;
const OBJECT_INHERIT_ACE: u8 = 0x01;
const CONTAINER_INHERIT_ACE: u8 = 0x02;
const SE_DACL_PROTECTED: u16 = 0x1000;
/// LocalSystem and BUILTIN\Administrators can take any file on the machine,
/// like root on Unix, so their grants don't make a file shared.
const SYSTEM_SID: &str = "S-1-5-18";
const ADMINISTRATORS_SID: &str = "S-1-5-32-544";

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 { Err(last_error()) } else { Ok(()) }
}

/// A NUL-terminated UTF-16 copy of `value`.
pub(crate) fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL character"));
    }
    wide.push(0);
    Ok(wide)
}

/// `path` for a Win32 file call, as std passes it: unchanged while it is
/// short, and otherwise absolute in `\\?\` form. Without long path support
/// opted in, Win32 refuses plain paths of `MAX_PATH` (260) or more, 248 for a
/// new directory; managed OMP's SDK profile under a release named for its
/// digest is that long.
pub(crate) fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
    use std::path::{Component, Prefix};
    // Below 248 every call takes it; std uses the same bound.
    if path.as_os_str().encode_wide().count() < 248 {
        return wide(path.as_os_str());
    }
    let unc = match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) => false,
            Prefix::UNC(..) => true,
            // Already verbatim or a device path: nothing to do.
            _ => return wide(path.as_os_str()),
        },
        // Relative or drive-relative: resolved against the current folder,
        // which only Win32 itself knows how to do.
        _ => return wide(path.as_os_str()),
    };
    // `\\?\` turns off Win32's normalization, so normalize first.
    let absolute = std::path::absolute(path)?;
    let mut verbatim: Vec<u16> = OsStr::new(if unc { r"\\?\UNC\" } else { r"\\?\" }).encode_wide().collect();
    verbatim.extend(absolute.as_os_str().encode_wide().skip(if unc { 2 } else { 0 }));
    wide(&OsString::from_wide(&verbatim))
}

/// A buffer the system allocated with `LocalAlloc`, freed on drop.
struct LocalBox(*mut c_void);

impl Drop for LocalBox {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer came from a Win32 call documented to allocate
            // with LocalAlloc, and is freed exactly once here.
            unsafe { LocalFree(self.0 as HLOCAL) };
        }
    }
}

/// Owns a handle returned by a Win32 call that reports failure as null.
fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(last_error());
    }
    // SAFETY: the handle is valid (checked above), freshly opened by the
    // caller, and not owned by anything else.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) })
}

/// The string form (`S-1-5-…`) of a SID inside a live buffer.
///
/// # Safety
/// `sid` must point to a valid SID that outlives this call.
unsafe fn sid_string(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: `sid` is valid per this function's contract; `text` receives a
    // LocalAlloc'd string that LocalBox frees.
    check(unsafe { ConvertSidToStringSidW(sid, &mut text) })?;
    let text = LocalBox(text.cast());
    let pointer = text.0.cast::<u16>();
    let mut len = 0;
    // SAFETY: the system returned a NUL-terminated string.
    while unsafe { *pointer.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` UTF-16 units precede the terminator.
    let units = unsafe { std::slice::from_raw_parts(pointer, len) };
    Ok(String::from_utf16_lossy(units))
}

/// Reads a variable-length token information class whose first field is a
/// `SID_AND_ATTRIBUTES` (`TokenUser`) or a `PSID` (`TokenOwner`).
fn token_sid(token: &OwnedHandle, owner: bool) -> io::Result<String> {
    let class = if owner { TokenOwner } else { TokenUser };
    let mut len = 0u32;
    // SAFETY: a null buffer of length 0 only queries the required size.
    let ok = unsafe { GetTokenInformation(token.as_raw_handle() as HANDLE, class, std::ptr::null_mut(), 0, &mut len) };
    if ok == 0 && io::Error::last_os_error().raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
        return Err(last_error());
    }
    // usize-aligned storage, so the SID pointer at the start is aligned.
    let mut buffer = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
    // SAFETY: `buffer` holds at least `len` writable bytes.
    check(unsafe {
        GetTokenInformation(token.as_raw_handle() as HANDLE, class, buffer.as_mut_ptr().cast(), len, &mut len)
    })?;
    // Both TOKEN_USER and TOKEN_OWNER begin with the SID pointer, which points
    // into `buffer`, alive until the end of this function.
    let sid = buffer[0] as PSID;
    // SAFETY: the system filled `buffer` with a valid structure whose SID
    // pointer refers into the same buffer.
    unsafe { sid_string(sid) }
}

fn process_token(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `process` is a live process handle; `token` receives a new one.
    check(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })?;
    owned(token)
}

/// The current process's token SID of one class, as an error code on failure
/// so it can be cached.
fn own_token_sid(owner: bool) -> Result<String, i32> {
    // SAFETY: the pseudo-handle of the current process needs no closing.
    let token = process_token(unsafe { GetCurrentProcess() }).map_err(code)?;
    token_sid(&token, owner).map_err(code)
}

static USER_SID: LazyLock<Result<String, i32>> = LazyLock::new(|| own_token_sid(false));
static OWNER_SID: LazyLock<Result<String, i32>> = LazyLock::new(|| own_token_sid(true));

/// The SID of the user this process runs as, as an SDDL string. Cached:
/// a process's user never changes.
pub(crate) fn current_user_sid() -> io::Result<&'static str> {
    USER_SID.as_deref().map_err(|&error| io::Error::from_raw_os_error(error))
}

/// The default owner of objects this process creates: the user, or
/// BUILTIN\Administrators for an elevated administrator.
pub(crate) fn current_owner_sid() -> io::Result<&'static str> {
    OWNER_SID.as_deref().map_err(|&error| io::Error::from_raw_os_error(error))
}

fn code(error: io::Error) -> i32 {
    error.raw_os_error().unwrap_or(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE as i32)
}

/// The user SID of process `pid`.
pub(crate) fn process_user_sid(pid: u32) -> io::Result<String> {
    // SAFETY: OpenProcess has no memory preconditions; the result is checked.
    let process = owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })?;
    let token = process_token(process.as_raw_handle() as HANDLE)?;
    token_sid(&token, false)
}

/// A self-relative security descriptor parsed from SDDL.
pub(crate) struct SecurityDescriptor(LocalBox);

// SAFETY: the descriptor is an immutable, self-relative heap buffer.
unsafe impl Send for SecurityDescriptor {}
// SAFETY: as above; it is only ever read after construction.
unsafe impl Sync for SecurityDescriptor {}

impl std::fmt::Debug for SecurityDescriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecurityDescriptor")
    }
}

impl SecurityDescriptor {
    pub(crate) fn from_sddl(sddl: &str) -> io::Result<Self> {
        let text = wide(OsStr::new(sddl))?;
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `text` is NUL-terminated; `descriptor` receives a LocalAlloc'd
        // buffer owned by the returned value.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        })?;
        Ok(Self(LocalBox(descriptor)))
    }

    /// A protected DACL granting full access to the current user only.
    /// `inherit` lets files and folders created inside inherit the grant.
    pub(crate) fn owner_only(inherit: bool) -> io::Result<Self> {
        let flags = if inherit { "OICI" } else { "" };
        Self::from_sddl(&format!("D:P(A;{flags};FA;;;{})", current_user_sid()?))
    }

    /// A protected DACL granting the current user full access to a kernel
    /// object (a named pipe), owned by the user's SID explicitly rather than
    /// the token's default owner, so clients can require that owner.
    pub(crate) fn kernel_owner_only() -> io::Result<Self> {
        let user = current_user_sid()?;
        Self::from_sddl(&format!("O:{user}D:P(A;;GA;;;{user})"))
    }

    pub(crate) fn as_ptr(&self) -> PSECURITY_DESCRIPTOR {
        self.0.0
    }

    /// Security attributes referring to this descriptor; valid while `self` is.
    pub(crate) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.as_ptr(),
            bInheritHandle: 0,
        }
    }

    fn dacl(&self) -> io::Result<*mut ACL> {
        let mut present = 0;
        let mut defaulted = 0;
        let mut dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY: the descriptor is valid; the DACL pointer points into it.
        check(unsafe { GetSecurityDescriptorDacl(self.as_ptr(), &mut present, &mut dacl, &mut defaulted) })?;
        Ok(if present == 0 { std::ptr::null_mut() } else { dacl })
    }
}

/// `open(2)`-style flags for [`create_file`].
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct OpenFlags {
    pub read: bool,
    pub write: bool,
    pub append: bool,
    pub truncate: bool,
    pub create: bool,
    pub create_new: bool,
}

/// Opens or creates a file the way `std::fs::OpenOptions` does, except that a
/// file this call creates gets `descriptor` atomically: there is no moment
/// when it exists with an inherited, wider DACL.
pub(crate) fn create_file(path: &Path, flags: OpenFlags, descriptor: &SecurityDescriptor) -> io::Result<std::fs::File> {
    // As std: append replaces write, so writes can only go to the end.
    let mut access = 0;
    if flags.read {
        access |= GENERIC_READ;
    }
    if flags.append {
        access |= FILE_GENERIC_WRITE & !FILE_WRITE_DATA;
    } else if flags.write {
        access |= GENERIC_WRITE;
    }
    if access == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "open needs read, write or append access"));
    }
    if flags.truncate && flags.append {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "truncate and append are exclusive"));
    }
    let disposition = match (flags.create, flags.truncate, flags.create_new) {
        (_, _, true) => CREATE_NEW,
        (true, false, false) => OPEN_ALWAYS,
        (false, true, false) => TRUNCATE_EXISTING,
        (true, true, false) => CREATE_ALWAYS,
        (false, false, false) => OPEN_EXISTING,
    };
    let path = wide_path(path)?;
    let attributes = descriptor.attributes();
    // A pipe path opened here may only identify this process, never
    // impersonate it.
    let flags = FILE_ATTRIBUTE_NORMAL | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
    // SAFETY: `path` is NUL-terminated and `attributes` refers to a descriptor
    // that outlives the call; the returned handle is checked and owned.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &attributes,
            disposition,
            flags,
            std::ptr::null_mut(),
        )
    };
    Ok(std::fs::File::from(owned(handle)?))
}

/// Creates one directory with `descriptor`.
pub(crate) fn create_directory(path: &Path, descriptor: &SecurityDescriptor) -> io::Result<()> {
    let path = wide_path(path)?;
    let attributes = descriptor.attributes();
    // SAFETY: `path` is NUL-terminated; `attributes` outlives the call.
    check(unsafe { CreateDirectoryW(path.as_ptr(), &attributes) })
}

/// Replaces the DACL of an existing file or directory with `descriptor`'s,
/// protected from inheritance.
pub(crate) fn set_dacl(path: &Path, descriptor: &SecurityDescriptor) -> io::Result<()> {
    replace_dacl(path, descriptor, true)
}

/// [`set_dacl`], optionally leaving the DACL open to its parent's
/// inheritable grants, as folders Noli didn't create may be.
#[cfg(test)]
pub(crate) fn set_dacl_for_test(path: &Path, descriptor: &SecurityDescriptor, protected: bool) -> io::Result<()> {
    replace_dacl(path, descriptor, protected)
}

fn replace_dacl(path: &Path, descriptor: &SecurityDescriptor, protected: bool) -> io::Result<()> {
    use windows_sys::Win32::Security::UNPROTECTED_DACL_SECURITY_INFORMATION;
    let path = wide_path(path)?;
    let dacl = descriptor.dacl()?;
    let protection = if protected { PROTECTED_DACL_SECURITY_INFORMATION } else { UNPROTECTED_DACL_SECURITY_INFORMATION };
    // SAFETY: `path` is NUL-terminated and `dacl` points into a descriptor
    // that outlives the call.
    let status = unsafe {
        SetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | protection,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        )
    };
    win32(status)
}

fn win32(status: u32) -> io::Result<()> {
    if status == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(status as i32)) }
}

/// Who an object's DACL lets in, apart from denials.
#[derive(Debug)]
pub(crate) struct Grants {
    /// No DACL at all: everyone has full access.
    pub null_dacl: bool,
    /// SIDs with an allow ACE that applies to the object itself.
    pub allowed: Vec<String>,
    /// SIDs with an allow ACE that files or folders created inside inherit,
    /// including inherit-only ACEs that don't apply to the object itself.
    pub inheritable: Vec<String>,
    /// An allow ACE this check can't attribute to a SID (object or
    /// conditional ACEs): treated as a grant to someone else.
    pub opaque: bool,
    /// The DACL is protected from its parent's inheritable ACEs. Only known
    /// for paths ([`path_grants`]); `false` otherwise.
    pub protected: bool,
}

impl Grants {
    /// Only the current user (and SYSTEM/Administrators, who can take any
    /// object anyway) is allowed in.
    pub(crate) fn owner_only(&self) -> io::Result<bool> {
        let user = current_user_sid()?;
        Ok(!self.null_dacl && !self.opaque && self.allowed.iter().all(|sid| private_sid(sid, &user)))
    }

    /// [`Grants::owner_only`], and so is everything created inside: every
    /// inheritable grant is owner-only too, and the DACL is protected, so a
    /// grant added to a parent later can't flow in. This is what
    /// [`set_private`](crate::fs::set_private) leaves on a folder.
    pub(crate) fn owner_only_inherited(&self) -> io::Result<bool> {
        let user = current_user_sid()?;
        Ok(self.protected && self.owner_only()? && self.inheritable.iter().all(|sid| private_sid(sid, &user)))
    }
}

fn private_sid(sid: &str, user: &str) -> bool {
    sid == user || sid == SYSTEM_SID || sid == ADMINISTRATORS_SID
}

/// # Safety
/// `dacl` must be null or point to a valid ACL that outlives this call.
unsafe fn grants(dacl: *const ACL) -> io::Result<Grants> {
    if dacl.is_null() {
        return Ok(Grants { null_dacl: true, allowed: Vec::new(), inheritable: Vec::new(), opaque: false, protected: false });
    }
    let mut allowed = Vec::new();
    let mut inheritable = Vec::new();
    let mut opaque = false;
    // SAFETY: `dacl` is valid per the contract.
    let count = unsafe { (*dacl).AceCount };
    for index in 0..u32::from(count) {
        let mut ace: *mut c_void = std::ptr::null_mut();
        // SAFETY: `index` is below the ACL's ACE count.
        check(unsafe { GetAce(dacl, index, &mut ace) })?;
        // SAFETY: every ACE starts with an ACE_HEADER.
        let header = unsafe { &*ace.cast::<ACE_HEADER>() };
        let applies = header.AceFlags & INHERIT_ONLY_ACE == 0;
        let inherits = header.AceFlags & (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE) != 0;
        match header.AceType {
            ACCESS_ALLOWED_ACE_TYPE => {
                let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
                // SAFETY: an ACCESS_ALLOWED_ACE's SID starts at SidStart and
                // lies within the ACE, inside the live ACL.
                let sid = unsafe { std::ptr::addr_of_mut!((*ace).SidStart) }.cast::<c_void>();
                // SAFETY: as above.
                let sid = unsafe { sid_string(sid) }?;
                if inherits { inheritable.push(sid.clone()); }
                if applies { allowed.push(sid); }
            }
            ACCESS_ALLOWED_OBJECT_ACE_TYPE
            | ACCESS_ALLOWED_CALLBACK_ACE_TYPE
            | ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE => opaque = true,
            _ => {}
        }
    }
    Ok(Grants { null_dacl: false, allowed, inheritable, opaque, protected: false })
}

/// The grants on a file or directory (following links).
pub(crate) fn path_grants(path: &Path) -> io::Result<Grants> {
    let path = wide_path(path)?;
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: `path` is NUL-terminated; the descriptor is LocalAlloc'd and
    // freed by LocalBox, and `dacl` points into it.
    let status = unsafe {
        GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    win32(status)?;
    let descriptor = LocalBox(descriptor);
    let (mut control, mut revision) = (0u16, 0u32);
    // SAFETY: `descriptor` is the live descriptor GetNamedSecurityInfoW returned.
    check(unsafe { GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) })?;
    // SAFETY: `dacl` is null or points into `descriptor`, alive here.
    let mut grants = unsafe { grants(dacl) }?;
    grants.protected = control & SE_DACL_PROTECTED != 0;
    Ok(grants)
}

/// The grants on a kernel object such as a named pipe (the pipe tests check
/// the DACL the listener applied).
#[cfg(test)]
pub(crate) fn handle_grants(handle: RawHandle) -> io::Result<Grants> {
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: `handle` is a live handle owned by the caller; outputs as in
    // `path_grants`.
    let status = unsafe {
        GetSecurityInfo(
            handle as HANDLE,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    win32(status)?;
    let _descriptor = LocalBox(descriptor);
    // SAFETY: `dacl` is null or points into `_descriptor`, alive here.
    unsafe { grants(dacl) }
}

/// The owner SID of a file or directory.
pub(crate) fn path_owner(path: &Path) -> io::Result<String> {
    let path = wide_path(path)?;
    let mut owner: PSID = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: as in `path_grants`; `owner` points into the descriptor.
    let status = unsafe {
        GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    win32(status)?;
    let _descriptor = LocalBox(descriptor);
    // SAFETY: `owner` points into `_descriptor`, alive here.
    unsafe { sid_string(owner) }
}

/// The owner SID of a kernel object (a named pipe) through a handle opened
/// with `READ_CONTROL`.
pub(crate) fn handle_owner(handle: RawHandle) -> io::Result<String> {
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
    let mut owner: PSID = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: `handle` is a live handle owned by the caller; `owner` points
    // into the LocalAlloc'd `descriptor`, freed below.
    let status = unsafe {
        GetSecurityInfo(
            handle as HANDLE,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    win32(status)?;
    let _descriptor = LocalBox(descriptor);
    // SAFETY: `owner` points into `_descriptor`, alive here.
    unsafe { sid_string(owner) }
}

/// The impersonation level a named pipe's client granted the server, read
/// by impersonating it on this thread and reverting at once. The client must
/// have written data that the server has read. For tests.
#[cfg(test)]
pub(crate) fn client_impersonation_level(server: RawHandle) -> io::Result<i32> {
    use windows_sys::Win32::Security::{RevertToSelf, TokenImpersonationLevel};
    use windows_sys::Win32::System::Pipes::ImpersonateNamedPipeClient;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
    // SAFETY: `server` is a live, connected server pipe handle.
    check(unsafe { ImpersonateNamedPipeClient(server as HANDLE) })?;
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo-handle of this thread needs no closing; OpenAsSelf
    // checks access as this process, not the client.
    let opened = check(unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) });
    // SAFETY: always revert, whatever happened above.
    let reverted = check(unsafe { RevertToSelf() });
    opened?;
    reverted?;
    let token = owned(token)?;
    let mut level = 0i32;
    let mut len = 0u32;
    // SAFETY: `level` is the i32 this class returns.
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle() as HANDLE,
            TokenImpersonationLevel,
            std::ptr::addr_of_mut!(level).cast(),
            size_of::<i32>() as u32,
            &mut len,
        )
    })?;
    Ok(level)
}

/// Whether this process runs with an elevated (administrator) token.
pub(crate) fn elevated() -> io::Result<bool> {
    use windows_sys::Win32::Security::{TOKEN_ELEVATION, TokenElevation};
    // SAFETY: the pseudo-handle of the current process needs no closing.
    let token = process_token(unsafe { GetCurrentProcess() })?;
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut len = 0u32;
    // SAFETY: `elevation` is the structure this class returns.
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle() as HANDLE,
            TokenElevation,
            std::ptr::addr_of_mut!(elevation).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    })?;
    Ok(elevation.TokenIsElevated != 0)
}

/// `bytes` from the system's preferred random number generator.
pub(crate) fn random(bytes: &mut [u8]) -> io::Result<()> {
    use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let len = u32::try_from(bytes.len()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "random buffer too large"))?;
    // SAFETY: `bytes` holds `len` writable bytes; no algorithm handle is
    // needed with BCRYPT_USE_SYSTEM_PREFERRED_RNG.
    let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), bytes.as_mut_ptr(), len, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status < 0 {
        return Err(io::Error::other(format!("BCryptGenRandom failed with NTSTATUS {status:#x}")));
    }
    Ok(())
}

/// Volume serial number, file index and hard link count of an open file or
/// directory.
pub(crate) fn file_index(handle: RawHandle) -> io::Result<(u64, u64, u64)> {
    // SAFETY: BY_HANDLE_FILE_INFORMATION is plain integers; all-zero is valid.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `handle` is a live file handle; `info` is writable.
    check(unsafe { GetFileInformationByHandle(handle as HANDLE, &mut info) })?;
    Ok((
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        u64::from(info.nNumberOfLinks),
    ))
}

/// `std::fs::OpenOptions` that let a pipe server reached through the path
/// only identify this process (`SECURITY_SQOS_PRESENT |
/// SECURITY_IDENTIFICATION`). std passes no quality-of-service flags by
/// default, which lets a named pipe server impersonate the client fully: a
/// link to `\\.\pipe\x` would let another local user act as Noli.
pub(crate) fn open_options() -> std::fs::OpenOptions {
    use std::os::windows::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    // std adds SECURITY_SQOS_PRESENT itself.
    options.security_qos_flags(SECURITY_IDENTIFICATION);
    options
}

/// The owner SID and DACL grants of an open file or directory, read
/// through the handle (opened with `READ_CONTROL`), so a link swapped in
/// after the open can't redirect the check.
pub(crate) fn handle_file_security(handle: RawHandle) -> io::Result<(String, Grants)> {
    use windows_sys::Win32::Security::Authorization::GetSecurityInfo;
    let mut owner: PSID = std::ptr::null_mut();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: `handle` is a live file handle owned by the caller; `owner` and
    // `dacl` point into the LocalAlloc'd `descriptor`, freed below.
    let status = unsafe {
        GetSecurityInfo(
            handle as HANDLE,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    win32(status)?;
    let _descriptor = LocalBox(descriptor);
    // SAFETY: `owner` and `dacl` (null or valid) point into `_descriptor`,
    // alive here.
    Ok((unsafe { sid_string(owner) }?, unsafe { grants(dacl) }?))
}

/// Deletes the open file itself (opened with `DELETE` access), never
/// whatever its name points at by now. POSIX semantics free the name at
/// once where the file system supports them; otherwise the name goes when
/// the last handle closes.
pub(crate) fn delete_by_handle(handle: RawHandle) -> io::Result<()> {
    use windows_sys::Win32::Foundation::{ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO,
        FILE_DISPOSITION_INFO_EX, FileDispositionInfo, FileDispositionInfoEx, SetFileInformationByHandle,
    };
    let extended = FILE_DISPOSITION_INFO_EX { Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS };
    // SAFETY: `handle` is a live file handle; `extended` is a valid
    // FILE_DISPOSITION_INFO_EX of the size passed.
    let posix = check(unsafe {
        SetFileInformationByHandle(
            handle as HANDLE,
            FileDispositionInfoEx,
            std::ptr::addr_of!(extended).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    });
    let unsupported = [ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, ERROR_INVALID_FUNCTION];
    match posix {
        Ok(()) => Ok(()),
        // Older systems and file systems without POSIX deletes (FAT).
        Err(error) if error.raw_os_error().is_some_and(|code| unsupported.iter().any(|known| code == *known as i32)) => {
            let basic = FILE_DISPOSITION_INFO { DeleteFile: true };
            // SAFETY: as above, with a FILE_DISPOSITION_INFO.
            check(unsafe {
                SetFileInformationByHandle(
                    handle as HANDLE,
                    FileDispositionInfo,
                    std::ptr::addr_of!(basic).cast(),
                    size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            })
        }
        Err(error) => Err(error),
    }
}

/// A Job Object that kills every process in it when its last handle closes.
#[derive(Debug)]
pub(crate) struct Job(OwnedHandle);

impl Job {
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: an anonymous job with default security; checked below.
        let job = Self(owned(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) })?);
        // SAFETY: all-zero is a valid "no limits" structure.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` is the structure this information class expects.
        check(unsafe {
            SetInformationJobObject(
                job.raw(),
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        })?;
        Ok(job)
    }

    fn raw(&self) -> HANDLE {
        self.0.as_raw_handle() as HANDLE
    }

    pub(crate) fn assign(&self, process: RawHandle) -> io::Result<()> {
        // SAFETY: both handles are live; the process handle is the caller's.
        check(unsafe { AssignProcessToJobObject(self.raw(), process as HANDLE) })
    }

    pub(crate) fn terminate(&self, exit_code: u32) -> io::Result<()> {
        // SAFETY: the job handle is live.
        check(unsafe { TerminateJobObject(self.raw(), exit_code) })
    }

    /// IDs of the processes currently in the job.
    pub(crate) fn process_ids(&self) -> io::Result<Vec<u32>> {
        let mut capacity = 64usize;
        loop {
            // The list header is two u32s, then usize IDs; usize storage keeps
            // the IDs aligned.
            let mut buffer = vec![0usize; 1 + capacity];
            let bytes = (buffer.len() * size_of::<usize>()) as u32;
            // SAFETY: `buffer` holds `bytes` writable, aligned bytes.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.raw(),
                    JobObjectBasicProcessIdList,
                    buffer.as_mut_ptr().cast(),
                    bytes,
                    std::ptr::null_mut(),
                )
            };
            let error = (ok == 0).then(last_error);
            // SAFETY: the header fields are always written on success and on
            // ERROR_MORE_DATA.
            let list = unsafe { &*buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
            let assigned = list.NumberOfAssignedProcesses as usize;
            match error {
                Some(error) if error.raw_os_error() != Some(ERROR_MORE_DATA as i32) => return Err(error),
                Some(_) => capacity = assigned.max(capacity * 2),
                None if (list.NumberOfProcessIdsInList as usize) < assigned => capacity = assigned.max(capacity * 2),
                None => {
                    let count = list.NumberOfProcessIdsInList as usize;
                    return Ok(buffer[1..=count].iter().map(|&id| id as u32).collect());
                }
            }
        }
    }
}

/// Resumes every thread of a process created with `CREATE_SUSPENDED`.
pub(crate) fn resume_threads(pid: u32) -> io::Result<()> {
    // SAFETY: a snapshot of all threads; the handle is checked and owned.
    let snapshot = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
    // SAFETY: all-zero is valid for this plain structure; dwSize is set next.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    let mut resumed = 0;
    // SAFETY: `entry` is writable with dwSize set; the snapshot is live.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle() as HANDLE, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: OpenThread has no memory preconditions; checked below.
            let thread = owned(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) })?;
            // SAFETY: the thread handle is live and has THREAD_SUSPEND_RESUME.
            if unsafe { ResumeThread(thread.as_raw_handle() as HANDLE) } == u32::MAX {
                return Err(last_error());
            }
            resumed += 1;
        }
        // SAFETY: as for Thread32First.
        more = unsafe { Thread32Next(snapshot.as_raw_handle() as HANDLE, &mut entry) } != 0;
    }
    if resumed == 0 {
        return Err(io::Error::new(io::ErrorKind::NotFound, "the suspended process has no threads"));
    }
    Ok(())
}

/// Whether process `pid` is running. A process this user may not open (a
/// system service) still exists.
pub(crate) fn process_running(pid: u32) -> bool {
    // SAFETY: OpenProcess has no memory preconditions; checked below.
    let process = match owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) }) {
        Ok(process) => process,
        Err(error) => return error.kind() == io::ErrorKind::PermissionDenied,
    };
    // SAFETY: the handle is live and has SYNCHRONIZE access.
    match unsafe { WaitForSingleObject(process.as_raw_handle() as HANDLE, 0) } {
        WAIT_TIMEOUT => true,
        WAIT_OBJECT_0 => false,
        _ => true,
    }
}

/// Terminates process `pid`. `NotFound` when there is no such process, or it
/// has already exited while someone still holds a handle to it (Windows then
/// keeps the PID and fails `TerminateProcess` with access denied).
pub(crate) fn terminate_process(pid: u32, exit_code: u32) -> io::Result<()> {
    let gone = || io::Error::new(io::ErrorKind::NotFound, "no such process");
    // SAFETY: OpenProcess has no memory preconditions; checked below.
    let process = owned(unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid) }).map_err(|error| {
        // ERROR_INVALID_PARAMETER: no process has this ID.
        if error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER as i32) {
            gone()
        } else {
            error
        }
    })?;
    if exited(&process) {
        return Err(gone());
    }
    // SAFETY: the handle is live and has PROCESS_TERMINATE access.
    check(unsafe { TerminateProcess(process.as_raw_handle() as HANDLE, exit_code) })
}

/// The process ID at the other end of a named pipe.
pub(crate) fn pipe_peer_pid(handle: RawHandle, server_side: bool) -> io::Result<u32> {
    let mut pid = 0u32;
    // SAFETY: `handle` is a live pipe handle; `pid` is writable.
    check(unsafe {
        if server_side {
            GetNamedPipeClientProcessId(handle as HANDLE, &mut pid)
        } else {
            GetNamedPipeServerProcessId(handle as HANDLE, &mut pid)
        }
    })?;
    Ok(pid)
}

/// The DNS host name of this machine.
pub(crate) fn hostname() -> io::Result<OsString> {
    let mut len = 0u32;
    // SAFETY: a null buffer only queries the length.
    unsafe { GetComputerNameExW(ComputerNameDnsHostname, std::ptr::null_mut(), &mut len) };
    let mut buffer = vec![0u16; len as usize + 1];
    len = buffer.len() as u32;
    // SAFETY: `buffer` holds `len` writable UTF-16 units.
    check(unsafe { GetComputerNameExW(ComputerNameDnsHostname, buffer.as_mut_ptr(), &mut len) })?;
    buffer.truncate(len as usize);
    Ok(OsString::from_wide(&buffer))
}

/// Creates one instance of a byte-mode named pipe guarded by `descriptor`.
/// `first` refuses a name that already exists, so another process can't
/// squat it ahead of us. Remote (SMB) clients are rejected.
pub(crate) fn create_pipe_instance(
    name: &OsStr,
    descriptor: &SecurityDescriptor,
    first: bool,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use tokio::net::windows::named_pipe::{PipeMode, ServerOptions};
    let mut attributes = descriptor.attributes();
    let mut options = ServerOptions::new();
    options.first_pipe_instance(first).reject_remote_clients(true).pipe_mode(PipeMode::Byte);
    // SAFETY: `attributes` is a valid SECURITY_ATTRIBUTES whose descriptor
    // outlives this call; the system copies it into the new pipe.
    unsafe { options.create_with_security_attributes_raw(name, std::ptr::addr_of_mut!(attributes).cast()) }
}

/// Whether a named pipe called `name` exists, without connecting to it:
/// `WaitNamedPipeW` reports a free instance, or times out on a busy one.
pub(crate) fn pipe_exists(name: &OsStr) -> bool {
    use windows_sys::Win32::Foundation::ERROR_SEM_TIMEOUT;
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
    let Ok(name) = wide(name) else { return false };
    // SAFETY: `name` is NUL-terminated; waits at most 1 ms.
    if unsafe { WaitNamedPipeW(name.as_ptr(), 1) } != 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() == Some(ERROR_SEM_TIMEOUT as i32)
}

/// Sends `CTRL_BREAK_EVENT` to the console process group led by `pid`, whose
/// process `leader` the caller holds open (so the PID can't be reused), only
/// while the leader is still running: a break to a group ID whose leader is
/// gone can reach every process on the console, this one included.
/// `NotFound` once the leader has exited (no break is sent); `Unsupported`
/// when this process has no console the group shares.
pub(crate) fn break_group(leader: &OwnedHandle, pid: u32) -> io::Result<()> {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
    if exited(leader) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("the leader of process group {pid} has exited; no console break was sent"),
        ));
    }
    // SAFETY: no memory is passed; `pid` names a group this crate created
    // with CREATE_NEW_PROCESS_GROUP, whose leader was running just above.
    if unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) } != 0 {
        return Ok(());
    }
    let error = last_error();
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!("no console shared with process group {pid} for a break: {error}"),
    ))
}

/// Opens process `pid` to wait for it; holding the handle keeps the PID from
/// being reused.
pub(crate) fn open_process(pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: OpenProcess has no memory preconditions; checked by `owned`.
    owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) })
}

/// Children started in their own console group, by PID, each with a handle
/// that keeps the PID from being reused while it is listed.
static STOPPABLE: LazyLock<std::sync::Mutex<std::collections::HashMap<u32, OwnedHandle>>> =
    LazyLock::new(Default::default);

pub(crate) fn exited(process: &OwnedHandle) -> bool {
    // SAFETY: the handle is live and has SYNCHRONIZE access.
    let state = unsafe { WaitForSingleObject(process.as_raw_handle() as HANDLE, 0) };
    state == WAIT_OBJECT_0
}

pub(crate) fn register_stoppable(pid: u32) -> io::Result<()> {
    let process = open_process(pid)?;
    let mut stoppable = STOPPABLE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    stoppable.retain(|_, process| !exited(process));
    stoppable.insert(pid, process);
    Ok(())
}

/// A console break to a registered, still running child; never to any other
/// PID, which could name no group, or this process's own.
pub(crate) fn break_stoppable(pid: u32) -> io::Result<()> {
    let mut stoppable = STOPPABLE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    stoppable.retain(|_, process| !exited(process));
    let Some(leader) = stoppable.get(&pid) else {
        return Err(if process_running(pid) {
            io::Error::new(io::ErrorKind::Unsupported, format!("process {pid} was not started in its own console group"))
        } else {
            io::Error::new(io::ErrorKind::NotFound, "no such process")
        });
    };
    break_group(leader, pid)
}

/// Last write and change times of an open file, as Unix seconds and
/// nanoseconds (`FILE_BASIC_INFO`).
pub(crate) fn file_times(handle: RawHandle) -> io::Result<((i64, i64), (i64, i64))> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx};
    // SAFETY: FILE_BASIC_INFO is plain integers; all-zero is valid.
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: `handle` is live; `info` is writable and sized for this class.
    check(unsafe {
        GetFileInformationByHandleEx(
            handle as HANDLE,
            FileBasicInfo,
            std::ptr::addr_of_mut!(info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    })?;
    Ok((unix_time(info.LastWriteTime), unix_time(info.ChangeTime)))
}

/// 100 ns ticks since 1601 to Unix seconds and nanoseconds.
fn unix_time(ticks: i64) -> (i64, i64) {
    const EPOCH_DIFFERENCE: i64 = 11_644_473_600 * 10_000_000;
    let since = ticks - EPOCH_DIFFERENCE;
    (since.div_euclid(10_000_000), since.rem_euclid(10_000_000) * 100)
}

/// A generic credential as Credential Manager returned it. The secret copy
/// is wiped when dropped.
pub(crate) struct StoredCredential {
    pub blob: zeroize::Zeroizing<Vec<u8>>,
    pub persist: u32,
}

impl std::fmt::Debug for StoredCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredCredential").field("persist", &self.persist).finish_non_exhaustive()
    }
}

/// A generic credential record for `target` that persists on this machine
/// only (`CRED_PERSIST_LOCAL_MACHINE`): it never roams with the profile to
/// other machines, as `CRED_PERSIST_ENTERPRISE` would. The pointers borrow
/// `target` and `blob`.
fn credential_record(target: &mut [u16], blob: &[u8]) -> io::Result<windows_sys::Win32::Security::Credentials::CREDENTIALW> {
    use windows_sys::Win32::Security::Credentials::{CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW};
    let size = u32::try_from(blob.len()).ok().filter(|size| *size <= CRED_MAX_CREDENTIAL_BLOB_SIZE).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Credential Manager holds at most {CRED_MAX_CREDENTIAL_BLOB_SIZE} bytes per secret; this one has {}", blob.len()),
        )
    })?;
    Ok(CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: size,
        CredentialBlob: blob.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    })
}

/// The persistence a credential record for `blob` gets, for tests.
#[cfg(test)]
pub(crate) fn credential_record_persist(blob: &[u8]) -> io::Result<(u32, u32)> {
    let mut target = wide(OsStr::new("noli-test"))?;
    let record = credential_record(&mut target, blob)?;
    Ok((record.Persist, record.Type))
}

/// Writes generic credential `target`, replacing an existing one.
pub(crate) fn cred_write(target: &str, blob: &[u8]) -> io::Result<()> {
    use windows_sys::Win32::Security::Credentials::CredWriteW;
    let mut name = wide(OsStr::new(target))?;
    let record = credential_record(&mut name, blob)?;
    // SAFETY: `record` points at `name` and `blob`, both alive for the call;
    // CredWriteW copies them.
    check(unsafe { CredWriteW(&record, 0) })
}

/// Credential Manager's buffer for one or more credentials, wiped and
/// released exactly once.
struct CredentialBuffer {
    buffer: *mut c_void,
    records: Vec<*mut windows_sys::Win32::Security::Credentials::CREDENTIALW>,
}

impl Drop for CredentialBuffer {
    fn drop(&mut self) {
        use windows_sys::Win32::Security::Credentials::CredFree;
        for record in &self.records {
            // SAFETY: each record points at a valid CREDENTIALW inside the
            // buffer, whose blob holds `CredentialBlobSize` writable bytes
            // that are ours until CredFree.
            unsafe {
                let record = &**record;
                if !record.CredentialBlob.is_null() {
                    zeroize::Zeroize::zeroize(std::slice::from_raw_parts_mut(record.CredentialBlob, record.CredentialBlobSize as usize));
                }
            }
        }
        // SAFETY: allocated by CredReadW/CredEnumerateW and freed once.
        unsafe { CredFree(self.buffer.cast_const()) };
    }
}

/// Reads generic credential `target`; `None` when there is none.
pub(crate) fn cred_read(target: &str) -> io::Result<Option<StoredCredential>> {
    use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
    use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredReadW};
    let name = wide(OsStr::new(target))?;
    let mut record: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `name` is NUL-terminated; `record` receives a buffer CredFree
    // releases.
    if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut record) } == 0 {
        let error = last_error();
        return if error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) { Ok(None) } else { Err(error) };
    }
    let buffer = CredentialBuffer { buffer: record.cast(), records: vec![record] };
    // SAFETY: CredReadW succeeded, so `record` points at a valid CREDENTIALW
    // whose blob holds `CredentialBlobSize` bytes, alive until `buffer` drops.
    let credential = unsafe { &*buffer.records[0] };
    // Sized up front: growing would leave unwiped copies behind.
    let mut blob = zeroize::Zeroizing::new(Vec::with_capacity(credential.CredentialBlobSize as usize));
    if !credential.CredentialBlob.is_null() && credential.CredentialBlobSize != 0 {
        // SAFETY: as above; copied into the wiped vector before the buffer
        // is wiped and freed.
        blob.extend_from_slice(unsafe { std::slice::from_raw_parts(credential.CredentialBlob, credential.CredentialBlobSize as usize) });
    }
    Ok(Some(StoredCredential { blob, persist: credential.Persist }))
}

/// The names of the generic credentials whose names start with `prefix`.
pub(crate) fn cred_names(prefix: &str) -> io::Result<Vec<String>> {
    use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
    use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredEnumerateW};
    // The filter is a name prefix followed by `*`.
    let filter = wide(OsStr::new(&format!("{prefix}*")))?;
    let mut count = 0u32;
    let mut records: *mut *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `filter` is NUL-terminated; `records` receives an array of
    // `count` credential pointers in one buffer CredFree releases.
    if unsafe { CredEnumerateW(filter.as_ptr(), 0, &mut count, &mut records) } == 0 {
        let error = last_error();
        return if error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) { Ok(Vec::new()) } else { Err(error) };
    }
    // SAFETY: CredEnumerateW succeeded: `records` holds `count` valid pointers.
    let pointers = unsafe { std::slice::from_raw_parts(records, count as usize) }.to_vec();
    let buffer = CredentialBuffer { buffer: records.cast(), records: pointers };
    let mut names = Vec::with_capacity(buffer.records.len());
    for record in &buffer.records {
        // SAFETY: as above; the record and its NUL-terminated name live in
        // `buffer`, alive here.
        let record = unsafe { &**record };
        if record.Type != CRED_TYPE_GENERIC || record.TargetName.is_null() {
            continue;
        }
        // SAFETY: TargetName is a NUL-terminated UTF-16 string in `buffer`.
        let length = (0..).take_while(|index| unsafe { *record.TargetName.add(*index) } != 0).count();
        // SAFETY: `length` UTF-16 units precede the terminator.
        let name = OsString::from_wide(unsafe { std::slice::from_raw_parts(record.TargetName, length) });
        if let Ok(name) = name.into_string() {
            names.push(name);
        }
    }
    Ok(names)
}

/// Deletes generic credential `target`; false when there was none.
pub(crate) fn cred_delete(target: &str) -> io::Result<bool> {
    use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
    use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW};
    let name = wide(OsStr::new(target))?;
    // SAFETY: `name` is NUL-terminated.
    if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } != 0 {
        return Ok(true);
    }
    let error = last_error();
    if error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) { Ok(false) } else { Err(error) }
}

/// Flushes the directory `directory` refers to. `FlushFileBuffers` needs
/// write access, which directory handles (a cap-std `Dir`, say) usually
/// lack, and `ReOpenFile` refuses directories. So the directory is opened
/// for writing at the path the handle resolves to now, and flushed only if
/// that is the same directory (volume and file index).
pub(crate) fn flush_directory(directory: RawHandle) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW};
    let mut buffer = vec![0u16; 512];
    let length = loop {
        // SAFETY: `directory` is a live handle; `buffer` holds its length in
        // writable UTF-16 units.
        let length = unsafe {
            GetFinalPathNameByHandleW(directory as HANDLE, buffer.as_mut_ptr(), buffer.len() as u32, FILE_NAME_NORMALIZED)
        } as usize;
        if length == 0 {
            return Err(last_error());
        }
        if length < buffer.len() {
            break length;
        }
        // Too small: `length` is the size needed, terminator included.
        buffer.resize(length + 1, 0);
    };
    let path = OsString::from_wide(&buffer[..length]);
    let writable = open_options().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(Path::new(&path))?;
    let same = |(volume, index, _): (u64, u64, u64)| (volume, index);
    if same(file_index(directory)?) != same(file_index(writable.as_raw_handle())?) {
        return Err(io::Error::other("the directory was replaced while it was synced"));
    }
    // SAFETY: the handle is live and has write access.
    check(unsafe { windows_sys::Win32::Storage::FileSystem::FlushFileBuffers(writable.as_raw_handle() as HANDLE) })
}

/// A pseudo console (ConPTY). Closing it ends the console host and the
/// processes still attached to it.
#[derive(Debug)]
pub(crate) struct PseudoConsole(windows_sys::Win32::System::Console::HPCON);

// SAFETY: an HPCON is an opaque handle that the console API accepts from any
// thread; this type is its only owner.
unsafe impl Send for PseudoConsole {}
// SAFETY: resizing is the only shared operation, and the API serialises it.
unsafe impl Sync for PseudoConsole {}

impl Drop for PseudoConsole {
    fn drop(&mut self) {
        // SAFETY: created by CreatePseudoConsole and closed exactly once.
        unsafe { windows_sys::Win32::System::Console::ClosePseudoConsole(self.0) };
    }
}

fn console_size(cols: u16, rows: u16) -> io::Result<windows_sys::Win32::System::Console::COORD> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "console size out of range");
    Ok(windows_sys::Win32::System::Console::COORD {
        X: i16::try_from(cols).map_err(|_| invalid())?,
        Y: i16::try_from(rows).map_err(|_| invalid())?,
    })
}

fn hresult(result: windows_sys::core::HRESULT) -> io::Result<()> {
    if result >= 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(result)) }
}

/// One anonymous pipe: (read end, write end), neither inheritable.
fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    use windows_sys::Win32::System::Pipes::CreatePipe;
    let mut read: HANDLE = std::ptr::null_mut();
    let mut write: HANDLE = std::ptr::null_mut();
    // SAFETY: both outputs are writable; no security attributes, so the
    // handles aren't inheritable.
    check(unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) })?;
    Ok((owned(read)?, owned(write)?))
}

impl PseudoConsole {
    /// A pseudo console of `cols` × `rows`, and this side's ends of its
    /// pipes: (write input here, read output here). No flags: the console
    /// never asks the terminal for its cursor position before it starts, and
    /// input stays plain VT.
    pub(crate) fn open(cols: u16, rows: u16) -> io::Result<(Self, std::fs::File, std::fs::File)> {
        use windows_sys::Win32::System::Console::CreatePseudoConsole;
        let size = console_size(cols, rows)?;
        let (input_read, input_write) = pipe()?;
        let (output_read, output_write) = pipe()?;
        let mut console: windows_sys::Win32::System::Console::HPCON = 0;
        // SAFETY: both pipe ends are live; the console host duplicates them,
        // so they are closed here once it exists.
        hresult(unsafe {
            CreatePseudoConsole(size, input_read.as_raw_handle() as HANDLE, output_write.as_raw_handle() as HANDLE, 0, &mut console)
        })?;
        Ok((Self(console), std::fs::File::from(input_write), std::fs::File::from(output_read)))
    }

    pub(crate) fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        // SAFETY: the console is live while `self` is.
        hresult(unsafe { windows_sys::Win32::System::Console::ResizePseudoConsole(self.0, console_size(cols, rows)?) })
    }

    /// Starts `application` (an absolute path) with `command_line` and the
    /// environment block `environment` (`KEY=value` UTF-16 strings, each
    /// NUL-terminated, sorted, then a final NUL) in `cwd`, attached to this
    /// console, suspended until it has joined a new kill-on-close Job
    /// Object, so nothing it starts escapes the job.
    pub(crate) fn spawn(&self, application: &Path, command_line: &OsStr, environment: &[u16], cwd: &Path) -> io::Result<(Job, OwnedHandle, u32)> {
        use windows_sys::Win32::System::Threading::{
            CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
            InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
            STARTUPINFOEXW, UpdateProcThreadAttribute,
        };
        struct Attributes(Vec<usize>);
        impl Drop for Attributes {
            fn drop(&mut self) {
                // SAFETY: initialised by InitializeProcThreadAttributeList.
                unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
            }
        }
        let mut bytes = 0usize;
        // SAFETY: a null list only asks for the size it needs (this call
        // reports ERROR_INSUFFICIENT_BUFFER by design).
        unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut bytes) };
        // usize storage keeps the opaque list pointer-aligned.
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        // SAFETY: `storage` holds at least `bytes` writable, aligned bytes.
        check(unsafe { InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 1, 0, &mut bytes) })?;
        let mut attributes = Attributes(storage);
        // SAFETY: the attribute's value is the HPCON itself, passed by value
        // as ConPTY requires; the console outlives the process creation.
        check(unsafe {
            UpdateProcThreadAttribute(
                attributes.0.as_mut_ptr().cast(),
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                self.0 as *const c_void,
                size_of::<windows_sys::Win32::System::Console::HPCON>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        })?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // The child must use the console, not this process's redirected
        // standard handles (a detached server's go to a log or NUL).
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
        startup.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
        startup.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
        startup.lpAttributeList = attributes.0.as_mut_ptr().cast();
        let application = wide(application.as_os_str())?;
        let mut command_line = wide(command_line)?;
        let cwd = wide(cwd.as_os_str())?;
        if environment.len() < 2 || environment[environment.len() - 2..] != [0, 0] {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the environment block must end with two NULs"));
        }
        // The terminal's programs take Ctrl+C from the console: ConPTY turns
        // the ETX byte an interrupt writes into CTRL_C_EVENT. A child inherits
        // "ignore Ctrl+C" from its creator, though, and this process may have
        // inherited it in turn (from a service, an SSH session or a new process
        // group), which left every program in the terminal deaf to interrupts.
        // Clear it here first. This process-wide flag only means the server's
        // own console Ctrl+C reaches its ShutdownSignals handler as a shutdown
        // request; a detached server has no console to send one.
        ignore_ctrl_c(false)?;
        let mut process = PROCESS_INFORMATION::default();
        // SAFETY: every string is NUL-terminated and alive for the call,
        // `command_line` is writable as CreateProcessW requires, and the
        // startup information points at the live attribute list.
        check(unsafe {
            CreateProcessW(
                application.as_ptr(),
                command_line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_SUSPENDED_FLAG | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(),
                cwd.as_ptr(),
                std::ptr::addr_of!(startup.StartupInfo),
                &mut process,
            )
        })?;
        drop(attributes);
        let child = owned(process.hProcess)?;
        let thread = owned(process.hThread)?;
        let started = Job::new().and_then(|job| {
            job.assign(child.as_raw_handle())?;
            // SAFETY: the thread handle is live and was created suspended.
            if unsafe { ResumeThread(thread.as_raw_handle() as HANDLE) } == u32::MAX {
                return Err(last_error());
            }
            Ok(job)
        });
        match started {
            Ok(job) => Ok((job, child, process.dwProcessId)),
            Err(error) => {
                // SAFETY: the process handle is live and has PROCESS_TERMINATE.
                unsafe { TerminateProcess(child.as_raw_handle() as HANDLE, 1) };
                Err(error)
            }
        }
    }
}

const CREATE_SUSPENDED_FLAG: u32 = windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

/// The exit code of a process, `None` while it runs.
pub(crate) fn exit_code(process: &OwnedHandle) -> io::Result<Option<u32>> {
    use windows_sys::Win32::System::Threading::GetExitCodeProcess;
    if !exited(process) {
        return Ok(None);
    }
    let mut code = 0u32;
    // SAFETY: the handle is live and has query access; `code` is writable.
    check(unsafe { GetExitCodeProcess(process.as_raw_handle() as HANDLE, &mut code) })?;
    Ok(Some(code))
}

/// Waits for a process to exit and returns its exit code.
pub(crate) fn wait_exit(process: &OwnedHandle) -> io::Result<u32> {
    use windows_sys::Win32::System::Threading::INFINITE;
    // SAFETY: the handle is live and has SYNCHRONIZE access.
    if unsafe { WaitForSingleObject(process.as_raw_handle() as HANDLE, INFINITE) } != WAIT_OBJECT_0 {
        return Err(last_error());
    }
    exit_code(process)?.ok_or_else(|| io::Error::other("the process is still running"))
}

/// Stops this process's standard handles from being inherited by children
/// it creates from now on. Windows children inherit every inheritable
/// handle, not just the three they are given.
pub(crate) fn disinherit_std_handles() -> io::Result<()> {
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: GetStdHandle has no preconditions; the result is checked.
        let handle = unsafe { GetStdHandle(which) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        // SAFETY: `handle` is this process's live standard handle; only its
        // inherit flag changes.
        check(unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) })?;
    }
    Ok(())
}

/// Sets whether this process ignores Ctrl+C, a flag the children it creates
/// from now on inherit (`SetConsoleCtrlHandler(NULL, ignore)`).
pub(crate) fn ignore_ctrl_c(ignore: bool) -> io::Result<()> {
    // SAFETY: no handler routine is passed; only the inherited flag changes.
    check(unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, i32::from(ignore)) })
}

/// Makes `link` a new junction (mount point) to the absolute local folder
/// `target`: an empty directory first, then its reparse data. Nothing is left
/// behind on failure.
pub(crate) fn create_junction(link: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let invalid = |why: &str| io::Error::new(io::ErrorKind::InvalidInput, format!("junction target {}: {why}", target.display()));
    // A junction names a folder on a local drive: `C:\…`, or its `\\?\C:\…` form.
    let text: Vec<u16> = target.as_os_str().encode_wide().collect();
    let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
    let print = text.strip_prefix(verbatim.as_slice()).unwrap_or(&text);
    let drive = print.len() >= 3 && print[1] == u16::from(b':') && print[2] == u16::from(b'\\') && char::from_u32(u32::from(print[0])).is_some_and(|letter| letter.is_ascii_alphabetic());
    if !drive {
        return Err(invalid("not an absolute path on a local drive"));
    }
    // Windows resolves the NT form (`\??\C:\…`) and shows the plain one.
    let substitute: Vec<u16> = r"\??\".encode_utf16().chain(print.iter().copied()).collect();
    let (substitute_bytes, print_bytes) = (substitute.len() * 2, print.len() * 2);
    // Four u16 name fields, then both names, each NUL-terminated.
    let data = 8 + substitute_bytes + 2 + print_bytes + 2;
    let field = |value: usize| u16::try_from(value).map_err(|_| invalid("too long"));
    let mut buffer = Vec::with_capacity(8 + data);
    buffer.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buffer.extend_from_slice(&field(data)?.to_le_bytes());
    buffer.extend_from_slice(&0u16.to_le_bytes());
    for value in [0, substitute_bytes, substitute_bytes + 2, print_bytes] {
        buffer.extend_from_slice(&field(value)?.to_le_bytes());
    }
    for unit in substitute.iter().chain(&[0]).chain(print).chain(&[0]) {
        buffer.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::create_dir(link)?;
    let made = (|| {
        let directory = open_options()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(link)?;
        let mut returned = 0u32;
        // SAFETY: `directory` is a live handle to the new, empty directory,
        // opened for writing; `buffer` is a complete mount point
        // REPARSE_DATA_BUFFER of the length passed; no output buffer.
        check(unsafe {
            DeviceIoControl(
                directory.as_raw_handle() as HANDLE,
                FSCTL_SET_REPARSE_POINT,
                buffer.as_ptr().cast(),
                buffer.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        })
    })();
    if made.is_err() {
        let _ = std::fs::remove_dir(link);
    }
    made
}
