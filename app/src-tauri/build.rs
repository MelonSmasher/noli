fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // WebView2 invokes Tauri's generated command/serde dispatch on the main
        // thread. Windows' default 1 MiB stack overflows opening a project in
        // the installed release app; reserve the same 8 MiB as Unix main threads.
        // This reserves address space, not committed memory. The installed-app
        // CDP smoke guards this path (including native settings dispatch).
        println!("cargo:rustc-link-arg-bin=noli-app=/STACK:8388608");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // Whisper's Objective-C Metal code uses availability checks. Rust does
        // not automatically link Clang's runtime when linking those objects.
        println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");
        println!("cargo:rerun-if-env-changed=SDKROOT");
        let output = std::process::Command::new("xcrun")
            .args([
                "--sdk",
                "macosx",
                "clang",
                "--print-file-name=libclang_rt.osx.a",
            ])
            .output()
            .unwrap_or_else(|err| panic!("could not locate Apple compiler runtime: {err}"));
        assert!(
            output.status.success(),
            "Apple compiler runtime lookup failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let runtime = String::from_utf8(output.stdout)
            .unwrap_or_else(|err| panic!("invalid Apple compiler runtime path: {err}"));
        let runtime = std::path::Path::new(runtime.trim());
        assert!(
            runtime.is_file(),
            "Apple compiler runtime missing: {}",
            runtime.display()
        );
        let directory = runtime.parent().expect("Apple compiler runtime directory");
        println!("cargo:rustc-link-search=native={}", directory.display());
        println!("cargo:rustc-link-lib=static=clang_rt.osx");
        // Both workarounds below serve the Intel build, whose oldest supported
        // macOS (12) only gets a new WebKit as a staged Safari update. They are
        // limited to x86_64: an embedded DYLD_VERSIONED_* path makes dyld skip
        // the app's prebuilt launch closure, and Apple Silicon (macOS 13+, built
        // with a current SDK) needs neither.
        if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64") {
            // A Safari update on macOS 12 installs its newer WebKit under
            // StagedFrameworks/Safari and leaves the system copy alone. Safari
            // reaches it through these two dyld environment load commands:
            // frameworks (WebKit, WebCore, JavaScriptCore) and the dylibs the
            // staged WebCore links (libANGLE-shared, libwebrtc). Without them,
            // WKWebView here stays on the OS's original WebKit (Safari 15.6 on
            // 12.7.6) even with Safari 17.6 installed, and webkit-check.js stops
            // the UI (#318). dyld only substitutes a staged image newer than the
            // system one, so an Intel Mac on macOS 13+ keeps its system WebKit.
            for variable in ["DYLD_VERSIONED_FRAMEWORK_PATH", "DYLD_VERSIONED_LIBRARY_PATH"] {
                println!("cargo:rustc-link-arg-bins=-Wl,-dyld_env,{variable}=/Library/Apple/System/Library/StagedFrameworks/Safari");
            }
            // WebKit enables some features, the Popover API among them (menus,
            // the terminal), only for apps linked against the macOS 14 SDK or
            // later, and reads that from the SDK field of LC_BUILD_VERSION. The
            // newest Command Line Tools that run on macOS 12 (14.2) carry the
            // 13.1 SDK. So when the SDK is older than 14, the binary is still
            // compiled and linked against that SDK but *advertises* SDK 14.0.
            // That is not a real SDK-14 build: every framework that checks the
            // linked SDK sees 14.0. Known SDK-gated behaviour it also switches on,
            // a risk on macOS 12/13 that only the popover and smoke paths have
            // been checked against: in WebKit, background-content suspension and
            // RunningBoard throttling, transient user activation during native
            // JavaScript evaluation, inspectability defaults, form-control
            // margins, screen orientation, history-path restrictions, transition
            // cancellation and user-agent overrides; in AppKit (per the macOS 14
            // release notes, which describe Sonoma), view clipping, secure state
            // restoration, TextKit coordinates, toolbar placement and main-menu
            // thread assertions. The deployment minimum is unchanged.
            println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
            let sdk = std::process::Command::new("xcrun")
                .args(["--sdk", "macosx", "--show-sdk-version"])
                .output()
                .unwrap_or_else(|err| panic!("could not read the macOS SDK version: {err}"));
            let sdk = String::from_utf8_lossy(&sdk.stdout).trim().to_owned();
            let major: u32 = sdk.split('.').next().and_then(|part| part.parse().ok())
                .unwrap_or_else(|| panic!("unreadable macOS SDK version: {sdk:?}"));
            if major < 14 {
                println!("cargo:rustc-link-arg-bins=-Wl,-platform_version,macos,{},14.0", deployment_target());
            }
        }
    }
    // Cargo check/tests do not run the Bun preparation hook. An empty resource
    // directory is valid for those flows; Tauri dev/build stages the real native
    // executable before invoking Cargo, and never ships a placeholder binary.
    std::fs::create_dir_all("resources/servers").unwrap_or_else(|err| {
        panic!("could not create generated server resource directory: {err}")
    });
    println!("cargo:rerun-if-changed=resources/servers");
    // Declaring the app's commands generates an `allow-<command>` permission
    // for each, so a command is only reachable when a capability grants it.
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "client_machines",
            "mesh_status",
            "mesh_pairing_hint",
            "mesh_request",
            "machine_update",
            "machine_reconnect",
            "client_call",
            "client_diagnostics_get",
            "client_diagnostics_export",
            "client_diagnostics_capture",
            "client_diagnostics_record_ui",
            "client_attach",
            "client_open",
            "client_close",
            "client_next",
            "forge_login_configuration",
            "forge_login_begin",
            "forge_login_observe",
            "forge_login_cancel",
            "dialog_pick_folder",
            "links_open",
            "editors_list",
            "editors_open",
            "attachment_save",
            "attachment_cancel",
            "text_file_save",
            "clipboard_image",
            "drafts_shutdown_ready",
            "drafts_shutdown_complete",
            "desktop_update_state",
            "desktop_update_check",
            "desktop_update_install",
            "desktop_update_resolve",
            "webview_unsupported",
            "radio_samples_start",
            "radio_samples_stop",
            "radio_samples_read",
            "radio_playback_control",
            "radio_playback_status",
            "radio_playback_ready",
            "radio_playback_timeout",
            "dictation_status",
            "dictation_configure",
            "dictation_delete",
            "dictation_cancel_download",
            "dictation_microphones",
            "dictation_start",
            "dictation_stop",
            "dictation_cancel",
        ]),
    ))
    .unwrap_or_else(|err| panic!("tauri build failed: {err:#}"));
}

/// The deployment target rustc links with: MACOSX_DEPLOYMENT_TARGET when set
/// (the Tauri CLI sets it from `minimumSystemVersion`), otherwise rustc's own
/// default for the target, so plain `cargo build`/`test` work too.
fn deployment_target() -> String {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let target = std::env::var("TARGET").expect("Cargo sets TARGET for build scripts");
    let output = std::process::Command::new(rustc)
        .args(["--print", "deployment-target", "--target", &target])
        .output()
        .unwrap_or_else(|err| panic!("could not ask rustc for the deployment target: {err}"));
    let text = String::from_utf8_lossy(&output.stdout);
    text.trim().strip_prefix("MACOSX_DEPLOYMENT_TARGET=").filter(|version| output.status.success() && !version.is_empty())
        .unwrap_or_else(|| panic!("unexpected `rustc --print deployment-target` output: {text:?}"))
        .to_owned()
}
