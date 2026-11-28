//! Installed, allowlisted editors and native folder launches. All discovery and
//! process work runs off the webview thread; remote paths are never stat'ed locally.
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use noli_client::{Pool, TransportSpec};
use serde::Serialize;

use super::{Result, error};
use noli_ui_api::ErrorClass;

#[path = "flatpak_editors.rs"]
mod flatpak_editors;

fn installed_editors() -> Vec<Installed> {
    if noli_client::flatpak::active() {
        flatpak_editors::discover()
    } else {
        Discovery::current().discover()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct EditorInfo {
    pub id: String,
    pub name: String,
    pub command: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Platform {
    Mac,
    Windows,
    Linux,
}
impl Platform {
    fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

struct Spec {
    id: &'static str,
    name: &'static str,
    command: &'static str,
    mac_app: &'static str,
    windows_app: &'static str,
    terminal: bool,
}
const SPECS: &[Spec] = &[
    Spec {
        id: "vscode",
        name: "Visual Studio Code",
        command: "code",
        mac_app: "Visual Studio Code.app/Contents/Resources/app/bin/code",
        windows_app: "Microsoft VS Code/Code.exe",
        terminal: false,
    },
    Spec {
        id: "cursor",
        name: "Cursor",
        command: "cursor",
        mac_app: "Cursor.app/Contents/Resources/app/bin/cursor",
        windows_app: "cursor/Cursor.exe",
        terminal: false,
    },
    Spec {
        id: "windsurf",
        name: "Windsurf",
        command: "windsurf",
        mac_app: "Windsurf.app/Contents/Resources/app/bin/windsurf",
        windows_app: "Windsurf/Windsurf.exe",
        terminal: false,
    },
    Spec {
        id: "zed",
        name: "Zed",
        command: "zed",
        mac_app: "Zed.app/Contents/MacOS/cli",
        windows_app: "Zed/zed.exe",
        terminal: false,
    },
    Spec {
        id: "sublime",
        name: "Sublime Text",
        command: "subl",
        mac_app: "Sublime Text.app/Contents/SharedSupport/bin/subl",
        windows_app: "Sublime Text/subl.exe",
        terminal: false,
    },
    Spec {
        id: "lapce",
        name: "Lapce",
        command: "lapce",
        mac_app: "Lapce.app/Contents/MacOS/lapce",
        windows_app: "Lapce/lapce.exe",
        terminal: false,
    },
    Spec {
        id: "kate",
        name: "Kate",
        command: "kate",
        mac_app: "kate.app/Contents/MacOS/kate",
        windows_app: "Kate/bin/kate.exe",
        terminal: false,
    },
    Spec {
        id: "gedit",
        name: "GNOME Text Editor",
        command: "gedit",
        mac_app: "",
        windows_app: "",
        terminal: false,
    },
    Spec {
        id: "nvim",
        name: "Neovim",
        command: "nvim",
        mac_app: "",
        windows_app: "Neovim/bin/nvim.exe",
        terminal: true,
    },
    Spec {
        id: "vim",
        name: "Vim",
        command: "vim",
        mac_app: "",
        windows_app: "Vim/vim91/vim.exe",
        terminal: true,
    },
];

#[derive(Clone, Debug)]
struct Installed {
    info: EditorInfo,
    executable: PathBuf,
    terminal: Option<Terminal>,
}
#[derive(Clone, Debug)]
enum Terminal {
    Mac(PathBuf),
    ITerm {
        executable: PathBuf,
        app: PathBuf,
    },
    Windows(PathBuf),
    Linux {
        executable: PathBuf,
        spec: &'static LinuxTerminal,
    },
}

#[derive(Debug)]
struct LinuxTerminal {
    command: &'static str,
    name: &'static str,
    prefix: &'static [&'static str],
    directory: Option<&'static str>,
    execute: &'static str,
}

// Order is also Automatic fallback order. Both native and Flatpak discovery
// use this catalog; execution flags consume argv rather than a shell string.
const LINUX_TERMINALS: &[LinuxTerminal] = &[
    LinuxTerminal {
        command: "xdg-terminal-exec",
        name: "Desktop default",
        prefix: &[],
        directory: Some("--dir="),
        execute: "--",
    },
    LinuxTerminal {
        command: "x-terminal-emulator",
        name: "System terminal alternative",
        prefix: &[],
        directory: None,
        execute: "-e",
    },
    LinuxTerminal {
        command: "gnome-terminal",
        name: "GNOME Terminal",
        prefix: &["--window"],
        directory: Some("--working-directory="),
        execute: "--",
    },
    LinuxTerminal {
        command: "konsole",
        name: "Konsole",
        prefix: &["--separate"],
        directory: Some("--workdir"),
        execute: "-e",
    },
    LinuxTerminal {
        command: "kgx",
        name: "GNOME Console",
        prefix: &[],
        directory: Some("--working-directory="),
        execute: "--",
    },
    LinuxTerminal {
        command: "ptyxis",
        name: "Ptyxis",
        prefix: &["--new-window"],
        directory: Some("--working-directory="),
        execute: "--",
    },
    LinuxTerminal {
        command: "xfce4-terminal",
        name: "Xfce Terminal",
        prefix: &["--window"],
        directory: Some("--working-directory="),
        execute: "--execute",
    },
    LinuxTerminal {
        command: "mate-terminal",
        name: "MATE Terminal",
        prefix: &["--window"],
        directory: Some("--working-directory="),
        execute: "--execute",
    },
    LinuxTerminal {
        command: "tilix",
        name: "Tilix",
        prefix: &["--action=app-new-window"],
        directory: Some("--working-directory="),
        execute: "-e",
    },
    LinuxTerminal {
        command: "kitty",
        name: "Kitty",
        prefix: &[],
        directory: Some("--directory"),
        execute: "--",
    },
    LinuxTerminal {
        command: "alacritty",
        name: "Alacritty",
        prefix: &[],
        directory: Some("--working-directory"),
        execute: "-e",
    },
    LinuxTerminal {
        command: "wezterm",
        name: "WezTerm",
        prefix: &["start", "--always-new-process"],
        directory: Some("--cwd"),
        execute: "--",
    },
    LinuxTerminal {
        command: "ghostty",
        name: "Ghostty",
        prefix: &[],
        directory: Some("--working-directory="),
        execute: "-e",
    },
    LinuxTerminal {
        command: "foot",
        name: "foot",
        prefix: &[],
        directory: Some("--working-directory="),
        execute: "--",
    },
    LinuxTerminal {
        command: "xterm",
        name: "xterm",
        prefix: &[],
        directory: None,
        execute: "-e",
    },
];

fn terminal_choice(id: &str) -> bool {
    matches!(id, "terminal" | "iterm2")
        || id
            .strip_prefix("terminal:")
            .is_some_and(|command| LINUX_TERMINALS.iter().any(|spec| spec.command == command))
}

fn linux_terminals(mut executable: impl FnMut(&str) -> Option<PathBuf>) -> Vec<Installed> {
    let Some(shell) = executable("sh") else {
        return Vec::new();
    };
    LINUX_TERMINALS
        .iter()
        .filter_map(|spec| {
            let executable = executable(spec.command)?;
            Some(Installed {
                info: EditorInfo {
                    id: format!("terminal:{}", spec.command),
                    name: spec.name.into(),
                    command: "terminal".into(),
                },
                executable: shell.clone(),
                terminal: Some(Terminal::Linux { executable, spec }),
            })
        })
        .collect()
}

struct Discovery {
    platform: Platform,
    path: Vec<PathBuf>,
    roots: Vec<PathBuf>,
}
impl Discovery {
    fn current() -> Self {
        let platform = Platform::current();
        let home = std::env::var_os(if platform == Platform::Windows {
            "USERPROFILE"
        } else {
            "HOME"
        })
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
        let mut path: Vec<_> = std::env::var_os("PATH")
            .map(|p| {
                std::env::split_paths(&p)
                    .filter(|p| p.is_absolute())
                    .collect()
            })
            .unwrap_or_default();
        let roots = match platform {
            Platform::Mac => {
                path.extend([
                    PathBuf::from("/opt/homebrew/bin"),
                    PathBuf::from("/usr/local/bin"),
                    PathBuf::from("/usr/bin"),
                ]);
                let mut roots = vec![PathBuf::from("/Applications")];
                if let Some(home) = &home {
                    roots.push(home.join("Applications"));
                }
                roots
            }
            Platform::Windows => {
                let mut roots = Vec::new();
                for key in ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"] {
                    if let Some(root) = std::env::var_os(key)
                        .map(PathBuf::from)
                        .filter(|p| p.is_absolute())
                    {
                        if key == "LOCALAPPDATA" {
                            roots.push(root.join("Programs"));
                        }
                        roots.push(root);
                    }
                }
                if let Some(root) = std::env::var_os("SystemRoot")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                {
                    path.push(root.clone());
                    path.push(root.join("System32"));
                }
                roots
            }
            Platform::Linux => {
                path.extend([
                    PathBuf::from("/usr/local/bin"),
                    PathBuf::from("/usr/bin"),
                    PathBuf::from("/snap/bin"),
                ]);
                if let Some(home) = &home {
                    path.push(home.join(".local/bin"));
                    path.push(home.join(".cargo/bin"));
                }
                vec![PathBuf::from("/opt"), PathBuf::from("/usr/share")]
            }
        };
        Self {
            platform,
            path,
            roots,
        }
    }
    fn executable(&self, name: &str) -> Option<PathBuf> {
        let name = if self.platform == Platform::Windows {
            format!("{name}.exe")
        } else {
            name.into()
        };
        self.path
            .iter()
            .map(|p| p.join(&name))
            .find(|p| is_executable(p))
    }
    fn terminal(&self) -> Option<Terminal> {
        match self.platform {
            Platform::Mac => self
                .executable("osascript")
                .filter(|_| {
                    Path::new("/System/Applications/Utilities/Terminal.app").is_dir()
                        || Path::new("/Applications/Utilities/Terminal.app").is_dir()
                })
                .map(Terminal::Mac),
            Platform::Windows => self.executable("conhost").map(Terminal::Windows),
            Platform::Linux => LINUX_TERMINALS.iter().find_map(|spec| {
                self.executable(spec.command)
                    .map(|executable| Terminal::Linux { executable, spec })
            }),
        }
    }
    fn discover(&self) -> Vec<Installed> {
        let terminal = self.terminal();
        let mut found = Vec::new();
        for spec in SPECS {
            if spec.terminal && terminal.is_none() {
                continue;
            }
            let executable = self
                .executable(spec.command)
                .or_else(|| {
                    let relative = match self.platform {
                        Platform::Mac => spec.mac_app,
                        Platform::Windows => spec.windows_app,
                        Platform::Linux => "",
                    };
                    if !relative.is_empty() {
                        self.roots
                            .iter()
                            .map(|p| p.join(relative))
                            .find(|p| is_executable(p))
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    if self.platform != Platform::Windows || spec.id != "vim" {
                        return None;
                    }
                    self.roots.iter().find_map(|root| {
                        let versions = std::fs::read_dir(root.join("Vim")).ok()?;
                        versions
                            .filter_map(std::result::Result::ok)
                            .filter(|entry| {
                                let name = entry.file_name();
                                let name = name.to_string_lossy();
                                name.strip_prefix("vim").is_some_and(|suffix| {
                                    !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())
                                })
                            })
                            .map(|entry| entry.path().join("vim.exe"))
                            .find(|path| is_executable(path))
                    })
                })
                .or_else(|| {
                    if self.platform != Platform::Linux || spec.terminal {
                        return None;
                    }
                    let relative = match spec.id {
                        "vscode" => "code/bin/code",
                        "cursor" => "cursor/cursor",
                        "windsurf" => "windsurf/bin/windsurf",
                        "zed" => "zed/zed",
                        "sublime" => "sublime_text/sublime_text",
                        "lapce" => "lapce/lapce",
                        _ => return None,
                    };
                    self.roots
                        .iter()
                        .map(|p| p.join(relative))
                        .find(|p| is_executable(p))
                });
            if let Some(executable) = executable {
                found.push(Installed {
                    info: EditorInfo {
                        id: spec.id.into(),
                        name: spec.name.into(),
                        command: spec.command.into(),
                    },
                    executable,
                    terminal: if spec.terminal {
                        terminal.clone()
                    } else {
                        None
                    },
                });
            }
        }
        if let Some(terminal) = terminal
            && let Some(shell) = self.executable("sh")
        {
            found.push(Installed {
                info: EditorInfo {
                    id: "terminal".into(),
                    name: "Terminal".into(),
                    command: "terminal".into(),
                },
                executable: shell,
                terminal: Some(terminal),
            });
        }
        if self.platform == Platform::Mac
            && let Some(app) = self
                .roots
                .iter()
                .map(|root| root.join("iTerm.app"))
                .find(|app| is_executable(&app.join("Contents/MacOS/iTerm2")))
            && let Some(executable) = self.executable("osascript")
            && let Some(shell) = self.executable("sh")
        {
            found.push(Installed {
                info: EditorInfo {
                    id: "iterm2".into(),
                    name: "iTerm2".into(),
                    command: "iterm2".into(),
                },
                executable: shell,
                terminal: Some(Terminal::ITerm { executable, app }),
            });
        }
        if self.platform == Platform::Linux {
            found.extend(linux_terminals(|name| self.executable(name)));
        }
        let files = match self.platform {
            Platform::Mac => self.executable("open").map(|p| ("Finder", p)),
            Platform::Windows => self.executable("explorer").map(|p| ("File Explorer", p)),
            Platform::Linux => self
                .executable("xdg-open")
                .or_else(|| self.executable("gio"))
                .map(|p| ("Files", p)),
        };
        if let Some((name, executable)) = files {
            found.push(Installed {
                info: EditorInfo {
                    id: "files".into(),
                    name: name.into(),
                    command: "files".into(),
                },
                executable,
                terminal: None,
            });
        }
        found
    }
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[tauri::command]
pub async fn editors_list() -> Vec<EditorInfo> {
    tauri::async_runtime::spawn_blocking(|| {
        installed_editors().into_iter().map(|e| e.info).collect()
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
pub async fn editors_open(
    pool: tauri::State<'_, Arc<Pool>>,
    machine_id: String,
    editor_id: String,
    path: String,
    terminal_id: Option<String>,
) -> Result<()> {
    let transport = pool
        .machines()
        .into_iter()
        .find(|view| view.machine.id == machine_id)
        .map(|view| view.machine.transport)
        .ok_or_else(|| {
            error(
                ErrorClass::Input,
                "unknown_machine",
                "The machine is no longer registered.",
            )
        })?;
    if matches!(transport, TransportSpec::Mesh { .. }) {
        validate_remote_editor(&editor_id, &path)?;
    }
    let remote = matches!(transport, TransportSpec::Mesh { .. });
    if remote && matches!(editor_id.as_str(), "vim" | "nvim") {
        let result = pool
            .call(
                &machine_id,
                noli_client::ClientCall {
                    command: noli_ui_api::UiCommand::ServerInfo,
                    expected: None,
                },
            )
            .await?;
        if !matches!(result, noli_ui_api::UiCommandResult::ServerInfo(info) if info.terminal_editors.contains(&editor_id))
        {
            return Err(error(
                ErrorClass::Capability,
                "editor_unavailable",
                "This editor is unavailable on the remote server.",
            ));
        }
    }
    let editor = tauri::async_runtime::spawn_blocking(move || {
        let mut catalog = installed_editors();
        let terminal = catalog
            .iter()
            .find(|e| {
                Some(e.info.id.as_str()) == terminal_id.as_deref() && terminal_choice(&e.info.id)
            })
            .or_else(|| catalog.iter().find(|e| e.info.id == "terminal"))
            .or_else(|| catalog.iter().find(|e| e.info.id == "iterm2"))
            .and_then(|e| e.terminal.clone());
        let mut editor = if remote && matches!(editor_id.as_str(), "vim" | "nvim") {
            Installed {
                info: EditorInfo {
                    id: editor_id.clone(),
                    name: editor_id.clone(),
                    command: editor_id.clone(),
                },
                executable: PathBuf::from(&editor_id),
                terminal: terminal.clone(),
            }
        } else {
            let index = catalog
                .iter()
                .position(|e| e.info.id == editor_id)
                .or_else(|| {
                    (editor_id == "terminal")
                        .then(|| catalog.iter().position(|e| e.info.id == "iterm2"))
                        .flatten()
                })
                .ok_or_else(|| {
                    error(
                        ErrorClass::Input,
                        "editor_unavailable",
                        "This editor is not installed or has no usable terminal.",
                    )
                })?;
            catalog.swap_remove(index)
        };
        if editor.terminal.is_some() {
            editor.terminal = terminal;
        }
        Ok::<_, noli_ui_api::UiError>(editor)
    })
    .await
    .map_err(|e| error(ErrorClass::Internal, "editor_task_failed", e.to_string()))??;
    let target = if matches!(transport, TransportSpec::Mesh { .. }) {
        Some(pool.prepare_editor_ssh(&machine_id).await?)
    } else {
        None
    };
    tauri::async_runtime::spawn_blocking(move || {
        let plan = match target {
            Some(target) => remote_launch_plan(&editor, &target.host, &path)?,
            None => local_launch_plan(&editor, &path)?,
        };
        launch(plan)
    })
    .await
    .map_err(|e| error(ErrorClass::Internal, "editor_task_failed", e.to_string()))?
}

#[derive(Debug)]
struct Launch {
    executable: PathBuf,
    args: Vec<OsString>,
    cwd: Option<PathBuf>,
}
fn validate_remote_editor(id: &str, path: &str) -> Result<()> {
    if !matches!(
        id,
        "vscode" | "cursor" | "windsurf" | "zed" | "terminal" | "iterm2" | "vim" | "nvim"
    ) {
        return Err(error(
            ErrorClass::Capability,
            "editor_remote_unsupported",
            "Choose an SSH-capable editor or Terminal for this remote workspace.",
        ));
    }
    if !path.starts_with('/') || path.chars().any(char::is_control) {
        return Err(error(
            ErrorClass::Input,
            "invalid_remote_folder",
            "Choose an absolute remote folder without control characters.",
        ));
    }
    Ok(())
}

fn remote_launch_plan(editor: &Installed, host: &str, path: &str) -> Result<Launch> {
    validate_remote_editor(&editor.info.id, path)?;
    if !host.strip_prefix("noli-").is_some_and(|id| {
        id.len() == 64
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err(error(
            ErrorClass::Internal,
            "invalid_ssh_target",
            "The managed SSH destination is invalid.",
        ));
    }
    if matches!(
        editor.info.id.as_str(),
        "terminal" | "iterm2" | "vim" | "nvim"
    ) {
        let terminal = editor.terminal.as_ref().ok_or_else(|| {
            error(
                ErrorClass::Capability,
                "terminal_unavailable",
                "No supported external terminal is installed.",
            )
        })?;
        // The command is interpreted only by the remote user's shell. No remote
        // path becomes a local cwd, and a failed cd never opens a different folder.
        let command = if matches!(editor.info.id.as_str(), "vim" | "nvim") {
            let command = format!("cd -- {} && exec {} .", shell_quote(path), editor.info.id);
            format!(
                "exec \"${{SHELL:-/bin/sh}}\" -lic {}",
                shell_quote(&command)
            )
        } else {
            format!(
                "cd -- {} && exec \"${{SHELL:-/bin/sh}}\" -l",
                shell_quote(path)
            )
        };
        return terminal_command_plan(
            terminal,
            Path::new("/usr/bin/ssh"),
            &["-t".into(), host.into(), command.into()],
            None,
        );
    }
    // URL setters preserve existing percent escapes; encode raw filesystem
    // bytes ourselves so a literal %2F never becomes a path separator.
    let mut encoded = String::with_capacity(path.len());
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    let args = if editor.info.id == "zed" {
        vec![format!("ssh://noli@{host}{encoded}").into()]
    } else {
        vec![
            "--new-window".into(),
            "--folder-uri".into(),
            format!("vscode-remote://ssh-remote+{host}{encoded}").into(),
        ]
    };
    Ok(Launch {
        executable: editor.executable.clone(),
        args,
        cwd: None,
    })
}

fn local_launch_plan(editor: &Installed, path: &str) -> Result<Launch> {
    if path.contains('\0') {
        return Err(error(
            ErrorClass::Input,
            "invalid_path",
            "A folder path cannot contain NUL.",
        ));
    }
    let folder = Path::new(path);
    let exists = if noli_client::flatpak::active() {
        folder.is_absolute() && flatpak_editors::folder_exists(folder)
    } else {
        folder.is_dir()
    };
    if !folder.is_absolute() || !exists {
        return Err(error(
            ErrorClass::Input,
            "invalid_local_folder",
            "Select an existing absolute local folder.",
        ));
    }
    if matches!(editor.info.id.as_str(), "terminal" | "iterm2") {
        let terminal = editor.terminal.as_ref().ok_or_else(|| {
            error(
                ErrorClass::Capability,
                "terminal_unavailable",
                "No supported external terminal is installed.",
            )
        })?;
        return terminal_command_plan(
            terminal,
            &editor.executable,
            &["-c".into(), "exec \"${SHELL:-/bin/sh}\" -l".into()],
            Some(folder),
        );
    }
    if let Some(terminal) = &editor.terminal {
        return terminal_plan(terminal, &editor.executable, folder);
    }
    let mut plan = Launch {
        executable: editor.executable.clone(),
        args: Vec::new(),
        cwd: None,
    };
    match editor.info.id.as_str() {
        "vscode" | "cursor" | "windsurf" | "sublime" => plan.args.push("--new-window".into()),
        "files" if editor.executable.file_stem().is_some_and(|n| n == "gio") => {
            plan.args.push("open".into())
        }
        _ => {}
    }
    plan.args.push(folder.as_os_str().into());
    Ok(plan)
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}
fn applescript_quote(text: &str) -> String {
    format!(
        "\"{}\"",
        text.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
    )
}
fn terminal_plan(terminal: &Terminal, editor: &Path, folder: &Path) -> Result<Launch> {
    terminal_command_plan(terminal, editor, &[".".into()], Some(folder))
}

fn terminal_command_plan(
    terminal: &Terminal,
    program: &Path,
    arguments: &[OsString],
    cwd: Option<&Path>,
) -> Result<Launch> {
    let mut args: Vec<OsString> = Vec::new();
    let executable = match terminal {
        Terminal::Mac(executable) | Terminal::ITerm { executable, .. } => {
            let quote = |value: &std::ffi::OsStr| {
                value.to_str().map(shell_quote).ok_or_else(|| {
                    error(
                        ErrorClass::Input,
                        "invalid_path",
                        "Terminal arguments must be UTF-8.",
                    )
                })
            };
            let mut script = String::new();
            if let Some(cwd) = cwd {
                script.push_str(&format!("cd -- {} && ", quote(cwd.as_os_str())?));
            }
            script.push_str(&quote(program.as_os_str())?);
            for argument in arguments {
                script.push(' ');
                script.push_str(&quote(argument)?);
            }
            let source = if let Terminal::ITerm { app, .. } = terminal {
                let app = app.to_str().ok_or_else(|| {
                    error(
                        ErrorClass::Input,
                        "invalid_path",
                        "iTerm2 application path must be UTF-8.",
                    )
                })?;
                format!(
                    "tell application {}\nactivate\nset newWindow to (create window with default profile)\ntell current session of newWindow\nwrite text {}\nend tell\nend tell",
                    applescript_quote(app),
                    applescript_quote(&script)
                )
            } else {
                format!(
                    "tell application \"Terminal\"\nactivate\ndo script {}\nend tell",
                    applescript_quote(&script)
                )
            };
            args.extend(["-e".into(), source.into()]);
            executable
        }
        Terminal::Windows(executable) => {
            args.push(program.as_os_str().into());
            args.extend_from_slice(arguments);
            executable
        }
        Terminal::Linux { executable, spec } => {
            args.extend(spec.prefix.iter().map(OsString::from));
            if let (Some(cwd), Some(option)) = (cwd, spec.directory) {
                args.push(option.into());
                if option.ends_with('=') {
                    if let Some(argument) = args.last_mut() {
                        argument.push(cwd);
                    }
                } else {
                    args.push(cwd.as_os_str().into());
                }
            }
            args.push(spec.execute.into());
            if let Some(cwd) = cwd.filter(|_| spec.directory.is_none()) {
                // System alternatives need xterm-compatible argv but have no
                // common cwd flag. Change directory inside the terminal child.
                args.extend([
                    "/bin/sh".into(),
                    "-c".into(),
                    "cd -- \"$1\" && shift && exec \"$@\"".into(),
                    "noli-terminal".into(),
                    cwd.as_os_str().into(),
                ]);
            }
            args.push(program.as_os_str().into());
            args.extend_from_slice(arguments);
            executable
        }
    };
    Ok(Launch {
        executable: executable.clone(),
        args,
        cwd: cwd.map(Path::to_path_buf),
    })
}

fn launch(plan: Launch) -> Result<()> {
    let host = noli_client::flatpak::active();
    let mut command = if host {
        let mut command = noli_client::flatpak::host_command();
        if let Some(cwd) = &plan.cwd {
            command.arg(format!("--directory={}", cwd.display()));
        }
        command.arg(&plan.executable);
        command
    } else {
        Command::new(&plan.executable)
    };
    command
        .args(plan.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if !host && let Some(cwd) = plan.cwd {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if plan
            .executable
            .file_stem()
            .is_some_and(|name| name == "conhost")
        {
            command.creation_flags(0x00000010); // Explicit new, visible console for Vim/Neovim.
        } else {
            command.creation_flags(0x08000000); // Graphical launchers need no auxiliary console.
        }
    }
    let mut child = command.spawn().map_err(|e| {
        error(
            ErrorClass::Internal,
            "editor_launch_failed",
            format!("Could not start the editor: {e}"),
        )
    })?;
    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(error(
                        ErrorClass::Internal,
                        "editor_launch_failed",
                        format!("The editor launcher exited with {status}."),
                    ))
                };
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            outcome => {
                // Always reap, including a failed try_wait. Never block the command
                // for the lifetime of a GUI editor or terminal window.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return outcome.map(|_| ()).map_err(|e| {
                    error(ErrorClass::Internal, "editor_launch_failed", e.to_string())
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("noli-editors-{}", uuid::Uuid::now_v7()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn executable(&self, relative: &str, body: &str) -> PathBuf {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        }
        fn discovery(&self, platform: Platform) -> Discovery {
            Discovery {
                platform,
                path: vec![self.0.join("bin")],
                roots: vec![self.0.join("apps")],
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn installed(id: &str) -> Installed {
        let spec = SPECS.iter().find(|s| s.id == id).unwrap();
        Installed {
            info: EditorInfo {
                id: id.into(),
                name: spec.name.into(),
                command: spec.command.into(),
            },
            executable: PathBuf::from("/installed/editor"),
            terminal: None,
        }
    }
    #[test]
    fn linux_discovery_lists_installed_terminals_and_prefers_system_dispatchers() {
        let fixture = Fixture::new();
        fixture.executable("bin/sh", "fixture");
        fixture.executable("bin/kitty", "fixture");
        fixture.executable("bin/foot", "fixture");
        let discovery = fixture.discovery(Platform::Linux);
        let found = discovery.discover();
        let choices: Vec<_> = found
            .iter()
            .filter(|e| e.info.id.starts_with("terminal:"))
            .map(|e| e.info.id.as_str())
            .collect();
        assert_eq!(choices, ["terminal:kitty", "terminal:foot"]);
        assert!(
            matches!(discovery.terminal(), Some(Terminal::Linux { spec, .. }) if spec.command == "kitty")
        );
        fixture.executable("bin/x-terminal-emulator", "fixture");
        assert!(
            matches!(discovery.terminal(), Some(Terminal::Linux { spec, .. }) if spec.command == "x-terminal-emulator")
        );
        fixture.executable("bin/xdg-terminal-exec", "fixture");
        assert!(
            matches!(discovery.terminal(), Some(Terminal::Linux { spec, .. }) if spec.command == "xdg-terminal-exec")
        );
        std::fs::remove_file(fixture.0.join("bin/xdg-terminal-exec")).unwrap();
        assert!(
            matches!(discovery.terminal(), Some(Terminal::Linux { spec, .. }) if spec.command == "x-terminal-emulator")
        );
    }

    #[test]
    fn system_terminal_child_preserves_cwd_and_literal_arguments() {
        let fixture = Fixture::new();
        let folder = fixture.0.join("quote' ; $(touch INJECTED) 雪");
        std::fs::create_dir(&folder).unwrap();
        let terminal = Terminal::Linux {
            executable: "/terminal".into(),
            spec: &LINUX_TERMINALS[1],
        };
        let payload: OsString = "' ; $(touch INJECTED)\n雪".into();
        let plan = terminal_command_plan(
            &terminal,
            Path::new("/bin/sh"),
            &[
                "-c".into(),
                "pwd -P; printf '%s' \"$1\"".into(),
                "probe".into(),
                payload.clone(),
            ],
            Some(&folder),
        )
        .unwrap();
        // Exercise the actual child command after the dispatcher's -e flag.
        let output = Command::new(&plan.args[1])
            .args(&plan.args[2..])
            .current_dir(&fixture.0)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!(
                "{}\n{}",
                folder.canonicalize().unwrap().display(),
                payload.to_str().unwrap()
            )
        );
        assert!(!fixture.0.join("INJECTED").exists());
        assert!(!folder.join("INJECTED").exists());
    }
    #[test]
    fn iterm_discovery_requires_installed_app_and_mac() {
        let fixture = Fixture::new();
        fixture.executable("bin/sh", "fixture");
        fixture.executable("bin/osascript", "fixture");
        assert!(
            !fixture
                .discovery(Platform::Mac)
                .discover()
                .iter()
                .any(|e| e.info.id == "iterm2")
        );
        fixture.executable("apps/iTerm.app/Contents/MacOS/iTerm2", "fixture");
        assert!(
            fixture
                .discovery(Platform::Mac)
                .discover()
                .iter()
                .any(|e| e.info.id == "iterm2")
        );
        assert!(
            !fixture
                .discovery(Platform::Linux)
                .discover()
                .iter()
                .any(|e| e.info.id == "iterm2")
        );
    }

    #[test]
    fn remote_vim_uses_remote_workspace_and_requested_editor() {
        let host = format!("noli-{}", "a".repeat(64));
        for id in ["vim", "nvim"] {
            let mut editor = installed(id);
            editor.terminal = Some(Terminal::Linux {
                executable: "/xterm".into(),
                spec: LINUX_TERMINALS.last().unwrap(),
            });
            let plan = remote_launch_plan(&editor, &host, "/remote/quote' folder").unwrap();
            assert!(plan.cwd.is_none());
            assert_eq!(
                plan.args[4],
                OsString::from(format!(
                    "exec \"${{SHELL:-/bin/sh}}\" -lic {}",
                    shell_quote(&format!(
                        "cd -- {} && exec {id} .",
                        shell_quote("/remote/quote' folder")
                    ))
                ))
            );
        }
    }
    #[test]
    fn discovery_uses_platform_installations_and_popularity_order() {
        for platform in [Platform::Mac, Platform::Windows, Platform::Linux] {
            let fixture = Fixture::new();
            let (code, cursor, opener) = match platform {
                Platform::Mac => (
                    "apps/Visual Studio Code.app/Contents/Resources/app/bin/code",
                    "apps/Cursor.app/Contents/Resources/app/bin/cursor",
                    "bin/open",
                ),
                Platform::Windows => (
                    "apps/Microsoft VS Code/Code.exe",
                    "apps/cursor/Cursor.exe",
                    "bin/explorer.exe",
                ),
                Platform::Linux => ("apps/code/bin/code", "apps/cursor/cursor", "bin/xdg-open"),
            };
            for path in [cursor, code, opener] {
                fixture.executable(path, "fixture");
            }
            let found = fixture.discovery(platform).discover();
            assert_eq!(
                found.iter().map(|e| e.info.id.as_str()).collect::<Vec<_>>(),
                ["vscode", "cursor", "files"]
            );
            assert_eq!(
                found[2].info.name,
                match platform {
                    Platform::Mac => "Finder",
                    Platform::Windows => "File Explorer",
                    Platform::Linux => "Files",
                }
            );
        }
    }
    #[test]
    fn cli_editor_is_omitted_without_a_terminal() {
        let fixture = Fixture::new();
        fixture.executable("bin/nvim", "fixture");
        assert!(fixture.discovery(Platform::Linux).discover().is_empty());
        fixture.executable("bin/xterm", "fixture");
        let found = fixture.discovery(Platform::Linux).discover();
        assert_eq!(found[0].info.id, "nvim");
        assert!(found[0].terminal.is_some());
    }
    #[cfg(unix)]
    #[test]
    fn non_executable_files_are_not_discovered() {
        let fixture = Fixture::new();
        let path = fixture.executable("bin/code", "fixture");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(fixture.discovery(Platform::Linux).discover().is_empty());
    }
    #[test]
    fn remote_paths_are_encoded_without_local_resolution() {
        let host = format!("noli-{}", "a".repeat(64));
        let path = "/not-local/space #?%2F/雪";
        for id in ["vscode", "cursor", "windsurf", "zed"] {
            let plan = remote_launch_plan(&installed(id), &host, path).unwrap();
            assert!(plan.cwd.is_none());
            let uri = reqwest::Url::parse(plan.args.last().unwrap().to_str().unwrap()).unwrap();
            assert_eq!(uri.path(), "/not-local/space%20%23%3F%252F/%E9%9B%AA");
            assert!(uri.fragment().is_none());
            assert!(uri.query().is_none());
            for invalid in ["relative", "/bad\npath", "/bad\0path"] {
                assert!(remote_launch_plan(&installed(id), &host, invalid).is_err());
            }
        }
        assert!(remote_launch_plan(&installed("vim"), &host, path).is_err());
        assert!(remote_launch_plan(&installed("vscode"), "-oProxyCommand=bad", path).is_err());
    }

    #[test]
    fn remote_terminal_keeps_workspace_in_remote_command() {
        let host = format!("noli-{}", "b".repeat(64));
        let mut editor = installed("vim");
        editor.info.id = "terminal".into();
        editor.terminal = Some(Terminal::Linux {
            executable: "/xterm".into(),
            spec: LINUX_TERMINALS.last().unwrap(),
        });
        let fixture = Fixture::new();
        let folder = fixture.0.join("quote' ; $(touch INJECTED)");
        std::fs::create_dir(&folder).unwrap();
        let plan = remote_launch_plan(&editor, &host, folder.to_str().unwrap()).unwrap();
        assert!(plan.cwd.is_none());
        let mut shell = Command::new("/bin/sh")
            .arg("-c")
            .arg(&plan.args[4])
            .env("SHELL", "/bin/sh")
            .env("HOME", &fixture.0)
            .current_dir(&fixture.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        shell
            .stdin
            .take()
            .unwrap()
            .write_all(b"pwd -P\nexit\n")
            .unwrap();
        let output = shell.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim(),
            folder.canonicalize().unwrap().to_str().unwrap()
        );
        assert!(!fixture.0.join("INJECTED").exists());
    }
    #[test]
    fn local_requires_existing_absolute_directory() {
        assert!(local_launch_plan(&installed("vscode"), ".").is_err());
        let fixture = Fixture::new();
        let file = fixture.executable("file", "fixture");
        assert!(local_launch_plan(&installed("vscode"), file.to_str().unwrap()).is_err());
        assert!(local_launch_plan(&installed("vscode"), fixture.0.to_str().unwrap()).is_ok());
    }
    // Parent runs this alongside the native suite after integration. This
    // exercises production discovery and launches only a controlled executable.
    #[cfg(unix)]
    #[test]
    fn discovery_and_launch_smoke_keeps_injection_path_literal_and_reports_failure() {
        let _installed = Discovery::current().discover();
        let fixture = Fixture::new();
        let folder = fixture.0.join("quote' ; $(touch INJECTED)");
        std::fs::create_dir(&folder).unwrap();
        let output = fixture.0.join("received");
        fixture.executable(
            "bin/code",
            &format!(
                "#!/bin/sh\nprintf '%s' \"$2\" > {}\n",
                shell_quote(output.to_str().unwrap())
            ),
        );
        let mut editor = fixture
            .discovery(Platform::Linux)
            .discover()
            .into_iter()
            .find(|e| e.info.id == "vscode")
            .unwrap();
        launch(local_launch_plan(&editor, folder.to_str().unwrap()).unwrap()).unwrap();
        // Launching a long-running editor is intentionally asynchronous; the
        // fixture may not have written its arguments when launch returns.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if std::fs::read_to_string(&output).ok().as_deref() == folder.to_str() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "editor did not receive the literal workspace path"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!fixture.0.join("INJECTED").exists());
        editor.executable = fixture.0.join("missing-editor");
        assert_eq!(
            launch(local_launch_plan(&editor, folder.to_str().unwrap()).unwrap())
                .unwrap_err()
                .code,
            "editor_launch_failed"
        );
    }
}
