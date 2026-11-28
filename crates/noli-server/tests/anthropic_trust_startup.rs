//! Child-process environment isolation: no mutation of the test runner's env.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::process::Command;

#[test]
fn invalid_explicit_bundle_rejects_real_server_startup() {
    let root = tempfile::tempdir().unwrap();
    for (index, contents) in [None, Some(""), Some("private-content-canary"), Some("-----BEGIN CERTIFICATE-----\nbad\n-----END CERTIFICATE-----")].into_iter().enumerate() {
        let case = root.path().join(index.to_string());
        std::fs::create_dir(&case).unwrap();
        let bundle = case.join("private-path-canary.pem");
        if let Some(contents) = contents { std::fs::write(&bundle, contents).unwrap(); }
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "startup_child", "--nocapture"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &case)
            .env("USERPROFILE", &case)
            .env("XDG_CONFIG_HOME", case.join("config"))
            .env("XDG_DATA_HOME", case.join("data"))
            .env("NOLI_TRUST_STARTUP_CHILD", &case)
            .env("NOLI_ANTHROPIC_CA_CERT", &bundle)
            .output().unwrap();
        assert!(output.status.success(), "child failed: {}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
}

#[test]
fn invalid_transport_configuration_rejects_real_server_startup() {
    let root = tempfile::tempdir().unwrap();
    let cases: &[&[(&str, &str)]] = &[
        &[("NOLI_ANTHROPIC_CLIENT_CERT", "private-path-canary")],
        &[("NOLI_ANTHROPIC_CLIENT_KEY", "private-path-canary")],
        &[("NOLI_ANTHROPIC_CLIENT_KEY_PASSPHRASE", "private-content-canary")],
        &[("NOLI_ANTHROPIC_CLIENT_CERT", "private-path-canary"), ("NOLI_ANTHROPIC_CLIENT_KEY", "private-path-canary")],
        &[("NOLI_ANTHROPIC_PROXY_CLIENT_KEY", "private-path-canary")],
        &[("NOLI_ANTHROPIC_UNIX_SOCKET", "")],
        &[("NOLI_ANTHROPIC_UNIX_SOCKET", "origin.sock"), ("NOLI_ANTHROPIC_PROXY_UNIX_SOCKET", "proxy.sock")],
    ];
    for (index, vars) in cases.iter().enumerate() {
        let case = root.path().join(index.to_string());
        std::fs::create_dir(&case).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "startup_child", "--nocapture"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &case)
            .env("XDG_CONFIG_HOME", case.join("config"))
            .env("XDG_DATA_HOME", case.join("data"))
            .env("NOLI_TRUST_STARTUP_CHILD", &case)
            .env("NOLI_TRANSPORT_STARTUP_ERROR", "1")
            .envs(vars.iter().copied())
            .output().unwrap();
        assert!(output.status.success(), "case {index} failed: {}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
}

#[tokio::test]
async fn startup_child() {
    let Some(root) = std::env::var_os("NOLI_TRUST_STARTUP_CHILD") else { return; };
    let root = std::path::PathBuf::from(root);
    let paths = noli_server::paths::ServerPaths::new(root.join("server"), root.join("data"));
    let socket = paths.socket();
    let result = noli_server::start(noli_server::Config {
        paths,
        secret_store: noli_ui_api::SecretStoreKind::File,
        limits: noli_wire::Limits::DEFAULT,
        agent: None,
    }).await;
    let error = match result {
        Err(error) => error.to_string(),
        Ok(server) => {
            server.shutdown();
            server.wait().await.unwrap();
            panic!("invalid trust did not reject startup");
        }
    };
    let expected = if std::env::var_os("NOLI_TRANSPORT_STARTUP_ERROR").is_some() {
        "Invalid Anthropic transport configuration"
    } else { "NOLI_ANTHROPIC_CA_CERT" };
    assert!(error.contains(expected), "configuration error swallowed: {error}");
    assert!(!error.contains("private-path-canary"));
    assert!(!error.contains("private-content-canary"));
    assert!(!socket.exists(), "invalid configuration published the RPC listener");
}
