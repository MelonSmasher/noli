//! Gateway credentials use the server's chosen SecretStore, never gateway.db.
//! All backend I/O runs on Tokio's blocking pool. Backend/decoder error text is
//! intentionally not propagated: it can contain the stored credential.
//! Native lifecycle admission CAS-wraps original credentials with a durable
//! revision without renewing them. Host admission/queue reads are observational:
//! only account-serialized lifecycle snapshots publish shared generation stamps.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use noli_gateway::auth::{CredentialVault, OAuthTokenSet, SecretMaterial, SecretRef, VaultError};
use noli_gateway::auth::refresh::CredentialGeneration;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::secrets::SecretStore;

/// The Gateway view of the existing platform/file credential store.
#[derive(Clone)]
pub struct SecretStoreVault {
    secrets: Arc<dyn SecretStore>,
    generations: Arc<parking_lot::Mutex<BTreeMap<SecretRef, CredentialGeneration>>>,
}

impl std::fmt::Debug for SecretStoreVault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A backend's Debug implementation is not a credential boundary.
        f.debug_struct("SecretStoreVault").finish_non_exhaustive()
    }
}

impl SecretStoreVault {
    pub fn new(secrets: Arc<dyn SecretStore>) -> Self {
        Self { secrets, generations: Arc::default() }
    }

    /// Loads or creates the machine's encryption identity atomically. Call only
    /// on a blocking worker; the private key never passes through gateway.db.
    pub(super) fn machine_key(
        &self,
    ) -> Result<noli_gateway::secrets_sync::seal::MachineKey, VaultError> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        const KEY: &str = "gateway.sync.x25519";
        let generated =
            noli_gateway::secrets_sync::seal::MachineKey::generate().map_err(|_| unavailable())?;
        let encoded = Zeroizing::new(STANDARD.encode(generated.secret_bytes().as_slice()));
        let _ = self
            .secrets
            .compare_exchange(KEY, None, Some(&encoded))
            .map_err(|_| unavailable())?;
        let encoded = Zeroizing::new(
            self.secrets
                .get(KEY)
                .map_err(|_| unavailable())?
                .ok_or_else(unavailable)?,
        );
        let bytes = Zeroizing::new(
            STANDARD
                .decode(encoded.as_bytes())
                .map_err(|_| unavailable())?,
        );
        let bytes: [u8; 32] = bytes.as_slice().try_into().map_err(|_| unavailable())?;
        Ok(noli_gateway::secrets_sync::seal::MachineKey::from_bytes(
            bytes,
        ))
    }

    /// The replica consumer holds its membership guard and account mutex while
    /// executing this fenced write on the database's blocking writer. An outbox
    /// acknowledgement is committed only after this CAS succeeds.
    pub(super) fn put_synced(
        &self,
        key: &SecretRef,
        material: &SecretMaterial,
    ) -> Result<(), VaultError> {
        validate(key)?;
        let material = match material {
            SecretMaterial::NoKey => EncodedSecret::NoKey,
            SecretMaterial::ApiKey(value) => EncodedSecret::ApiKey { value },
            SecretMaterial::ServiceAccount(value) => EncodedSecret::ServiceAccount { value },
            SecretMaterial::OAuth(tokens) => EncodedSecret::OAuth {
                access: &tokens.access,
                refresh: tokens.refresh.as_ref().map(|s| s.as_str()),
                expires_ms: tokens.expires_ms,
                scopes: &tokens.scopes,
                id_token: tokens.id_token.as_ref().map(|s| s.as_str()),
                extra: &tokens.extra,
            },
        };
        let expected = self
            .secrets
            .get(key.as_str())
            .map_err(|_| unavailable())?
            .map(Zeroizing::new);
        let revision = uuid::Uuid::new_v4();
        let encoded = Zeroizing::new(
            serde_json::to_string(&EncodedRecord {
                revision,
                material: Some(material),
            })
            .map_err(|_| unavailable())?,
        );
        if self
            .secrets
            .compare_exchange(
                key.as_str(),
                expected.as_ref().map(|value| value.as_str()),
                Some(&encoded),
            )
            .map_err(|_| unavailable())?
        {
            self.generations.lock().insert(key.clone(), CredentialGeneration::from_revision(revision));
            Ok(())
        } else {
            Err(VaultError::Conflict(key.clone()))
        }
    }
}

#[derive(Serialize)]
struct EncodedRecord<'a> {
    revision: uuid::Uuid,
    material: Option<EncodedSecret<'a>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DecodedRecord {
    Versioned {
        revision: uuid::Uuid,
        material: Option<DecodedSecret>,
    },
    // Existing records promote on guarded native admission or their next mutation.
    Original(DecodedSecret),
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum EncodedSecret<'a> {
    NoKey,
    ApiKey {
        value: &'a str,
    },
    OAuth {
        access: &'a str,
        refresh: Option<&'a str>,
        expires_ms: i64,
        scopes: &'a noli_gateway::auth::GrantedScopes,
        id_token: Option<&'a str>,
        extra: &'a BTreeMap<String, String>,
    },
    ServiceAccount {
        value: &'a str,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum DecodedSecret {
    NoKey,
    ApiKey {
        value: Zeroizing<String>,
    },
    OAuth {
        access: Zeroizing<String>,
        refresh: Option<Zeroizing<String>>,
        expires_ms: i64,
        #[serde(default)]
        scopes: noli_gateway::auth::GrantedScopes,
        id_token: Option<Zeroizing<String>>,
        extra: BTreeMap<String, String>,
    },
    ServiceAccount {
        value: Zeroizing<String>,
    },
}

impl Drop for DecodedSecret {
    fn drop(&mut self) {
        if let Self::OAuth { extra, .. } = self {
            for value in extra.values_mut() {
                value.zeroize();
            }
        }
    }
}

impl DecodedSecret {
    fn into_material(mut self) -> SecretMaterial {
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

fn validate(key: &SecretRef) -> Result<(), VaultError> {
    let valid = key
        .account()
        .and_then(|account| {
            uuid::Uuid::parse_str(account.as_str())
                .ok()
                .map(|id| id.to_string() == account.as_str())
        })
        .unwrap_or(false);
    if valid {
        Ok(())
    } else {
        Err(VaultError::Unavailable(
            "invalid gateway credential reference".into(),
        ))
    }
}

fn unavailable() -> VaultError {
    VaultError::Unavailable("credential backend operation failed".into())
}

#[async_trait]
impl CredentialVault for SecretStoreVault {
    async fn get(&self, key: &SecretRef) -> Result<Option<SecretMaterial>, VaultError> {
        let vault = self.clone();
        let key = key.clone();
        tokio::task::spawn_blocking(move || vault.read_snapshot_blocking(&key)
            .map(|value| value.map(|(material, _)| material)))
            .await.map_err(|_| unavailable())?
    }

    async fn snapshot(&self, key: &SecretRef) -> Result<Option<(SecretMaterial, Option<CredentialGeneration>)>, VaultError> {
        let vault = self.clone();
        let reference = key.clone();
        let snapshot = tokio::task::spawn_blocking(move || vault.read_snapshot_blocking(&reference))
            .await.map_err(|_| unavailable())??;
        // Publish only in the still-live caller holding the account guard.
        // A cancelled blocking read must not later overwrite a newer cache stamp.
        self.observe_generation(key, snapshot.as_ref().and_then(|(_, generation)| *generation));
        Ok(snapshot)
    }

    async fn read_snapshot(&self, key: &SecretRef) -> Result<Option<(SecretMaterial, Option<CredentialGeneration>)>, VaultError> {
        let vault = self.clone();
        let reference = key.clone();
        tokio::task::spawn_blocking(move || vault.read_snapshot_blocking(&reference))
            .await.map_err(|_| unavailable())?
    }

    async fn ensure_versioned_snapshot(&self, key: &SecretRef) -> Result<Option<(SecretMaterial, Option<CredentialGeneration>)>, VaultError> {
        let vault = self.clone();
        let reference = key.clone();
        let snapshot = tokio::task::spawn_blocking(move || vault.ensure_versioned_snapshot_blocking(&reference))
            .await.map_err(|_| unavailable())??;
        // Like snapshot(), only its live, account-serialized caller publishes.
        self.observe_generation(key, snapshot.as_ref().and_then(|(_, generation)| *generation));
        Ok(snapshot)
    }

    fn cached_generation(&self, key: &SecretRef) -> Option<CredentialGeneration> {
        self.generations.lock().get(key).copied()
    }

    fn load_generation_blocking(&self, key: &SecretRef) -> Result<Option<CredentialGeneration>, VaultError> {
        let snapshot = match self.read_snapshot_blocking(key) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.observe_generation(key, None);
                return Err(error);
            }
        };
        let generation = snapshot.and_then(|(_, generation)| generation);
        self.observe_generation(key, generation);
        Ok(generation)
    }

    async fn put(&self, key: &SecretRef, material: &SecretMaterial) -> Result<(), VaultError> {
        self.put_checked(key, material, None).await.map(|_| ())
    }
    async fn put_if(&self, key: &SecretRef, material: &SecretMaterial, valid: noli_gateway::auth::RejectionCheck) -> Result<bool, VaultError> {
        self.put_checked(key, material, Some(valid)).await
    }

    async fn delete(&self, key: &SecretRef) -> Result<(), VaultError> {
        self.replace(key, None, None).await?;
        self.observe_generation(key, None);
        Ok(())
    }
}

impl SecretStoreVault {
    /// Caller serializes snapshot publication with this account's mutations.
    fn observe_generation(&self, key: &SecretRef, generation: Option<CredentialGeneration>) {
        let mut cache = self.generations.lock();
        if let Some(generation) = generation { cache.insert(key.clone(), generation); }
        else { cache.remove(key); }
    }

    fn read_snapshot_blocking(&self, key: &SecretRef) -> Result<Option<(SecretMaterial, Option<CredentialGeneration>)>, VaultError> {
        validate(key)?;
        let Some(text) = self.secrets.get(key.as_str()).map_err(|_| unavailable())?.map(Zeroizing::new) else { return Ok(None); };
        match serde_json::from_str::<DecodedRecord>(&text) {
            Ok(DecodedRecord::Versioned { revision, material }) => Ok(material.map(|material|
                (material.into_material(), Some(CredentialGeneration::from_revision(revision))))),
            Ok(DecodedRecord::Original(material)) => Ok(Some((material.into_material(), None))),
            Err(_) => Err(VaultError::Corrupt(key.clone())),
        }
    }

    fn ensure_versioned_snapshot_blocking(&self, key: &SecretRef) -> Result<Option<(SecretMaterial, Option<CredentialGeneration>)>, VaultError> {
        validate(key)?;
        let Some(text) = self.secrets.get(key.as_str()).map_err(|_| unavailable())?.map(Zeroizing::new) else { return Ok(None); };
        match serde_json::from_str::<DecodedRecord>(&text).map_err(|_| VaultError::Corrupt(key.clone()))? {
            DecodedRecord::Versioned { revision, material } => Ok(material.map(|material|
                (material.into_material(), Some(CredentialGeneration::from_revision(revision))))),
            DecodedRecord::Original(material) => {
                let revision = uuid::Uuid::new_v4();
                // The original text was validated above. Wrapping it preserves
                // the exact credential; no refresh, native login or profile I/O.
                let encoded = Zeroizing::new(format!("{{\"revision\":\"{revision}\",\"material\":{}}}", text.as_str()));
                if !self.secrets.compare_exchange(key.as_str(), Some(&text), Some(&encoded)).map_err(|_| unavailable())? {
                    // A concurrent authoritative replacement won. Observe it
                    // once; never retry promotion against, or overwrite, it.
                    return self.read_snapshot_blocking(key);
                }
                Ok(Some((material.into_material(), Some(CredentialGeneration::from_revision(revision)))))
            }
        }
    }

    async fn put_checked(&self, key: &SecretRef, material: &SecretMaterial, valid: Option<noli_gateway::auth::RejectionCheck>) -> Result<bool, VaultError> {
        let encoded = match material {
            SecretMaterial::NoKey => EncodedSecret::NoKey,
            SecretMaterial::ApiKey(value) => EncodedSecret::ApiKey { value },
            SecretMaterial::ServiceAccount(value) => EncodedSecret::ServiceAccount { value },
            SecretMaterial::OAuth(tokens) => EncodedSecret::OAuth {
                access: &tokens.access, refresh: tokens.refresh.as_ref().map(|s| s.as_str()),
                expires_ms: tokens.expires_ms, scopes: &tokens.scopes,
                id_token: tokens.id_token.as_ref().map(|s| s.as_str()), extra: &tokens.extra,
            },
        };
        let Some(revision) = self.replace(key, Some(encoded), valid).await? else { return Ok(false); };
        self.observe_generation(key, Some(revision));
        Ok(true)
    }

    async fn replace(
        &self,
        key: &SecretRef,
        material: Option<EncodedSecret<'_>>,
        valid: Option<noli_gateway::auth::RejectionCheck>,
    ) -> Result<Option<CredentialGeneration>, VaultError> {
        validate(key)?;
        // Even identical values and deletions get a unique revision. Tombstones
        // prevent a delayed write from treating delete/recreate as the old value.
        let record = EncodedRecord {
            revision: uuid::Uuid::new_v4(),
            material,
        };
        let revision = CredentialGeneration::from_revision(record.revision);
        let encoded = Zeroizing::new(serde_json::to_string(&record).map_err(|_| unavailable())?);
        // Capture the expected generation before dispatching a mutation. A
        // cancelled read cannot later start a write, and a queued write cannot
        // adopt a newer generation merely because its blocking thread ran late.
        let store = self.secrets.clone();
        let reference = key.clone();
        let expected = tokio::task::spawn_blocking(move || {
            store
                .get(reference.as_str())
                .map(|value| value.map(Zeroizing::new))
                .map_err(|_| unavailable())
        })
        .await
        .map_err(|_| unavailable())??;
        let store = self.secrets.clone();
        let key = key.clone();
        tokio::task::spawn_blocking(move || {
            if valid.as_ref().is_some_and(|valid| !valid()) { return Ok(None); }
            if store
                .compare_exchange(
                    key.as_str(),
                    expected.as_ref().map(|value| value.as_str()),
                    Some(&encoded),
                )
                .map_err(|_| unavailable())?
            {
                Ok(Some(revision))
            } else {
                Err(VaultError::Conflict(key))
            }
        })
        .await
        .map_err(|_| unavailable())?
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::secrets::{FileStore, SecretError};
    use noli_gateway::accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
    use noli_gateway::ids::{AccountId, MachineId};
    use noli_gateway::ledger::store::GatewayStore;
    use noli_gateway::provider::{Channel, ProviderFamily};
    use noli_ui_api::{SecretStoreInfo, SecretStoreKind};
    use std::sync::atomic::{AtomicBool, Ordering};

    fn encoded(material: &SecretMaterial) -> Zeroizing<String> {
        let secret = match material {
            SecretMaterial::NoKey => EncodedSecret::NoKey,
            SecretMaterial::ApiKey(value) => EncodedSecret::ApiKey { value },
            SecretMaterial::ServiceAccount(value) => EncodedSecret::ServiceAccount { value },
            SecretMaterial::OAuth(tokens) => EncodedSecret::OAuth {
                access: &tokens.access,
                refresh: tokens.refresh.as_ref().map(|s| s.as_str()),
                expires_ms: tokens.expires_ms,
                scopes: &tokens.scopes,
                id_token: tokens.id_token.as_ref().map(|s| s.as_str()),
                extra: &tokens.extra,
            },
        };
        Zeroizing::new(serde_json::to_string(&secret).unwrap())
    }

    #[tokio::test]
    async fn vault_roundtrips_all_material_without_leaking_into_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(FileStore::new(dir.path().join("secrets.json")));
        let vault = SecretStoreVault::new(secrets.clone());
        let store = GatewayStore::open(dir.path()).unwrap();
        let id = AccountId::generate();
        let key = SecretRef::for_account(&id);
        let record = AccountRecord {
            id,
            family: ProviderFamily::OpenAi,
            channel: Channel::ApiKey { workspace_id: None },
            label: "Work".into(),
            plan: None,
            secret: key.clone(),
            state: AccountState::Ready,
            origin: MachineId::new("local"),
            sync: SecretSyncScope::Fleet,
            created_ms: 1,
            updated_ms: 1,
        };
        store.upsert(record.clone()).unwrap();
        // Synthetic random canary, never printed even if an assertion fails.
        let canary = Zeroizing::new(uuid::Uuid::new_v4().to_string());
        let materials = [
            SecretMaterial::ApiKey(canary.clone()),
            SecretMaterial::ServiceAccount(Zeroizing::new(format!(
                "{{\"private_key\":\"{}\"}}",
                canary.as_str()
            ))),
            SecretMaterial::OAuth(OAuthTokenSet {
                access: canary.clone(),
                refresh: Some(canary.clone()),
                expires_ms: 123,
                scopes: Default::default(),
                id_token: Some(canary.clone()),
                extra: BTreeMap::from([("project".into(), canary.to_string())]),
            }),
        ];
        assert!(vault.get(&key).await.unwrap().is_none());
        for material in materials {
            vault.put(&key, &material).await.unwrap();
            assert!(
                std::fs::read_to_string(dir.path().join("secrets.json"))
                    .unwrap()
                    .contains(canary.as_str()),
                "positive canary control failed"
            );
            let reopened = SecretStoreVault::new(secrets.clone());
            let recovered = reopened.get(&key).await.unwrap().unwrap();
            assert!(
                encoded(&material) == encoded(&recovered),
                "credential roundtrip mismatch"
            );
            assert!(!format!("{material:?} {recovered:?} {vault:?}").contains(canary.as_str()));
            let documents = [
                serde_json::to_string(&record).unwrap(),
                noli_ui_api::schema_json().to_string(),
                noli_wire::schema_json().to_string(),
                include_str!("../../../../protocol/noli-client.schema.json").into(),
                include_str!("../../../../protocol/noli-agent.schema.json").into(),
                serde_json::to_string(&noli_ui_api::gateway::GatewayItem::Accounts(vec![]))
                    .unwrap(),
            ];
            for document in documents {
                assert!(!document.contains(canary.as_str()));
            }
            for entry in std::fs::read_dir(dir.path().join("gateway")).unwrap() {
                let bytes = std::fs::read(entry.unwrap().path()).unwrap();
                assert!(
                    !bytes
                        .windows(canary.len())
                        .any(|part| part == canary.as_bytes()),
                    "credential reached gateway storage"
                );
            }
            vault.delete(&key).await.unwrap();
            vault.delete(&key).await.unwrap();
            assert!(vault.get(&key).await.unwrap().is_none());
            assert!(
                !std::fs::read_to_string(dir.path().join("secrets.json"))
                    .unwrap()
                    .contains(canary.as_str()),
                "deleted credential remains in the tombstone"
            );
        }
        assert!(noli_platform::fs::is_private(dir.path().join("secrets.json")).unwrap());
        // Malformed stored text is not copied into the public error.
        secrets.set(key.as_str(), &canary).unwrap();
        let error = vault.get(&key).await.unwrap_err();
        assert!(matches!(error, VaultError::Corrupt(_)));
        assert!(!format!("{error:?} {error}").contains(canary.as_str()));
    }

    #[tokio::test]
    async fn vault_migrates_original_credentials_on_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(FileStore::new(dir.path().join("secrets.json")));
        let key = SecretRef::for_account(&AccountId::generate());
        let material = SecretMaterial::ApiKey("migration-fixture".to_owned().into());
        secrets.set(key.as_str(), &encoded(&material)).unwrap();
        let vault = SecretStoreVault::new(secrets.clone());
        assert!(encoded(&vault.get(&key).await.unwrap().unwrap()) == encoded(&material));
        vault.put(&key, &material).await.unwrap();
        let saved = Zeroizing::new(secrets.get(key.as_str()).unwrap().unwrap());
        assert!(matches!(
            serde_json::from_str::<DecodedRecord>(&saved).unwrap(),
            DecodedRecord::Versioned {
                material: Some(_),
                ..
            }
        ));
        let reopened = SecretStoreVault::new(secrets);
        assert!(encoded(&reopened.get(&key).await.unwrap().unwrap()) == encoded(&material));
    }

    #[tokio::test]
    async fn oauth_scopes_and_durable_generation_survive_vault_restart() {
        use noli_gateway::auth::GrantedScopes;
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(FileStore::new(dir.path().join("secrets.json")));
        let key = SecretRef::for_account(&AccountId::generate());
        // A historical payload with no scopes is unknown, not requested grants.
        let mut legacy = serde_json::to_value(EncodedSecret::OAuth {
            access: "synthetic", refresh: Some("synthetic-refresh"), expires_ms: 42,
            scopes: &GrantedScopes::Unknown, id_token: None, extra: &BTreeMap::new(),
        }).unwrap();
        legacy.as_object_mut().unwrap().remove("scopes");
        secrets.set(key.as_str(), &legacy.to_string()).unwrap();
        let vault = SecretStoreVault::new(secrets.clone());
        let (material, generation) = vault.snapshot(&key).await.unwrap().unwrap();
        assert!(generation.is_none());
        let SecretMaterial::OAuth(mut tokens) = material else { panic!("OAuth fixture"); };
        assert_eq!(tokens.scopes, GrantedScopes::Unknown);
        let mut previous = None;
        for scopes in [GrantedScopes::Unknown, GrantedScopes::Known(Default::default()), GrantedScopes::Known(["user:inference".into()].into_iter().collect())] {
            tokens.scopes = scopes.clone();
            vault.put(&key, &SecretMaterial::OAuth(tokens.clone())).await.unwrap();
            let (material, generation) = vault.snapshot(&key).await.unwrap().unwrap();
            let generation = generation.unwrap();
            assert_ne!(Some(generation), previous);
            previous = Some(generation);
            let reopened = SecretStoreVault::new(secrets.clone());
            let startup = reopened.clone(); let reference = key.clone();
            assert_eq!(tokio::task::spawn_blocking(move || startup.load_generation_blocking(&reference)).await.unwrap().unwrap(), Some(generation));
            assert_eq!(reopened.cached_generation(&key), Some(generation));
            let (recovered, stable) = reopened.snapshot(&key).await.unwrap().unwrap();
            assert_eq!(stable, Some(generation));
            assert!(matches!(material, SecretMaterial::OAuth(tokens) if tokens.scopes == scopes));
            assert!(matches!(recovered, SecretMaterial::OAuth(tokens) if tokens.scopes == scopes));
        }
    }

    struct FailingStore {
        origin_thread: std::thread::ThreadId,
        called: AtomicBool,
        canary: Zeroizing<String>,
    }

    impl std::fmt::Debug for FailingStore {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.canary)
        }
    }

    impl FailingStore {
        fn fail<T>(&self) -> Result<T, SecretError> {
            assert_ne!(
                std::thread::current().id(),
                self.origin_thread,
                "secret I/O ran on async thread"
            );
            self.called.store(true, Ordering::SeqCst);
            Err(SecretError(self.canary.to_string()))
        }
    }

    impl SecretStore for FailingStore {
        fn get(&self, _: &str) -> Result<Option<String>, SecretError> {
            self.fail()
        }
        fn set(&self, _: &str, _: &str) -> Result<(), SecretError> {
            self.fail()
        }
        fn compare_exchange(
            &self,
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<bool, SecretError> {
            self.fail()
        }
        fn delete(&self, _: &str) -> Result<(), SecretError> {
            self.fail()
        }
        fn info(&self) -> SecretStoreInfo {
            SecretStoreInfo {
                kind: SecretStoreKind::File,
                location: "test".into(),
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn vault_offloads_backend_io_and_redacts_backend_errors_and_debug() {
        let store = Arc::new(FailingStore {
            origin_thread: std::thread::current().id(),
            called: AtomicBool::new(false),
            canary: Zeroizing::new(uuid::Uuid::new_v4().to_string()),
        });
        let vault = SecretStoreVault::new(store.clone());
        let key = SecretRef::for_account(&AccountId::generate());
        let errors = [
            vault.get(&key).await.unwrap_err(),
            vault
                .put(&key, &SecretMaterial::ApiKey(Zeroizing::new(String::new())))
                .await
                .unwrap_err(),
            vault.delete(&key).await.unwrap_err(),
        ];
        assert!(store.called.load(Ordering::SeqCst));
        for error in errors {
            assert!(!format!("{error:?} {error} {vault:?}").contains(store.canary.as_str()));
        }
        store.called.store(false, Ordering::SeqCst);
        let bad: SecretRef = serde_json::from_str("\"unowned-key\"").unwrap();
        assert!(vault.get(&bad).await.is_err());
        assert!(vault.delete(&bad).await.is_err());
        assert!(
            !store.called.load(Ordering::SeqCst),
            "invalid reference escaped the namespace"
        );
    }


    struct GatedReadStore {
        inner: FileStore,
        hold: AtomicBool,
        entered: tokio::sync::Notify,
        released: parking_lot::Mutex<bool>,
        release: parking_lot::Condvar,
    }
    impl std::fmt::Debug for GatedReadStore {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("GatedReadStore") }
    }
    struct ReleaseRead(Arc<GatedReadStore>);
    impl Drop for ReleaseRead {
        fn drop(&mut self) {
            *self.0.released.lock() = true;
            self.0.release.notify_all();
        }
    }
    impl GatedReadStore {
        fn new(path: std::path::PathBuf) -> Arc<Self> {
            Arc::new(Self { inner: FileStore::new(path), hold: AtomicBool::new(false),
                entered: tokio::sync::Notify::new(), released: parking_lot::Mutex::new(false), release: parking_lot::Condvar::new() })
        }
        fn hold_next_read(self: &Arc<Self>) -> ReleaseRead {
            *self.released.lock() = false;
            self.hold.store(true, Ordering::SeqCst);
            ReleaseRead(self.clone())
        }
    }
    impl SecretStore for GatedReadStore {
        fn get(&self, key: &str) -> Result<Option<String>, SecretError> {
            // Capture A before the gate: a concurrent mutation must remain able
            // to read and commit B while this stale result is in flight.
            let result = self.inner.get(key);
            if self.hold.swap(false, Ordering::SeqCst) {
                self.entered.notify_one();
                let mut released = self.released.lock();
                while !*released { self.release.wait(&mut released); }
            }
            result
        }
        fn set(&self, key: &str, value: &str) -> Result<(), SecretError> { self.inner.set(key, value) }
        fn compare_exchange(&self, key: &str, expected: Option<&str>, replacement: Option<&str>) -> Result<bool, SecretError> {
            self.inner.compare_exchange(key, expected, replacement)
        }
        fn delete(&self, key: &str) -> Result<(), SecretError> { self.inner.delete(key) }
        fn info(&self) -> SecretStoreInfo { self.inner.info() }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_native_admission_read_cannot_roll_back_a_new_vault_generation_or_its_refresh() {
        use noli_gateway::auth::{AccessProvider, refresh::{AlwaysRefreshGate, RefreshAccessProvider}};
        use crate::gateway::auth::tests::support::auth_client::{MockNative, client};
        let dir = tempfile::tempdir().unwrap();
        let backend = GatedReadStore::new(dir.path().join("secrets.json"));
        let vault = Arc::new(SecretStoreVault::new(backend.clone()));
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let mock = MockNative::start().await;
        let id = AccountId::generate();
        let record = AccountRecord { id: id.clone(), secret: SecretRef::for_account(&id), family: ProviderFamily::OpenAi,
            channel: Channel::Subscription, label: "Native generation fence".into(), plan: None, state: AccountState::Ready,
            origin: MachineId::new("vault-test"), sync: SecretSyncScope::ThisMachine, created_ms: 0, updated_ms: 0 };
        vault.put(&record.secret, &SecretMaterial::OAuth(mock.tokens(record.family))).await.unwrap();
        store.upsert(record.clone()).unwrap();
        let access = Arc::new(RefreshAccessProvider::new(store.clone(), vault.clone(), client(&mock), Arc::new(AlwaysRefreshGate)));
        access.set_settings(Arc::new(crate::gateway::auth::tests::support::account_settings::Settings(store.clone())));
        let grant_a = access.access(&id).await.unwrap();
        let generation_a = grant_a.generation;
        let host = crate::gateway::auth::tests::native_host(dir.path(), vault.clone());
        let context = noli_gateway::provider::AccountCtx { record: record.clone(), access: grant_a, proxy: None, headers: Default::default() };
        let held = backend.hold_next_read();
        let admission = tokio::spawn(async move { host.quota(&context, &tokio_util::sync::CancellationToken::new()).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), backend.entered.notified()).await.unwrap();
        let generation_b = {
            let _guard = access.lock_account(&id).await;
            vault.put(&record.secret, &SecretMaterial::OAuth(mock.tokens(record.family))).await.unwrap();
            access.replaced(&id);
            vault.cached_generation(&record.secret).unwrap()
        };
        assert_ne!(generation_a, generation_b);
        drop(held);
        assert!(tokio::time::timeout(std::time::Duration::from_secs(5), admission).await.unwrap().unwrap().is_err(),
            "the test resolver cannot launch an official client");
        assert_eq!(vault.cached_generation(&record.secret), Some(generation_b));
        assert_eq!(access.current_generation(&id), Some(generation_b));
        let refreshed = access.force_refresh(&id).await.unwrap();
        assert_ne!(refreshed.generation, generation_b);
        assert_eq!(vault.cached_generation(&record.secret), Some(refreshed.generation));
        assert_eq!(access.current_generation(&id), Some(refreshed.generation));
        assert_eq!(store.get(&id).unwrap().state, AccountState::Ready);
        assert_eq!(mock.stats().refreshes, 1);
        assert_eq!(mock.stats().reuse_detections, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn adversarial_original_native_promotion_reads_concurrent_replacement_without_overwriting_it() {
        let dir = tempfile::tempdir().unwrap();
        let backend = GatedReadStore::new(dir.path().join("secrets.json"));
        let key = SecretRef::for_account(&AccountId::generate());
        let original = SecretMaterial::OAuth(OAuthTokenSet { access: "original-native".to_owned().into(),
            refresh: Some("original-refresh".to_owned().into()), expires_ms: i64::MAX, scopes: Default::default(), id_token: None, extra: Default::default() });
        backend.set(key.as_str(), &encoded(&original)).unwrap();
        let vault = Arc::new(SecretStoreVault::new(backend.clone()));
        let held = backend.hold_next_read();
        let migration = tokio::spawn({ let vault = vault.clone(); let key = key.clone(); async move { vault.ensure_versioned_snapshot(&key).await } });
        tokio::time::timeout(std::time::Duration::from_secs(5), backend.entered.notified()).await.unwrap();
        let replacement = SecretMaterial::ApiKey("replacement-material".to_owned().into());
        vault.put(&key, &replacement).await.unwrap();
        let generation_b = vault.cached_generation(&key).unwrap();
        drop(held);
        let (winner, winner_generation) = migration.await.unwrap().unwrap().unwrap();
        assert_eq!(winner_generation, Some(generation_b));
        assert!(encoded(&winner) == encoded(&replacement));
        assert_eq!(vault.cached_generation(&key), Some(generation_b));
        let (stored, revision) = vault.read_snapshot(&key).await.unwrap().unwrap();
        assert_eq!(revision, Some(generation_b));
        assert!(encoded(&stored) == encoded(&replacement));
    }

    #[tokio::test]
    async fn valid_original_native_credentials_gain_a_durable_revision_without_login_or_renewal() {
        use noli_gateway::auth::{AccessProvider, refresh::{AlwaysRefreshGate, RefreshAccessProvider}};
        use crate::gateway::auth::tests::support::auth_client::{MockNative, client};
        for family in [ProviderFamily::Anthropic, ProviderFamily::OpenAi] {
            let dir = tempfile::tempdir().unwrap();
            let file = Arc::new(FileStore::new(dir.path().join("secrets.json")));
            let vault = Arc::new(SecretStoreVault::new(file.clone()));
            let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
            let mock = MockNative::start().await;
            let tokens = mock.tokens(family);
            let original = SecretMaterial::OAuth(tokens.clone());
            let id = AccountId::generate();
            let record = AccountRecord { id: id.clone(), secret: SecretRef::for_account(&id), family,
                channel: Channel::Subscription, label: "Original native credential".into(), plan: None, state: AccountState::Ready,
                origin: MachineId::new("legacy-vault-test"), sync: SecretSyncScope::ThisMachine, created_ms: 0, updated_ms: 0 };
            file.set(record.secret.as_str(), &encoded(&original)).unwrap();
            store.upsert(record.clone()).unwrap();
            assert!(vault.read_snapshot(&record.secret).await.unwrap().unwrap().1.is_none());
            let access = Arc::new(RefreshAccessProvider::new(store.clone(), vault.clone(), client(&mock), Arc::new(AlwaysRefreshGate)));
            access.set_settings(Arc::new(crate::gateway::auth::tests::support::account_settings::Settings(store)));
            let grant = access.access(&id).await.unwrap();
            assert_eq!(vault.cached_generation(&record.secret), Some(grant.generation));
            let (stored, durable) = vault.read_snapshot(&record.secret).await.unwrap().unwrap();
            assert_eq!(durable, Some(grant.generation));
            assert!(encoded(&stored) == encoded(&original), "promotion preserves every credential field");
            let SecretMaterial::OAuth(stored) = stored else { panic!("native OAuth credential"); };
            let exported = noli_gateway::auth::native::export(family, &stored).unwrap();
            assert_eq!(exported["format"], if family == ProviderFamily::Anthropic { "claude-code" } else { "codex" });
            assert_eq!(mock.stats().login_calls, 0);
            assert_eq!(mock.stats().refresh_calls, 0);
            let reopened = SecretStoreVault::new(file);
            assert_eq!(reopened.read_snapshot(&record.secret).await.unwrap().unwrap().1, durable);
            let host = crate::gateway::auth::tests::native_host(dir.path(), vault);
            let context = noli_gateway::provider::AccountCtx { record, access: grant, proxy: None, headers: Default::default() };
            let error = host.quota(&context, &tokio_util::sync::CancellationToken::new()).await.unwrap_err();
            assert!(matches!(error, noli_gateway::provider::ProviderError::Unsupported(message) if message == "synthetic test runtime unavailable"),
                "native credential admission reaches the deliberately unavailable test runtime");
            assert_eq!(mock.stats().login_calls, 0);
            assert_eq!(mock.stats().refresh_calls, 0);
        }
    }
}
