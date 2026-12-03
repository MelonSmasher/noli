use tauri::ipc::Origin;

#[test]
fn desktop_update_is_available_only_to_the_local_main_webview() {
    let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!();
    let authority = context.runtime_authority_mut();
    let Ok(url) = "https://example.com".parse() else { panic!("Invalid test URL"); };
    let remote = Origin::Remote { url };
    for command in [
        "desktop_update_state",
        "desktop_update_check",
        "desktop_update_install",
        "desktop_update_resolve",
    ] {
        assert!(authority.resolve_access(command, "main", "main", &Origin::Local).is_some());
        for (window, webview) in [("other", "other"), ("main", "child"), ("radio-playback", "radio-playback")] {
            assert!(authority.resolve_access(command, window, webview, &Origin::Local).is_none());
        }
        assert!(authority.resolve_access(command, "main", "main", &remote).is_none());
    }
    for command in [
        "plugin:updater|check",
        "plugin:updater|download",
        "plugin:updater|install",
        "plugin:updater|download_and_install",
        "plugin:process|restart",
        "plugin:process|exit",
    ] {
        assert!(authority.resolve_access(command, "main", "main", &Origin::Local).is_none());
    }
}
