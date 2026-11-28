//! Shutdown requests from the OS: SIGTERM and SIGINT on Unix; Ctrl+C,
//! Ctrl+Break, console close, logoff and system shutdown on Windows.

use std::io;

/// Listens for shutdown requests. Create it before publishing readiness:
/// a request that arrives earlier is not seen.
#[derive(Debug)]
pub struct ShutdownSignals {
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(windows)]
    ctrl_c: tokio::signal::windows::CtrlC,
    #[cfg(windows)]
    ctrl_break: tokio::signal::windows::CtrlBreak,
    #[cfg(windows)]
    ctrl_close: tokio::signal::windows::CtrlClose,
    #[cfg(windows)]
    ctrl_logoff: tokio::signal::windows::CtrlLogoff,
    #[cfg(windows)]
    ctrl_shutdown: tokio::signal::windows::CtrlShutdown,
}

impl ShutdownSignals {
    /// Installs the handlers. Needs a Tokio runtime with I/O enabled.
    pub fn install() -> io::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Self { terminate: signal(SignalKind::terminate())?, interrupt: signal(SignalKind::interrupt())? })
        }
        #[cfg(windows)]
        {
            use tokio::signal::windows;
            Ok(Self {
                ctrl_c: windows::ctrl_c()?,
                ctrl_break: windows::ctrl_break()?,
                ctrl_close: windows::ctrl_close()?,
                ctrl_logoff: windows::ctrl_logoff()?,
                ctrl_shutdown: windows::ctrl_shutdown()?,
            })
        }
    }

    /// Waits for the next request and names it (`SIGTERM`, `CTRL_C`, …).
    pub async fn recv(&mut self) -> &'static str {
        #[cfg(unix)]
        {
            tokio::select! {
                _ = self.terminate.recv() => "SIGTERM",
                _ = self.interrupt.recv() => "SIGINT",
            }
        }
        #[cfg(windows)]
        {
            tokio::select! {
                _ = self.ctrl_c.recv() => "CTRL_C",
                _ = self.ctrl_break.recv() => "CTRL_BREAK",
                _ = self.ctrl_close.recv() => "CTRL_CLOSE",
                _ = self.ctrl_logoff.recv() => "CTRL_LOGOFF",
                _ = self.ctrl_shutdown.recv() => "CTRL_SHUTDOWN",
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_terminate_signal_is_reported_as_sigterm() {
        let mut signals = ShutdownSignals::install().unwrap();
        nix::sys::signal::raise(nix::sys::signal::Signal::SIGTERM).unwrap();
        let received = tokio::time::timeout(std::time::Duration::from_secs(5), signals.recv()).await.unwrap();
        assert_eq!(received, "SIGTERM");
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn handlers_install_and_stay_quiet_without_a_request() {
        let mut signals = ShutdownSignals::install().unwrap();
        let waited = tokio::time::timeout(std::time::Duration::from_millis(100), signals.recv()).await;
        assert!(waited.is_err(), "no console event was sent");
    }
}
