//! A Windows server never runs elevated. An elevated token makes the
//! server's files, pipes, secrets and agent processes administrator objects
//! (Administrators becomes their default owner), and gives every agent and
//! tool it starts administrator rights. Unix has no equivalent check.

/// Why the server refuses to start.
#[derive(Debug, thiserror::Error)]
pub enum ElevationError {
    #[error(
        "noli-server: refusing to run elevated (as administrator). An elevated server would give every agent and tool \
         administrator rights and make its files and pipes administrator-owned. Start Noli from a normal, non-elevated \
         session."
    )]
    Elevated,
    #[error("noli-server: could not tell whether this process is elevated, so it won't start: {0}")]
    Unknown(#[source] std::io::Error),
}

/// `Err` when this process is elevated, or its elevation can't be read.
#[cfg(windows)]
pub fn refuse_elevated() -> Result<(), ElevationError> {
    match noli_platform::user::is_elevated() {
        Ok(false) => Ok(()),
        Ok(true) => Err(ElevationError::Elevated),
        Err(error) => Err(ElevationError::Unknown(error)),
    }
}

#[cfg(all(test, windows))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Refused exactly when the token is elevated, as the integrity level
    /// shows independently.
    #[test]
    fn an_elevated_server_is_refused_with_a_typed_error() {
        let output = std::process::Command::new("whoami").arg("/groups").output().unwrap();
        let groups = String::from_utf8_lossy(&output.stdout);
        let elevated = groups.contains("S-1-16-12288") || groups.contains("S-1-16-16384");
        match refuse_elevated() {
            Ok(()) => assert!(!elevated, "an elevated process was allowed: {groups}"),
            Err(ElevationError::Elevated) => assert!(elevated, "a non-elevated process was refused: {groups}"),
            Err(error) => panic!("{error}"),
        }
        assert!(ElevationError::Elevated.to_string().contains("non-elevated session"));
    }
}
