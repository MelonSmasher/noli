//! Synthetic trusted producer fixtures, never inferred from a provider body:
//! the omp-noli out-of-band flow (announce, register, private body tag).
use noli_adapter_omp::GatewayLease;
use serde_json::{Value, json};

pub fn facts(root: &str) -> Value {
    json!({"version":1,"producerSessionId":root,"parentProducerSessionId":null,"producerAgentId":"fixture-root",
        "branchAnchor":null,"historyRevision":1,"requestClass":"main","querySource":"fixture",
        "firstEligible":{"messageId":"fixture-source","textBlockIndex":0,"sample":"abc"},
        "prompt":{"id":"00000000-0000-4000-8000-000000000003","origin":"human","position":{"promptIndex":1,"turnIndex":1}}})
}
/// `producer.session` for the root OMP session (idempotent).
pub fn announce(lease: &dyn GatewayLease, root: &str) {
    lease.producer_event("producer.session", &json!({"ompSessionId":root,"parentOmpSessionId":null,"agentKind":"main",
        "agentId":"fixture-root","epochEntryId":null,"ompVersion":"18.13.2","systemPrefix":null}))
        .expect("synthetic producer announcement");
}
pub fn register_facts(lease: &dyn GatewayLease, root: &str, facts: &Value) -> String {
    announce(lease, root);
    lease.register_request(root, facts).expect("synthetic trusted registration")
}
/// The body exactly as omp-noli's `before_provider_request` tags it.
pub fn tag(body: &str, session: &str, reference: Option<&str>) -> String {
    let tag = json!({"session":session,"ref":reference,"warm":false});
    format!("{{\"noli_request\":{tag},{}", body.strip_prefix('{').expect("JSON object body"))
}
/// A registered main-loop body for `root`.
pub fn tagged(lease: &dyn GatewayLease, root: &str, body: &str) -> String {
    let reference = register_facts(lease, root, &facts(root));
    tag(body, root, Some(&reference))
}
