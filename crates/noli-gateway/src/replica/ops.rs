//! Signed domain-scoped causal operations. Native sync supplies the signing key.
use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Domain, ReplicaError, Result};

pub const MAX_AUTHORS: usize = 1024;
pub type Frontier = BTreeMap<String, u64>;
/// Frontiers are domain-specific: withholding one domain must not acknowledge
/// its missing operations merely because a later sequence from another arrived.
pub type DomainFrontiers = BTreeMap<Domain, Frontier>;
/// Author allowlists are local domain policy, authenticated by the Mesh sender.
pub type DomainAuthors = BTreeMap<Domain, BTreeSet<String>>;

#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct OpId {
    pub author: String,
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub id: OpId,
    pub group: String,
    pub domain: Domain,
    pub key: String,
    pub payload: Value,
    /// Signed observed frontier, not a requirement to apply foreign history.
    /// The own-author entry is the previous operation in this domain and is
    /// mandatory for gap-free receipts; usage application is commutative.
    pub context: Frontier,
    pub signature: String,
}

impl Operation {
    fn signable(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "noli.gateway.replica.v1",
            &self.id,
            &self.group,
            self.domain,
            &self.key,
            &self.payload,
            &self.context,
        ))?)
    }

    pub fn sign(&mut self, key: &SigningKey) -> Result<()> {
        self.validate()?;
        self.signature = STANDARD.encode(key.sign(&self.signable()?).to_bytes());
        Ok(())
    }

    pub fn verify(&self, key: &VerifyingKey) -> Result<()> {
        self.validate()?;
        let mut bytes = [0; 64];
        let count = STANDARD
            .decode_slice(&self.signature, &mut bytes)
            .map_err(|_| ReplicaError::Signature)?;
        if count != bytes.len() {
            return Err(ReplicaError::Signature);
        }
        let signature = Signature::from_bytes(&bytes);
        key.verify_strict(&self.signable()?, &signature)
            .map_err(|_| ReplicaError::Signature)
    }

    pub fn encoded_len(&self) -> Result<usize> {
        encoded_len(self)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if !identifier(&self.id.author)
            || !identifier(&self.group)
            || self.id.seq == 0
            || self.id.seq > i64::MAX as u64
            || self.key.is_empty()
            || self.key.len() > 1024
            || self.context.len() > MAX_AUTHORS
            || self
                .context
                .iter()
                .any(|(author, seq)| !identifier(author) || *seq == 0 || *seq > i64::MAX as u64)
            || self
                .context
                .get(&self.id.author)
                .is_some_and(|seq| *seq >= self.id.seq)
        {
            return Err(ReplicaError::Invalid);
        }
        match self.domain {
            Domain::Policy => crate::policy::replicate::validate_operation(self)?,
            Domain::Usage => {
                super::usage::validate_operation(self)?;
            }
            Domain::Secrets => {
                let secret = crate::secrets_sync::SecretOp::deserialize(&self.payload)?;
                secret
                    .validate(&self.id.author, &self.key)
                    .map_err(|_| ReplicaError::Invalid)?;
            }
            Domain::Serve => {
                super::serve::ServeOffer::deserialize(&self.payload)?.validate(&self.key)?
            }
            Domain::UsageProjects => {
                super::projects::validate_operation(self)?;
            }
        }
        Ok(())
    }
}

/// Serialize directly into a byte counter, rather than allocating a second copy.
pub fn encoded_len(value: &impl Serialize) -> Result<usize> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value)?;
    Ok(counter.0)
}

pub(crate) fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "mode",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum DesiredValue<T = Value> {
    Set(T),
    Default,
    Inherit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyValue<T = Value> {
    /// Fleet or a logical machine id; never a filesystem profile path.
    pub profile: String,
    pub desired: DesiredValue<T>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UsageValue {
    pub origin: String,
    pub attempt_id: String,
    /// Finalized, human-safe attempt record supplied by the usage consumer.
    pub record: super::usage::UsageRecord,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PolicyConflict {
    pub profile: String,
    pub field: String,
    pub candidates: Vec<Operation>,
}
