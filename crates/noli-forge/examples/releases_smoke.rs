//! Fixture-only native TLS and disposable local-Git scenarios. Never uses a user repository.
//! Does not prove the server approval journal, official OMP, a fleet, or live forge policy.
#[allow(dead_code)]
#[path = "../tests/native_mutations.rs"]
mod native;
use std::{path::PathBuf, sync::atomic::Ordering};
use noli_forge::{releases, release_tags, release_storage::ReleaseStorage, Cmd, CmdOutput, RunError, Runner, transport::ForgeRequester};
use noli_ui_api::*;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
const SHA: &str = native::SHA;
const OTHER: &str = "2222222222222222222222222222222222222222";
const TAG: &str = "release-v1";

struct LocalRunner { home: PathBuf }
#[async_trait::async_trait]
impl Runner for LocalRunner {
    async fn run(&self, cmd: Cmd) -> std::result::Result<CmdOutput,RunError> {
        let mut child=tokio::process::Command::new(&cmd.program);
        child.args(&cmd.args).env_clear().env("PATH",std::env::var_os("PATH").unwrap_or_default()).env("HOME",&self.home)
            .env("GIT_CONFIG_NOSYSTEM","1").env("GIT_CONFIG_GLOBAL","/dev/null").envs(cmd.env).kill_on_drop(true);
        if let Some(cwd)=cmd.cwd {child.current_dir(cwd);}
        let output=tokio::time::timeout(cmd.timeout,child.output()).await.map_err(|_|RunError("Disposable Git scenario timed out".into()))?.map_err(|error|RunError(error.to_string()))?;
        if output.stdout.len()>cmd.max_output || output.stderr.len()>cmd.max_output {return Err(RunError("Disposable Git output exceeded its bound".into()));}
        Ok(CmdOutput {code:output.status.code(),stdout:output.stdout,stderr:output.stderr,timed_out:false,truncated:false})
    }
}
async fn git(runner: &LocalRunner, cwd: &str, args: &[&str]) -> Result<String> {
    let output=runner.run(Cmd::git(args.iter().copied()).cwd(cwd)).await?;
    if !output.success() {return Err(format!("Disposable Git command failed: {}",output.stderr_text()).into());}
    Ok(output.stdout_text().trim().into())
}
fn operation_approval(operation: &ForgeReleaseWrite) {
    let payload=ForgeMutationPayload::Release {operation:operation.clone()};
    assert_eq!(ForgeWriteClass::of(&payload).tier(),ForgeApprovalTier::Operation,"Tags, releases and uploads cannot borrow a reusable low-impact grant");
}
async fn local_signing() -> Result<()> {
    let temp=tempfile::tempdir()?; let cwd=temp.path().to_str().ok_or("non-UTF8 temporary path")?;
    let runner=LocalRunner {home:temp.path().to_owned()};
    git(&runner,cwd,&["init","--quiet"]).await?;
    git(&runner,cwd,&["config","user.name","Release scenario"]).await?;
    git(&runner,cwd,&["config","user.email","fixture@example.invalid"]).await?;
    git(&runner,cwd,&["-c","commit.gpgsign=false","commit","--allow-empty","-m","Disposable release target"]).await?;
    let target=git(&runner,cwd,&["rev-parse","HEAD"]).await?;
    let key=temp.path().join("signer"); let key=key.to_str().ok_or("non-UTF8 key path")?;
    assert!(runner.run(Cmd::new("ssh-keygen",["-q","-t","ed25519","-N","","-f",key])).await?.success());
    let public=std::fs::read_to_string(format!("{key}.pub"))?;
    let allowed=temp.path().join("allowed-signers"); std::fs::write(&allowed,format!("fixture@example.invalid {public}"))?;
    git(&runner,cwd,&["config","gpg.format","ssh"]).await?;
    git(&runner,cwd,&["config","user.signingkey",key]).await?;
    git(&runner,cwd,&["config","gpg.ssh.allowedSignersFile",allowed.to_str().ok_or("non-UTF8 signer path")?]).await?;
    let cancel=CancellationToken::new();
    let operation=ForgeReleaseWrite::LocalTag {name:"release-scenario".into(),target_sha:target.clone(),message:"Approved disposable tag".into(),signed:true};
    operation_approval(&operation);
    let configuration=release_tags::signing_configuration_digest(&runner,cwd,&cancel).await?;
    let prepared=release_tags::prepare(&runner,cwd,&operation,&cancel).await?;
    assert_eq!(release_tags::signing_configuration_digest(&runner,cwd,&cancel).await?,configuration);
    assert!(runner.run(prepared.into_command()).await?.success());
    let evidence=release_tags::reconcile(&runner,cwd,&operation,&cancel).await?.ok_or("missing signed tag")?;
    assert_eq!(evidence.target_sha,target); assert_ne!(evidence.native_id,target,"An annotated signed tag is a distinct object");
    assert!(operation.matches_evidence(&evidence));
    assert!(release_tags::prepare(&runner,cwd,&operation,&cancel).await.is_err());
    let failed_signer=ForgeReleaseWrite::LocalTag {name:"no-unsigned-fallback".into(),target_sha:target.clone(),message:"Must be signed".into(),signed:true};
    git(&runner,cwd,&["config","user.signingkey",temp.path().join("absent-key").to_str().ok_or("non-UTF8 path")?]).await?;
    assert!(!runner.run(release_tags::prepare(&runner,cwd,&failed_signer,&cancel).await?.into_command()).await?.success());
    assert!(release_tags::reconcile(&runner,cwd,&failed_signer,&cancel).await?.is_none());
    git(&runner,cwd,&["config","user.signingkey",key]).await?;
    let remote=tempfile::tempdir()?; let remote_path=remote.path().to_str().ok_or("non-UTF8 remote path")?;
    git(&runner,remote_path,&["init","--bare","--quiet"]).await?;
    git(&runner,cwd,&["remote","add","origin",remote_path]).await?;
    let push=ForgeReleaseWrite::PushTag {name:"release-scenario".into(),target_sha:target,object_sha:evidence.native_id.clone(),remote:"origin".into(),remote_url:remote_path.into()};
    operation_approval(&push);
    let mut wrong=push.clone(); if let ForgeReleaseWrite::PushTag {object_sha,..}=&mut wrong {*object_sha=OTHER.into();}
    assert!(release_tags::prepare(&runner,cwd,&wrong,&cancel).await.is_err());
    let prepared=release_tags::prepare(&runner,cwd,&push,&cancel).await?;
    // Move the local name after preparation. The prepared push must still send the captured object.
    git(&runner,cwd,&["tag","--force","--no-sign","release-scenario","HEAD"]).await?;
    assert!(runner.run(prepared.into_command()).await?.success());
    assert_eq!(git(&runner,remote_path,&["rev-parse","refs/tags/release-scenario"]).await?,evidence.native_id);
    for _ in 0..2 {assert!(push.matches_evidence(&release_tags::reconcile(&runner,cwd,&push,&cancel).await?.ok_or("missing pushed object")?));}
    assert!(release_tags::prepare(&runner,cwd,&push,&cancel).await.is_err());
    println!("RELEASE_LOCAL_SIGNED_TAG_AND_EXACT_PUSH_OK fixture-only; signer failure has no unsigned fallback; captured object survives ref movement");
    Ok(())
}

async fn transport() -> Result<()> {
    for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
        let fixture = native::Fixture::start(provider).await?;
        fixture.reset();
        let client = fixture.client()?;
        let context = fixture.identity(6)?.context;
        let cancel = CancellationToken::new();
        let tag_read = ForgeReleaseRead::Tag { name: TAG.into() };
        let data = releases::read(&client, &context, &tag_read, &cancel).await?;
        releases::validate_data(&context, &tag_read, &data)?;
        let ForgeReleaseData::Tag(tag) = data else {
            return Err("missing exact tag observation".into());
        };
        assert_eq!(tag.object_sha, SHA);
        assert_eq!(tag.target_sha, SHA);
        assert_eq!(
            tag.signature,
            ForgeTagSignature::Unsigned,
            "A native server tag must not claim the local signer proof"
        );
        let create = ForgeReleaseWrite::Create {
            tag: TAG.into(),
            target_sha: SHA.into(),
            content: ForgeReleaseContent {
                name: "Release scenario".into(),
                body: "<script>untrusted</script>".into(),
                draft: provider == ForgeKind::Github,
                prerelease: false,
                options: None,
            },
        };
        operation_approval(&create);
        assert!(releases::reconcile(&client,&context,&create,"19",&cancel).await?.is_none(),"An absent outcome remains unknown, not permission to replay");
        fixture.state.lock().deny_writes=true;
        assert!(matches!(releases::prepare(&client,&context,&create,None,&cancel).await,Err(noli_forge::ForgeError::PermissionDenied(_))),"provider={provider:?} phase=deny_writes_create_prepare expected=PermissionDenied");
        assert_eq!(fixture.state.lock().write_requests,0); fixture.state.lock().deny_writes=false;
        let request=releases::prepare(&client,&context,&create,None,&cancel).await
            .map_err(|error|format!("provider={provider:?} phase=allowed_create_prepare error_code={}",error.code()))?.into_request();
        fixture.drop_response.store(true,Ordering::SeqCst); assert!(client.request(request,&cancel).await.is_err());
        let restarted=fixture.client()?;
        let created=releases::reconcile(&restarted,&context,&create,"19",&cancel).await?.ok_or("unreconciled release")?;
        assert!(create.matches_evidence(&created)); assert_eq!(fixture.state.lock().effects,1); assert_eq!(fixture.state.lock().write_requests,1);
        assert!(create.matches_evidence(&releases::reconcile(&restarted,&context,&create,"19",&cancel).await?.ok_or("creation acknowledgement disappeared")?));
        assert_eq!(fixture.state.lock().write_requests,1,"Read-only reconciliation must not repeat creation");
        assert!(releases::reconcile(&restarted,&context,&create,"20",&cancel).await?.is_none(),"A foreign author does not acknowledge creation");
        assert!(releases::prepare(&restarted,&context,&create,None,&cancel).await.is_err());
        if provider==ForgeKind::Github {
            let root=tempfile::tempdir()?; let storage=std::sync::Arc::new(ReleaseStorage::new(root.path())?);
            let owner=ForgeMutationOwner::Rpc {session_id:"fixture-session-a".into()};
            let foreign=ForgeMutationOwner::Rpc {session_id:"fixture-session-b".into()};
            let bytes=b"selected immutable asset\n";
            for name in ["../asset.zip","/asset.zip","CON.zip","a\\b"] {assert!(storage.begin(&context,&owner,name.into(),bytes.len() as u64,"application/zip".into()).await.is_err());}
            let ticket=storage.begin(&context,&owner,"asset.zip".into(),bytes.len() as u64,"application/zip".into()).await?;
            assert!(storage.append(&ticket,&context,&owner,1,bytes.to_vec()).await.is_err());
            assert!(storage.append(&ticket,&context,&foreign,0,bytes.to_vec()).await.is_err());
            storage.append(&ticket,&context,&owner,0,bytes.to_vec()).await?; let asset=storage.seal(&ticket,&context,&owner).await?;
            assert_eq!(asset.sha256,format!("{:x}",Sha256::digest(bytes)));
            let mut revoked=context.clone(); revoked.authorization_generation+=1;
            assert!(storage.bytes(&asset,&revoked,&owner).is_err()); assert!(storage.bytes(&asset,&context,&foreign).is_err());
            let mut changed=asset.clone(); changed.name="other.zip".into(); assert!(storage.bytes(&changed,&context,&owner).is_err());
            let upload=ForgeReleaseWrite::UploadAsset {release_id:created.native_id.clone(),tag:TAG.into(),target_sha:SHA.into(),asset:asset.clone()};
            operation_approval(&upload);
            assert_ne!(serde_json::to_vec(&create)?,serde_json::to_vec(&upload)?,"An upload is a separate operation-bound approval payload");
            assert!(releases::prepare(&restarted,&context,&upload,None,&cancel).await.is_err());
            assert_eq!(fixture.state.lock().write_requests,1,"Selecting a file is not an upload");
            let request=releases::prepare(&restarted,&context,&upload,Some(storage.bytes(&asset,&context,&owner)?),&cancel).await?.into_request();
            fixture.drop_response.store(true,Ordering::SeqCst); assert!(restarted.request(request,&cancel).await.is_err());
            let restarted=fixture.client()?;
            for _ in 0..2 {assert!(upload.matches_evidence(&releases::reconcile(&restarted,&context,&upload,"19",&cancel).await?.ok_or("unreconciled upload")?));}
            assert_eq!(fixture.state.lock().effects,2); assert_eq!(fixture.state.lock().write_requests,2);
            assert!(releases::prepare(&restarted,&context,&upload,Some(storage.bytes(&asset,&context,&owner)?),&cancel).await.is_err());
            let read=ForgeReleaseRead::Detail {tag:TAG.into()}; let data=releases::read(&restarted,&context,&read,&cancel).await?;
            releases::validate_data(&context,&read,&data)?;
            let ForgeReleaseData::Detail(detail)=data else {return Err("missing release detail".into());};
            let publish=ForgeReleaseWrite::Publish {release_id:created.native_id,tag:TAG.into(),target_sha:SHA.into(),expected_digest:releases::release_digest(&detail)?,assets:vec![ForgeReleaseAssetDigest {name:asset.name.clone(),size:asset.size,sha256:asset.sha256.clone()}]};
            operation_approval(&publish);
            assert_ne!(serde_json::to_vec(&publish)?,serde_json::to_vec(&upload)?,"Publication cannot reuse an asset upload approval payload");
            let mut wrong=publish.clone(); if let ForgeReleaseWrite::Publish {assets,..}=&mut wrong {assets[0].sha256="a".repeat(64);}
            assert!(releases::prepare(&restarted,&context,&wrong,None,&cancel).await.is_err());
            assert_eq!(fixture.state.lock().write_requests,2,"Mismatched approval bytes cannot publish");
            let request=releases::prepare(&restarted,&context,&publish,None,&cancel).await?.into_request();
            fixture.drop_response.store(true,Ordering::SeqCst); assert!(restarted.request(request,&cancel).await.is_err());
            let restarted=fixture.client()?;
            for _ in 0..2 {assert!(publish.matches_evidence(&releases::reconcile(&restarted,&context,&publish,"19",&cancel).await?.ok_or("unreconciled publication")?));}
            assert_eq!(fixture.state.lock().effects,3); assert_eq!(fixture.state.lock().write_requests,3);
            fixture.state.lock().tags.insert(TAG.into(),OTHER.into()); assert!(releases::reconcile(&restarted,&context,&publish,"19",&cancel).await.is_err());
            assert_eq!(fixture.state.lock().write_requests,3,"Uncertain or changed outcomes never replay");
            assert!(storage.discard(&ticket,&context,&owner,false).is_err());
            storage.discard(&ticket,&context,&owner,true)?; assert!(storage.bytes(&asset,&context,&owner).is_err());
        }
        println!("RELEASE_NATIVE_INTERRUPTED_RECONCILIATION_OK {provider:?} fixture-only; native TLS; independent client restart; committed-effect and write counters");
    }
    Ok(())
}
#[tokio::main]
async fn main() -> Result<()> { transport().await?; local_signing().await?; Ok(()) }
