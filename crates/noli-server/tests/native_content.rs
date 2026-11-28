//! Signed authored documents persist independently; transport does not authorize file writes.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::sync::Arc;
use noli_server::native_content::{NativeContentEnvelope, validate_portable_content};
use noli_server::native_resources::{NativeResourceRoots, NativeResourceStore, NativeResourceValidator, NativeValidation};
use noli_server::native_settings::NativeSettingsStore;
use noli_ui_api::NativeResourceKind as Kind;
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Debug)]
struct BoundaryValidator { reject: bool }
#[async_trait::async_trait]
impl NativeResourceValidator for BoundaryValidator {
    async fn validate(&self, _: &Kind, _: &str, _: &str) -> Result<NativeValidation, String> {
        Ok(NativeValidation { diagnostics: if self.reject { vec!["Unsupported target fixture".into()] } else { vec![] }, ..Default::default() })
    }
}
struct Node { dir: tempfile::TempDir, store: NativeSettingsStore, resources: NativeResourceStore, id: &'static str }
impl Node {
    fn new(id: &'static str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let roots = NativeResourceRoots { agent: dir.path().join("agent"), config: dir.path().join("config"), data: dir.path().join("data") };
        for root in [&roots.agent, &roots.config, &roots.data] { std::fs::create_dir(root).unwrap(); }
        let resources = NativeResourceStore::new(roots, Arc::new(BoundaryValidator { reject: false })).unwrap();
        let store = NativeSettingsStore::open(dir.path(), id.into()).unwrap(); Self { dir, store, resources, id }
    }
    fn restart(&mut self) { self.store = NativeSettingsStore::open(self.dir.path(), self.id.into()).unwrap(); }
    async fn publish(&self, path: &str, text: &str) {
        let current = self.resources.revision_optional(&Kind::Agents, path).await.unwrap();
        let resource = self.resources.write(Kind::Agents, path, text, current.as_deref(), false).await.unwrap();
        self.resources.validate_portable(&Kind::Agents, path, text).await.unwrap();
        self.store.content_publish("profile", Kind::Agents, path, text.into(), &resource.revision).await.unwrap();
    }
    async fn status(&self) -> Value { self.store.content_status_with_resources("profile", &self.resources).await.unwrap() }
}
async fn nodes() -> (Node, Node, Node) {
    let a = Node::new("author-a"); let b = Node::new("author-b"); let c = Node::new("author-c");
    for (node, peers) in [(&a, [&b, &c]), (&b, [&a, &c]), (&c, [&a, &b])] {
        for peer in peers { node.store.authorize(format!("mesh-{}", peer.id), peer.store.identity().await.unwrap(), "group".into(), peer.id.into(), true).await.unwrap(); }
    } (a, b, c)
}
async fn exchange(to: &Node, from: &Node) {
    to.store.merge_content_from(&format!("mesh-{}", from.id), from.store.encode_content_for(&format!("mesh-{}", to.id)).await.unwrap()).await.unwrap();
}
const PATH: &str = "agent/agents/reviewer.md";

#[tokio::test]
async fn three_persisted_nodes_partition_reorder_resolve_and_target_acceptance_are_independent() {
    let (mut a, mut b, mut c) = nodes().await;
    a.publish(PATH, "Review correctness carefully.").await;
    b.publish(PATH, "Review readability carefully.").await;
    b.publish("agent/agents/independent.md", "Keep changes concise.").await;
    let stale = a.store.encode_content_for("mesh-author-b").await.unwrap();
    a.restart(); b.restart(); c.restart();
    exchange(&a, &b).await;
    b.store.merge_content_from("mesh-author-a", stale.clone()).await.unwrap();
    exchange(&c, &a).await; exchange(&c, &b).await;
    for node in [&a, &b, &c] {
        let status = node.status().await;
        let item = status["items"].as_array().unwrap().iter().find(|v| v["path"] == PATH).unwrap();
        assert_eq!(item["status"], "conflict"); assert_eq!(item["candidates"].as_array().unwrap().len(), 2);
        assert!(node.store.content_accept("profile", &node.resources, Kind::Agents, PATH, "author-a", 1, None, true).await.is_err());
    }
    assert!(c.resources.read(Kind::Agents, PATH).await.is_err(), "receiving doesn't materialize");
    a.store.content_resolve("profile", Kind::Agents, PATH, "author-b", 1, true).await.unwrap();
    exchange(&b, &a).await;
    b.store.merge_content_from("mesh-author-a", stale).await.unwrap();
    exchange(&c, &b).await;
    assert_eq!(c.status().await["items"][1]["candidates"].as_array().unwrap().len(), 1);
    assert!(c.store.content_accept("profile", &c.resources, Kind::Agents, PATH, "author-a", 2, None, false).await.is_err());
    c.store.content_accept("profile", &c.resources, Kind::Agents, PATH, "author-a", 2, None, true).await.unwrap();
    assert_eq!(c.resources.read(Kind::Agents, PATH).await.unwrap().content.as_deref(), Some("Review readability carefully."));
    exchange(&a, &c).await;
    assert_eq!(a.resources.read(Kind::Agents, PATH).await.unwrap().content.as_deref(), Some("Review correctness carefully."));
    assert_eq!(b.resources.read(Kind::Agents, PATH).await.unwrap().content.as_deref(), Some("Review readability carefully."));
    let encoded = serde_json::to_value(c.store.encode_content_for("mesh-author-a").await.unwrap()).unwrap();
    assert!(encoded.get("accepted").is_none(), "local opt-in never replicates");
    assert!(encoded.get("signing_seed").is_none());
    c.restart();
    let status = c.status().await;
    assert_eq!(status["items"].as_array().unwrap().iter().find(|v| v["path"] == PATH).unwrap()["status"], "accepted");
}

#[tokio::test]
async fn tombstones_survive_restart_and_require_each_target_confirmation_and_revision() {
    let (mut a, b, mut c) = nodes().await;
    a.publish(PATH, "Review safely.").await; exchange(&b, &a).await; exchange(&c, &a).await;
    b.store.content_accept("profile", &b.resources, Kind::Agents, PATH, "author-a", 1, None, true).await.unwrap();
    c.store.content_accept("profile", &c.resources, Kind::Agents, PATH, "author-a", 1, None, true).await.unwrap();
    a.store.content_remove("profile", Kind::Agents, PATH, true).await.unwrap(); a.restart();
    exchange(&b, &a).await; exchange(&c, &b).await; c.restart();
    let current = c.resources.read(Kind::Agents, PATH).await.unwrap();
    assert!(c.store.content_accept("profile", &c.resources, Kind::Agents, PATH, "author-a", 2, Some("stale"), true).await.is_err());
    assert!(c.store.content_accept("profile", &c.resources, Kind::Agents, PATH, "author-a", 2, Some(&current.revision), false).await.is_err());
    c.store.content_accept("profile", &c.resources, Kind::Agents, PATH, "author-a", 2, Some(&current.revision), true).await.unwrap();
    assert!(c.resources.read(Kind::Agents, PATH).await.is_err());
    assert!(a.resources.read(Kind::Agents, PATH).await.is_ok()); assert!(b.resources.read(Kind::Agents, PATH).await.is_ok());
    exchange(&b, &c).await;
    assert!(b.resources.read(Kind::Agents, PATH).await.is_ok(), "target acceptance cannot delete another peer");
    c.restart(); assert_eq!(c.status().await["items"][0]["status"], "accepted");
}

#[tokio::test]
async fn revoked_authors_cannot_forward_new_content_or_gain_target_acceptance() {
    let (a, mut b, c) = nodes().await;
    b.publish(PATH, "First authored revision.").await; exchange(&a, &b).await; exchange(&c, &b).await;
    a.store.revoke("mesh-author-b").await.unwrap();
    assert!(a.store.content_accept("profile", &a.resources, Kind::Agents, PATH, "author-b", 1, None, true).await.is_err());
    b.publish(PATH, "Second authored revision.").await; b.restart(); exchange(&c, &b).await;
    assert!(a.store.merge_content_from("mesh-author-c", c.store.encode_content_for("mesh-author-a").await.unwrap()).await.is_err());
    assert!(a.store.encode_content_for("mesh-author-b").await.is_err());
    assert_eq!(a.status().await["items"][0]["candidates"][0]["sequence"], 1);
}

#[tokio::test]
async fn signatures_causal_ancestry_transport_and_boundaries_are_fail_closed() {
    let (a, b, _) = nodes().await; b.publish(PATH, "One safe instruction.").await;
    let original = b.store.encode_content_for("mesh-author-a").await.unwrap();
    let mut forged = original.clone(); forged.operations[0].path = "agent/agents/changed.md".into();
    assert!(a.store.merge_content_from("mesh-author-b", forged).await.is_err());
    assert!(a.store.merge_content_from("paired-only", original.clone()).await.is_err());
    let mut huge = original.clone(); huge.operations = vec![original.operations[0].clone(); 1025];
    assert!(a.store.merge_content_from("mesh-author-b", huge).await.is_err());
    assert!(a.status().await["items"].as_array().unwrap().is_empty(), "failed merges are atomic");
    b.publish(PATH, "Two safe instructions.").await;
    let mut incomplete = b.store.encode_content_for("mesh-author-a").await.unwrap(); incomplete.operations.remove(0);
    assert!(a.store.merge_content_from("mesh-author-b", incomplete).await.is_err());
    let raw = std::fs::read_to_string(b.dir.path().join("native-settings/content.json")).unwrap();
    assert!(!raw.contains("signing_seed"));
    let _: NativeContentEnvelope = serde_json::from_value(serde_json::to_value(original).unwrap()).unwrap();
}

#[tokio::test]
async fn target_native_validation_and_local_edits_remain_pending_without_replacement() {
    let (a, b, _) = nodes().await; a.publish(PATH, "Safe authored revision.").await; exchange(&b, &a).await;
    let rejected = NativeResourceStore::new(b.resources.roots().clone(), Arc::new(BoundaryValidator { reject: true })).unwrap();
    assert!(b.store.content_accept("profile", &rejected, Kind::Agents, PATH, "author-a", 1, None, true).await.is_err());
    assert!(b.resources.read(Kind::Agents, PATH).await.is_err());
    assert!(b.status().await["items"][0]["error"].is_string());
    let current = b.resources.write(Kind::Agents, PATH, "Unrelated local work.", None, false).await.unwrap();
    assert!(b.store.content_accept("profile", &b.resources, Kind::Agents, PATH, "author-a", 1, None, true).await.is_err());
    assert_eq!(b.resources.read(Kind::Agents, PATH).await.unwrap().content.as_deref(), Some("Unrelated local work."));
    b.store.content_accept("profile", &b.resources, Kind::Agents, PATH, "author-a", 1, Some(&current.revision), true).await.unwrap();
    assert_eq!(b.status().await["items"][0]["status"], "accepted");
}

#[tokio::test]
async fn reviewed_candidate_cannot_authorize_a_successor_write_or_tombstone() {
    for tombstone in [false, true] {
        let (a, b, _) = nodes().await;
        a.publish(PATH, "Reviewed authored revision.").await;
        exchange(&b, &a).await;
        let local = b.resources.write(Kind::Agents, PATH, "Unchanged local work.", None, false).await.unwrap();
        let reviewed = b.status().await;
        let candidate = &reviewed["items"][0]["candidates"][0];
        let author = candidate["author"].as_str().unwrap();
        let sequence = candidate["sequence"].as_u64().unwrap();
        assert_eq!(author, "author-a"); assert_eq!(sequence, 1);
        assert_eq!(reviewed["items"][0]["local_revision"], local.revision);
        if tombstone {
            a.store.content_remove("profile", Kind::Agents, PATH, true).await.unwrap();
        } else {
            a.publish(PATH, "Successor authored revision.").await;
        }
        exchange(&b, &a).await;
        let error = b.store.content_accept("profile", &b.resources, Kind::Agents, PATH, author, sequence, Some(&local.revision), true).await.unwrap_err();
        assert_eq!(error, "This content candidate changed; refresh before accepting.");
        let unchanged = b.resources.read(Kind::Agents, PATH).await.unwrap();
        assert_eq!(unchanged.revision, local.revision);
        assert_eq!(unchanged.content.as_deref(), Some("Unchanged local work."));
        let refreshed = b.status().await;
        let candidate = &refreshed["items"][0]["candidates"][0];
        assert_eq!(candidate["sequence"], 2); assert_eq!(candidate["tombstone"], tombstone);
        b.store.content_accept("profile", &b.resources, Kind::Agents, PATH, candidate["author"].as_str().unwrap(), candidate["sequence"].as_u64().unwrap(), Some(&local.revision), true).await.unwrap();
        if tombstone {
            assert!(b.resources.read(Kind::Agents, PATH).await.is_err());
        } else {
            assert_eq!(b.resources.read(Kind::Agents, PATH).await.unwrap().content.as_deref(), Some("Successor authored revision."));
        }
        assert_eq!(b.status().await["items"][0]["status"], "accepted");
    }
}

#[tokio::test]
async fn secrets_local_paths_imports_and_executable_assets_never_enter_content_document() {
    let (a, _, _) = nodes().await;
    for content in ["---\napiKey: classified\n---\nInstructions.", "---\n{imports: local}\n---", "Read /private/local.", "Read relative/file.txt.", "Endpoint https://example.invalid", "Bearer classified", "-----BEGIN PRIVATE KEY-----", "```sh\ncurl example\n```", "{% include local %}", "[local](relative.md)", "---\nsecret: classified\n---"] {
        let hash = format!("{:x}", Sha256::digest(content.as_bytes()));
        assert!(a.store.content_publish("profile", Kind::Agents, PATH, content.into(), &hash).await.is_err(), "{content}");
    }
    assert!(validate_portable_content("skills", "agent/skills/demo/run.sh", "plain").is_err());
    assert!(validate_portable_content("extensions", "agent/extensions/package.json", "{}").is_err());
    assert!(validate_portable_content("skills", "agent/skills/demo/package.json", r#"{"name":"demo","dependencies":{"safe":"^1.0.0"}}"#).is_ok());
    assert!(validate_portable_content("skills", "agent/skills/demo/package.json", r#"{"scripts":{"postinstall":"execute"}}"#).is_err());
    assert!(validate_portable_content("skills", "agent/skills/demo/notes.txt", "Inert authored notes.").is_ok());
    assert!(a.store.encode_content_for("mesh-author-b").await.unwrap().operations.is_empty());
    assert!(!std::fs::read_to_string(a.dir.path().join("native-settings/content.json")).unwrap().contains("classified"));
}

#[derive(Debug, Default)]
struct SlowValidator { entered: tokio::sync::Notify, release: tokio::sync::Notify }
#[async_trait::async_trait]
impl NativeResourceValidator for SlowValidator {
    async fn validate(&self, _: &Kind, _: &str, _: &str) -> Result<NativeValidation, String> {
        self.entered.notify_one();self.release.notified().await;
        Ok(NativeValidation::default())
    }
}

// Tokio's paused clock: the bounds count time the runtime waits on locks,
// notifications and timers, never blocking-pool I/O, which holds the clock.
// Revocation publishes durably (file and directory fsync, 100–300 ms each on
// a loaded disk), so a wall-clock bound timed the disk (#271). A validator
// that pins membership leaves the runtime idle and the clock passes the bound.
#[tokio::test(start_paused = true)]
async fn slow_content_validation_does_not_lock_settings_or_ignore_author_revocation() {
    let (a,b,_c)=nodes().await;
    a.publish(PATH,"Reviewed safe instructions.").await;exchange(&b,&a).await;
    let validator=Arc::new(SlowValidator::default());
    let resources=Arc::new(NativeResourceStore::new(b.resources.roots().clone(),validator.clone()).unwrap());
    let store=Arc::new(b.store);
    let task=tokio::spawn({let store=store.clone();let resources=resources.clone();async move {
        store.content_accept("profile",&resources,Kind::Agents,PATH,"author-a",1,None,true).await
    }});
    tokio::time::timeout(std::time::Duration::from_secs(2),validator.entered.notified()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_millis(250),async {
        store.status().await;
        store.revoke("mesh-author-a").await.unwrap();
    }).await.expect("native validator never pins settings membership");
    validator.release.notify_one();
    assert!(task.await.unwrap().is_err());
    assert!(resources.read(Kind::Agents,PATH).await.is_err(),"revocation before write leaves native files untouched");
    assert_eq!(store.content_status("profile").await.unwrap()["items"][0]["status"],"pending");
}
