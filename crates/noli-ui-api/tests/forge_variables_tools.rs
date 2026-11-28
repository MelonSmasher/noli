use noli_ui_api::{ForgeReadToolRequest, ForgeWriteToolProposal};
use serde_json::json;

#[test]
fn variable_tools_accept_metadata_reads_and_selected_value_intents() {
    let read = json!({"action":"read","read":{"resource":"variables","request":{"offline":false,"read":{"action":"list","scope":{"kind":"gitlab_project"},"kind":"secret","page":1}}}});
    serde_json::from_value::<ForgeReadToolRequest>(read).expect("Native read tool must expose variable metadata");
    let write = json!({"payload":{"kind":"variables","operation":{"action":"create","target":{"scope":{"kind":"github_repository"},"kind":"secret","key":"DEPLOY_TOKEN"},"flags":{"protected":false,"masked":false,"hidden":false,"raw":false,"environment_scope":"*","description":null},"selection_id":"human-handover"}}});
    serde_json::from_value::<ForgeWriteToolProposal>(write.clone()).expect("Native write tool must expose selection-backed variable changes");
    let mut inline = write;
    inline["payload"]["operation"]["value"] = json!("secret-canary-never-inline");
    assert!(serde_json::from_value::<ForgeWriteToolProposal>(inline).is_err(), "Inline values must never reach transcripts or approval intents");
}
