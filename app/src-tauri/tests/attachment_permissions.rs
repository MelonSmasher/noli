use tauri::ipc::Origin;

#[test]
fn attachment_saving_is_allowed_only_from_the_local_main_webview() {
    let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!();
    let authority = context.runtime_authority_mut();
    for command in ["attachment_save", "attachment_cancel"] {
        assert!(authority.resolve_access(command, "main", "main", &Origin::Local).is_some());
        for (window, webview) in [("ungranted", "ungranted"), ("main", "child"), ("main", "ungranted")] {
            assert!(authority.resolve_access(command, window, webview, &Origin::Local).is_none(), "{webview} can invoke {command}");
        }
        assert!(authority.resolve_access(command, "main", "main", &Origin::Remote {
            url: "https://example.com".parse().unwrap(),
        }).is_none(), "remote content can invoke {command}");
    }
}
