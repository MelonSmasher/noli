//! Keep the AppImage runtime in the GUI, not in host tools or the server.
use std::{env, ffi::OsString, path::Path, process::Command};

/// Remove AppImage-owned environment entries from an inheriting child only.
/// Outside an AppImage launch this leaves the command unchanged.
pub fn clean_environment(command: &mut Command) {
    if let Some(appdir) = env::var_os("APPDIR").filter(|value| !value.is_empty()) {
        clean(command, Path::new(&appdir), |key| env::var_os(key));
    }
}

fn clean(command: &mut Command, appdir: &Path, value: impl Fn(&str) -> Option<OsString>) {
    for key in [
        "PATH",
        "LD_LIBRARY_PATH",
        "GIO_MODULE_DIR",
        "GI_TYPELIB_PATH",
        "GSETTINGS_SCHEMA_DIR",
        "GTK_PATH",
        "XDG_DATA_DIRS",
        "PYTHONPATH",
        "QT_PLUGIN_PATH",
        "QT_QPA_PLATFORM_PLUGIN_PATH",
        "GST_PLUGIN_SYSTEM_PATH_1_0",
        "GST_PLUGIN_PATH_1_0",
    ] {
        if let Some(value) = value(key) {
            let paths: Vec<_> = env::split_paths(&value)
                .filter(|path| !path.starts_with(appdir))
                .collect();
            if paths.is_empty() {
                command.env_remove(key);
            } else if let Ok(value) = env::join_paths(paths) {
                command.env(key, value);
            }
        }
    }
    for key in [
        "GTK_DATA_PREFIX",
        "GTK_EXE_PREFIX",
        "GTK_IM_MODULE_FILE",
        "GDK_PIXBUF_MODULE_FILE",
        "GDK_PIXBUF_MODULEDIR",
        "GST_PLUGIN_SCANNER_1_0",
        "GST_PTP_HELPER_1_0",
        "PYTHONHOME",
    ] {
        if value(key).is_some_and(|value| Path::new(&value).starts_with(appdir)) {
            command.env_remove(key);
        }
    }
    // LD_PRELOAD accepts both spaces and colons, unlike ordinary path lists.
    // AppImage is Linux-only; Windows has no LD_PRELOAD.
    #[cfg(unix)]
    if let Some(value) = value("LD_PRELOAD") {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let entries: Vec<_> = value
            .as_bytes()
            .split(|byte| *byte == b':' || byte.is_ascii_whitespace())
            .filter(|entry| {
                !entry.is_empty()
                    && !Path::new(std::ffi::OsStr::from_bytes(entry)).starts_with(appdir)
            })
            .collect();
        if entries.is_empty() {
            command.env_remove("LD_PRELOAD");
        } else {
            command.env("LD_PRELOAD", OsString::from_vec(entries.join(&b' ')));
        }
    }
    // ARGV0 is an executable-name override in tools such as mise. Descendants
    // must not identify themselves as noli.appimage; the other markers belong
    // only to the AppImage launcher, not to the host server or its shells.
    for key in ["APPDIR", "APPIMAGE", "ARGV0", "OWD"] {
        command.env_remove(key);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn child_environment(vars: &[(&str, &str)]) -> String {
        let mut command = Command::new("/usr/bin/env");
        command.env_clear().envs(vars.iter().copied());
        clean(&mut command, Path::new("/tmp/noli"), |key| {
            vars.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).into())
        });
        let output = command.output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn host_children_drop_bundle_paths_and_launcher_identity() {
        let output = child_environment(&[
            ("APPDIR", "/tmp/noli"),
            ("APPIMAGE", "/home/user/noli.appimage"),
            ("ARGV0", "/home/user/noli.appimage"),
            ("OWD", "/home/user"),
            (
                "PATH",
                "/tmp/noli/usr/bin:/home/user/bin:/usr/bin:/tmp/noli-other/bin",
            ),
            ("PYTHONHOME", "/tmp/noli/usr/"),
            (
                "PYTHONPATH",
                "/tmp/noli/usr/share/pyshared/:/home/user/python:",
            ),
            ("LD_LIBRARY_PATH", "/tmp/noli/usr/lib"),
            (
                "LD_PRELOAD",
                "/tmp/noli/lib/a.so:/opt/host/a.so /tmp/noli/lib/b.so\t/opt/host/b.so",
            ),
            ("GDK_PIXBUF_MODULE_FILE", "/tmp/noli/usr/lib/loaders.cache"),
            (
                "GI_TYPELIB_PATH",
                "/tmp/noli/usr/lib/girepository-1.0:/opt/host/typelibs",
            ),
            (
                "GST_PLUGIN_SYSTEM_PATH_1_0",
                "/tmp/noli/usr/lib/gstreamer-1.0",
            ),
            (
                "GST_PLUGIN_PATH_1_0",
                "/tmp/noli/usr/lib/gstreamer-1.0:/opt/host/gstreamer",
            ),
            (
                "GST_PLUGIN_SCANNER_1_0",
                "/tmp/noli/usr/lib/gstreamer1.0/gst-plugin-scanner",
            ),
            (
                "GST_PTP_HELPER_1_0",
                "/tmp/noli/usr/lib/gstreamer1.0/gst-ptp-helper",
            ),
            ("SSH_AUTH_SOCK", "/run/user/1000/agent.sock"),
        ]);
        let entries: std::collections::HashMap<_, _> = output
            .lines()
            .map(|line| line.split_once('=').unwrap())
            .collect();
        assert_eq!(
            entries.get("PATH"),
            Some(&"/home/user/bin:/usr/bin:/tmp/noli-other/bin")
        );
        assert_eq!(entries.get("PYTHONPATH"), Some(&"/home/user/python:"));
        assert_eq!(
            entries.get("LD_PRELOAD"),
            Some(&"/opt/host/a.so /opt/host/b.so")
        );
        assert_eq!(entries.get("GI_TYPELIB_PATH"), Some(&"/opt/host/typelibs"));
        assert_eq!(
            entries.get("GST_PLUGIN_PATH_1_0"),
            Some(&"/opt/host/gstreamer")
        );
        assert_eq!(
            entries.get("SSH_AUTH_SOCK"),
            Some(&"/run/user/1000/agent.sock")
        );
        for key in [
            "APPDIR",
            "APPIMAGE",
            "ARGV0",
            "OWD",
            "PYTHONHOME",
            "LD_LIBRARY_PATH",
            "GDK_PIXBUF_MODULE_FILE",
            "GST_PLUGIN_SYSTEM_PATH_1_0",
            "GST_PLUGIN_SCANNER_1_0",
            "GST_PTP_HELPER_1_0",
        ] {
            assert!(
                !entries.contains_key(key),
                "{key} must not reach host children"
            );
        }
    }

    #[test]
    fn user_python_configuration_survives_and_bundle_only_paths_are_unset() {
        let output = child_environment(&[
            ("PYTHONHOME", "/opt/user/python"),
            ("PYTHONPATH", "/tmp/noli/usr/share/pyshared"),
            ("LD_PRELOAD", "/tmp/noli/lib/a.so"),
            ("GDK_PIXBUF_MODULE_FILE", "/opt/user/loaders.cache"),
        ]);
        assert!(
            output
                .lines()
                .any(|line| line == "PYTHONHOME=/opt/user/python")
        );
        assert!(
            output
                .lines()
                .any(|line| line == "GDK_PIXBUF_MODULE_FILE=/opt/user/loaders.cache")
        );
        assert!(
            !output
                .lines()
                .any(|line| line.starts_with("PYTHONPATH=") || line.starts_with("LD_PRELOAD="))
        );
    }
}
