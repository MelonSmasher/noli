//! The operating-system layer shared by Noli's desktop and server crates.
//!
//! Each module has one Unix implementation (nix and `std::os::unix`) and one
//! Windows implementation (windows-sys and `std::os::windows`) behind the same
//! API, so callers don't scatter `cfg(unix)` blocks:
//!
//! - [`fs`]: owner-only files and directories (Unix modes, Windows protected
//!   DACLs), executability, and file identity.
//! - [`io`]: positional reads and writes.
//! - [`process`]: process groups (Unix) and Job Objects (Windows).
//! - [`os_error`]: OS error classification (errno, Win32 and WinSock codes).
//! - [`signal`]: shutdown requests (SIGTERM/SIGINT, console control events).
//! - [`host`]: the machine's host name.
//! - [`ipc`]: the local IPC transport: Unix domain sockets, or named pipes
//!   restricted to the current user.
//! - [`user`]: OS user identity (UID or SID), and on Windows elevation.
//! - `credentials` (Windows): Credential Manager secrets that stay on this
//!   machine.
//! - `pty` (Windows): pseudo consoles (ConPTY) whose shells run in a Job
//!   Object.

#[cfg(windows)]
pub mod credentials;
pub mod fs;
pub mod host;
pub mod io;
pub mod ipc;
pub mod os_error;
pub mod process;
pub mod signal;
#[cfg(windows)]
pub mod pty;
pub mod user;

#[cfg(windows)]
mod windows;
