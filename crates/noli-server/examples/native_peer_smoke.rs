//! Run with: cargo run -p noli-server --features snapshot-profile --example native_peer_smoke
//! Browser mode is launched by noli-client Pool as `serve --owner-stdin` with
//! NOLI_NATIVE_PEER_FIXTURE=1, NOLI_SMOKE_ROOT, NOLI_SECRET_STORE=file, and explicit
//! NOLI_SERVER_DIR/NOLI_DATA_DIR inside that disposable root. Its private
//! fixture-control.sock accepts JSON lines; the browser uses real Pool RPC.
#[cfg(feature = "snapshot-profile")]
#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next();
    if mode.as_deref() == Some("serve") {
        if args.next().as_deref() != Some("--owner-stdin") || args.next().is_some() {
            eprintln!("browser fixture requires Pool-owned serve --owner-stdin");
            std::process::exit(2);
        }
        if nix::unistd::getpgrp() != nix::unistd::getpid()
            && let Err(error) = nix::unistd::setpgid(nix::unistd::Pid::from_raw(0), nix::unistd::Pid::from_raw(0))
        {
            eprintln!("browser fixture process group: {error}");
            std::process::exit(2);
        }
        if let Err(error) = noli_server::gateway::replica::native_peer_tests::run_browser_fixture().await {
            eprintln!("browser fixture: {error}");
            std::process::exit(1);
        }
        return;
    }
    let evidence = if mode.as_deref() == Some("--content-faults") {
        noli_server::gateway::replica::native_peer_tests::run_content_fault_smoke().await
    } else {
        noli_server::gateway::replica::native_peer_tests::run_smoke().await
    };
    println!("{evidence}");
}

#[cfg(not(feature = "snapshot-profile"))]
fn main() {
    eprintln!("native_peer_smoke requires --features snapshot-profile");
    std::process::exit(2);
}
