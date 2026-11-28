use tauri::ipc::Origin;

#[test]
fn mesh_management_is_allowed_only_from_the_local_main_webview() {
    let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!();
    let authority = context.runtime_authority_mut();
    for command in ["mesh_status", "mesh_pairing_hint", "mesh_request"] {
        assert!(
            authority
                .resolve_access(command, "main", "main", &Origin::Local)
                .is_some()
        );
        for (window, webview) in [
            ("ungranted", "ungranted"),
            ("main", "child"),
            ("main", "ungranted"),
        ] {
            assert!(
                authority
                    .resolve_access(command, window, webview, &Origin::Local)
                    .is_none(),
                "{webview} can invoke {command}"
            );
        }
        assert!(
            authority
                .resolve_access(
                    command,
                    "main",
                    "main",
                    &Origin::Remote {
                        url: "https://example.com".parse().unwrap()
                    }
                )
                .is_none()
        );
    }
    assert!(
        authority
            .resolve_access("machine_add", "main", "main", &Origin::Local)
            .is_none()
    );
    assert!(
        authority
            .resolve_access("machine_remove", "main", "main", &Origin::Local)
            .is_none()
    );
}
