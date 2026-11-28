use tauri::ipc::Origin;

#[test]
fn diagnostic_history_and_capture_are_private_to_the_local_main_webview() {
    let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!();
    let authority = context.runtime_authority_mut();
    for command in ["client_diagnostics_get", "client_diagnostics_export", "client_diagnostics_capture", "client_diagnostics_record_ui"] {
        assert!(authority.resolve_access(command, "main", "main", &Origin::Local).is_some(), "main cannot invoke {command}");
        for (window, webview) in [("child", "child"), ("main", "child"), ("main", "ungranted")] {
            assert!(authority.resolve_access(command, window, webview, &Origin::Local).is_none(), "{webview} can invoke {command}");
        }
        assert!(authority.resolve_access(command, "main", "main", &Origin::Remote { url: "https://example.com".parse().unwrap() }).is_none(), "remote content can invoke {command}");
    }
}
