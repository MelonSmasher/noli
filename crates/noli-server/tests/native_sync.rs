#![allow(clippy::expect_used)]
use noli_server::native_sync::{DesiredValue, NativeSyncState};
use serde_json::json;

fn nodes()->(NativeSyncState,NativeSyncState,NativeSyncState) {
    let mut a=NativeSyncState::new("author-a".into()).expect("identity");
    let mut b=NativeSyncState::new("author-b".into()).expect("identity");
    let mut c=NativeSyncState::new("author-c".into()).expect("identity");
    let ia=a.identity().expect("identity");let ib=b.identity().expect("identity");let ic=c.identity().expect("identity");
    a.authorize("mesh-b".into(),ib.clone(),"group".into(),"B".into(),true).expect("authorize");
    a.authorize("mesh-c".into(),ic.clone(),"group".into(),"C".into(),true).expect("authorize");
    b.authorize("mesh-a".into(),ia.clone(),"group".into(),"A".into(),true).expect("authorize");
    b.authorize("mesh-c".into(),ic,"group".into(),"C".into(),true).expect("authorize");
    c.authorize("mesh-a".into(),ia,"group".into(),"A".into(),true).expect("authorize");
    c.authorize("mesh-b".into(),ib,"group".into(),"B".into(),true).expect("authorize");
    (a,b,c)
}
#[test]
fn partitions_preserve_independent_keys_and_expose_same_key_candidates() {
    let (mut a,mut b,mut c)=nodes();
    a.append("logical-profile","retry.maxRetries",DesiredValue::Set(json!(3))).expect("write");
    b.append("logical-profile","compaction.enabled",DesiredValue::Set(json!(false))).expect("write");
    b.append("logical-profile","retry.maxRetries",DesiredValue::Set(json!(8))).expect("write");
    let stale=a.encode_for("mesh-b").expect("snapshot");
    a.merge_from("mesh-b",b.encode_for("mesh-a").expect("snapshot")).expect("merge");
    b.merge_from("mesh-a",stale.clone()).expect("merge");
    assert_eq!(a.candidates("logical-profile","retry.maxRetries").len(),2);
    assert_eq!(a.effective("logical-profile","compaction.enabled"),Some(&DesiredValue::Set(json!(false))));
    assert_eq!(a.effective("logical-profile","retry.maxRetries"),b.effective("logical-profile","retry.maxRetries"));
    c.merge_from("mesh-a",a.encode_for("mesh-c").expect("snapshot")).expect("merge");
    c.merge_from("mesh-b",b.encode_for("mesh-c").expect("snapshot")).expect("merge duplicate");
    a.append("logical-profile","retry.maxRetries",DesiredValue::Inherit).expect("resolution");
    b.merge_from("mesh-a",a.encode_for("mesh-b").expect("snapshot")).expect("resolution");
    b.merge_from("mesh-a",stale).expect("stale duplicate");
    c.merge_from("mesh-b",b.encode_for("mesh-c").expect("snapshot")).expect("forward resolution");
    assert_eq!(c.candidates("logical-profile","retry.maxRetries").len(),1);
    assert_eq!(c.effective("logical-profile","retry.maxRetries"),Some(&DesiredValue::Inherit));
}
#[test]
fn restart_retains_candidates_tombstones_and_transport_bindings() {
    let (mut a,mut b,_)=nodes();a.append("p","retry.enabled",DesiredValue::Set(json!(true))).expect("write");
    b.merge_from("mesh-a",a.encode_for("mesh-b").expect("snapshot")).expect("merge");
    b.append("p","retry.enabled",DesiredValue::Inherit).expect("clear");
    let encoded=serde_json::to_vec(&b).expect("private persistence");
    let recovered:NativeSyncState=serde_json::from_slice(&encoded).expect("restart");
    a.merge_from("mesh-b",recovered.encode_for("mesh-a").expect("snapshot")).expect("merge");
    assert_eq!(a.effective("p","retry.enabled"),Some(&DesiredValue::Inherit));
    assert_eq!(a.status().peers[0].instance_id,"mesh-b");
}
#[test]
fn pairing_without_grant_revocation_and_impersonation_fail_closed() {
    let (mut a,mut b,mut c)=nodes();
    b.append("p","retry.maxRetries",DesiredValue::Set(json!(4))).expect("write");
    let mut forged=b.encode_for("mesh-a").expect("snapshot");
    forged.operations[0].desired=DesiredValue::Set(json!(100));
    assert!(a.merge_from("mesh-b",forged).is_err());
    assert!(a.encode_for("paired-but-not-enrolled").is_err());
    assert!(a.merge_from("paired-but-not-enrolled",b.encode_for("mesh-a").expect("snapshot")).is_err());
    c.merge_from("mesh-b",b.encode_for("mesh-c").expect("snapshot")).expect("accept origin");
    a.revoke("mesh-b").expect("revoke");
    assert!(a.encode_for("mesh-b").is_err());
    assert!(a.merge_from("mesh-c",c.encode_for("mesh-a").expect("snapshot")).is_err(),"forwarding cannot authorize a revoked original writer");
}
#[test]
fn recursive_secrets_paths_endpoints_and_executable_references_never_encode() {
    let (mut a,_,_)=nodes();
    for (key,value) in [("modelRoles",json!({"default":{"apiKey":"hidden"}})),("modelPresets",json!({"x":{"cwd":"/private/home"}})),("modelRoles",json!({"default":"http://127.0.0.1/model"})),("extensions",json!(["package-name"])),("skills.customDirectories",json!(["relative-directory"])),("auth.broker.token",json!("hidden"))] {
        assert!(a.append("p",key,DesiredValue::Set(value)).is_err(),"{key}");
    }
    assert!(a.encode_for("mesh-b").expect("snapshot").operations.is_empty());
}

/// Old full-scan head computation, kept as an oracle for the cached head index.
fn scanned_heads(state:&NativeSyncState,profile:&str,key:&str)->Vec<noli_server::native_sync::OperationId> {
    let values:Vec<_>=state.operations.values().filter(|op|op.profile_id==profile&&op.key==key).collect();
    let mut active:Vec<_>=values.iter().filter(|op|!values.iter().any(|other|other.context.contains(&op.id))).map(|op|op.id.clone()).collect();
    active.sort();
    active
}
fn full_envelope(state:&NativeSyncState)->noli_server::native_sync::NativeSyncEnvelope {
    noli_server::native_sync::NativeSyncEnvelope {protocol:1,group_id:state.group_id.clone().expect("group"),sender:state.identity().expect("identity"),operations:state.operations.values().cloned().collect(),applied:state.applied.clone()}
}
#[test]
fn subset_exchange_is_equivalent_to_full_snapshots_and_omits_held_operations() {
    let (mut a,mut b,mut c)=nodes();
    let mut observer=NativeSyncState::new("author-o".into()).expect("identity");
    for (transport,node) in [("mesh-a",&a),("mesh-b",&b),("mesh-c",&c)] {
        observer.authorize(transport.into(),node.identity().expect("identity"),"group".into(),transport.into(),true).expect("authorize");
    }
    let keys=["retry.maxRetries","compaction.enabled","retry.enabled"];
    let mut seed=0x2545_f491_4f6c_dd1du64;
    let mut next=|bound:u64|{seed^=seed<<13;seed^=seed>>7;seed^=seed<<17;seed%bound};
    for step in 0..90 {
        let key=keys[next(3) as usize];
        let author=next(3);
        let node=match author {0=>&mut a,1=>&mut b,_=>&mut c};
        node.append("p",key,DesiredValue::Set(json!(step))).expect("write");
        // Random pairwise subset exchanges.
        let (from,to)=(next(3),next(3));
        if from!=to {
            let names=["mesh-a","mesh-b","mesh-c"];
            let envelope={let sender=match from {0=>&a,1=>&b,_=>&c};sender.encode_for(names[to as usize]).expect("subset")};
            let receiver=match to {0=>&mut a,1=>&mut b,_=>&mut c};
            receiver.merge_from(names[from as usize],envelope).expect("receivers resolve omitted ancestors from their journal");
        }
    }
    // Converge with subset exchanges in both directions.
    for _ in 0..2 {
        for (from,to) in [(0,1),(1,2),(2,0),(1,0),(2,1),(0,2)] {
            let names=["mesh-a","mesh-b","mesh-c"];
            let envelope={let sender=match from {0=>&a,1=>&b,_=>&c};sender.encode_for(names[to]).expect("subset")};
            let receiver=match to {0=>&mut a,1=>&mut b,_=>&mut c};
            receiver.merge_from(names[from],envelope).expect("merge");
        }
    }
    for (transport,node) in [("mesh-a",&a),("mesh-b",&b),("mesh-c",&c)] { observer.merge_from(transport,full_envelope(node)).expect("full snapshot"); }
    for node in [&a,&b,&c] {
        assert_eq!(node.operations.len(),observer.operations.len());
        assert_eq!(node.status().conflicts,observer.status().conflicts);
        for key in keys {
            let cached:Vec<_>=node.candidates("p",key).into_iter().map(|op|op.id.clone()).collect();
            assert_eq!(cached,scanned_heads(node,"p",key),"cached heads equal the full scan");
            assert_eq!(node.effective("p",key),observer.effective("p",key));
        }
    }
    // Everything b holds is omitted once its latest operation proves it.
    b.append("p","retry.enabled",DesiredValue::Inherit).expect("write");
    a.merge_from("mesh-b",b.encode_for("mesh-a").expect("subset")).expect("merge");
    assert!(a.encode_for("mesh-b").expect("subset").operations.is_empty(),"operations the peer holds are not resent");
    a.append("p","retry.enabled",DesiredValue::Default).expect("write");
    assert_eq!(a.encode_for("mesh-b").expect("subset").operations.len(),1,"only the new operation is sent");
}
