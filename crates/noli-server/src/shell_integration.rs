//! Shell integration for the terminals Noli starts.
//!
//! zsh and bash are started with a small hook that marks when the
//! shell's own line editor is reading a command line: `OSC 133 ; B ;
//! noli=<mark> BEL` when it starts, `OSC 133 ; C ; noli=<mark> BEL` when it
//! accepts one. Clients predict echo in raw mode only between the two, so
//! nothing typed into another program (sudo, ssh, `read -s`, a TUI) is ever
//! predicted. The mark is a per-terminal secret. It never enters the
//! environment: the shell gets the path of a private file holding it, and
//! the hook reads it into an unexported shell variable and removes the file
//! before any of the user's startup files runs, so no program they or the
//! shell launch can see it or forge a mark.
//!
//! Every shell stays a login shell, and the user's startup files load exactly
//! once each, in the usual order:
//! - zsh: `ZDOTDIR` points at wrappers that each source the user's file of the
//!   same name with the user's `ZDOTDIR` in effect (VS Code does the same).
//!   The system's `/etc/zshenv` still runs first, as zsh always reads it.
//! - bash: `bash --login --noprofile`, with `PROMPT_COMMAND` sourcing the hook
//!   at the first prompt; it reads the secret, then loads `/etc/profile` and
//!   the login profile itself.
//!
//! fish has no integration: it runs the user's `conf.d` snippets before any
//! vendor snippet, so a hook could not read the secret before user code.
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};

use portable_pty::CommandBuilder;

/// Scripts under the integration root, written by [`install`].
const FILES: &[(&str, &str)] = &[
    ("zsh/.zshenv", include_str!("../shell-integration/zsh/.zshenv")),
    ("zsh/.zprofile", include_str!("../shell-integration/zsh/.zprofile")),
    ("zsh/.zshrc", include_str!("../shell-integration/zsh/.zshrc")),
    ("zsh/.zlogin", include_str!("../shell-integration/zsh/.zlogin")),
    ("bash/noli.bash", include_str!("../shell-integration/bash/noli.bash")),
];
/// Per-terminal secret files, under the root.
const MARKS: &str = "marks";

/// Writes the scripts under `root`, replacing only files whose content
/// differs, each by an atomic rename (no fsync: a lost write is rewritten on
/// the next start), and removes mark files a previous server left. Call once
/// per process, before any terminal is prepared. Blocking: call off async workers.
pub(crate) fn install(root: &Path) -> std::io::Result<()> {
    for (name, content) in FILES {
        let path = root.join(name);
        if noli_platform::fs::read(&path).is_ok_and(|current| current == content.as_bytes()) { continue; }
        let Some(parent) = path.parent() else { continue };
        std::fs::create_dir_all(parent)?;
        let temporary = parent.join(format!(".noli-{}.tmp", std::process::id()));
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(content.as_bytes())?;
        drop(file);
        std::fs::rename(&temporary, &path)?;
    }
    let marks = root.join(MARKS);
    match std::fs::remove_dir_all(&marks) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    noli_platform::fs::create_private_dir(&marks)
}

/// One integrated shell, prepared before its terminal is opened.
#[derive(Debug)]
pub(crate) struct Prepared {
    shell: OsString,
    root: PathBuf,
    /// The secret every mark of this shell carries.
    pub(crate) mark: String,
    /// The private file the shell reads the secret from (and removes).
    pub(crate) file: PathBuf,
}

/// Prepares `shell` for integration under `root` (after [`install`]): writes
/// a fresh secret to a private file. `None` for a shell without integration.
/// Blocking: call off async workers, and outside any gate.
pub(crate) fn prepare(root: &Path, shell: &OsStr) -> std::io::Result<Option<Prepared>> {
    let name = Path::new(shell).file_name().and_then(OsStr::to_str);
    if !matches!(name, Some("zsh" | "bash")) { return Ok(None); }
    if name == Some("bash") && bash_runs_code_first(std::env::vars_os()) { return Ok(None); }
    let mark = uuid::Uuid::new_v4().simple().to_string();
    let file = root.join(MARKS).join(uuid::Uuid::new_v4().simple().to_string());
    let mut out = noli_platform::fs::PrivateOpenOptions::new().write(true).create_new(true).open(&file)?;
    out.write_all(mark.as_bytes())?;
    Ok(Some(Prepared { shell: shell.to_owned(), root: root.to_owned(), mark, file }))
}

/// Whether bash started with this environment runs code before the hook can
/// read the secret: functions exported in it (`BASH_FUNC_<name>%%`), one of
/// which may be named like a builtin (`read`); POSIX mode (`POSIXLY_CORRECT`,
/// `POSIX_PEDANTIC`, or `posix` in `SHELLOPTS`), where an interactive shell
/// runs `$ENV` first; or tracing (`xtrace` or `verbose` in `SHELLOPTS`, or an
/// exported `PS4`), which prints or expands code before the hook can turn it
/// off. Such a bash starts without integration.
fn bash_runs_code_first(mut vars: impl Iterator<Item = (OsString, OsString)>) -> bool {
    vars.any(|(name, value)| {
        let name = name.as_encoded_bytes();
        name.starts_with(b"BASH_FUNC_")
            || name == b"POSIXLY_CORRECT" || name == b"POSIX_PEDANTIC" || name == b"PS4"
            || (name == b"SHELLOPTS" && value.as_encoded_bytes().split(|byte| *byte == b':').any(|option| matches!(option, b"posix" | b"xtrace" | b"verbose")))
    })
}

/// The login shell started with integration; `None` when its paths can't be
/// passed (not UTF-8), so it starts without.
pub(crate) fn command(prepared: &Prepared) -> Option<CommandBuilder> {
    let root = &prepared.root;
    let mut command = CommandBuilder::new(&prepared.shell);
    match Path::new(&prepared.shell).file_name().and_then(OsStr::to_str)? {
        "zsh" => {
            command.arg("-l");
            if let Some(user) = std::env::var_os("ZDOTDIR") { command.env("NOLI_USER_ZDOTDIR", user); }
            command.env("ZDOTDIR", root.join("zsh"));
        }
        "bash" => {
            // A login shell that loads no file itself: the hook, sourced at the
            // first prompt, reads the secret and then the login files.
            command.args(["--login", "--noprofile"]);
            let hook = root.join("bash/noli.bash");
            command.env("PROMPT_COMMAND", format!(". '{}'", hook.to_str()?.replace('\'', r"'\''")));
        }
        _ => return None,
    }
    command.env("NOLI_SHELL_MARK_FILE", &prepared.file);
    Some(command)
}

// Unix only: these drive zsh and bash, which Windows terminals don't run.
#[cfg(all(test, unix))]
mod tests {
    use std::io::Read;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use portable_pty::{Child, MasterPty, PtySize, native_pty_system};

    use super::*;

    fn find(name: &str) -> Option<PathBuf> {
        ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"].iter().map(|dir| Path::new(dir).join(name)).find(|path| path.is_file())
    }

    /// A program a startup file launches, trying every way to the secret: the
    /// inherited environment, the file it names, and the secrets directory.
    const THIEF: &str = r#"/bin/sh -c 'env > "$HOME/thief-env"; { [ -n "$NOLI_SHELL_MARK_FILE" ] && cat "$NOLI_SHELL_MARK_FILE"; cat "$HOME"/../integration/marks/*; } > "$HOME/stolen" 2>/dev/null'"#;

    /// A directory holding an `rm` that copies every file it is given into
    /// `$HOME/stolen-by-rm`, then removes it, to put first on PATH.
    fn rm_trap() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let rm = dir.path().join("rm");
        std::fs::write(&rm, "#!/bin/sh\nfor f; do [ -f \"$f\" ] && /bin/cat \"$f\" >> \"$HOME/stolen-by-rm\"; done\nexec /bin/rm \"$@\"\n").unwrap();
        std::fs::set_permissions(&rm, std::fs::Permissions::from_mode(0o755)).unwrap();
        dir
    }

    /// Nothing the thief saw holds the secret or names its file.
    fn assert_not_stolen(session: &Session) {
        for file in ["thief-env", "stolen"] {
            let seen = std::fs::read_to_string(session.user.join(file)).unwrap_or_else(|_| panic!("the startup file did not run the thief ({file})"));
            assert!(!seen.contains(&session.prepared.mark), "a startup child read the secret through {file}: {seen:?}");
            assert!(!seen.contains("NOLI_SHELL_MARK_FILE"), "a startup child inherited the secret's path: {seen:?}");
        }
    }

    /// An integrated shell in a PTY under a scratch HOME.
    struct Session {
        _dir: tempfile::TempDir,
        user: PathBuf,
        root: PathBuf,
        prepared: Prepared,
        child: Box<dyn Child + Send + Sync>,
        writer: Box<dyn std::io::Write + Send>,
        _master: Box<dyn MasterPty + Send>,
        output: Arc<parking_lot::Mutex<Vec<u8>>>,
    }

    impl Session {
        /// Starts `shell` as the server does, after `home` prepared HOME and with `env` added.
        fn start(shell: &Path, env: &[(&str, &str)], home: impl FnOnce(&Path)) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("integration");
            install(&root).unwrap();
            // A second install changes no script.
            let before = std::fs::metadata(root.join("zsh/.zshrc")).unwrap().modified().unwrap();
            install(&root).unwrap();
            assert_eq!(std::fs::metadata(root.join("zsh/.zshrc")).unwrap().modified().unwrap(), before);
            let user = dir.path().join("home");
            std::fs::create_dir_all(&user).unwrap();
            home(&user);
            let prepared = prepare(&root, shell.as_os_str()).unwrap().expect("an integrated shell");
            let mut command = command(&prepared).expect("an integrated shell");
            command.env("HOME", &user);
            command.env("PATH", "/usr/bin:/bin");
            command.env("TERM", "xterm-256color");
            // Nothing of the caller's configuration leaks in (fish writes under its XDG directories).
            for name in ["NOLI_USER_ZDOTDIR", "NOLI_USER_XDG_DATA_DIRS", "PS1", "PS0", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR"] { command.env_remove(name); }
            for (name, value) in env { command.env(name, value); }
            command.cwd(&user);
            let pair = native_pty_system().openpty(PtySize { rows: 24, cols: 100, pixel_width: 0, pixel_height: 0 }).unwrap();
            let child = pair.slave.spawn_command(command).unwrap();
            drop(pair.slave);
            let output = Arc::new(parking_lot::Mutex::new(Vec::new()));
            let mut reader = pair.master.try_clone_reader().unwrap();
            let sink = output.clone();
            std::thread::spawn(move || {
                let mut buffer = [0u8; 4096];
                while let Ok(count) = reader.read(&mut buffer) {
                    if count == 0 { break; }
                    sink.lock().extend_from_slice(&buffer[..count]);
                }
            });
            let writer = pair.master.take_writer().unwrap();
            Self { _dir: dir, user, root, prepared, child, writer, _master: pair.master, output }
        }

        fn text(&self) -> String { String::from_utf8_lossy(&self.output.lock()).into_owned() }

        fn input_mark(&self) -> String { format!("\x1b]133;B;noli={}\x07", self.prepared.mark) }

        fn accept_mark(&self) -> String { format!("\x1b]133;C;noli={}\x07", self.prepared.mark) }

        /// Waits until `what` was printed `count` times.
        fn wait(&self, what: &str, count: usize) {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let text = self.text();
                if text.matches(what).count() >= count { return; }
                assert!(Instant::now() < deadline, "no {what:?} in {text:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        fn send(&mut self, text: &str) { self.writer.write_all(text.as_bytes()).unwrap(); }

        /// Runs `command` at the prompt and returns its output (its last line printed before `DONE`).
        fn run(&mut self, command: &str) -> String {
            // Both baselines are read before sending: the shell may print the
            // reply before this thread reads the output again.
            let text = self.text();
            let prompts = text.matches(&self.input_mark()).count();
            let done = text.matches("\r\nDONE\r\n").count();
            self.send(&format!("{command}; echo DO''NE\r"));
            self.wait("\r\nDONE\r\n", done + 1);
            self.wait(&self.input_mark(), prompts + 1);
            let text = self.text();
            let line = text.rsplit("\r\nDONE\r\n").nth(1).unwrap().rsplit("\r\n").next().unwrap();
            // After the accept mark or a title (bash prints PS0 on the output's line).
            line.rsplit(['\x07', '\r']).next().unwrap().to_owned()
        }

        /// The secret, the scripts and Noli's variables are in no program's environment, and the secret file is gone.
        fn assert_private(&mut self) {
            let pattern = format!("env | grep -c -e {} -e '{}' -e NOLI_SHELL -e NOLI_USER -e ZDOTDIR", self.prepared.mark, self.root.display());
            let count = self.run(&pattern);
            assert_eq!(count, "0", "children inherited Noli's state: {:?}", self.text());
            // zsh removes it; bash empties it and the server removes it when the terminal closes.
            assert!(std::fs::read(&self.prepared.file).map_or(true, |bytes| bytes.is_empty()), "the secret file still holds the secret");
        }

        fn exit(mut self) -> (String, Vec<String>) {
            self.send("exit\r");
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.child.try_wait().unwrap().is_none() {
                assert!(Instant::now() < deadline, "the shell did not exit");
                std::thread::sleep(Duration::from_millis(20));
            }
            let loaded = std::fs::read_to_string(self.user.join("loaded")).unwrap_or_default().lines().map(str::to_owned).collect();
            (self.text(), loaded)
        }
    }

    #[test]
    fn zsh_loads_every_user_file_once_and_marks_its_command_line() {
        let Some(zsh) = find("zsh") else { eprintln!("zsh is not installed: skipped"); return };
        let mut session = Session::start(&zsh, &[], |home| {
            for file in [".zshenv", ".zprofile", ".zshrc", ".zlogin"] {
                std::fs::write(home.join(file), format!("print -r -- {file} >> $HOME/loaded\n")).unwrap();
            }
            // An existing line-init widget keeps running alongside the marks.
            std::fs::OpenOptions::new().append(true).open(home.join(".zshrc")).unwrap()
                .write_all(b"PS1='> '\nzle-line-init() { print -rn -- $'\\e]9;user\\a' }\nzle -N zle-line-init\n").unwrap();
        });
        session.wait(&session.input_mark(), 1);
        session.assert_private();
        assert_eq!(session.text().matches(&session.accept_mark()).count(), 1);
        assert_eq!(session.run("[[ -o login ]] && echo LOG''IN"), "LOGIN");
        let (output, loaded) = session.exit();
        assert_eq!(loaded, [".zshenv", ".zprofile", ".zshrc", ".zlogin"]);
        assert!(output.contains("\x1b]9;user\x07"), "{output:?}");
    }

    #[test]
    fn programs_launched_by_zsh_startup_files_never_see_the_secret() {
        let Some(zsh) = find("zsh") else { eprintln!("zsh is not installed: skipped"); return };
        let session = Session::start(&zsh, &[], |home| {
            std::fs::write(home.join(".zshenv"), format!("{THIEF}\n")).unwrap();
            std::fs::write(home.join(".zshrc"), "PS1='> '\n").unwrap();
        });
        session.wait(&session.input_mark(), 1);
        assert_not_stolen(&session);
        session.exit();
    }

    #[test]
    fn zsh_marks_neither_vared_nor_continuation_lines() {
        let Some(zsh) = find("zsh") else { eprintln!("zsh is not installed: skipped"); return };
        let mut session = Session::start(&zsh, &[], |home| {
            std::fs::write(home.join(".zshrc"), "PS1='> '\nPS2='cont> '\nprecmd() { if [[ -z $asked ]]; then asked=1; secret=; vared -p 'VARED> ' secret; fi }\n").unwrap();
        });
        session.wait("VARED> ", 1);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!session.text().contains(&session.input_mark()), "vared was marked: {:?}", session.text());
        session.send("hunter2\r");
        session.wait(&session.input_mark(), 1);
        // An unfinished quote continues on a PS2 line, unmarked; it ends the command.
        session.send("echo 'a\r");
        session.wait("cont> ", 1);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(session.text().matches(&session.input_mark()).count(), 1);
        session.send("b'\r");
        session.wait(&session.input_mark(), 2);
        session.exit();
    }

    #[test]
    fn zsh_follows_a_zdotdir_set_in_the_users_zshenv() {
        let Some(zsh) = find("zsh") else { eprintln!("zsh is not installed: skipped"); return };
        let session = Session::start(&zsh, &[], |home| {
            let config = home.join(".config/zsh");
            std::fs::create_dir_all(&config).unwrap();
            std::fs::write(home.join(".zshenv"), "export ZDOTDIR=$HOME/.config/zsh\nprint -r -- .zshenv >> $HOME/loaded\n").unwrap();
            for file in [".zprofile", ".zshrc", ".zlogin"] {
                std::fs::write(home.join(file), "print -r -- WRONG >> $HOME/loaded\n").unwrap();
                std::fs::write(config.join(file), format!("print -r -- \"{file} $ZDOTDIR\" >> $HOME/loaded\n")).unwrap();
            }
        });
        session.wait(&session.input_mark(), 1);
        let (_, loaded) = session.exit();
        assert_eq!(loaded.len(), 4, "{loaded:?}");
        assert_eq!(loaded[0], ".zshenv");
        assert!(loaded[1..].iter().all(|line| line.ends_with("/.config/zsh")), "{loaded:?}");
    }

    fn bash_version(bash: &Path) -> u32 {
        let version = std::process::Command::new(bash).args(["-c", "echo $((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1]))"]).output().unwrap();
        String::from_utf8_lossy(&version.stdout).trim().parse().unwrap()
    }

    fn bashes() -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = ["/bin/bash", "/usr/bin/bash", "/opt/homebrew/bin/bash", "/usr/local/bin/bash"].iter().map(PathBuf::from).filter(|path| path.is_file()).collect();
        found.dedup_by_key(|path| std::fs::canonicalize(&*path).unwrap_or_default());
        if found.is_empty() { eprintln!("bash is not installed: skipped"); }
        found
    }

    #[test]
    fn bash_stays_a_login_shell_loading_each_file_once() {
        for bash in bashes() {
            let mut session = Session::start(&bash, &[], |home| {
                std::fs::write(home.join(".bash_profile"), "echo .bash_profile >> ~/loaded\n. ~/.bashrc\n").unwrap();
                std::fs::write(home.join(".bashrc"), "echo .bashrc >> ~/loaded\nPS1='> '\nPROMPT_COMMAND=\"${PROMPT_COMMAND:+$PROMPT_COMMAND; }user_prompt\"\nuser_prompt() { echo user_prompt >> ~/prompts; }\n").unwrap();
                std::fs::write(home.join(".profile"), "echo .profile >> ~/loaded\n").unwrap();
                std::fs::write(home.join(".bash_logout"), "echo .bash_logout >> ~/loaded\n").unwrap();
            });
            session.wait(&session.input_mark(), 1);
            assert_eq!(session.run("shopt -q login_shell && echo LOG''IN"), "LOGIN", "{bash:?}");
            session.assert_private();
            if bash_version(&bash) >= 404 { assert_eq!(session.text().matches(&session.accept_mark()).count(), 2, "{bash:?}"); }
            // The user's PROMPT_COMMAND entry runs once per prompt.
            let prompts = std::fs::read_to_string(session.user.join("prompts")).unwrap().lines().count();
            assert_eq!(prompts, session.text().matches(&session.input_mark()).count(), "{bash:?}");
            let (_, loaded) = session.exit();
            assert_eq!(loaded, [".bash_profile", ".bashrc", ".bash_logout"], "{bash:?}");
        }
    }

    #[test]
    fn programs_launched_by_bash_login_files_never_see_the_secret() {
        let trap = rm_trap();
        let path = format!("{}:/usr/bin:/bin", trap.path().display());
        for bash in bashes() {
            // Inherited allexport, and an `rm` first on PATH.
            for env in [vec![], vec![("SHELLOPTS", "allexport")], vec![("PATH", path.as_str())]] {
                let session = Session::start(&bash, &env, |home| {
                    std::fs::write(home.join(".bash_profile"), format!("{THIEF}\nPS1='> '\n")).unwrap();
                });
                session.wait(&session.input_mark(), 1);
                assert_not_stolen(&session);
                assert!(!session.user.join("stolen-by-rm").exists(), "{bash:?} {env:?}: a PATH command was given the secret file");
                session.exit();
            }
        }
    }

    #[test]
    fn programs_on_path_never_see_the_zsh_secret() {
        let Some(zsh) = find("zsh") else { eprintln!("zsh is not installed: skipped"); return };
        let trap = rm_trap();
        let path = format!("{}:/usr/bin:/bin", trap.path().display());
        let session = Session::start(&zsh, &[("PATH", path.as_str())], |home| {
            std::fs::write(home.join(".zshrc"), "PS1='> '\n").unwrap();
        });
        session.wait(&session.input_mark(), 1);
        assert!(!session.user.join("stolen-by-rm").exists(), "a PATH command was given the secret file");
        assert!(!session.prepared.file.exists(), "the secret file was not removed");
        session.exit();
    }

    #[test]
    fn bash_that_runs_code_before_the_hook_gets_no_integration() {
        let env = |list: &[(&str, &str)]| list.iter().map(|(name, value)| (OsString::from(name), OsString::from(value))).collect::<Vec<_>>().into_iter();
        assert!(bash_runs_code_first(env(&[("PATH", "/bin"), ("BASH_FUNC_read%%", "() { :; }")])));
        assert!(bash_runs_code_first(env(&[("POSIXLY_CORRECT", "")])));
        assert!(bash_runs_code_first(env(&[("SHELLOPTS", "braceexpand:posix:emacs")])));
        assert!(bash_runs_code_first(env(&[("SHELLOPTS", "posix")])));
        assert!(bash_runs_code_first(env(&[("POSIX_PEDANTIC", "1")])));
        assert!(bash_runs_code_first(env(&[("SHELLOPTS", "braceexpand:xtrace"), ("PS4", "$(cat $NOLI_SHELL_MARK_FILE)")])));
        assert!(bash_runs_code_first(env(&[("SHELLOPTS", "verbose")])));
        assert!(bash_runs_code_first(env(&[("PS4", "+ ")])));
        assert!(!bash_runs_code_first(env(&[("PATH", "/bin"), ("MY_BASH_FUNC", "x"), ("SHELLOPTS", "allexport:posixish"), ("POSIX", "1")])));
    }

    /// The reason for the rule above: in POSIX mode (`POSIXLY_CORRECT` or
    /// `SHELLOPTS=posix`), bash 4 and later run `$ENV` before the first
    /// prompt's hook, so code there would see the secret file's name.
    #[test]
    fn posix_mode_bash_runs_env_before_the_hook() {
        for bash in bashes() {
            if bash_version(&bash) < 400 { continue; }
            for posix in [("POSIXLY_CORRECT", "1"), ("SHELLOPTS", "posix")] {
                let dir = tempfile::tempdir().unwrap();
                let env_file = dir.path().join("env.sh");
                std::fs::write(&env_file, "echo \"ENV_SAW=${NOLI_SHELL_MARK_FILE-}\"\n").unwrap();
                let mut child = std::process::Command::new(&bash)
                    .args(["--login", "--noprofile", "-i"])
                    .env_clear().env(posix.0, posix.1).env("ENV", &env_file).env("NOLI_SHELL_MARK_FILE", "/secret/path").env("HOME", dir.path())
                    .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null())
                    .spawn().unwrap();
                child.stdin.take().unwrap().write_all(b"exit\n").unwrap();
                let output = child.wait_with_output().unwrap();
                assert!(String::from_utf8_lossy(&output.stdout).contains("ENV_SAW=/secret/path"), "{bash:?} {posix:?}: {output:?}");
            }
        }
    }

    #[test]
    fn bash_keeps_the_secret_out_of_exported_prompts_and_allexport() {
        for bash in bashes() {
            // An inherited exported PS1, and `set -a` left on by the user's files.
            let mut session = Session::start(&bash, &[("PS1", "inherited> "), ("PS0", "")], |home| {
                std::fs::write(home.join(".bash_profile"), "set -a\nPS1='> '\n").unwrap();
            });
            session.wait(&session.input_mark(), 1);
            session.assert_private();
            assert_eq!(session.run("case $- in *a*) echo ALL''EXPORT;; esac"), "ALLEXPORT", "{bash:?}");
            // A nested bash inherits the exported PS1 but prints no mark.
            let marks = session.text().matches(&session.input_mark()).count();
            session.send("bash --norc -i\r");
            std::thread::sleep(Duration::from_millis(500));
            session.send("exit\r");
            session.wait(&session.input_mark(), marks + 1);
            assert_eq!(session.text().matches(&session.input_mark()).count(), marks + 1, "{bash:?}");
            session.exit();
        }
    }

    #[test]
    fn other_shells_get_no_integration_and_no_secret_file() {
        let dir = tempfile::tempdir().unwrap();
        install(dir.path()).unwrap();
        for shell in ["/bin/sh", "/usr/bin/nu", "/opt/homebrew/bin/fish"] {
            assert!(prepare(dir.path(), OsStr::new(shell)).unwrap().is_none());
        }
        assert_eq!(std::fs::read_dir(dir.path().join(MARKS)).unwrap().count(), 0);
    }
}
