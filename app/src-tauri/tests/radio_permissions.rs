use tauri::ipc::Origin;

#[test]
fn radio_sampling_is_allowed_only_from_the_local_main_window() {
    // Resolve the generated production ACL, not a permissive test context.
    let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!();
    let authority = context.runtime_authority_mut();
    for command in [
        "radio_samples_start",
        "radio_samples_stop",
        "radio_samples_read",
        "radio_playback_timeout",
    ] {
        assert!(
            authority
                .resolve_access(command, "main", "main", &Origin::Local)
                .is_some(),
            "main window cannot invoke {command}"
        );
        assert!(
            authority
                .resolve_access(command, "ungranted", "ungranted", &Origin::Local)
                .is_none(),
            "ungranted window can invoke {command}"
        );
        assert!(
            authority
                .resolve_access(command, "radio-playback", "radio-playback", &Origin::Local)
                .is_none(),
            "isolated audible page can invoke {command}"
        );
        assert!(
            authority
                .resolve_access(
                    command,
                    "main",
                    "main",
                    &Origin::Remote {
                        url: "https://example.com".parse().unwrap()
                    },
                )
                .is_none(),
            "remote content can invoke {command}"
        );
    }
}
