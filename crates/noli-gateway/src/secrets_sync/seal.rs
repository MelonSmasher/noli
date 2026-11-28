//! Versioned authenticated encryption. Only ciphertext types implement public schemas.
use std::collections::BTreeMap;

use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::{Zeroize, Zeroizing};

use super::{Result, SyncError};
use crate::accounts::AccountRecord;
use crate::auth::{OAuthTokenSet, SecretMaterial};

/// Stored only in SecretStore at `gateway.sync.x25519`.
pub struct MachineKey(StaticSecret);
impl std::fmt::Debug for MachineKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MachineKey(<redacted>)")
    }
}
impl MachineKey {
    pub fn generate() -> Result<Self> {
        Ok(Self::from_bytes(random()?))
    }
    pub fn from_bytes(mut bytes: [u8; 32]) -> Self {
        let secret = StaticSecret::from(bytes);
        bytes.zeroize();
        Self(secret)
    }
    pub fn secret_bytes(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.0.to_bytes())
    }
    pub fn public(&self) -> [u8; 32] {
        PublicKey::from(&self.0).to_bytes()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Version {
    pub epoch: u64,
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SealedKey {
    pub ephemeral: [u8; 32],
    pub nonce: [u8; 12],
    pub ciphertext: Vec<u8>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Recipient {
    pub instance_id: String,
    pub sealed_key: SealedKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretEnvelope {
    pub account_id: String,
    pub version: Version,
    pub author: String,
    pub recipients: Vec<Recipient>,
    pub nonce: [u8; 12],
    pub ciphertext: Vec<u8>,
}

/// Private typed content; only the encrypted envelope belongs on the wire.
pub enum SecretPayload<'a, F> {
    Inference { account: &'a AccountRecord, material: &'a SecretMaterial },
    Forge { account_id: &'a str, payload: &'a F },
}

impl<F> std::fmt::Debug for SecretPayload<'_, F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretPayload(<redacted>)")
    }
}

pub enum OpenedSecret<F> {
    Inference { account: AccountRecord, material: SecretMaterial },
    Forge { account_id: String, payload: F },
}

impl<F> std::fmt::Debug for OpenedSecret<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpenedSecret(<redacted>)")
    }
}

pub fn forge_account_id(account_id: &str) -> String {
    format!("forge:{account_id}")
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ForgePayloadKind { Forge }

#[derive(Serialize)]
#[serde(untagged)]
enum EncodedPayload<'a, F> {
    Inference((&'a AccountRecord, Encoded<'a>)),
    Forge { kind: ForgePayloadKind, account_id: &'a str, payload: &'a F },
}

enum DecodedPayload<F> {
    Inference((AccountRecord, Decoded)),
    Forge { kind: ForgePayloadKind, account_id: String, payload: F },
}

// Dispatch by JSON shape without serde's untagged content buffer, which would
// create an additional, non-zeroizing copy of the decrypted credentials.
impl<'de, F: Deserialize<'de>> Deserialize<'de> for DecodedPayload<F> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        use serde::de::{Error, MapAccess, SeqAccess, Visitor};
        struct PayloadVisitor<F>(std::marker::PhantomData<F>);
        impl<'de, F: Deserialize<'de>> Visitor<'de> for PayloadVisitor<F> {
            type Value = DecodedPayload<F>;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an inference credential tuple or a tagged forge payload")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error> {
                let account = sequence.next_element()?.ok_or_else(|| A::Error::invalid_length(0, &self))?;
                let material = sequence.next_element()?.ok_or_else(|| A::Error::invalid_length(1, &self))?;
                if sequence.next_element::<serde::de::IgnoredAny>()?.is_some() { return Err(A::Error::invalid_length(3, &self)); }
                Ok(DecodedPayload::Inference((account, material)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
                #[derive(Deserialize)]
                #[serde(field_identifier, rename_all = "snake_case")]
                enum Field { Kind, AccountId, Payload }
                let mut kind = None; let mut account_id = None; let mut payload = None;
                while let Some(field) = map.next_key()? {
                    match field {
                        Field::Kind => {
                            if kind.is_some() { return Err(A::Error::duplicate_field("kind")); }
                            kind = Some(map.next_value()?);
                        }
                        Field::AccountId => {
                            if account_id.is_some() { return Err(A::Error::duplicate_field("account_id")); }
                            account_id = Some(map.next_value()?);
                        }
                        Field::Payload => {
                            if payload.is_some() { return Err(A::Error::duplicate_field("payload")); }
                            payload = Some(map.next_value()?);
                        }
                    }
                }
                Ok(DecodedPayload::Forge {
                    kind: kind.ok_or_else(|| A::Error::missing_field("kind"))?,
                    account_id: account_id.ok_or_else(|| A::Error::missing_field("account_id"))?,
                    payload: payload.ok_or_else(|| A::Error::missing_field("payload"))?,
                })
            }
        }
        deserializer.deserialize_any(PayloadVisitor(std::marker::PhantomData))
    }
}

// The private codec is deliberately not JsonSchema. SecretMaterial itself stays
// non-serializable, so generic domain payloads cannot accidentally serialize it.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Encoded<'a> {
    NoKey,
    ApiKey {
        value: &'a str,
    },
    ServiceAccount {
        value: &'a str,
    },
    OAuth {
        access: &'a str,
        refresh: Option<&'a str>,
        expires_ms: i64,
        scopes: &'a crate::auth::GrantedScopes,
        id_token: Option<&'a str>,
        extra: &'a BTreeMap<String, String>,
    },
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Decoded {
    NoKey,
    ApiKey {
        value: Zeroizing<String>,
    },
    ServiceAccount {
        value: Zeroizing<String>,
    },
    OAuth {
        access: Zeroizing<String>,
        refresh: Option<Zeroizing<String>>,
        expires_ms: i64,
        #[serde(default)]
        scopes: crate::auth::GrantedScopes,
        id_token: Option<Zeroizing<String>>,
        extra: BTreeMap<String, String>,
    },
}
impl Drop for Decoded {
    fn drop(&mut self) {
        if let Self::OAuth { extra, .. } = self {
            for value in extra.values_mut() {
                value.zeroize();
            }
        }
    }
}
impl Decoded {
    fn material(mut self) -> SecretMaterial {
        match &mut self {
            Self::NoKey => SecretMaterial::NoKey,
            Self::ApiKey { value } => SecretMaterial::ApiKey(std::mem::take(value)),
            Self::ServiceAccount { value } => SecretMaterial::ServiceAccount(std::mem::take(value)),
            Self::OAuth {
                access,
                refresh,
                expires_ms,
                scopes,
                id_token,
                extra,
            } => SecretMaterial::OAuth(OAuthTokenSet {
                access: std::mem::take(access),
                refresh: refresh.take(),
                expires_ms: *expires_ms,
                scopes: std::mem::take(scopes),
                id_token: id_token.take(),
                extra: std::mem::take(extra),
            }),
        }
    }
}
fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| SyncError::Crypto)?;
    Ok(bytes)
}
fn aad(group: &str, envelope: &SecretEnvelope, recipient: &str) -> Result<Vec<u8>> {
    serde_json::to_vec(&(
        group,
        &envelope.account_id,
        envelope.version,
        &envelope.author,
        recipient,
    ))
    .map_err(|_| SyncError::Invalid)
}
fn wrapping_key(
    secret: &StaticSecret,
    public: [u8; 32],
    group: &str,
    envelope: &SecretEnvelope,
    recipient: &str,
) -> Result<Zeroizing<[u8; 32]>> {
    let shared = secret.diffie_hellman(&PublicKey::from(public));
    if !shared.was_contributory() {
        return Err(SyncError::Crypto);
    }
    let version = format!("{}:{}", envelope.version.epoch, envelope.version.sequence);
    let info = format!(
        "noli-gw-secret-v1|{group}|{}|{version}|{recipient}",
        envelope.account_id
    );
    let mut key = Zeroizing::new([0; 32]);
    Hkdf::<Sha256>::new(None, shared.as_bytes())
        .expand(info.as_bytes(), key.as_mut())
        .map_err(|_| SyncError::Crypto)?;
    Ok(key)
}

pub fn seal<F: Serialize>(
    group: &str,
    author: &str,
    version: Version,
    payload: SecretPayload<'_, F>,
    recipients: &BTreeMap<String, [u8; 32]>,
) -> Result<SecretEnvelope> {
    if recipients.is_empty() {
        return Err(SyncError::Invalid);
    }
    let (account_id, encoded) = match payload {
        SecretPayload::Inference { account, material } => {
            if account.sync != crate::accounts::SecretSyncScope::Fleet || account.id.as_str().starts_with("forge:") || !super::valid_account_id(account.id.as_str()) {
                return Err(SyncError::Invalid);
            }
            let encoded = match material {
                SecretMaterial::NoKey => Encoded::NoKey,
                SecretMaterial::ApiKey(value) => Encoded::ApiKey { value },
                SecretMaterial::ServiceAccount(value) => Encoded::ServiceAccount { value },
                SecretMaterial::OAuth(tokens) => Encoded::OAuth {
                    access: &tokens.access,
                    refresh: tokens.refresh.as_deref().map(String::as_str),
                    expires_ms: tokens.expires_ms,
                    scopes: &tokens.scopes,
                    id_token: tokens.id_token.as_deref().map(String::as_str),
                    extra: &tokens.extra,
                },
            };
            (account.id.as_str(), EncodedPayload::Inference((account, encoded)))
        }
        SecretPayload::Forge { account_id, payload } => {
            if !account_id.starts_with("forge:") || !super::valid_account_id(account_id) {
                return Err(SyncError::Invalid);
            }
            (account_id, EncodedPayload::Forge { kind: ForgePayloadKind::Forge, account_id, payload })
        }
    };
    let plaintext = Zeroizing::new(serde_json::to_vec(&encoded).map_err(|_| SyncError::Invalid)?);
    let content_key = Zeroizing::new(random::<32>()?);
    let mut envelope = SecretEnvelope {
        account_id: account_id.to_owned(),
        author: author.into(),
        version,
        recipients: Vec::with_capacity(recipients.len()),
        nonce: random()?,
        ciphertext: Vec::new(),
    };
    envelope.ciphertext = ChaCha20Poly1305::new((&*content_key).into())
        .encrypt(
            (&envelope.nonce).into(),
            Payload {
                msg: &plaintext,
                aad: &aad(group, &envelope, "")?,
            },
        )
        .map_err(|_| SyncError::Crypto)?;
    for (recipient, public) in recipients {
        let ephemeral = StaticSecret::from(random::<32>()?);
        let wrapping = wrapping_key(&ephemeral, *public, group, &envelope, recipient)?;
        let nonce = random()?;
        let ciphertext = ChaCha20Poly1305::new((&*wrapping).into())
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: &*content_key,
                    aad: &aad(group, &envelope, recipient)?,
                },
            )
            .map_err(|_| SyncError::Crypto)?;
        envelope.recipients.push(Recipient {
            instance_id: recipient.clone(),
            sealed_key: SealedKey {
                ephemeral: PublicKey::from(&ephemeral).to_bytes(),
                nonce,
                ciphertext,
            },
        });
    }
    Ok(envelope)
}

pub fn unseal<F: serde::de::DeserializeOwned>(
    group: &str,
    recipient: &str,
    key: &MachineKey,
    envelope: &SecretEnvelope,
) -> Result<OpenedSecret<F>> {
    let sealed = &envelope
        .recipients
        .iter()
        .find(|entry| entry.instance_id == recipient)
        .ok_or(SyncError::NotRecipient)?
        .sealed_key;
    let wrapping = wrapping_key(&key.0, sealed.ephemeral, group, envelope, recipient)?;
    let content_key = Zeroizing::new(
        ChaCha20Poly1305::new((&*wrapping).into())
            .decrypt(
                (&sealed.nonce).into(),
                Payload {
                    msg: &sealed.ciphertext,
                    aad: &aad(group, envelope, recipient)?,
                },
            )
            .map_err(|_| SyncError::Crypto)?,
    );
    if content_key.len() != 32 {
        return Err(SyncError::Crypto);
    }
    let cipher = ChaCha20Poly1305::new_from_slice(&content_key).map_err(|_| SyncError::Crypto)?;
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                (&envelope.nonce).into(),
                Payload {
                    msg: &envelope.ciphertext,
                    aad: &aad(group, envelope, "")?,
                },
            )
            .map_err(|_| SyncError::Crypto)?,
    );
    let decoded: DecodedPayload<F> = serde_json::from_slice(&plaintext).map_err(|_| SyncError::Invalid)?;
    match decoded {
        DecodedPayload::Inference((mut account, material)) => {
            if account.id.as_str() != envelope.account_id
                || account.id.as_str().starts_with("forge:")
                || !super::valid_account_id(account.id.as_str())
                || account.secret != crate::auth::SecretRef::for_account(&account.id)
                || account.sync != crate::accounts::SecretSyncScope::Fleet
            {
                return Err(SyncError::Invalid);
            }
            let material = material.material();
            if let SecretMaterial::OAuth(tokens) = &material {
                crate::auth::lifecycle::enforce_scope_admission(&mut account, &tokens.scopes);
            }
            crate::auth::lifecycle::validate_material(&account, &material).map_err(|_| SyncError::Invalid)?;
            Ok(OpenedSecret::Inference { account, material })
        }
        DecodedPayload::Forge { kind: ForgePayloadKind::Forge, account_id, payload } => {
            if account_id != envelope.account_id || !account_id.starts_with("forge:") || !super::valid_account_id(&account_id) {
                return Err(SyncError::Invalid);
            }
            Ok(OpenedSecret::Forge { account_id, payload })
        }
    }
}

#[cfg(test)]
mod native_payload_tests {
    use super::*;

    #[derive(Serialize, Deserialize)]
    struct NativeGrant { token: Zeroizing<String>, revision: u64 }

    #[test]
    fn native_payload_is_typed_namespaced_authenticated_and_redacted() {
        let key = MachineKey::generate().unwrap();
        let recipients = BTreeMap::from([("peer".into(), key.public())]);
        let grant = NativeGrant { token: Zeroizing::new("private-native-codec-canary".into()), revision: 7 };
        let account = forge_account_id(&uuid::Uuid::new_v4().to_string());
        let payload = SecretPayload::Forge { account_id: &account, payload: &grant };
        assert!(!format!("{payload:?}").contains(grant.token.as_str()));
        let envelope = seal("fleet", "issuer", Version { epoch: 1, sequence: 1 }, payload, &recipients).unwrap();
        assert!(!serde_json::to_string(&envelope).unwrap().contains(grant.token.as_str()));
        let opened = unseal::<NativeGrant>("fleet", "peer", &key, &envelope).unwrap();
        assert!(!format!("{opened:?}").contains(grant.token.as_str()));
        let OpenedSecret::Forge { account_id, payload } = opened else { panic!("wrong secret domain"); };
        assert_eq!(account_id, account); assert_eq!(payload.revision, 7); assert!(payload.token == grant.token);
        assert!(unseal::<()>("fleet", "peer", &key, &envelope).is_err(), "an inference-only consumer cannot decode a native grant");
        let mut altered = envelope; altered.account_id = "actor".into();
        assert!(unseal::<NativeGrant>("fleet", "peer", &key, &altered).is_err());
        for invalid in ["actor", "forge:actor", "forge:", "forge:forge:00000000-0000-0000-0000-000000000000", "other:00000000-0000-0000-0000-000000000000"] {
            assert!(seal("fleet", "issuer", Version { epoch: 1, sequence: 1 }, SecretPayload::Forge { account_id: invalid, payload: &grant }, &recipients).is_err());
        }
    }
}
