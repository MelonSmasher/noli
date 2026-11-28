//! Qualification driver for explicitly marked disposable packaged server roots.
//! This talks to real RPC/Mesh endpoints; it does not provide fixture responses.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use clap::Parser;
use serde::Deserialize;
use noli_ui_api::UiCommand;
use sha2::{Digest, Sha256};

#[derive(Parser)]
struct Args {
    #[arg(long)] root: PathBuf,
    #[arg(long)] run_id: String,
    #[arg(long)] packaged_server: PathBuf,
    #[arg(long)] packaged_sha256: String,
    #[arg(long)] package_archive: PathBuf,
    #[arg(long)] package_member: String,
    #[arg(long)] package_sha256: String,
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Request { command: UiCommand },
    MeshStatus,
    Identity,
    AppIdentity { pid: u32, executable: PathBuf, expected_sha256: String, driver_pid: u32, driver_executable: PathBuf, driver_sha256: String, webdriver_port: u16 },
    RendererIdentity { pid: u32, executable: PathBuf, expected_sha256: String, cdp_port: u16 },
    Disconnect,
    Reconnect,
    Restart { packaged_server: PathBuf, expected_sha256: String },
}
/// Coordinator fleet qualification observes processes with ps/lsof and Unix
/// ownership; it supports Linux and macOS only.
#[cfg(not(unix))]
fn isolated_root(_root: &Path, _run_id: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    Err("Coordinator fleet qualification supports Linux and macOS only.".into())
}

#[cfg(not(unix))]
async fn process_identity(_root: &Path, _pid: u32, _executable: &Path, _expected_sha256: &str) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    Err("Coordinator fleet qualification supports Linux and macOS only.".into())
}

#[cfg(not(unix))]
async fn observation(_program: &str, _args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    Err("Coordinator fleet qualification supports Linux and macOS only.".into())
}

#[cfg(unix)]
fn isolated_root(root: &Path, run_id: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(root)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() || metadata.mode() & 0o077 != 0 {
        return Err("Use an owner-only real disposable directory, not a link.".into());
    }
    let root = root.canonicalize()?;
    if root.to_string_lossy().chars().any(char::is_whitespace) {
        return Err("Process environment observations require a whitespace-free disposable root.".into());
    }
    if uuid::Uuid::parse_str(run_id).is_err()
        || root.file_name().and_then(|name| name.to_str()) != Some(format!("noli-task-coordination-{run_id}").as_str()) {
        return Err("Use the exact disposable qualification root and run ID.".into());
    }
    let parent = root.parent().ok_or("Missing disposable parent.")?;
    let temporary = std::env::temp_dir().canonicalize()?;
    let tmp = Path::new("/tmp").canonicalize()?;
    if parent != temporary && parent != tmp { return Err("Qualification roots must be direct children of a temporary directory.".into()); }
    // Validate all existing objects, not just the top-level parents. Packaged
    // startup chmods state/logs and opens server.log and omp-cleanup.lock.
    // A hard link can redirect writes just as a symbolic link can.
    contained_tree(&root, metadata.uid())?;
    if std::fs::read_to_string(root.join(".noli-task-coordination-qualification"))?.trim() != run_id {
        return Err("The disposable-root authorization marker does not match.".into());
    }
    for child in ["state", "data"] {
        if !root.join(child).is_dir() { return Err("Prepare actual state/data directories first.".into()); }
    }
    for entry in ["state/logs", "state/logs/server.log", "data/omp-cleanup.lock", "state/server.pid", "state/server.lock", "state/server-id", "state/secrets.json", "data/noli.db", "data/noli.db-wal", "data/noli.db-shm", "data/machines.json"] {
        match std::fs::symlink_metadata(root.join(entry)) {
            Ok(metadata) if (entry == "state/logs" && metadata.is_dir()) || (entry != "state/logs" && metadata.is_file()) => {},
            Ok(_) => return Err(format!("Unexpected startup object type: {entry}").into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(error.into()),
        }
    }
    Ok(root)
}

#[cfg(unix)]
fn contained_tree(path: &Path, owner: u32) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || metadata.uid() != owner || metadata.mode() & 0o022 != 0
        || (metadata.is_file() && metadata.nlink() != 1)
        || !(metadata.is_file() || metadata.is_dir() || metadata.file_type().is_socket()) {
        return Err(format!("Disposable object is redirected, shared, unowned or unsupported: {}", path.display()).into());
    }
    if path.canonicalize()? != path { return Err("Disposable ancestors must not redirect.".into()); }
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)? { contained_tree(&entry?.path(), owner)?; }
    }
    Ok(())
}

fn file_sha256(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 { break; }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(unix)]
async fn observation(program: &str, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let executable = match program {
        "ps" => "/bin/ps",
        "lsof" => if cfg!(target_os = "macos") { "/usr/sbin/lsof" } else { "/usr/bin/lsof" },
        _ => return Err("Unsupported identity observer.".into()),
    };
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), tokio::process::Command::new(executable).args(args).env("LC_ALL", "C").kill_on_drop(true).output()).await??;
    if !output.status.success() { return Err(format!("Required OS observation {program} failed: {}", output.status).into()); }
    Ok(String::from_utf8(output.stdout)?)
}

#[cfg(unix)]
async fn process_identity(root: &Path, pid: u32, executable: &Path, expected_sha256: &str) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let executable = executable.canonicalize()?;
    if pid <= 1 || !executable.starts_with(root) || file_sha256(&executable)? != expected_sha256 {
        return Err("Actual executable must match retained package bytes inside the marked root.".into());
    }
    let pid_text = pid.to_string();
    use std::os::unix::fs::MetadataExt;
    let owner: u32 = observation("ps", &["-p", &pid_text, "-o", "uid="]).await?.trim().parse()?;
    if owner != std::fs::metadata(root)?.uid() { return Err("Observed process does not belong to the disposable root owner.".into()); }
    let birth = observation("ps", &["-p", &pid_text, "-o", "lstart="]).await?;
    #[cfg(target_os = "linux")]
    let actual = std::fs::read_link(format!("/proc/{pid}/exe"))?;
    #[cfg(target_os = "macos")]
    let actual = PathBuf::from(observation("ps", &["-ww", "-p", &pid_text, "-o", "comm="]).await?.trim());
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    compile_error!("Coordinator fleet qualification supports Linux and macOS only.");
    if actual != executable || file_sha256(&actual)? != expected_sha256 {
        return Err("Running executable differs from the retained packaged executable.".into());
    }
    #[cfg(target_os = "macos")]
    {
        // ps names alone are not package proof. Require the kernel-observed
        // executable text object as well, not a manifest or process title.
        let text = observation("lsof", &["-a", "-p", &pid_text, "-d", "txt", "-Fn"]).await?;
        if !text.lines().any(|line| line.strip_prefix('n').is_some_and(|name| name == actual.to_string_lossy())) {
            return Err("The claimed macOS executable is not an observed process text object.".into());
        }
    }
    #[cfg(target_os = "linux")]
    let environment = String::from_utf8(std::fs::read(format!("/proc/{pid}/environ"))?)?.replace('\0', "\n");
    #[cfg(target_os = "macos")]
    let environment = observation("ps", &["eww", "-p", &pid_text, "-o", "command="]).await?;
    // Do not retain a process's raw environment: it can contain credentials.
    for (key, value) in [("HOME", root.to_path_buf()), ("NOLI_SERVER_DIR", root.join("state")), ("NOLI_DATA_DIR", root.join("data"))] {
        let expected = format!("{key}={}", value.display());
        let prefix = format!("{key}=");
        let mut found = environment.split_whitespace().filter(|token| token.starts_with(&prefix));
        if found.next() != Some(expected.as_str()) || found.next().is_some() { return Err(format!("Running process has no unique contained {key} binding.").into()); }
    }
    if cfg!(target_os = "macos") {
        let expected = format!("CFFIXED_USER_HOME={}", root.display());
        let mut found = environment.split_whitespace().filter(|token| token.starts_with("CFFIXED_USER_HOME="));
        if found.next() != Some(expected.as_str()) || found.next().is_some() {
            return Err("macOS native profile requires actual CFFIXED_USER_HOME isolation.".into());
        }
    }
    for key in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "TMPDIR"] {
        let prefix = format!("{key}=");
        for token in environment.split_whitespace().filter_map(|token| token.strip_prefix(&prefix)) {
            if !Path::new(token).canonicalize()?.starts_with(root) { return Err(format!("Running {key} escapes the disposable profile.").into()); }
        }
    }
    if birth != observation("ps", &["-p", &pid_text, "-o", "lstart="]).await? {
        return Err("Process changed during identity observation.".into());
    }
    Ok(serde_json::json!({"pid":pid,"started":birth.trim(),"executable":actual,"executable_sha256":expected_sha256,
        "home":root,"server_dir":root.join("state"),"data_dir":root.join("data"),"os":std::env::consts::OS,"arch":std::env::consts::ARCH}))
}

async fn packaged_identity(args: &Args, root: &Path) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let binary = args.packaged_server.canonicalize()?;
    let archive = args.package_archive.canonicalize()?;
    let archive_sha256 = file_sha256(&archive)?;
    if !archive.starts_with(root) || archive_sha256 != args.package_sha256
        || args.package_member.starts_with('-') || Path::new(&args.package_member).components().any(|part| !matches!(part, std::path::Component::Normal(_) | std::path::Component::CurDir)) {
        return Err("Require contained actual shipped tar archive, exact hash and safe server member.".into());
    }
    // Read package bytes, never extract or execute a supplied preparation script.
    use tokio::io::AsyncReadExt;
    let mut child = tokio::process::Command::new("/usr/bin/tar").arg("-xOf").arg(&archive).arg(&args.package_member)
        .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).kill_on_drop(true).spawn()?;
    let mut stdout = child.stdout.take().ok_or("Missing package byte reader.")?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let status = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let count = stdout.read(&mut buffer).await?;
            if count == 0 { break; }
            digest.update(&buffer[..count]);
        }
        child.wait().await
    }).await??;
    let member_sha256 = format!("{:x}", digest.finalize());
    if !status.success() || member_sha256 != args.packaged_sha256 {
        return Err("Shipped package member does not match the running server bytes.".into());
    }
    let pid: u32 = std::fs::read_to_string(root.join("state/server.pid"))?.trim().parse()?;
    let process = process_identity(root, pid, &binary, &args.packaged_sha256).await?;
    let pid_text = pid.to_string();
    let socket = root.join("state/server.sock");
    let sockets = observation("lsof", &["-a", "-p", &pid_text, "-U", "-Fn"]).await?;
    if !sockets.lines().any(|line| line.strip_prefix('n').is_some_and(|name| name == socket.to_string_lossy() || name.strip_prefix(socket.to_string_lossy().as_ref()).is_some_and(|suffix| suffix.starts_with(' ')))) {
        return Err("PID file is not proof: packaged process must actually own the contained server socket.".into());
    }
    Ok(serde_json::json!({"process":process,"package_archive":archive,"package_sha256":archive_sha256,"package_member":args.package_member,"package_member_sha256":member_sha256,"server_id":std::fs::read_to_string(root.join("state/server-id"))?.trim()}))
}

async fn disposable_projects(connection: &noli_client::ServerConnection, root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let stream = connection.open(noli_ui_api::StreamRequest::Shell { after: None });
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let Some(noli_client::StreamEvent::Items { items }) = stream.next().await else {
                return Err::<(), Box<dyn std::error::Error>>("The isolation snapshot was interrupted; no command was sent.".into());
            };
            for item in items {
                if let noli_ui_api::StreamItem::Shell(noli_ui_api::ShellItem::Snapshot { projects, .. }) = item {
                    for project in projects {
                        let checkout = Path::new(&project.path).canonicalize()?;
                        if !checkout.starts_with(root) || !checkout.join(".git").is_dir()
                            || !checkout.join(".git").canonicalize()?.starts_with(root) {
                            return Err("Use dedicated Git checkouts inside the marked root, never a user checkout or linked worktree.".into());
                        }
                    }
                    return Ok(());
                }
            }
        }
    }).await;
    stream.close();
    outcome?
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let root = isolated_root(&args.root, &args.run_id)?;
    let mut input = String::new();
    use std::io::Read;
    std::io::stdin().take(1024 * 1024 + 1).read_to_string(&mut input)?;
    if input.len() > 1024 * 1024 { return Err("Qualification request is too large.".into()); }
    let action: Action = serde_json::from_str(&input)?;
    let package = packaged_identity(&args, &root).await?;
    let control = noli_mesh::MeshClient::new(root.join("state/mesh.sock"));
    let result = match action {
        Action::Request { command } => {
            let options = noli_client::ConnectOptions::new(noli_wire::ClientInfo { name: "Noli coordinator qualification".into(), version: noli_server::SERVER_VERSION.into(), device: args.run_id.clone(), kind: None });
            let connection = noli_client::ServerConnection::start(noli_client::Machine::this_device(),
                Arc::new(noli_client::LocalSocket::connect_only(root.join("state/server.sock"))), options);
            let mut state = connection.watch();
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                loop {
                    if matches!(connection.state(), noli_client::ConnectionState::Connected { .. }) { return Ok::<_, Box<dyn std::error::Error>>(()); }
                    state.changed().await?;
                }
            }).await??;
            if let noli_client::ConnectionState::Connected { server, .. } = connection.state() {
                if server.server_id != package["server_id"].as_str().ok_or("Missing observed server ID.")? {
                    return Err("Authenticated endpoint does not match the packaged root's server ID.".into());
                }
            } else { return Err("Authenticated connection was lost before preflight.".into()); }
            // The authenticated server, not the input manifest, supplies checkout paths.
            disposable_projects(&connection, &root).await?;
            let outcome = tokio::time::timeout(std::time::Duration::from_secs(180), connection.call_connected(command, None)).await;
            connection.shutdown().await;
            match outcome {
                Ok(Ok(result)) => serde_json::json!({"ok":true,"result":result}),
                Ok(Err(error)) => serde_json::json!({"ok":false,"error":error}),
                Err(_) => serde_json::json!({"ok":false,"error":{"code":"qualification.timeout","message":"Request outcome unknown; it was not replayed."}}),
            }
        },
        Action::MeshStatus => {
            let status = control.status().await?;
            serde_json::json!({"ok":true,"mesh":{"instance_id":status.instance_id,"state":status.state,"servers":status.servers,"controllers":status.controllers}})
        },
        Action::Identity => {
            let options = noli_client::ConnectOptions::new(noli_wire::ClientInfo { name: "Noli package identity qualification".into(), version: noli_server::SERVER_VERSION.into(), device: args.run_id.clone(), kind: None });
            let connection = noli_client::ServerConnection::start(noli_client::Machine::this_device(), Arc::new(noli_client::LocalSocket::connect_only(root.join("state/server.sock"))), options);
            let mut state = connection.watch();
            let authenticated = tokio::time::timeout(std::time::Duration::from_secs(30), async {
                loop {
                    if let noli_client::ConnectionState::Connected { server, session, .. } = connection.state() {
                        if server.server_id != package["server_id"].as_str().ok_or("Missing observed server ID.")? { return Err::<_, Box<dyn std::error::Error>>("Native descriptor does not match the root.".into()); }
                        return Ok(serde_json::json!({"server":server,"session":session}));
                    }
                    state.changed().await?;
                }
            }).await??;
            connection.shutdown().await;
            serde_json::json!({"ok":true,"identity":package,"authenticated":authenticated})
        },
        Action::AppIdentity { pid, executable, expected_sha256, driver_pid, driver_executable, driver_sha256, webdriver_port } => {
            let app = process_identity(&root, pid, &executable, &expected_sha256).await?;
            let driver = process_identity(&root, driver_pid, &driver_executable, &driver_sha256).await?;
            let driver_pid_text = driver_pid.to_string();
            let port = format!("TCP:127.0.0.1:{webdriver_port}");
            let listener = observation("lsof", &["-a", "-p", &driver_pid_text, "-i", &port, "-sTCP:LISTEN", "-Fp"]).await?;
            if !listener.lines().any(|line| line == format!("p{driver_pid}")) { return Err("Native WebDriver does not own its addressed loopback listener.".into()); }
            let mut ancestor = pid;
            let mut lineage = Vec::new();
            while ancestor != driver_pid && ancestor > 1 && lineage.len() < 32 {
                lineage.push(ancestor);
                ancestor = observation("ps", &["-p", &ancestor.to_string(), "-o", "ppid="]).await?.trim().parse()?;
            }
            if ancestor != driver_pid { return Err("Actual native app was not launched by the addressed native WebDriver.".into()); }
            serde_json::json!({"ok":true,"app_identity":app,"native_driver":driver,"lineage":lineage,"webdriver_port":webdriver_port})
        },
        Action::RendererIdentity { pid, executable, expected_sha256, cdp_port } => {
            let browser = process_identity(&root, pid, &executable, &expected_sha256).await?;
            let pid_text = pid.to_string();
            let arguments = observation("ps", &["-ww", "-p", &pid_text, "-o", "args="]).await?;
            let expected = format!("--user-data-dir={}", root.join("renderer-profile").display());
            let mut profiles = arguments.split_whitespace().filter(|argument| argument.starts_with("--user-data-dir"));
            if profiles.next() != Some(expected.as_str()) || profiles.next().is_some() {
                return Err("Renderer regression requires its own actual root-contained browser profile.".into());
            }
            let port = format!("TCP:127.0.0.1:{cdp_port}");
            let listener = observation("lsof", &["-a", "-p", &pid_text, "-i", &port, "-sTCP:LISTEN", "-Fp"]).await?;
            if !listener.lines().any(|line| line == format!("p{pid}")) { return Err("Disposable renderer browser does not own its CDP listener.".into()); }
            serde_json::json!({"ok":true,"renderer_identity":browser,"native_proof":false})
        },
        Action::Disconnect => { control.request(noli_mesh::MeshRequest::Disconnect).await?; serde_json::json!({"ok":true,"disconnected":true}) },
        Action::Reconnect => { control.request(noli_mesh::MeshRequest::Login).await?; serde_json::json!({"ok":true,"reconnect_requested":true}) },
        Action::Restart { packaged_server, expected_sha256 } => {
            let binary = packaged_server.canonicalize()?;
            if binary != args.packaged_server.canonicalize()? || expected_sha256 != args.packaged_sha256 {
                return Err("Restart must use the same initially observed packaged server.".into());
            }
            for command in ["stop", "start"] {
                isolated_root(&root, &args.run_id)?;
                let mut process = tokio::process::Command::new(&binary);
                process.arg(command);
                if command == "start" { process.args(["--secret-store", "file"]); }
                let output = process.env_clear().env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                    .env("NOLI_SERVER_DIR", root.join("state")).env("NOLI_DATA_DIR", root.join("data"))
                    .env("CFFIXED_USER_HOME", &root).env("XDG_STATE_HOME", root.join("state"))
                    .env("HOME", &root).env("TMPDIR", root.join("tmp"))
                    .env("XDG_CONFIG_HOME", root.join("config")).env("XDG_DATA_HOME", root.join("data"))
                    .env("XDG_CACHE_HOME", root.join("cache")).env("NOLI_SECRET_STORE", "file").kill_on_drop(true).output().await?;
                if !output.status.success() { return Err(format!("Packaged server {command} failed with {}.", output.status).into()); }
            }
            let restarted_identity = packaged_identity(&args, &root).await?;
            serde_json::json!({"ok":true,"restarted":true,"identity":restarted_identity})
        },
    };
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}
