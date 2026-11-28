//! Facts about this machine.

use std::ffi::OsString;
use std::io;

/// The machine's host name: `gethostname(2)` on Unix, the DNS host name
/// (`GetComputerNameExW`) on Windows.
pub fn hostname() -> io::Result<OsString> {
    #[cfg(unix)]
    {
        nix::unistd::gethostname().map_err(io::Error::from)
    }
    #[cfg(windows)]
    {
        crate::windows::hostname()
    }
}

/// The machine's hardware name: `uname -m` on Unix (the kernel's, so a
/// translated process still reports the real CPU), this build's
/// architecture on Windows.
pub fn machine() -> String {
    #[cfg(unix)]
    {
        nix::sys::utsname::uname()
            .map(|name| name.machine().to_string_lossy().into_owned())
            .unwrap_or_else(|_| std::env::consts::ARCH.into())
    }
    #[cfg(windows)]
    {
        std::env::consts::ARCH.into()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_host_name_is_present_and_has_no_terminator() {
        let name = super::hostname().unwrap();
        let name = name.to_string_lossy();
        assert!(!name.is_empty());
        assert!(!name.contains('\0'));
    }

    #[test]
    fn the_machine_names_a_cpu() {
        let machine = super::machine();
        assert!(!machine.is_empty() && !machine.contains(char::is_whitespace), "{machine}");
    }
}
