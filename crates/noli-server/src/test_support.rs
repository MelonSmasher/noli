//! Fixture helpers shared by the library tests.

use std::path::{Path, PathBuf};

/// The Python interpreter fixtures run: `python3` on Unix. Windows installs
/// it as `python`; its `python3` is the Microsoft Store stub.
pub(crate) const PYTHON: &str = if cfg!(windows) { "python" } else { "python3" };

/// A command that prints `text` exactly and exits, standing in for a tool.
pub(crate) fn printing(text: &str) -> tokio::process::Command {
    #[cfg(unix)]
    {
        let mut command = tokio::process::Command::new("/usr/bin/printf");
        command.args(["%s", text]);
        command
    }
    #[cfg(windows)]
    {
        let mut command = tokio::process::Command::new(PYTHON);
        command.args(["-c", "import sys; sys.stdout.write(sys.argv[1])", text]);
        command
    }
}

/// The Git this test process finds first on its `PATH`. Fixtures that clear
/// the environment exec this absolute path rather than assuming where the
/// system installs Git: CI builds it into `/usr/local/bin`, with no
/// `/usr/bin/git` at all.
pub(crate) fn git_executable() -> PathBuf {
    let name = if cfg!(windows) { "git.exe" } else { "git" };
    std::env::var_os("PATH")
        .and_then(|path| std::env::split_paths(&path).map(|dir| dir.join(name)).find(|candidate| candidate.is_file()))
        .expect("the tests require Git on PATH")
}

/// A `/bin/sh` command word that runs `path`, single-quoted for scripts.
pub(crate) fn shell_quoted(path: &Path) -> String {
    format!("'{}'", path.to_str().expect("UTF-8 fixture path").replace('\'', r"'\''"))
}

/// Creates `bin` holding only a `git` that execs [`git_executable`]. A cleared
/// `PATH` can lead with it to reach Git without exposing the rest of Git's
/// install folder, where `gh` or `glab` may also live.
#[cfg(unix)]
pub(crate) fn git_only_bin(bin: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(bin).unwrap();
    let git = bin.join("git");
    std::fs::write(&git, format!("#!/bin/sh\nexec {} \"$@\"\n", shell_quoted(&git_executable()))).unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Clears `command`'s environment for a re-executed test that must not see
/// the user's credentials or Git configuration: `home` is its home folder
/// and `home/config` its configuration folder. Windows programs also need
/// the system folders (Winsock fails to start without `SystemRoot`, and
/// OpenSSH's `ssh-keygen` without `ProgramData`), and find Git on the
/// inherited `PATH`, which carries no secret. Unix programs get only
/// `/usr/bin:/bin` and a private `git` in `home/.noli-test-bin`.
///
/// The child's test thread gets an 8 MiB stack. These children drive whole
/// native forge reads on one current-thread runtime, and unoptimized builds
/// keep every temporary future on the stack: gdb measured
/// `native_forge_read_inner`'s poll frames alone at about 1.4 MB on Linux, past
/// libtest's 2 MiB default with the Git work under them, and Windows frames
/// are larger and have overflowed in Windows CI.
pub(crate) fn isolated_env(command: &mut tokio::process::Command, home: &Path) {
    command.env_clear().env("HOME", home).env("XDG_CONFIG_HOME", home.join("config"))
        .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_TERMINAL_PROMPT", "0").env("LANG", "C")
        .env("RUST_MIN_STACK", (8 * 1024 * 1024).to_string());
    #[cfg(unix)]
    {
        let bin = home.join(".noli-test-bin");
        git_only_bin(&bin);
        command.env("PATH", format!("{}:/usr/bin:/bin", bin.display())).env("SHELL", "/bin/sh").env("GIT_CONFIG_GLOBAL", "/dev/null");
    }
    #[cfg(windows)]
    {
        for key in ["SystemRoot", "SystemDrive", "windir", "ComSpec", "PATHEXT", "PATH", "TEMP", "TMP", "ProgramData"] {
            if let Some(value) = std::env::var_os(key) { command.env(key, value); }
        }
        command.env("USERPROFILE", home).env("APPDATA", home.join("roaming")).env("LOCALAPPDATA", home.join("local"))
            .env("GIT_CONFIG_GLOBAL", "NUL");
    }
}
