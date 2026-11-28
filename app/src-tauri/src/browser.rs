//! Host browser launches must not load the AppImage's private runtime.
use std::{io, process::Command};

pub(crate) fn open(url: &str) -> io::Result<()> {
    let mut command = Command::new("xdg-open");
    command.arg(url);
    noli_client::appimage::clean_environment(&mut command);
    let output = command.output()?;
    if output.status.success() {
        Ok(())
    } else {
        // Launcher output can contain authentication URLs; do not expose it.
        Err(io::Error::other(format!(
            "The system browser launcher exited with {}.",
            output.status
        )))
    }
}
