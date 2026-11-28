//! OS user identity: a UID on Unix, a SID on Windows.

use std::fmt;
use std::io;

/// An OS user account.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UserId(Inner);

#[cfg(unix)]
type Inner = u32;
#[cfg(windows)]
type Inner = String;

impl UserId {
    /// The user this process runs as: the real UID on Unix (as `getuid`),
    /// the token user's SID on Windows.
    pub fn current() -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self(nix::unistd::getuid().as_raw()))
        }
        #[cfg(windows)]
        {
            Ok(Self(crate::windows::current_user_sid()?.to_owned()))
        }
    }

    /// The user process `pid` runs as (Windows).
    #[cfg(windows)]
    pub fn of_process(pid: u32) -> io::Result<Self> {
        crate::windows::process_user_sid(pid).map(Self)
    }

    #[cfg(unix)]
    pub fn from_uid(uid: u32) -> Self {
        Self(uid)
    }

    #[cfg(unix)]
    pub fn uid(&self) -> u32 {
        self.0
    }

    /// A user named by its SID string (`S-1-5-…`).
    #[cfg(windows)]
    pub fn from_sid(sid: impl Into<String>) -> Self {
        Self(sid.into())
    }
}

/// Whether this process runs with an elevated (administrator) token on
/// Windows (`TokenElevation`).
#[cfg(windows)]
pub fn is_elevated() -> io::Result<bool> {
    crate::windows::elevated()
}

impl fmt::Display for UserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(unix)]
        {
            write!(f, "uid {}", self.0)
        }
        #[cfg(windows)]
        {
            write!(f, "sid {}", self.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_current_user_is_stable_and_named() {
        let user = UserId::current().unwrap();
        assert_eq!(user, UserId::current().unwrap());
        #[cfg(unix)]
        assert!(user.to_string().starts_with("uid "));
        #[cfg(windows)]
        {
            assert!(user.to_string().starts_with("sid S-1-5-"), "{user}");
            assert_eq!(UserId::of_process(std::process::id()).unwrap(), user);
        }
    }

    /// Elevation agrees with the token's integrity level as `whoami` reports
    /// it: High (S-1-16-12288) or System for an elevated token.
    #[cfg(windows)]
    #[test]
    fn elevation_matches_the_integrity_level() {
        let output = std::process::Command::new("whoami").arg("/groups").output().unwrap();
        let groups = String::from_utf8_lossy(&output.stdout);
        let high = groups.contains("S-1-16-12288") || groups.contains("S-1-16-16384");
        assert_eq!(is_elevated().unwrap(), high, "{groups}");
    }
}
