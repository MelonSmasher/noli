//! The helper is an app-owned process, not a system Tailscale daemon. Only
//! this ingress accepts its authenticated identity assertion; the ordinary
//! local socket never interprets network-supplied identity headers.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::AsyncReadExt;
use noli_platform::ipc::LocalStream;
use tokio_util::sync::CancellationToken;

use crate::listener::{Listener, PeerIdentity, Transport, UnixSocketListener};
use crate::paths::ServerPaths;

#[derive(Debug)]
pub(crate) struct MeshListener {
    inner: UnixSocketListener,
}

impl MeshListener {
    pub(crate) fn bind(paths: &ServerPaths) -> std::io::Result<Self> {
        Ok(Self {
            inner: UnixSocketListener::bind(&ingress_path(paths))?,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preface {
    version: u32,
    controller_id: String,
}

async fn identity(stream: &mut LocalStream) -> std::io::Result<PeerIdentity> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "invalid mesh ingress identity",
        )
    };
    if noli_platform::ipc::peer(stream)?.user != noli_platform::user::UserId::current()? {
        return Err(invalid());
    }
    // Read exactly the preface, never bytes from the following HTTP request.
    let mut bytes = [0_u8; 1024];
    let mut length = 0;
    loop {
        let byte = stream.read_u8().await?;
        if byte == b'\n' {
            break;
        }
        if length == bytes.len() {
            return Err(invalid());
        }
        bytes[length] = byte;
        length += 1;
    }
    let preface: Preface = serde_json::from_slice(&bytes[..length]).map_err(|_| invalid())?;
    if preface.version != 1
        || preface.controller_id.len() != 64
        || !preface
            .controller_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid());
    }
    Ok(PeerIdentity {
        description: format!("paired application {}", preface.controller_id),
        transport: Transport::Mesh {
            controller_id: preface.controller_id,
        },
        user: None,
    })
}

impl Listener for MeshListener {
    type Io = LocalStream;

    async fn accept(&mut self) -> std::io::Result<(Self::Io, PeerIdentity)> {
        let (mut stream, _) = self.inner.accept().await?;
        let peer = tokio::time::timeout(Duration::from_secs(3), identity(&mut stream))
            .await
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "mesh ingress preface timed out",
                )
            })??;
        Ok((stream, peer))
    }

    fn describe(&self) -> String {
        format!("mesh-ingress:{}", self.inner.path().display())
    }
}

pub(crate) fn ingress_path(paths: &ServerPaths) -> PathBuf {
    paths.dir.join("mesh-ingress.sock")
}
pub fn control_path(paths: &ServerPaths) -> PathBuf {
    paths.dir.join("mesh.sock")
}

/// The packaged helper beside this executable: `noli-mesh` (headless archive)
/// or `noli-mesh-<os>-<arch>` (desktop bundle), with `.exe` on Windows.
fn helper_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("NOLI_MESH_BINARY").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let executable = std::env::current_exe().ok()?;
    helper_candidates(executable.parent()?)
        .into_iter()
        .find(|path| path.is_file())
}

fn helper_candidates(directory: &Path) -> [PathBuf; 2] {
    let os = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    };
    let (arch, suffix) = (std::env::consts::ARCH, std::env::consts::EXE_SUFFIX);
    [
        directory.join(format!("noli-mesh{suffix}")),
        directory.join(format!("noli-mesh-{os}-{arch}{suffix}")),
    ]
}

/// Restart failed helpers without restarting the local server. The helper
/// starts disabled unless the user previously enabled this persistent identity.
/// Its owner pipe is closed before shutdown, so it cannot outlive this server.
pub(crate) async fn supervise(paths: ServerPaths, stop: CancellationToken) {
    let Some(binary) = helper_binary() else {
        tracing::warn!("mesh helper is not packaged; local operation remains available");
        return;
    };
    let name = noli_platform::host::hostname()
        .ok()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_else(|| "noli".to_owned());
    loop {
        if stop.is_cancelled() {
            return;
        }
        let mut command = tokio::process::Command::new(&binary);
        // Noli enrollment is interactive. Never inherit provisioning keys or
        // force-login switches from an unrelated system Tailscale setup.
        for key in [
            "TS_AUTHKEY",
            "TS_AUTH_KEY",
            "TS_CLIENT_SECRET",
            "TS_CLIENT_ID",
            "TS_ID_TOKEN",
            "TS_AUDIENCE",
            "TSNET_FORCE_LOGIN",
        ] {
            command.env_remove(key);
        }
        command
            .arg("serve")
            .arg("--state-dir")
            .arg(paths.data.join("mesh"))
            .arg("--control")
            .arg(control_path(&paths))
            .arg("--ingress")
            .arg(ingress_path(&paths))
            .arg("--name")
            .arg(&name)
            .arg("--owner-stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        match command.spawn() {
            Ok(mut child) => {
                // Child::wait closes child.stdin before waiting. Retain the
                // ownership writer separately until explicit server shutdown.
                let owner = child.stdin.take();
                tokio::select! {
                    _ = stop.cancelled() => {
                        drop(owner);
                        if tokio::time::timeout(Duration::from_secs(5), child.wait()).await.is_err() {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                        }
                        return;
                    }
                    result = child.wait() => {
                        match result {
                            Ok(status) => tracing::warn!(%status, "mesh helper exited; retrying"),
                            Err(_) => tracing::warn!("mesh helper wait failed; retrying"),
                        }
                    }
                }
            }
            Err(_) => tracing::warn!("could not start packaged mesh helper; retrying"),
        }
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
        }
    }
}

/// Only print provider login URLs in response to an explicit local login
/// command; generic status is safe for terminals and support transcripts.
/// Pairings awaiting a decision are also shown as their comparison emoji
/// (noli#328) on stderr, so stdout stays the helper's JSON for scripts.
pub async fn command(paths: &ServerPaths, request: noli_mesh::MeshRequest) -> Result<(), String> {
    let login = matches!(&request, noli_mesh::MeshRequest::Login);
    let status = matches!(&request, noli_mesh::MeshRequest::Status);
    let client = noli_mesh::MeshClient::new(control_path(paths));
    let mut value = client.request(request).await.map_err(|e| {
        format!("mesh: {e}; ensure noli-server is running with its packaged helper")
    })?;
    if !login && let Some(object) = value.as_object_mut() {
        object.remove("auth_url");
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?
    );
    let comparison = crate::mesh_comparison::comparison_text(&value, crate::reactor::now_ms(), 80);
    if !comparison.is_empty() {
        eprint!("\n{comparison}");
    }
    // Best effort: controllers this server refuses while they try to sync (noli#142).
    if status
        && value["controllers"].as_array().is_some_and(|controllers| !controllers.is_empty())
        && let Ok(views) = fleet_replicas(paths, noli_ui_api::gateway::GatewayRequest::FleetReplicas).await
    {
        let refused = refused_text(&views);
        if !refused.is_empty() {
            eprint!("\n{refused}");
        }
    }
    if login {
        // Interactive enrollment URLs can arrive asynchronously from the
        // provider. Wait boundedly without treating enrollment itself as done.
        for _ in 0..60 {
            let status = client.status().await.map_err(|e| e.to_string())?;
            // Terminal for this run: waiting or logging in again only repeats it.
            if status.policy_requires_logs() {
                return Err(status.error.unwrap_or_else(|| {
                    "This tailnet requires Tailscale network flow logs, which Noli never uploads.".into()
                }));
            }
            if let Some(url) = status.auth_url {
                println!("Open this Tailscale enrollment URL in a browser:\n{url}");
                return Ok(());
            }
            if status.state == "online" {
                return Ok(());
            }
            if let Some(error) = status.error {
                return Err(error);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        return Err(
            "Tailscale has not supplied an enrollment URL yet; run mesh login again to continue."
                .into(),
        );
    }
    Ok(())
}

pub(crate) fn remove_socket(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Lists, or as this host changes, which paired peers replicate fleet
/// credentials and settings with this server (noli#205). Talks to the running
/// server over its local socket only, never the Mesh: the server refuses this
/// change from Mesh callers.
pub async fn replica_command(paths: &ServerPaths, change: Option<(String, bool)>) -> Result<(), String> {
    use noli_ui_api::gateway::GatewayRequest;
    let list = change.is_none();
    let request = match change {
        Some((peer, replicate)) => GatewayRequest::FleetReplica { peer, replicate },
        None => GatewayRequest::FleetReplicas,
    };
    let views = fleet_replicas(paths, request).await?;
    println!("{}", serde_json::to_string_pretty(&views).map_err(|e| e.to_string())?);
    let refused = refused_text(&views);
    if list && !refused.is_empty() {
        eprint!("\n{refused}");
    }
    Ok(())
}

async fn fleet_replicas(
    paths: &ServerPaths,
    request: noli_ui_api::gateway::GatewayRequest,
) -> Result<Vec<noli_ui_api::gateway::FleetReplicaView>, String> {
    use noli_ui_api::gateway::GatewayResponse;
    let machine = noli_client::Machine { id: noli_client::THIS_DEVICE.into(), label: "This device".into(),
        name_override: None, hostname: None, transport: noli_client::TransportSpec::Local };
    let connection = noli_client::ServerConnection::start(machine,
        std::sync::Arc::new(noli_client::LocalSocket::connect_only(paths.socket())),
        noli_client::ConnectOptions::new(noli_wire::ClientInfo { name: "noli-server mesh".into(), version: crate::SERVER_VERSION.into(), device: "cli".into(), kind: None }));
    let result = tokio::time::timeout(Duration::from_secs(30),
        connection.call(noli_ui_api::UiCommand::Gateway { request }, None)).await;
    connection.shutdown().await;
    match result {
        Err(_) => Err("mesh: the local server did not answer; ensure noli-server is running".into()),
        Ok(Err(error)) => Err(format!("mesh: {}", error.message)),
        Ok(Ok(noli_ui_api::UiCommandResult::Gateway(GatewayResponse::FleetReplicas(views) | GatewayResponse::FleetReplica(views)))) => Ok(views),
        Ok(Ok(_)) => Err("mesh: the local server returned an unexpected result".into()),
    }
}

/// One line per controller this server refused while it tries to sync the
/// fleet (noli#142), with the command that allows it. Empty when none.
fn refused_text(views: &[noli_ui_api::gateway::FleetReplicaView]) -> String {
    let printable = |text: &str| -> String { text.chars().filter(|c| !c.is_control()).collect() };
    views
        .iter()
        .filter(|view| view.refused && view.basis == noli_ui_api::gateway::FleetReplicaBasis::ControllerOnly)
        .map(|view| format!(
            "{} is trying to sync fleet settings, provider accounts and forge accounts with this server, but it is not allowed. If it is your own computer, allow it: noli-server mesh replica {} --allow\n",
            printable(&view.machine_label),
            printable(&view.peer),
        ))
        .collect()
}

/// `mesh approve --fleet-sync` (noli#142): approves the request, waits for the
/// controller to confirm it, then allows fleet sync for that new grant, so no
/// separate `mesh replica --allow` is needed. Stdout is only the resulting
/// fleet sync views, as `mesh replica` prints them.
pub async fn approve_fleet_sync_command(paths: &ServerPaths, request_id: String) -> Result<(), String> {
    let controller = approve_and_await_grant(paths, &request_id).await?;
    replica_command(paths, Some((controller, true))).await
}

/// Approves an incoming request and returns its controller once its new grant
/// exists. Refused before approving when this host never discovered the
/// requester as a Noli server: phones never sync the fleet. The wait is
/// bounded by the request's own expiry, like `mesh login`'s.
async fn approve_and_await_grant(paths: &ServerPaths, request_id: &str) -> Result<String, String> {
    let client = noli_mesh::MeshClient::new(control_path(paths));
    let unavailable = |e: noli_mesh::MeshError| format!("mesh: {e}; ensure noli-server is running with its packaged helper");
    let status = client.status().await.map_err(unavailable)?;
    let pairing = status.pairings.iter()
        .find(|pairing| pairing.request_id == request_id && pairing.direction == "incoming")
        .cloned()
        .ok_or_else(|| format!("mesh: no incoming pairing request {request_id}; see noli-server mesh status"))?;
    let name: String = pairing.name.chars().filter(|c| !c.is_control()).collect();
    if !crate::mesh_comparison::offers_fleet_sync(&status.peers, &pairing) {
        return Err(format!("mesh: {name} is not a Noli server this device discovered, so it cannot sync the fleet (phones never do). Approve it without --fleet-sync, or run noli-server mesh discover and try again."));
    }
    let controller = pairing.instance_id;
    let previous = grant_generation(&status, &controller).map(str::to_owned);
    client.request(noli_mesh::MeshRequest::PairApprove { request_id: request_id.into() }).await.map_err(unavailable)?;
    eprintln!("Approved. Waiting for {name} to confirm the pairing; fleet sync turns on once it does.");
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let value = client.request(noli_mesh::MeshRequest::Status).await.map_err(unavailable)?;
        if granted(&value, &controller, request_id, previous.as_deref()) {
            return Ok(controller);
        }
        let status: noli_mesh::MeshStatus = serde_json::from_value(value).map_err(|_| unavailable(noli_mesh::MeshError::InvalidResponse))?;
        let waiting = status.pairings.iter().find(|pairing| pairing.request_id == request_id).is_some_and(|pairing| {
            matches!(pairing.state.as_str(), "pending" | "approved" | "complete") && pairing.expires_ms > crate::reactor::now_ms()
        });
        if !waiting {
            return Err(format!("mesh: the pairing with {name} did not complete, so fleet sync stays off. Once it is paired, run: noli-server mesh replica {controller} --allow"));
        }
    }
}

/// The controller's current Mesh grant generation, if it is paired.
fn grant_generation<'a>(status: &'a noli_mesh::MeshStatus, controller: &str) -> Option<&'a str> {
    status.controllers.iter().find(|grant| grant.controller_id == controller).map(|grant| grant.generation.as_str())
}

/// One grant in the helper's status. The pinned Mesh Core also names the
/// pairing request that created it; an older helper leaves that empty.
#[derive(Deserialize)]
struct Grant {
    controller_id: String,
    #[serde(default)]
    generation: String,
    #[serde(default)]
    request_id: String,
}

/// Whether `status` holds the grant `request_id` created for `controller`:
/// that request's own grant when the helper names it (another request's
/// grant never counts), else any generation other than `previous`.
fn granted(status: &serde_json::Value, controller: &str, request_id: &str, previous: Option<&str>) -> bool {
    let grants: Vec<Grant> = status.get("controllers").and_then(|grants| serde_json::from_value(grants.clone()).ok()).unwrap_or_default();
    grants.iter().any(|grant| {
        grant.controller_id == controller
            && !grant.generation.is_empty()
            && if grant.request_id.is_empty() { Some(grant.generation.as_str()) != previous } else { grant.request_id == request_id }
    })
}

/// Exports this server's pairing hint (noli#27): the payload on stdout for
/// scripts, and on stderr the QR code (only to a terminal wide enough for
/// it) with the rest of the headless phone flow. Reads the helper's status
/// only, so it changes no pairing, grant or request; approval stays
/// `mesh approve` on this host.
pub async fn hint_command(paths: &ServerPaths) -> Result<(), String> {
    use std::io::IsTerminal;
    let status = noli_mesh::MeshClient::new(control_path(paths)).status().await.map_err(|e| {
        format!("mesh: {e}; ensure noli-server is running with its packaged helper")
    })?;
    let stderr = std::io::stderr();
    let columns = if stderr.is_terminal() {
        HintTerminal::Columns(terminal_size::terminal_size_of(&stderr).map(|(width, _)| usize::from(width.0)))
    } else {
        HintTerminal::Piped
    };
    let (payload, guide) = hint_output(&status, crate::reactor::now_ms(), columns)?;
    println!("{payload}");
    eprint!("{guide}");
    Ok(())
}

/// Where `mesh hint` would draw its QR code.
#[derive(Debug, Clone, Copy)]
enum HintTerminal {
    Piped,
    /// A terminal, and its width in columns when the system reports one.
    Columns(Option<usize>),
}

/// The payload line and the stderr guide for `mesh hint`. The QR code is
/// drawn only where a whole line fits: a wrapped one can't be scanned.
fn hint_output(status: &noli_mesh::MeshStatus, now_ms: i64, terminal: HintTerminal) -> Result<(String, String), String> {
    let hint = noli_mesh::PairingHint::for_status(status, now_ms).map_err(|e| format!("mesh: {e}"))?;
    let name = hint.name.clone();
    let code = noli_mesh::PairingHintCode::new(hint).map_err(|e| format!("mesh: {e}"))?;
    let needed = code.terminal_columns();
    let qr = match terminal {
        HintTerminal::Columns(Some(columns)) if columns >= needed => format!("\n{}\n", code.terminal()),
        HintTerminal::Columns(Some(columns)) => format!(
            "\nNo QR code is drawn: it needs a terminal {needed} columns wide, and this one is {columns}. Widen it and run mesh hint again, or encode the stdout line as a QR code.\n\n"
        ),
        HintTerminal::Columns(None) => format!(
            "\nNo QR code is drawn: this terminal's width is unknown, and the code needs {needed} columns, so encode the stdout line as a QR code instead.\n\n"
        ),
        HintTerminal::Piped => "\nstderr is not a terminal, so no QR code is drawn: encode the stdout line as one.\n\n".to_owned(),
    };
    let minutes = noli_mesh::PAIRING_HINT_LIFETIME_MS / 60_000;
    let guide = format!(
        "{qr}Scanning the code in Noli Mobile picks {name}. It only selects this server: nothing is paired or granted until you compare and approve here.\n\
         When the phone starts pairing, within its two minutes:\n\
         \x20 noli-server mesh status                  # compare the emoji shown here with the phone's\n\
         \x20 noli-server mesh approve <request-id>    # allow the phone; it then confirms on its side\n\
         \x20 noli-server mesh reject <request-id>     # or refuse it\n\
         This code expires in {minutes} minutes; run mesh hint again for a new one.\n\
         A lost phone is revoked here only: noli-server mesh revoke <controller-id>\n"
    );
    Ok((code.payload, guide))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    /// The names packaging stages: the headless archive's `noli-mesh` and the
    /// desktop bundle's `noli-mesh-<os>-<arch>`, with `.exe` on Windows.
    #[test]
    fn the_helper_is_looked_up_by_the_names_packaging_stages() {
        let names = helper_candidates(Path::new("bundle"))
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned());
        let (os, suffix) = if cfg!(windows) {
            ("windows", ".exe")
        } else if cfg!(target_os = "macos") {
            ("macos", "")
        } else {
            ("linux", "")
        };
        let arch = std::env::consts::ARCH;
        let expected = [
            format!("noli-mesh{suffix}"),
            format!("noli-mesh-{os}-{arch}{suffix}"),
        ];
        assert_eq!(names, expected);
    }

    #[tokio::test]
    async fn mesh_preface_is_required_and_does_not_consume_rpc_bytes() {
        for preface in [
            "GET / HTTP/1.1\r\n".to_owned(),
            "{\"version\":1,\"controller_id\":\"bad\"}\n".to_owned(),
            format!(
                "{{\"version\":2,\"controller_id\":\"{}\"}}\n",
                "a".repeat(64)
            ),
            format!("{}\n", "a".repeat(1025)),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (mut input, mut output) = noli_platform::ipc::pair(&noli_platform::ipc::Endpoint::new(dir.path().join("pair.sock"))).await.unwrap();
            input.write_all(preface.as_bytes()).await.unwrap();
            assert!(identity(&mut output).await.is_err());
        }
        let dir = tempfile::tempdir().unwrap();
        let (mut input, mut output) = noli_platform::ipc::pair(&noli_platform::ipc::Endpoint::new(dir.path().join("pair.sock"))).await.unwrap();
        input
            .write_all(
                format!(
                    "{{\"version\":1,\"controller_id\":\"{}\"}}\nGET /",
                    "a".repeat(64)
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let peer = identity(&mut output).await.unwrap();
        assert_eq!(peer.user, None);
        assert!(matches!(peer.transport, Transport::Mesh { .. }));
        let mut remaining = [0; 5];
        output.read_exact(&mut remaining).await.unwrap();
        assert_eq!(&remaining, b"GET /");
        let grant = crate::auth::Authenticator::for_current_user(std::sync::Arc::new(
            crate::auth::NoTokens,
        )).unwrap()
        .authenticate(&peer, None, 0)
        .unwrap();
        assert_eq!(grant.method, noli_ui_api::AuthMethod::PairedKey);
    }

    /// Answers each control connection with `status` and records the requests.
    fn fake_helper(paths: &ServerPaths, status: serde_json::Value) -> std::sync::Arc<parking_lot::Mutex<Vec<String>>> {
        fake_helper_then(paths, status.clone(), status)
    }

    /// Like [`fake_helper`], but answers `after` once a `pair_approve` arrived.
    fn fake_helper_then(paths: &ServerPaths, before: serde_json::Value, after: serde_json::Value) -> std::sync::Arc<parking_lot::Mutex<Vec<String>>> {
        use tokio::io::AsyncBufReadExt;
        let mut listener = noli_platform::ipc::LocalListener::bind(noli_platform::ipc::Endpoint::new(control_path(paths))).unwrap();
        let requests = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let seen = requests.clone();
        tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                let mut reader = tokio::io::BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                let request: noli_mesh::MeshRequest = serde_json::from_str(&line).unwrap();
                let status = if seen.lock().iter().any(|op| op == "pair_approve") { &after } else { &before };
                seen.lock().push(serde_json::to_value(request).unwrap()["op"].as_str().unwrap().to_owned());
                let mut reply = serde_json::to_vec(&serde_json::json!({"ok": true, "value": status})).unwrap();
                reply.push(b'\n');
                reader.get_mut().write_all(&reply).await.unwrap();
            }
        });
        requests
    }

    /// A status with one incoming request `r1` from the desktop `d…d`.
    fn requested(peers: serde_json::Value, controllers: serde_json::Value, state: &str, expires_ms: i64) -> serde_json::Value {
        let mut status = helper_status("online", "noli-host");
        status["peers"] = peers;
        status["controllers"] = controllers;
        status["pairings"] = serde_json::json!([{"request_id": "r1", "peer_id": "node-desk", "instance_id": "d".repeat(64), "name": "Desk",
            "direction": "incoming", "code": "0000-0000-0000-0000", "state": state, "expires_ms": expires_ms, "error": null}]);
        status
    }

    /// noli#142: `mesh approve --fleet-sync` never approves a requester this
    /// host did not discover as a Noli server (a phone), returns the
    /// controller only once the approved request's own grant exists, and gives
    /// up, with the command for later, when the request expires unconfirmed.
    #[tokio::test]
    async fn fleet_sync_approval_waits_for_the_new_grant_and_never_approves_a_phone() {
        let desk = "d".repeat(64);
        let discovered = serde_json::json!([{"peer_id": "node-desk", "instance_id": desk, "name": "Desk", "online": true, "paired": false}]);
        let grant = |generation: &str, request: &str| serde_json::json!([{"controller_id": desk, "name": "Desk", "created_ms": 0, "generation": generation, "request_id": request}]);
        let later = crate::reactor::now_ms() + 60_000;
        let approved = &["status", "pair_approve", "status"][..];
        let cases = [
            // Undiscovered, as a phone is: only status reaches the helper.
            (requested(serde_json::json!([]), serde_json::json!([]), "pending", later), None, Err("cannot sync the fleet"), &["status"][..]),
            // Paired again: the old grant doesn't count, this request's confirmed one does.
            (requested(discovered.clone(), grant("g1", "r0"), "pending", later), Some(requested(discovered.clone(), grant("g2", "r1"), "complete", later)), Ok(()), approved),
            // A grant another request created never counts; this one expired unconfirmed.
            (requested(discovered.clone(), serde_json::json!([]), "pending", later), Some(requested(discovered.clone(), grant("g2", "r2"), "approved", 1)), Err("did not complete"), approved),
            // An older helper names no request: a new generation counts.
            (requested(discovered.clone(), grant("g1", ""), "pending", later), Some(requested(discovered.clone(), grant("g2", ""), "complete", later)), Ok(()), approved),
        ];
        for (before, after, expected, sent) in cases {
            let dir = tempfile::tempdir().unwrap();
            let paths = ServerPaths::new(dir.path().into(), dir.path().into());
            let requests = fake_helper_then(&paths, before.clone(), after.unwrap_or(before));
            let result = tokio::time::timeout(Duration::from_secs(10), approve_and_await_grant(&paths, "r1")).await.unwrap();
            match expected {
                Ok(()) => assert_eq!(result, Ok(desk.clone())),
                Err(text) => assert!(result.as_ref().is_err_and(|error| error.contains(text)), "{result:?}"),
            }
            assert_eq!(*requests.lock(), sent);
        }
    }

    #[tokio::test]
    async fn login_stops_at_a_flow_log_policy_refusal_with_the_helpers_error() {
        let message = "This tailnet requires Tailscale network flow logs, which need client log uploads. Ask the tailnet admin.";
        for (error, expected) in [
            (serde_json::json!(message), message),
            // A helper that omits its text still must not wait out the login loop.
            (serde_json::Value::Null, "This tailnet requires Tailscale network flow logs, which Noli never uploads."),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let paths = ServerPaths::new(dir.path().into(), dir.path().into());
            let requests = fake_helper(&paths, serde_json::json!({
                "enabled": true, "state": noli_mesh::STATE_POLICY_REQUIRES_LOGS, "auth_url": null, "error": error,
                "instance_id": "a".repeat(64), "name": "noli-host", "peers": [], "servers": [],
                "controllers": [], "pairings": [], "context_api": 1,
            }));
            let result = tokio::time::timeout(Duration::from_secs(5), command(&paths, noli_mesh::MeshRequest::Login))
                .await
                .expect("a policy refusal must not wait for an enrollment URL");
            assert_eq!(result, Err(expected.to_owned()));
            // One login, one status read: no retried login and no polling.
            assert_eq!(*requests.lock(), ["login", "status"]);
        }
    }

    fn helper_status(state: &str, name: &str) -> serde_json::Value {
        serde_json::json!({
            "enabled": true, "state": state, "auth_url": null, "error": null,
            "instance_id": "a".repeat(64), "name": name, "peers": [], "servers": [],
            "controllers": [], "pairings": [], "context_api": 1,
        })
    }

    /// Exporting a hint reads status and nothing else: no pairing, approval
    /// or other trust change reaches the helper. An offline node exports none.
    #[tokio::test]
    async fn hint_export_only_reads_status_and_needs_an_online_node() {
        for (state, ok) in [("online", true), ("needs_login", false), ("starting", false)] {
            let dir = tempfile::tempdir().unwrap();
            let paths = ServerPaths::new(dir.path().into(), dir.path().into());
            let requests = fake_helper(&paths, helper_status(state, "noli-host"));
            let result = hint_command(&paths).await;
            assert_eq!(result.is_ok(), ok, "{state}: {result:?}");
            if !ok {
                assert_eq!(result, Err(format!("mesh: {}", noli_mesh::PairingHintError::Offline)));
            }
            assert_eq!(*requests.lock(), ["status"], "{state}");
        }
    }

    #[test]
    fn hint_output_is_the_payload_and_the_headless_flow() {
        let status: noli_mesh::MeshStatus = serde_json::from_value(helper_status("online", " rack\u{1b}[31m ")).unwrap();
        let now = 1_800_000_000_000;
        let (payload, guide) = hint_output(&status, now, HintTerminal::Columns(Some(200))).unwrap();
        assert_eq!(payload, format!(
            r#"{{"noli_pairing_hint":1,"instance_id":"{}","name":"rack[31m","expires_ms":{}}}"#,
            "a".repeat(64), now + noli_mesh::PAIRING_HINT_LIFETIME_MS,
        ));
        // The display name can't carry a terminal escape; only the QR code's colours do.
        let qr = noli_mesh::PairingHintCode::new(noli_mesh::PairingHint::for_status(&status, now).unwrap()).unwrap().terminal();
        assert_eq!(guide.matches('\x1b').count(), qr.matches('\x1b').count());
        assert!(guide.contains(&qr));
        for step in ["Noli Mobile picks rack[31m", "noli-server mesh status", "noli-server mesh approve <request-id>",
            "within its two minutes", "expires in 10 minutes", "noli-server mesh revoke <controller-id>"] {
            assert!(guide.contains(step), "missing {step:?} in {guide}");
        }
        let (_, piped) = hint_output(&status, now, HintTerminal::Piped).unwrap();
        assert!(!piped.contains('\x1b') && !piped.contains('█'), "{piped}");
        assert!(piped.contains("encode the stdout line"));
    }

    /// A terminal narrower than the code would wrap every line into
    /// something no camera reads: it gets the width it needs instead, and
    /// stdout still carries the payload. Exactly wide enough draws it.
    #[test]
    fn hint_output_never_draws_a_code_the_terminal_would_wrap() {
        // A long name makes a larger code than an 80-column terminal holds.
        for name in ["rack", &"\u{1F600}".repeat(80)] {
            let status: noli_mesh::MeshStatus = serde_json::from_value(helper_status("online", name)).unwrap();
            let now = 1_800_000_000_000;
            let code = noli_mesh::PairingHintCode::new(noli_mesh::PairingHint::for_status(&status, now).unwrap()).unwrap();
            let needed = code.terminal_columns();
            let (fits, drawn) = hint_output(&status, now, HintTerminal::Columns(Some(needed))).unwrap();
            assert!(drawn.contains(&code.terminal()));
            for (terminal, says) in [
                (HintTerminal::Columns(Some(needed - 1)), format!("it needs a terminal {needed} columns wide, and this one is {}", needed - 1)),
                (HintTerminal::Columns(None), format!("this terminal's width is unknown, and the code needs {needed} columns")),
            ] {
                let (payload, guide) = hint_output(&status, now, terminal).unwrap();
                assert_eq!(payload, fits);
                assert!(!guide.contains('\x1b') && !guide.contains('▀') && !guide.contains('█'), "{guide}");
                assert!(guide.contains(&says), "{guide}");
                assert!(guide.contains("encode the stdout line"));
            }
        }
        let large = noli_mesh::PairingHintCode::new(noli_mesh::PairingHint::new(&"a".repeat(64), &"\u{1F600}".repeat(80), 0).unwrap()).unwrap();
        assert!(large.terminal_columns() > 80, "{}", large.terminal_columns());
    }
}
