//! Authorized, signed causal settings operations. Snapshots retain tombstones and competing
//! candidates; wall clocks never decide ordering. Transport authentication alone is not membership.
use std::collections::{BTreeMap, BTreeSet};
use base64::Engine;
use ed25519_dalek::{Signer, Verifier, SigningKey, VerifyingKey, Signature};
use serde::{Serialize, Deserialize};
use serde_json::Value;
use noli_ui_api::{NativeSyncStatus, NativeSyncPeer};
use crate::native_schema::portable_value;

pub type Result<T, E = String> = std::result::Result<T, E>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeSyncIdentity { pub instance_id: String, pub public_key: String }

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct OperationId { pub author: String, pub sequence: u64 }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag="mode", content="value", rename_all="snake_case")]
pub enum DesiredValue { Set(Value), Default, Inherit }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeSyncOperation {
    pub id: OperationId,
    pub group_id: String,
    pub profile_id: String,
    pub key: String,
    pub desired: DesiredValue,
    /// Complete causal frontier, signed by its original author.
    pub context: BTreeSet<OperationId>,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeSyncEnvelope {
    pub protocol: u32,
    pub group_id: String,
    pub sender: NativeSyncIdentity,
    pub operations: Vec<NativeSyncOperation>,
    /// Only this transport sender's own application acknowledgement is trusted.
    pub applied: BTreeSet<OperationId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeSyncGrant {
    pub transport_id: String,
    pub identity: NativeSyncIdentity,
    pub group_id: String,
    pub name: String,
    pub revoked: bool,
    pub status: String,
    pub error: Option<String>,
    pub acknowledged: BTreeSet<OperationId>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeSyncState {
    pub instance_id: String,
    /// Kept only in the private server-local state file; never exposed/replicated.
    signing_seed: String,
    pub group_id: Option<String>,
    pub sequence: u64,
    pub grants: BTreeMap<String, NativeSyncGrant>,
    pub operations: BTreeMap<String, NativeSyncOperation>,
    pub applied: BTreeSet<OperationId>,
    /// Incremented only by durable replicated mutations, not delivery status.
    #[serde(default)]
    pub(crate) replication_revision: u64,
    /// Derived head index; never persisted, replicated or compared.
    #[serde(skip)]
    heads: HeadCache,
}

/// Candidate heads per (profile, key) and their conflicts. The operation map is
/// append-only, so (replication revision, operation count) identifies its contents;
/// settings reads and renders reuse one index instead of rescanning the journal per key.
struct Heads {
    stamp: (u64, usize),
    by_profile: BTreeMap<String, BTreeMap<String, Vec<String>>>,
    conflicts: Vec<String>,
}
#[derive(Default)]
struct HeadCache(parking_lot::Mutex<Option<std::sync::Arc<Heads>>>);
impl Clone for HeadCache {
    fn clone(&self) -> Self { Self(parking_lot::Mutex::new(self.0.lock().clone())) }
}
impl PartialEq for HeadCache {
    fn eq(&self, _: &Self) -> bool { true }
}

/// Validated, not yet applied receipt from one authenticated peer.
pub(crate) struct MergeDelta {
    added: Vec<NativeSyncOperation>,
    acknowledged: BTreeSet<OperationId>,
    profiles: BTreeSet<String>,
}
impl MergeDelta {
    /// Whether every newly admitted operation satisfies `admit`.
    pub(crate) fn only(&self, admit: impl Fn(&NativeSyncOperation) -> bool) -> bool {
        self.added.iter().all(admit)
    }
}

impl std::fmt::Debug for NativeSyncState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeSyncState")
            .field("instance_id", &self.instance_id)
            .field("group_id", &self.group_id)
            .field("sequence", &self.sequence)
            .field("grant_count", &self.grants.len())
            .field("operation_count", &self.operations.len())
            .finish_non_exhaustive()
    }
}

fn b64(bytes: &[u8]) -> String { base64::engine::general_purpose::STANDARD.encode(bytes) }
fn unb64(s: &str) -> Result<Vec<u8>> { base64::engine::general_purpose::STANDARD.decode(s).map_err(|_|"Invalid sync identity.".into()) }
fn op_key(id:&OperationId)->String { format!("{}:{}",id.author,id.sequence) }
fn signable(op:&NativeSyncOperation)->Result<Vec<u8>> {
    serde_json::to_vec(&(&op.id,&op.group_id,&op.profile_id,&op.key,&op.desired,&op.context)).map_err(|_|"Cannot encode sync operation.".into())
}
fn safe_identifier(value:&str)->bool { !value.is_empty()&&value.len()<=256&&value.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_'|b'.')) }

fn validate_desired(profile: &str, key: &str, desired: &DesiredValue) -> Result<()> {
    if !safe_identifier(profile) { return Err("Invalid settings profile.".into()); }
    if profile == crate::noli_preferences::PROFILE {
        return crate::noli_preferences::validate_operation(key, desired);
    }
    if !safe_identifier(key) || !portable_value(key, &Value::Null)
        || matches!(desired, DesiredValue::Set(value) if !portable_value(key, value)) {
        return Err("This setting is machine-local or sensitive and cannot synchronize.".into());
    }
    Ok(())
}

impl NativeSyncState {
    pub(crate) fn replication_changed(&mut self) {
        self.replication_revision = self.replication_revision.wrapping_add(1);
    }
    pub(crate) fn acknowledge(&mut self, id: OperationId, applied: bool) {
        let changed = if applied { self.applied.insert(id) } else { self.applied.remove(&id) };
        if changed { self.replication_changed(); }
    }
    /// Records every known operation as applied, for journals whose receipt is
    /// their application. Returns whether the receipt set changed.
    pub(crate) fn acknowledge_all(&mut self) -> bool {
        let before = self.applied.len();
        self.applied.extend(self.operations.values().map(|op| op.id.clone()));
        let changed = self.applied.len() != before;
        if changed { self.replication_changed(); }
        changed
    }
    pub fn new(instance_id: String) -> Result<Self> {
        let mut seed=[0;32];
        getrandom::fill(&mut seed).map_err(|_|"Cannot create sync identity.".to_string())?;
        Ok(Self {instance_id,signing_seed:b64(&seed),group_id:None,sequence:0,grants:BTreeMap::new(),operations:BTreeMap::new(),applied:BTreeSet::new(),replication_revision:0,heads:HeadCache::default()})
    }
    pub(crate) fn signer(&self)->Result<SigningKey> {
        let seed:[u8;32]=unb64(&self.signing_seed)?.try_into().map_err(|_|"Invalid private sync identity.".to_string())?;
        Ok(SigningKey::from_bytes(&seed))
    }
    pub fn identity(&self)->Result<NativeSyncIdentity> { Ok(NativeSyncIdentity {instance_id:self.instance_id.clone(),public_key:b64(self.signer()?.verifying_key().as_bytes())}) }
    /// The caller must obtain `identity` through an authenticated, pinned mesh connection and
    /// a distinct, explicit local administrator confirmation. Pairing is never this grant.
    pub fn authorize(&mut self,transport_id:String,identity:NativeSyncIdentity,group_id:String,name:String,confirmed:bool)->Result<()> {
        if !confirmed {return Err("Settings synchronization requires explicit confirmation.".into());}
        if identity.instance_id==self.instance_id || !safe_identifier(&identity.instance_id) || !safe_identifier(&transport_id) || !safe_identifier(&group_id) {return Err("Invalid sync membership.".into());}
        let bytes:[u8;32]=unb64(&identity.public_key)?.try_into().map_err(|_|"Invalid sync public key.".to_string())?;
        VerifyingKey::from_bytes(&bytes).map_err(|_|"Invalid sync public key.".to_string())?;
        if self.group_id.as_ref().is_some_and(|g|g!=&group_id) {return Err("Leave the existing sync group before joining another.".into());}
        if let Some(old)=self.grants.get(&transport_id) && old.identity!=identity {return Err("Sync identity changed; explicit identity replacement is required.".into());}
        if self.grants.values().any(|g|g.transport_id!=transport_id && g.identity.instance_id==identity.instance_id) {return Err("This author is already bound to another mesh identity.".into());}
        if self.group_id.as_ref() == Some(&group_id)
            && self.grants.get(&transport_id).is_some_and(|g| !g.revoked && g.identity == identity && g.group_id == group_id && g.name == name) {
            return Ok(());
        }
        self.group_id=Some(group_id.clone());
        self.grants.insert(transport_id.clone(),NativeSyncGrant {transport_id,identity,group_id,name,revoked:false,status:"pending".into(),error:None,acknowledged:BTreeSet::new()});
        self.replication_changed();
        Ok(())
    }
    pub fn revoke(&mut self,peer:&str)->Result<()> {
        let grant=self.grants.get_mut(peer).ok_or("Unknown sync member.")?;
        if grant.revoked { return Ok(()); }
        grant.revoked=true;grant.status="revoked".into();grant.error=None;grant.acknowledged.clear();
        self.replication_changed();
        Ok(())
    }
    pub fn check_peer(&self,peer:&str)->Result<&NativeSyncGrant> {
        self.grants.get(peer).filter(|g|!g.revoked && self.group_id.as_ref()==Some(&g.group_id)).ok_or_else(||"This peer is not authorized for settings synchronization.".into())
    }
    fn heads(&self) -> std::sync::Arc<Heads> {
        let stamp = (self.replication_revision, self.operations.len());
        let mut cache = self.heads.0.lock();
        if let Some(heads) = cache.as_ref().filter(|heads| heads.stamp == stamp) { return heads.clone(); }
        let mut groups: BTreeMap<(&str, &str), Vec<&NativeSyncOperation>> = BTreeMap::new();
        for op in self.operations.values() { groups.entry((op.profile_id.as_str(), op.key.as_str())).or_default().push(op); }
        let mut by_profile: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
        let mut conflicts = Vec::new();
        for ((profile, key), values) in groups {
            let mut active: Vec<_> = values.iter().copied().filter(|op| !values.iter().any(|other| other.context.contains(&op.id))).collect();
            active.sort_by(|a, b| a.id.cmp(&b.id));
            if active.first().is_some_and(|first| active.iter().any(|other| other.desired != first.desired)) {
                conflicts.push(format!("{profile}:{key}"));
            }
            by_profile.entry(profile.to_owned()).or_default().insert(key.to_owned(), active.iter().map(|op| op_key(&op.id)).collect());
        }
        conflicts.sort();
        let heads = std::sync::Arc::new(Heads { stamp, by_profile, conflicts });
        *cache = Some(heads.clone());
        heads
    }
    /// Historical keys remain indexed even after Default/clear operations.
    /// Reuse the shared heads cache rather than scanning the signed journal.
    pub(crate) fn requires_machine_icons(&self) -> bool {
        let heads = self.heads();
        heads.by_profile.get(crate::noli_preferences::PROFILE).is_some_and(|keys|
            keys.range::<str, _>((std::ops::Bound::Included("machine_icon."), std::ops::Bound::Unbounded))
                .next().is_some_and(|(key, _)| key.starts_with("machine_icon.")))
    }
    pub fn candidates(&self,profile:&str,key:&str)->Vec<&NativeSyncOperation> {
        let heads = self.heads();
        heads.by_profile.get(profile).and_then(|keys| keys.get(key))
            .map(|ids| ids.iter().filter_map(|id| self.operations.get(id)).collect())
            .unwrap_or_default()
    }
    pub fn effective(&self,profile:&str,key:&str)->Option<&DesiredValue> { self.candidates(profile,key).last().map(|op|&op.desired) }
    pub fn keys(&self,profile:&str)->BTreeSet<String> {
        self.heads().by_profile.get(profile).map(|keys| keys.keys().cloned().collect()).unwrap_or_default()
    }
    pub fn append(&mut self,profile:&str,key:&str,desired:DesiredValue)->Result<OperationId> {
        validate_desired(profile, key, &desired)?;
        let group=self.group_id.clone().ok_or("Authorize a settings-sync group before editing Global settings.")?;
        // A journal cloned for Gateway membership drops its operations but inherits the
        // counter; own history must start at 1 for receivers' predecessor check.
        if !self.operations.values().any(|op| op.id.author == self.instance_id) { self.sequence = 0; }
        self.sequence=self.sequence.checked_add(1).ok_or("Sync sequence exhausted.")?;
        let id=OperationId {author:self.instance_id.clone(),sequence:self.sequence};
        let mut op=NativeSyncOperation {id:id.clone(),group_id:group,profile_id:profile.into(),key:key.into(),desired,context:self.operations.values().map(|op|op.id.clone()).collect(),signature:String::new()};
        op.signature=b64(&self.signer()?.sign(&signable(&op)?).to_bytes());
        self.operations.insert(op_key(&id),op);
        self.replication_changed();
        for grant in self.grants.values_mut().filter(|g|!g.revoked && g.status == "applied") {
            grant.status.clear();
            grant.status.push_str("pending");
        }
        Ok(id)
    }
    /// Omits operations the peer provably holds: its own authored history, the causal
    /// context of its latest authored operation and its acknowledged applications.
    /// Receivers resolve omitted ancestors from their own journal, so every protocol-1
    /// peer accepts this subset; anything else is resent until acknowledged.
    pub fn encode_for(&self,peer:&str)->Result<NativeSyncEnvelope> {
        let grant=self.check_peer(peer)?;
        let author=grant.identity.instance_id.as_str();
        let latest=self.operations.values().filter(|op|op.id.author==author).max_by_key(|op|op.id.sequence);
        let held=|id:&OperationId| id.author==author || grant.acknowledged.contains(id) || latest.is_some_and(|op|op.context.contains(id));
        Ok(NativeSyncEnvelope {protocol:1,group_id:self.group_id.clone().ok_or("No settings-sync group.")?,sender:self.identity()?,operations:self.operations.values().filter(|op|!held(&op.id)).cloned().collect(),applied:self.applied.clone()})
    }
    /// Atomic caller publication is required: merge into a cloned state, persist, then publish.
    pub fn merge_from(&mut self,authenticated_peer:&str,envelope:NativeSyncEnvelope)->Result<BTreeSet<String>> {
        let delta=self.prepare_merge(authenticated_peer,envelope)?;
        self.apply_merge(authenticated_peer,delta)
    }
    /// Verifies a receipt without mutating or cloning the journal. Known operations
    /// are compared byte-for-byte and skip verification; their ancestry was proven
    /// when they were admitted.
    pub(crate) fn prepare_merge(&self,authenticated_peer:&str,envelope:NativeSyncEnvelope)->Result<MergeDelta> {
        let transport=self.check_peer(authenticated_peer)?;
        if envelope.protocol!=1 || envelope.group_id!=transport.group_id || envelope.sender!=transport.identity {return Err("Settings sync identity/group mismatch.".into());}
        if envelope.operations.len()>100_000 {return Err("Settings sync snapshot is too large.".into());}
        let mut added:BTreeMap<String,NativeSyncOperation>=BTreeMap::new();
        let local_identity=self.identity()?;
        for op in envelope.operations {
            if op.group_id!=transport.group_id || op.id.sequence==0 || !safe_identifier(&op.id.author) || op.context.contains(&op.id) || op.context.len()>100_000 {return Err("Invalid causal settings operation.".into());}
            let id=op_key(&op.id);
            if let Some(old)=self.operations.get(&id).or_else(||added.get(&id)) {
                if signable(old)?!=signable(&op)? || old.signature!=op.signature {return Err("Settings author reused a causal operation ID.".into());}
                // Immutable admitted history survives later policy or membership changes.
                // Every unknown operation still needs current value and author admission.
                continue;
            }
            validate_desired(&op.profile_id, &op.key, &op.desired)?;
            if op.id.author==self.instance_id && op.id.sequence>self.sequence {return Err("Unknown operation claims the local author identity.".into());}
            let author=if op.id.author==self.instance_id {&local_identity} else {&self.grants.values().find(|g|!g.revoked&&g.group_id==transport.group_id&&g.identity.instance_id==op.id.author).ok_or("The forwarded operation author is not an authorized member.")?.identity};
            let key_bytes:[u8;32]=unb64(&author.public_key)?.try_into().map_err(|_|"Invalid author key.".to_string())?;
            let key=VerifyingKey::from_bytes(&key_bytes).map_err(|_|"Invalid author key.".to_string())?;
            let signature=Signature::from_slice(&unb64(&op.signature)?).map_err(|_|"Invalid operation signature.".to_string())?;
            key.verify(&signable(&op)?,&signature).map_err(|_|"Settings operation signature rejected.".to_string())?;
            added.insert(id,op);
        }
        // New operations prove their causal context against the receiver's journal
        // plus this receipt; incomplete/forged dominance is rejected.
        for op in added.values() {
            for id in &op.context {
                let key=op_key(id);
                let ancestor=self.operations.get(&key).or_else(||added.get(&key)).ok_or("Incomplete causal snapshot.")?;
                if ancestor.context.contains(&op.id) || !ancestor.context.is_subset(&op.context) {return Err("Invalid causal ancestry.".into());}
            }
            if op.id.sequence>1 && !op.context.contains(&OperationId {author:op.id.author.clone(),sequence:op.id.sequence-1}) {return Err("Missing author causal predecessor.".into());}
        }
        let profiles=added.values().map(|op|op.profile_id.clone()).collect();
        let acknowledged=envelope.applied.into_iter().filter(|id|{let key=op_key(id);self.operations.contains_key(&key)||added.contains_key(&key)}).collect();
        Ok(MergeDelta {added:added.into_values().collect(),acknowledged,profiles})
    }
    /// True when applying `delta` changes durable state (new operations or receipts),
    /// as opposed to only the in-memory delivery status.
    pub(crate) fn merge_is_durable(&self,authenticated_peer:&str,delta:&MergeDelta)->bool {
        !delta.added.is_empty() || self.grants.get(authenticated_peer).is_none_or(|peer|peer.acknowledged!=delta.acknowledged)
    }
    pub(crate) fn apply_merge(&mut self,authenticated_peer:&str,delta:MergeDelta)->Result<BTreeSet<String>> {
        let MergeDelta {added,acknowledged,profiles}=delta;
        let grew=!added.is_empty();
        for op in added { self.operations.insert(op_key(&op.id),op); }
        let total=self.operations.len();
        let peer=self.grants.get_mut(authenticated_peer).ok_or("Unknown sync member.")?;
        let changed = grew || peer.acknowledged != acknowledged;
        peer.acknowledged = acknowledged;
        // Receipts are a subset of known operations, so equal size means all applied.
        let status=if peer.acknowledged.len()==total {"applied"} else {"pending"};
        if peer.status!=status { peer.status=status.into(); }
        peer.error=None;
        if changed { self.replication_changed(); }
        Ok(profiles)
    }
    pub fn status(&self)->NativeSyncStatus {
        NativeSyncStatus {group_id:self.group_id.clone(),peers:self.grants.values().map(|g|NativeSyncPeer {instance_id:g.transport_id.clone(),name:g.name.clone(),authorized:!g.revoked,status:g.status.clone(),error:g.error.clone()}).collect(),conflicts:self.heads().conflicts.clone(),pending_profiles:vec![],application_errors:BTreeMap::new(),pending_keys:vec![]}
    }
    /// Delivery status is diagnostic and kept in memory until the next durable
    /// publication; returns whether it changed.
    pub fn mark_offline(&mut self,peer:&str,error:Option<String>)->bool {self.set_delivery(peer,"offline",error)}
    pub fn mark_error(&mut self,peer:&str)->bool {self.set_delivery(peer,"error",Some("Authenticated settings synchronization failed; desired changes remain pending.".into()))}
    pub(crate) fn mark_unsupported(&mut self, peer: &str)->bool {
        self.set_delivery(peer,"unsupported",Some("This peer does not support retained native synchronization. Update it to receive queued preferences.".into()))
    }
    pub(crate) fn set_delivery(&mut self,peer:&str,status:&str,error:Option<String>)->bool {
        let Some(grant)=self.grants.get_mut(peer).filter(|grant|!grant.revoked) else { return false; };
        if grant.status==status && grant.error==error { return false; }
        grant.status=status.into();grant.error=error;true
    }
    /// Applies a status-only receipt (no new operations or acknowledgements).
    pub(crate) fn delivered(&mut self,authenticated_peer:&str)->bool {
        let total=self.operations.len();
        let Some(peer)=self.grants.get_mut(authenticated_peer) else { return false; };
        let status=if peer.acknowledged.len()==total {"applied"} else {"pending"};
        if peer.status==status && peer.error.is_none() { return false; }
        peer.status=status.into();peer.error=None;true
    }
}
