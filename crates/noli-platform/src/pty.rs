//! Pseudo consoles for terminals on Windows (ConPTY). Unix terminals use
//! `portable-pty` in the server.
//!
//! The shell starts suspended, joins a new kill-on-close Job Object, then
//! resumes, so [`ConsoleProcess::kill`] and dropping it end everything the
//! shell started, never only the shell. The console is created without
//! flags: it never asks the terminal for the cursor position before drawing,
//! and input stays plain VT, so a Ctrl+C byte (`0x03`) reaches the shell as
//! an interrupt.
//!
//! Closing a [`PseudoConsole`] waits (before Windows 11 24H2) until its last
//! output has been read, so keep reading the output until end of file while
//! it closes.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::OwnedHandle;
use std::path::{Path, PathBuf};

/// A pseudo console. Dropping it closes the console and ends the processes
/// still attached to it.
#[derive(Debug)]
pub struct PseudoConsole(crate::windows::PseudoConsole);

/// A process attached to a pseudo console, in its own Job Object.
#[derive(Debug)]
pub struct ConsoleProcess {
    job: crate::windows::Job,
    process: OwnedHandle,
    pid: u32,
}

/// Opens a pseudo console of `cols` × `rows` and returns it with this side
/// of its pipes: the input to write the terminal's keys to, and the output
/// to read what the console draws.
pub fn open(cols: u16, rows: u16) -> io::Result<(PseudoConsole, File, File)> {
    let (console, input, output) = crate::windows::PseudoConsole::open(cols, rows)?;
    Ok((PseudoConsole(console), input, output))
}

impl PseudoConsole {
    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.0.resize(cols, rows)
    }

    /// Starts `program` (an absolute path) with `args` in `cwd`, attached to
    /// this console. Its environment is this process's, with `env` set on
    /// top (names compare case-insensitively, as Windows does).
    pub fn spawn(&self, program: &Path, args: &[&OsStr], cwd: &Path, env: &[(&OsStr, &OsStr)]) -> io::Result<ConsoleProcess> {
        if !program.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the console program must be an absolute path"));
        }
        let command_line = command_line(program, args)?;
        let environment = environment_block(std::env::vars_os(), env)?;
        let (job, process, pid) = self.0.spawn(program, &command_line, &environment, cwd)?;
        Ok(ConsoleProcess { job, process, pid })
    }
}

impl ConsoleProcess {
    pub fn id(&self) -> u32 {
        self.pid
    }

    /// The exit code once the process has exited.
    pub fn try_wait(&mut self) -> io::Result<Option<u32>> {
        crate::windows::exit_code(&self.process)
    }

    /// Blocks until the process exits.
    pub fn wait(&mut self) -> io::Result<u32> {
        crate::windows::wait_exit(&self.process)
    }

    /// Ends the process and everything it started.
    pub fn kill(&mut self) -> io::Result<()> {
        self.job.terminate(crate::process::TERMINATED_EXIT_CODE)
    }

    /// IDs of the processes in its job: it and its descendants.
    pub fn process_ids(&self) -> io::Result<Vec<u32>> {
        self.job.process_ids()
    }
}

/// The shell a Windows terminal starts: PowerShell 7 (`pwsh.exe`) when it is
/// on `path`, else Windows PowerShell, else `%ComSpec%` (`cmd.exe`).
pub fn default_shell(path: Option<&OsStr>) -> Option<PathBuf> {
    let found = path
        .into_iter()
        .flat_map(std::env::split_paths)
        .find_map(|directory| crate::fs::executable_in(&directory, "pwsh.exe"));
    let system = std::env::var_os("SystemRoot").map(PathBuf::from);
    let powershell = system.as_ref().map(|root| root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
    let comspec = std::env::var_os("ComSpec").map(PathBuf::from);
    found
        .into_iter()
        .chain(powershell)
        .chain(comspec)
        .find(|candidate| candidate.is_absolute() && candidate.is_file())
}

/// `program` and `args` quoted as the C runtime parses a command line.
fn command_line(program: &Path, args: &[&OsStr]) -> io::Result<OsString> {
    let program = program.as_os_str();
    // The program name ends at the first quote, so it can't contain one.
    if program.encode_wide().any(|unit| unit == u16::from(b'"')) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the program path contains a quote"));
    }
    let mut line = OsString::from("\"");
    line.push(program);
    line.push("\"");
    for arg in args {
        line.push(" ");
        line.push(quote(arg));
    }
    Ok(line)
}

/// One argument quoted so `CommandLineToArgvW` and the C runtime read it
/// back unchanged: backslashes double only before a quote.
fn quote(arg: &OsStr) -> OsString {
    let units: Vec<u16> = arg.encode_wide().collect();
    let plain = !units.is_empty() && !units.iter().any(|&unit| matches!(unit, 0x20 | 0x09 | 0x0A | 0x0B | 0x22));
    if plain {
        return arg.to_owned();
    }
    let mut quoted: Vec<u16> = vec![u16::from(b'"')];
    let mut backslashes = 0usize;
    for &unit in &units {
        if unit == u16::from(b'\\') {
            backslashes += 1;
            continue;
        }
        let doubled = if unit == u16::from(b'"') { backslashes * 2 + 1 } else { backslashes };
        quoted.extend(std::iter::repeat_n(u16::from(b'\\'), doubled));
        backslashes = 0;
        quoted.push(unit);
    }
    quoted.extend(std::iter::repeat_n(u16::from(b'\\'), backslashes * 2));
    quoted.push(u16::from(b'"'));
    std::os::windows::ffi::OsStringExt::from_wide(&quoted)
}

/// A `CREATE_UNICODE_ENVIRONMENT` block: `inherited` with `overrides` set
/// on top, names compared case-insensitively, sorted case-insensitively as
/// Windows requires, each `NAME=value` NUL-terminated, then a final NUL.
fn environment_block(
    inherited: impl Iterator<Item = (OsString, OsString)>,
    overrides: &[(&OsStr, &OsStr)],
) -> io::Result<Vec<u16>> {
    let upper = |name: &OsStr| name.to_string_lossy().to_uppercase();
    let mut variables: std::collections::BTreeMap<String, (OsString, OsString)> = inherited
        .map(|(name, value)| (upper(&name), (name, value)))
        .collect();
    for (name, value) in overrides {
        variables.insert(upper(name), ((*name).to_owned(), (*value).to_owned()));
    }
    let mut block = Vec::new();
    for (name, value) in variables.values() {
        // A name may start with `=` (the hidden per-drive `=C:` variables)
        // but contain none after that.
        if name.is_empty() || name.encode_wide().skip(1).any(|unit| unit == u16::from(b'=')) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "an environment name contains '='"));
        }
        if name.encode_wide().chain(value.encode_wide()).any(|unit| unit == 0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "an environment variable contains NUL"));
        }
        block.extend(name.encode_wide());
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};

    #[test]
    fn arguments_round_trip_through_the_c_runtime_rules() {
        assert_eq!(quote(OsStr::new("-NoLogo")), "-NoLogo");
        assert_eq!(quote(OsStr::new("a b")), "\"a b\"");
        assert_eq!(quote(OsStr::new(r#"say "hi""#)), r#""say \"hi\"""#);
        assert_eq!(quote(OsStr::new(r"C:\dir\ ")), r#""C:\dir\ ""#);
        assert_eq!(quote(OsStr::new(r"C:\dir with space\")), r#""C:\dir with space\\""#);
        assert_eq!(quote(OsStr::new("")), "\"\"");
        assert_eq!(command_line(Path::new(r"C:\Windows\System32\cmd.exe"), &[OsStr::new("/d")]).unwrap(), r#""C:\Windows\System32\cmd.exe" /d"#);
    }

    #[test]
    fn environment_blocks_override_case_insensitively_and_sort() {
        let inherited = [("Path", "C:\\old"), ("b", "2"), ("A", "1"), ("=C:", "C:\\")]
            .into_iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value)));
        let block = environment_block(inherited, &[(OsStr::new("PATH"), OsStr::new("C:\\new")), (OsStr::new("TERM"), OsStr::new("xterm-256color"))]).unwrap();
        let text = String::from_utf16(&block).unwrap();
        assert_eq!(text, "=C:=C:\\\0A=1\0b=2\0PATH=C:\\new\0TERM=xterm-256color\0\0");
        assert!(environment_block(std::iter::empty(), &[(OsStr::new("A=B"), OsStr::new("x"))]).is_err());
    }

    /// Reads `output` on a thread until `marker` appears, returning all text.
    fn read_until(mut output: File, marker: &'static str) -> std::thread::JoinHandle<(File, String)> {
        std::thread::spawn(move || {
            let mut seen = Vec::new();
            let mut buffer = [0u8; 4096];
            while !String::from_utf8_lossy(&seen).contains(marker) {
                match output.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => seen.extend_from_slice(&buffer[..count]),
                }
            }
            (output, String::from_utf8_lossy(&seen).into_owned())
        })
    }

    /// A real console: a command's output arrives, the shell and what it
    /// started live in one job that kill ends, and closing the console ends
    /// the output.
    #[test]
    fn a_console_runs_a_shell_in_a_job_and_closes_cleanly() {
        let comspec = std::env::var_os("ComSpec").map(PathBuf::from).unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let (console, mut input, output) = open(80, 24).unwrap();
        let mut shell = console
            .spawn(&comspec, &[OsStr::new("/d"), OsStr::new("/q")], cwd.path(), &[(OsStr::new("NOLI_PTY_TEST"), OsStr::new("ok-42"))])
            .unwrap();
        let reader = read_until(output, "ok-42");
        input.write_all(b"echo %NOLI_PTY_TEST%\r\n").unwrap();
        let (output, seen) = reader.join().unwrap();
        assert!(seen.contains("ok-42"), "{seen:?}");
        console.resize(100, 30).unwrap();
        // A descendant the shell starts joins its job.
        input.write_all(b"start /b ping -n 60 127.0.0.1 >nul\r\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let descendant = loop {
            if let Some(&pid) = shell.process_ids().unwrap().iter().find(|&&pid| pid != shell.id()) {
                break pid;
            }
            assert!(Instant::now() < deadline, "the descendant never joined the job");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(shell.try_wait().unwrap(), None);
        shell.kill().unwrap();
        assert_eq!(shell.wait().unwrap(), crate::process::TERMINATED_EXIT_CODE);
        let deadline = Instant::now() + Duration::from_secs(5);
        while crate::process::exists(descendant) {
            assert!(Instant::now() < deadline, "the descendant survived");
            std::thread::sleep(Duration::from_millis(20));
        }
        // Closing the console ends its output once what is left is read.
        let drained = read_until(output, "never printed");
        drop(console);
        drained.join().unwrap();
    }

    #[test]
    fn the_default_shell_exists() {
        let shell = default_shell(std::env::var_os("PATH").as_deref()).unwrap();
        assert!(shell.is_absolute() && shell.is_file(), "{}", shell.display());
    }
}
