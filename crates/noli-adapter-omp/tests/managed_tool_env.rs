//! Opt-in real CLI/worker smoke through the production managed launcher.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use noli_adapter_omp::{LaunchCommand, Launcher, LocalLauncher, ProfileLauncher};
use std::{path::PathBuf, sync::Arc, time::Duration};

#[tokio::test]
#[ignore = "requires NOLI_TEST_OMP_SDK and NOLI_TEST_BUN"]
async fn managed_cli_tool_environment() {
    let home = tempfile::tempdir().unwrap();
    let output = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "managed_cli_tool_environment_worker",
            "--nocapture",
        ])
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env(
            "NOLI_TEST_OMP_SDK",
            std::env::var_os("NOLI_TEST_OMP_SDK").unwrap(),
        )
        .env("NOLI_TEST_BUN", std::env::var_os("NOLI_TEST_BUN").unwrap())
        .env("GITLAB_TOKEN", "inherited-model-canary")
        .env("OPENAI_API_KEY", "inherited-model-canary")
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "isolated managed CLI regression failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    println!("MANAGED_TOOL_ENV_OK");
}

#[tokio::test]
#[ignore = "internal isolated worker; invoke managed_cli_tool_environment"]
async fn managed_cli_tool_environment_worker() {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let sdk = PathBuf::from(std::env::var_os("NOLI_TEST_OMP_SDK").unwrap());
    let root = home.join("private");
    let agent = root.join("profiles/tool-env/agent");
    let project = home.join("project");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(agent.join("noli-empty.yml"), "{}\n").unwrap();
    std::fs::write(
        agent.join("config.yml"),
        "bash:\n  direnv: off\npower:\n  sleepPrevention: off\n",
    )
    .unwrap();
    std::fs::write(agent.join("models.yml"), "providers:\n  custom:\n    apiKey: CUSTOM_MODEL_KEY\n    headers:\n      x-auth: CUSTOM_HEADER_KEY\n  noli-openai-chat:\n    apiKey: PRIVATE_COLLISION_KEY\n    headers:\n      x-auth: PRIVATE_COLLISION_HEADER\n").unwrap();
    let extension = home.join("probe.ts");
    std::fs::write(&extension, include_str!("managed-tool-env.ts")).unwrap();
    let launcher = ProfileLauncher {
        launcher: Arc::new(LocalLauncher::default()),
        binary: PathBuf::from(std::env::var_os("NOLI_TEST_BUN").unwrap()),
        sdk_root: sdk,
        root: root.clone(),
        profile: "tool-env".into(),
        config_files: vec![],
        tool_path: None,
        sdk: false,
    };
    let canary = "PI_COMPILED=true\nOPENAI_API_KEY=dotenv-model-canary\nGITLAB_TOKEN=dotenv-model-canary\nHF_TOKEN=dotenv-model-canary\nAWS_ACCESS_KEY_ID=dotenv-model-canary\nAWS_SECRET_ACCESS_KEY=dotenv-model-canary\nCUSTOM_MODEL_KEY=dotenv-model-canary\nCUSTOM_HEADER_KEY=dotenv-model-canary\nPRIVATE_COLLISION_KEY=dotenv-model-canary\nPRIVATE_COLLISION_HEADER=dotenv-model-canary\nOMP_AUTH_BROKER_URL=http://127.0.0.1:9\nOMP_AUTH_BROKER_TOKEN=dotenv-model-canary\n";
    for (kind, source) in [
        ("home", home.join(".env")),
        ("config", root.join("profiles/tool-env/.env")),
        ("agent", agent.join(".env")),
        ("project", project.join(".env")),
    ] {
        let canary = canary.replace(
            "dotenv-model-canary",
            &format!("dotenv-model-canary-{kind}"),
        );
        std::fs::write(&source, &canary).unwrap();
        let child = launcher
            .launch(LaunchCommand {
                binary: None,
                args: vec![
                    "--mode".into(),
                    "rpc-ui".into(),
                    "--no-session".into(),
                    "--no-skills".into(),
                    "--no-rules".into(),
                    "--no-lsp".into(),
                    "--no-prewalk".into(),
                    "--no-extensions".into(),
                    "--extension".into(),
                    extension.to_string_lossy().into_owned(),
                ],
                working_dir: project.clone(),
                env: vec![("NOLI_TEST_ENV_SOURCE".into(), kind.into())],
                env_remove: vec![],
            })
            .await
            .unwrap();
        let output = tokio::time::timeout(Duration::from_secs(90), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            output.status.success(),
            "managed CLI probe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("NATIVE_TOOL_ENV_OK"),
            "probe did not finish: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        for secret in [
            b"dotenv-model-canary".as_slice(),
            b"inherited-model-canary".as_slice(),
        ] {
            assert!(
                !output
                    .stdout
                    .windows(secret.len())
                    .any(|part| part == secret)
            );
            assert!(
                !output
                    .stderr
                    .windows(secret.len())
                    .any(|part| part == secret)
            );
        }
        assert_eq!(std::fs::read_to_string(&source).unwrap(), canary);
        std::fs::remove_file(source).unwrap();
    }
}
