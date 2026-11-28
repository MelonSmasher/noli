//! Attestation reads reuse the selected native account and private file consent fences.
use std::sync::Arc;
use noli_forge::{attestations, release_attestations, releases, ForgeError, transport::ForgeRequester};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use super::{Failure, Result, Runtime, Supervisor};
use super::forge_releases::NativeReleaseFilesReadGuard;

pub(crate) struct NativeAttestationReadGuard {
    files: NativeReleaseFilesReadGuard,
    requester: super::forge_approvals::ForgeApprovalAuthority,
}

fn cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Attestation read cancelled.".into()))); }
    Ok(())
}
fn worker() -> Failure { Failure::internal("forge_attestation_worker", "The attestation verification worker stopped.") }
fn install_bundles(storage:&noli_forge::release_storage::ReleaseStorage,context:&ForgeCacheContext,owner:&ForgeMutationOwner,bundles:Vec<bytes::Bytes>)
    ->std::result::Result<Vec<ForgeSelectedReleaseAsset>,ForgeError> {
    let mut selected:Vec<ForgeSelectedReleaseAsset>=Vec::with_capacity(bundles.len());
    for (index,bundle) in bundles.into_iter().enumerate() {
        match storage.install_readonly(bundle,context,owner,format!("attestation-{index}.sigstore.json")) {
            Ok(file)=>selected.push(file),
            Err(error)=>{
                for file in selected {let _=storage.discard(&file.selection_id,context,owner,true);}
                return Err(error);
            },
        }
    }
    Ok(selected)
}

async fn release_identity(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, tag: &str, cancel: &CancellationToken)
    -> Result<ForgeReleaseAttestationIdentity> {
    let ForgeReleaseData::Detail(release) = releases::read(client, context, &ForgeReleaseRead::Detail { tag: tag.into() }, cancel).await.map_err(Failure::forge)?
        else { return Err(worker()); };
    let ForgeReleaseData::Tag(reference) = releases::read(client, context, &ForgeReleaseRead::Tag { name: tag.into() }, cancel).await.map_err(Failure::forge)?
        else { return Err(worker()); };
    if release.target_sha != reference.target_sha { return Err(Failure::forge(ForgeError::Conflict("Release tag changed while reading its attestation identity.".into()))); }
    let repository = noli_forge::origins::resolve_repository(client, noli_forge::origins::RepositorySelector::Stable(context.repository.id.clone()), cancel).await.map_err(Failure::forge)?;
    let StableRepositoryId::Github { repository_id, .. } = &context.repository.id else { return Err(Failure::forge(ForgeError::Unsupported("GitHub release attestations are unavailable on GitLab.".into()))); };
    Ok(ForgeReleaseAttestationIdentity { repository: repository.repository.path, repository_id: repository_id.clone(), release_id: release.id,
        tag: release.tag, tag_object_sha: reference.object_sha, target_sha: reference.target_sha })
}

impl Runtime {
    pub(crate) async fn ensure_native_attestations_read(&self, guard: &NativeAttestationReadGuard) -> Result<()> {
        self.check_forge_approval_authority(&guard.requester).await?;
        self.ensure_native_release_files_read(&guard.files).await
    }
    async fn attestation_root(&self, guard: &NativeReleaseFilesReadGuard, policy: &ForgeAttestationPolicy) -> Result<bytes::Bytes> {
        attestations::validate_policy(policy).map_err(Failure::forge)?;
        self.attestation_trust_root(guard, &policy.trust).await
    }

    async fn attestation_trust_root(&self, guard: &NativeReleaseFilesReadGuard, trust: &ForgeAttestationTrust) -> Result<bytes::Bytes> {
        match trust {
            ForgeAttestationTrust::Selected { root } => {
                if root.size > attestations::MAX_BUNDLE_BYTES as u64 { return Err(Failure::input("forge_attestation_root_size", "The trusted-root document exceeds 1 MiB.")); }
                self.native_release_selection_bytes(guard, root).await
            },
            _ => attestations::embedded_root(trust).map(bytes::Bytes::from_static)
                .ok_or_else(|| Failure::input("forge_attestation_trust", "Select an explicit, digest-pinned trust root.")),
        }
    }

    async fn verify_attestation_bundles(&self, guard: &NativeReleaseFilesReadGuard, sha256: String,
        bundles: attestations::Attestations, root: bytes::Bytes, policy: &ForgeAttestationPolicy,
        cancel: &CancellationToken) -> Result<ForgeAttestationResult> {
        match bundles {
            attestations::Attestations::Missing => Ok(ForgeAttestationResult::Missing { sha256 }),
            attestations::Attestations::Unsupported(reason) => Ok(ForgeAttestationResult::Unsupported { reason }),
            attestations::Attestations::Bundles(bundles) => {
                let policy = policy.clone();
                let cancellation = cancel.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let mut first_failure = None;
                    for bundle in bundles {
                        if cancellation.is_cancelled() { return None; }
                        let result = attestations::verify(&sha256, &bundle, &root, &policy);
                        if matches!(result, ForgeAttestationResult::Verified { .. }) { return Some(result); }
                        if first_failure.is_none() { first_failure = Some(result); }
                    }
                    first_failure
                }).await.map_err(|_| worker())?;
                cancelled(cancel)?;
                self.ensure_native_release_files_read(guard).await?;
                result.ok_or_else(|| Failure::internal("forge_attestation_empty", "Attestation verification requires a nonempty bundle collection."))
            },
        }
    }

    pub(crate) async fn native_attestations_read(self: &Arc<Self>, thread: &str, supervisor: Arc<Supervisor>,
        session: &noli_protocol::NativeSessionId, requester: Option<&noli_protocol::NativeRequester>, request: ForgeAttestationRead, cancel: &CancellationToken)
        -> Result<(ForgeAttestationResponse, NativeAttestationReadGuard)> {
        cancelled(cancel)?;
        let requester = match requester {
            None => None,
            Some(noli_protocol::NativeRequester::Child { agent_id }) => Some(agent_id.clone()),
            Some(noli_protocol::NativeRequester::Advisor) => return Err(Failure::forge(ForgeError::PermissionDenied("Private attestation file reads require the owning main agent or an active child.".into()))),
        };
        let requester = self.native_forge_approval_authority_as(thread, supervisor.clone(), session, requester, cancel).await?;
        let (_, guard) = self.native_release_files_read(thread, supervisor, session, cancel).await?;
        let context = guard.context().clone();
        let read_owner = ForgeReadOwner::Thread { thread_id: thread.into() };
        let authority = self.forge_read_authority(&read_owner).await?;
        let client = self.forge_accounts().client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        if client.cache_context(&authority.repository).await.map_err(Failure::forge)? != context {
            return Err(Failure::forge(ForgeError::Conflict("Attestation account changed.".into())));
        }
        let cleanup_context=context.clone();let cleanup_owner=requester.owner().principal.clone();
        let mut downloaded_tickets=Vec::new();
        let result=async {
        let _admission = self.release_storage.admit_download(cancel).await.map_err(Failure::forge)?;
        let mut results = Vec::new();
        let mut complete = true;
        let mut release_result = None;
        match request {
            ForgeAttestationRead::Download { sha256 } => {
                match attestations::fetch(&client, &context, &sha256, cancel).await.map_err(Failure::forge)? {
                    attestations::Attestations::Missing => results.push(ForgeAttestationAssetResult { asset_id: sha256.clone(), name: "attestations".into(), result: ForgeAttestationResult::Missing { sha256 } }),
                    attestations::Attestations::Unsupported(reason) => {
                        complete = false;
                        results.push(ForgeAttestationAssetResult { asset_id: sha256, name: "attestations".into(), result: ForgeAttestationResult::Unsupported { reason } });
                    },
                    attestations::Attestations::Bundles(bundles) => {
                        let storage=self.release_storage.clone();let context=context.clone();let owner=requester.owner().principal.clone();
                        let selected=tokio::task::spawn_blocking(move ||install_bundles(&storage,&context,&owner,bundles)).await
                            .map_err(|_|worker())?.map_err(Failure::forge)?;
                        for (index,selected) in selected.into_iter().enumerate() {
                            downloaded_tickets.push(selected.selection_id.clone());
                            results.push(ForgeAttestationAssetResult {asset_id:index.to_string(),name:selected.name,
                                result:ForgeAttestationResult::Downloaded {sha256:sha256.clone(),ticket:selected.selection_id,
                                    bytes:selected.size,bundle_sha256:selected.sha256,expires_ms:crate::reactor::now_ms()+30*60*1000}});
                        }
                    },
                }
            },
            ForgeAttestationRead::Verify { artifact, bundle, policy } => {
                if bundle.size > attestations::MAX_BUNDLE_BYTES as u64 { return Err(Failure::input("forge_attestation_bundle_size", "The Sigstore bundle exceeds 1 MiB.")); }
                let root = self.attestation_root(&guard, &policy).await?;
                // Hash the consent-bound selection on the blocking pool without materializing its bytes.
                let sha256=self.native_release_selection_digest(&guard,&artifact).await?;
                let bundle_bytes = self.native_release_selection_bytes(&guard, &bundle).await?;
                let cancellation = cancel.clone();
                let result = tokio::task::spawn_blocking(move || {
                    if cancellation.is_cancelled() { return None; }
                    Some(attestations::verify(&sha256, &bundle_bytes, &root, &policy))
                }).await.map_err(|_| worker())?;
                cancelled(cancel)?;
                let result = result.ok_or_else(|| Failure::forge(ForgeError::Cancelled("Attestation verification cancelled.".into())))?;
                if matches!(result, ForgeAttestationResult::Unsupported { .. }) { complete = false; }
                results.push(ForgeAttestationAssetResult { asset_id: artifact.selection_id, name: artifact.name, result });
            },
            request @ (ForgeAttestationRead::VerifyAssetProvenance { .. } | ForgeAttestationRead::VerifyReleaseProvenance { .. }) => {
                let (tag, asset_id, policy) = match request {
                    ForgeAttestationRead::VerifyAssetProvenance { tag, asset_id, policy } => (tag, Some(asset_id), policy),
                    ForgeAttestationRead::VerifyReleaseProvenance { tag, policy } => (tag, None, policy),
                    _ => unreachable!(),
                };
                let root = self.attestation_root(&guard, &policy).await?;
                let mut assets = Vec::new();
                let mut page = Some(1);
                while let Some(current) = page {
                    if current > 20 { return Err(Failure::forge(ForgeError::Unsupported("Release attestation inventory exceeds 1000 assets.".into()))); }
                    let observed = releases::attestation_assets(&client, &context, &tag, current, cancel).await.map_err(Failure::forge)?;
                    if observed.truncated { return Err(Failure::forge(ForgeError::Unsupported("Release inventory was truncated; verification is incomplete.".into()))); }
                    assets.extend(observed.items.into_iter().filter(|asset| asset_id.as_ref().is_none_or(|id| id == &asset.id)));
                    page = observed.next_page;
                }
                if asset_id.is_some() && assets.len() != 1 { return Err(Failure::forge(ForgeError::NotFound("The selected release asset is missing or ambiguous.".into()))); }
                for asset in assets {
                    cancelled(cancel)?;
                    self.ensure_native_release_files_read(&guard).await?;
                    let storage = self.release_storage.clone();
                    let file = storage.stage().await.map_err(Failure::forge)?;
                    let (download, provenance) = releases::download(&client, &context, &tag, &asset.id, file, cancel).await.map_err(Failure::forge)?;
                    let cancellation = cancel.clone();
                    let sha256 = tokio::task::spawn_blocking(move || -> std::result::Result<String, ForgeError> {
                        use std::io::{Read, Seek, SeekFrom};
                        use sha2::{Digest, Sha256};
                        let mut file = download.file;
                        file.as_file_mut().seek(SeekFrom::Start(0)).map_err(|_| ForgeError::Failed("Cannot read private release download.".into()))?;
                        let mut hash = Sha256::new();
                        let mut buffer = [0; 64 * 1024];
                        loop {
                            if cancellation.is_cancelled() { return Err(ForgeError::Cancelled("Attestation hashing cancelled.".into())); }
                            let count = file.as_file_mut().read(&mut buffer).map_err(|_| ForgeError::Failed("Cannot hash private release download.".into()))?;
                            if count == 0 { break; }
                            hash.update(&buffer[..count]);
                        }
                        let observed = format!("{:x}", hash.finalize());
                        if !provenance.sha256.is_empty() && observed != provenance.sha256 { return Err(ForgeError::Conflict("Release download digest differs from provider observation.".into())); }
                        Ok(observed)
                    }).await.map_err(|_| worker())?.map_err(Failure::forge)?;
                    let bundles = attestations::fetch(&client, &context, &sha256, cancel).await.map_err(Failure::forge)?;
                    let result = self.verify_attestation_bundles(&guard, sha256, bundles, root.clone(), &policy, cancel).await?;
                    if matches!(result, ForgeAttestationResult::Unsupported { .. }) { complete = false; }
                    results.push(ForgeAttestationAssetResult { asset_id: asset.id, name: asset.name, result });
                }
            },
            request @ (ForgeAttestationRead::VerifyRelease { .. } | ForgeAttestationRead::VerifyAsset { .. }) => {
                let (tag, artifact, policy) = match request {
                    ForgeAttestationRead::VerifyRelease { tag, policy } => (tag, None, policy),
                    ForgeAttestationRead::VerifyAsset { tag, artifact, policy } => (tag, Some(artifact), policy),
                    _ => unreachable!(),
                };
                release_attestations::validate_policy(&policy).map_err(Failure::forge)?;
                if client.origin().provider != ForgeKind::Github {
                    complete = false;
                    release_result = Some(ForgeReleaseAttestationResult::Unsupported { reason: "GitLab does not expose GitHub immutable release attestations.".into() });
                } else {
                    let root = self.attestation_trust_root(&guard, &policy.trust).await?;
                    let identity = release_identity(&client, &context, &tag, cancel).await?;
                    let local = if let Some(artifact) = artifact {
                        let digest = self.native_release_selection_digest(&guard, &artifact).await?;
                        Some(ForgeReleaseAttestedAsset { name: artifact.name, sha256: digest })
                    } else { None };
                    let bundles = attestations::fetch_release(&client, &context, &identity.tag_object_sha, cancel).await.map_err(Failure::forge)?;
                    let expected = identity.clone();
                    let outcome = tokio::task::spawn_blocking(move || release_attestations::verify_inventory(bundles, &root, &policy, &expected, local.as_ref()))
                        .await.map_err(|_| worker())?;
                    cancelled(cancel)?;
                    if matches!(outcome, ForgeReleaseAttestationResult::Verified { .. })
                        && release_identity(&client, &context, &tag, cancel).await? != identity {
                        return Err(Failure::forge(ForgeError::Conflict("Release identity changed during attestation verification.".into())));
                    }
                    if matches!(outcome, ForgeReleaseAttestationResult::Unsupported { .. }) { complete = false; }
                    release_result = Some(outcome);
                }
            },
        }
        self.ensure_forge_read_authority(&read_owner, &authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        self.ensure_native_release_files_read(&guard).await?;
        cancelled(cancel)?;
        let guard = NativeAttestationReadGuard { files: guard, requester };
        self.ensure_native_attestations_read(&guard).await?;
        Ok((ForgeAttestationResponse { context, checked_ms: crate::reactor::now_ms(), results, complete, release: release_result }, guard))
        }.await;
        if result.is_err() && !downloaded_tickets.is_empty() {
            let storage=self.release_storage.clone();
            let _=tokio::task::spawn_blocking(move || {
                for ticket in downloaded_tickets {let _=storage.discard(&ticket,&cleanup_context,&cleanup_owner,true);}
            }).await;
        }
        result
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn failed_bundle_batches_reclaim_only_their_own_unpublished_tickets() {
        let root=tempfile::tempdir().unwrap();let storage=noli_forge::release_storage::ReleaseStorage::new(root.path()).unwrap();
        let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:ForgeOriginId("https://forge.example.test".into()),id:StableRepositoryId::Gitlab {project_id:"17".into()}},
            account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:None};
        let owner=ForgeMutationOwner::Native {binding_id:"binding".into(),native_session_id:"session".into(),process_generation:1,requester:Some("0-Attestation".into())};
        let held=(0..15).map(|index|storage.install_readonly(bytes::Bytes::new(),&context,&owner,format!("existing-{index}.json")).unwrap()).collect::<Vec<_>>();
        assert!(install_bundles(&storage,&context,&owner,vec![bytes::Bytes::new(),bytes::Bytes::new()]).is_err());
        for file in held {assert!(storage.ensure_download(&file.selection_id,&context,&owner).is_ok());}
        assert!(install_bundles(&storage,&context,&owner,vec![bytes::Bytes::new()]).is_ok());
    }
}
