//! OS error codes that `std::io::ErrorKind` doesn't classify: errno values on
//! Unix; Win32 and WinSock codes on Windows (sockets report WinSock codes).

use std::io;

/// Codes meaning the process or system ran out of descriptors or handles:
/// `EMFILE`/`ENFILE`; `ERROR_TOO_MANY_OPEN_FILES`, `WSAEMFILE` and
/// `WSAENOBUFS`.
#[cfg(unix)]
pub const RESOURCE_EXHAUSTED: &[i32] = &[nix::libc::EMFILE, nix::libc::ENFILE];
#[cfg(windows)]
pub const RESOURCE_EXHAUSTED: &[i32] = &[
    windows_sys::Win32::Foundation::ERROR_TOO_MANY_OPEN_FILES as i32,
    windows_sys::Win32::Networking::WinSock::WSAEMFILE,
    windows_sys::Win32::Networking::WinSock::WSAENOBUFS,
];

/// The code a socket bind reports for an address in use.
#[cfg(unix)]
pub const ADDRESS_IN_USE: i32 = nix::libc::EADDRINUSE;
#[cfg(windows)]
pub const ADDRESS_IN_USE: i32 = windows_sys::Win32::Networking::WinSock::WSAEADDRINUSE;

/// The code a socket bind reports when it is not permitted.
#[cfg(unix)]
pub const ACCESS_DENIED: i32 = nix::libc::EACCES;
#[cfg(windows)]
pub const ACCESS_DENIED: i32 = windows_sys::Win32::Networking::WinSock::WSAEACCES;

/// Whether `error` reports descriptor or handle exhaustion.
pub fn is_resource_exhausted(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| RESOURCE_EXHAUSTED.contains(&code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhaustion_codes_are_recognised_and_others_are_not() {
        for &code in RESOURCE_EXHAUSTED {
            assert!(is_resource_exhausted(&io::Error::from_raw_os_error(code)), "{code}");
        }
        assert!(!is_resource_exhausted(&io::Error::from_raw_os_error(ADDRESS_IN_USE)));
        assert!(!is_resource_exhausted(&io::Error::from_raw_os_error(ACCESS_DENIED)));
        assert!(!is_resource_exhausted(&io::Error::other("no code")));
    }

    #[test]
    fn socket_codes_match_the_kinds_std_reports() {
        assert_eq!(io::Error::from_raw_os_error(ADDRESS_IN_USE).kind(), io::ErrorKind::AddrInUse);
        assert_eq!(io::Error::from_raw_os_error(ACCESS_DENIED).kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_real_bind_conflict_reports_the_address_in_use_code() {
        let first = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let error = std::net::TcpListener::bind(first.local_addr().unwrap()).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(ADDRESS_IN_USE));
    }
}
