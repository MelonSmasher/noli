//! The client API the app's webview is typed from.

#![allow(clippy::expect_used, clippy::unwrap_used)]

const SCHEMA_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../protocol/noli-client.schema.json"
);

#[test]
fn committed_schema_is_current() {
    let current = noli_client::schema_json();
    if std::env::var_os("NOLI_UPDATE_SCHEMAS").is_some() {
        std::fs::write(SCHEMA_PATH, &current).expect("write schema");
        return;
    }
    let committed = std::fs::read_to_string(SCHEMA_PATH).unwrap_or_default();
    assert!(
        committed == current,
        "protocol/noli-client.schema.json is stale; rerun with NOLI_UPDATE_SCHEMAS=1 and review the diff"
    );
}
