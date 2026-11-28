//! Host-only editor discovery. No host GTK/WebKit dependency and no user text
//! interpolated into shell code. The same editor allowlist drives both modes.

use super::{EditorInfo, Installed, LINUX_TERMINALS, SPECS, linux_terminals};
use noli_client::flatpak;
use std::{
    collections::HashMap,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
};

pub(super) fn discover() -> Vec<Installed> {
    let mut names: Vec<&str> = SPECS.iter().map(|spec| spec.command).collect();
    names.extend(["sh", "xdg-open", "gio"]);
    names.extend(LINUX_TERMINALS.iter().map(|spec| spec.command));
    let mut command = flatpak::host_command();
    command.args(["/bin/sh", "-c", r#"
for name do
    found=$(command -v "$name" 2>/dev/null) || found=
    case "$found" in /*) ;; *) found= ;; esac
    if [ -z "$found" ]; then
        for dir in /usr/local/bin /usr/bin /snap/bin "$HOME/.local/bin" "$HOME/.cargo/bin"; do
            if [ -f "$dir/$name" ] && [ -x "$dir/$name" ]; then found=$dir/$name; break; fi
        done
    fi
    if [ -z "$found" ]; then
        case "$name" in
            code) relative=code/bin/code ;; cursor) relative=cursor/cursor ;;
            windsurf) relative=windsurf/bin/windsurf ;; zed) relative=zed/zed ;;
            subl) relative=sublime_text/sublime_text ;; lapce) relative=lapce/lapce ;;
            *) relative= ;;
        esac
        if [ -n "$relative" ]; then
            for dir in /opt /usr/share; do
                if [ -f "$dir/$relative" ] && [ -x "$dir/$relative" ]; then found=$dir/$relative; break; fi
            done
        fi
    fi
    if [ -n "$found" ]; then printf '%s\000%s\000' "$name" "$found"; fi
done
"#, "noli-editor-discovery"]);
    command
        .args(names)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let Ok(output) = command.output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let mut executables = HashMap::new();
    let mut fields = output.stdout.split(|byte| *byte == 0);
    while let (Some(name), Some(path)) = (fields.next(), fields.next()) {
        let (Ok(name), Ok(path)) = (std::str::from_utf8(name), std::str::from_utf8(path)) else {
            continue;
        };
        if Path::new(path).is_absolute() {
            executables.insert(name, PathBuf::from(path));
        }
    }
    let terminals = linux_terminals(|name| executables.get(name).cloned());
    let terminal = terminals.first().and_then(|entry| entry.terminal.clone());
    let mut found = Vec::new();
    for spec in SPECS {
        if spec.terminal && terminal.is_none() {
            continue;
        }
        if let Some(executable) = executables.get(spec.command) {
            found.push(Installed {
                info: EditorInfo {
                    id: spec.id.into(),
                    name: spec.name.into(),
                    command: spec.command.into(),
                },
                executable: executable.clone(),
                terminal: if spec.terminal {
                    terminal.clone()
                } else {
                    None
                },
            });
        }
    }
    if let (Some(terminal), Some(shell)) = (terminal, executables.get("sh")) {
        found.push(Installed {
            info: EditorInfo {
                id: "terminal".into(),
                name: "Terminal".into(),
                command: "terminal".into(),
            },
            executable: shell.clone(),
            terminal: Some(terminal),
        });
    }
    found.extend(terminals);
    if let Some(executable) = executables
        .get("xdg-open")
        .or_else(|| executables.get("gio"))
    {
        found.push(Installed {
            info: EditorInfo {
                id: "files".into(),
                name: "Files".into(),
                command: "files".into(),
            },
            executable: executable.clone(),
            terminal: None,
        });
    }
    found
}

pub(super) fn folder_exists(path: &Path) -> bool {
    flatpak::host_command()
        .args([
            OsString::from("/bin/sh"),
            OsString::from("-c"),
            OsString::from("test -d \"$1\""),
            OsString::from("noli-folder-check"),
            path.as_os_str().into(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
