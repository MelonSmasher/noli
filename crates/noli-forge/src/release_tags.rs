//! Local tag signing uses Git's configured signer. API-created tags never enter this path.
use std::time::Duration;
use noli_ui_api::ForgeReleaseWrite;
use tokio_util::sync::CancellationToken;
use crate::{Cmd, ForgeError, Runner};
type Result<T, E = ForgeError> = std::result::Result<T, E>;

pub struct PreparedLocalTag { command: Cmd }
impl PreparedLocalTag { pub fn into_command(self)->Cmd {self.command} }
async fn git(runner: &dyn Runner, cwd: &str, args: Vec<String>, cancel: &CancellationToken) -> Result<crate::CmdOutput> {
    if cancel.is_cancelled() { return Err(ForgeError::Cancelled("Tag operation cancelled.".into())); }
    runner.run_streaming(Cmd::git(args).cwd(cwd).timeout(Duration::from_secs(60)),&mut |_|{},cancel).await
        .map_err(|_|ForgeError::Failed("Local Git could not complete the tag operation.".into()))
}
fn exact_output(out: crate::CmdOutput) -> Result<String> {
    if !out.success() || out.truncated { return Err(ForgeError::Conflict("Git could not verify the selected tag or commit.".into())); }
    let text=std::str::from_utf8(&out.stdout).map_err(|_|ForgeError::Failed("Git returned invalid object identity.".into()))?.trim();
    if !crate::releases::sha(text) { return Err(ForgeError::Failed("Git returned an invalid object identity.".into())); }
    Ok(text.into())
}

pub async fn signing_configuration_digest(runner:&dyn Runner,cwd:&str,cancel:&CancellationToken)->Result<String> {
    use sha2::{Digest,Sha256};
    let output=git(runner,cwd,vec!["config".into(),"--null".into(),"--get-regexp".into(),"^(user\\.|gpg\\.|tag\\.|core\\.(hooksPath|sshCommand)|remote\\.)".into()],cancel).await?;
    if output.truncated || !output.success() && output.code!=Some(1) {return Err(ForgeError::Failed("Cannot capture the configured local Git signer.".into()));}
    Ok(format!("{:x}",Sha256::digest(&output.stdout)))
}
pub async fn prepare(runner: &dyn Runner, cwd: &str, operation: &ForgeReleaseWrite, cancel: &CancellationToken) -> Result<PreparedLocalTag> {
    crate::releases::validate_write(operation)?;
    match operation {
        ForgeReleaseWrite::LocalTag {name,target_sha,message,signed} => {
            let target=exact_output(git(runner,cwd,vec!["rev-parse".into(),"--verify".into(),format!("{target_sha}^{{commit}}")],cancel).await?)?;
            if target!=*target_sha { return Err(ForgeError::Conflict("Selected tag commit changed.".into())); }
            let exists=git(runner,cwd,vec!["show-ref".into(),"--verify".into(),"--quiet".into(),format!("refs/tags/{name}")],cancel).await?;
            if exists.truncated || exists.code!=Some(1) { return Err(ForgeError::Conflict("Tag already exists or its absence could not be verified.".into())); }
            // Git's verbatim cleanup does not terminate the annotation for us.
            // A signature header must begin on its own line for verify-tag to find it.
            let needs_newline = *signed && !message.ends_with('\n');
            let mut annotation = String::with_capacity(message.len() + usize::from(needs_newline));
            annotation.push_str(message);
            if needs_newline { annotation.push('\n'); }
            // Do not choose a key, change signing configuration, or fall back to unsigned after a signer failure.
            let command=Cmd::git(["tag".into(),"--annotate".into(),if *signed {"--sign".into()} else {"--no-sign".into()},"--no-force".into(),"--cleanup=verbatim".into(),"--message".into(),annotation,"--".into(),name.clone(),target_sha.clone()])
                .cwd(cwd).timeout(Duration::from_secs(120));
            Ok(PreparedLocalTag {command})
        },
        ForgeReleaseWrite::PushTag {name,target_sha,object_sha,remote,remote_url} => {
            if remote.is_empty() || remote.starts_with('-') || remote.len()>128 || !remote.bytes().all(|b|b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
                return Err(ForgeError::Input("Select a configured Git remote.".into()));
            }
            let current=git(runner,cwd,vec!["remote".into(),"get-url".into(),"--push".into(),"--all".into(),remote.clone()],cancel).await?;
            let lines=std::str::from_utf8(&current.stdout).map_err(|_|ForgeError::Input("Invalid Git remote.".into()))?;
            if current.truncated || !current.success() || lines.lines().collect::<Vec<_>>()!=vec![remote_url.as_str()] { return Err(ForgeError::Conflict("The selected push remote changed or has multiple destinations.".into())); }
            let object=exact_output(git(runner,cwd,vec!["rev-parse".into(),"--verify".into(),format!("refs/tags/{name}")],cancel).await?)?;
            let target=exact_output(git(runner,cwd,vec!["rev-parse".into(),"--verify".into(),format!("refs/tags/{name}^{{commit}}")],cancel).await?)?;
            if object!=*object_sha || target!=*target_sha { return Err(ForgeError::Conflict("The local tag object or commit changed.".into())); }
            let remote_tag=remote_object(runner,cwd,remote_url,name,cancel).await?;
            if remote_tag.is_some() { return Err(ForgeError::Conflict("The remote tag already exists. It will not be replaced.".into())); }
            // Pin the source object and the exact verified URL, not a mutable local ref or remote alias.
            let command=Cmd::git(["push","--porcelain","--no-follow-tags","--",remote_url,&format!("{object_sha}:refs/tags/{name}")])
                .cwd(cwd).timeout(Duration::from_secs(120));
            Ok(PreparedLocalTag {command})
        },
        _=>Err(ForgeError::Input("This is not a local tag operation.".into())),
    }
}
async fn remote_object(runner: &dyn Runner, cwd: &str, remote: &str, name: &str, cancel: &CancellationToken) -> Result<Option<String>> {
    let reference=format!("refs/tags/{name}");
    let out=git(runner,cwd,vec!["ls-remote".into(),"--refs".into(),"--exit-code".into(),"--".into(),remote.into(),reference.clone()],cancel).await?;
    if out.truncated { return Err(ForgeError::Failed("The exact remote tag observation was incomplete.".into())); }
    if out.code==Some(2) && out.stdout.is_empty() { return Ok(None); }
    if !out.success() { return Err(ForgeError::Failed("Could not observe the exact remote tag.".into())); }
    let text=std::str::from_utf8(&out.stdout).map_err(|_|ForgeError::Failed("Invalid remote tag observation.".into()))?;
    let mut lines=text.lines();
    let (object,observed)=lines.next().and_then(|line|line.split_once('\t')).ok_or_else(||ForgeError::Failed("Remote tag identity is missing.".into()))?;
    if lines.next().is_some() || observed!=reference || !crate::releases::sha(object) { return Err(ForgeError::Conflict("Remote tag observation is ambiguous.".into())); }
    Ok(Some(object.into()))
}
pub async fn reconcile(runner: &dyn Runner, cwd: &str, operation: &ForgeReleaseWrite, cancel: &CancellationToken) -> Result<Option<noli_ui_api::ForgeReleaseEvidence>> {
    crate::releases::validate_write(operation)?;
    match operation {
        ForgeReleaseWrite::PushTag {name,target_sha,object_sha,remote_url,..} => {
            match remote_object(runner,cwd,remote_url,name,cancel).await? {
                Some(object) if object==*object_sha => Ok(Some(noli_ui_api::ForgeReleaseEvidence {native_id:object,tag:name.clone(),target_sha:target_sha.clone(),asset_name:None,sha256:None,result:None})),
                Some(_) => Err(ForgeError::Conflict("Remote tag points to a different object.".into())),
                None => Ok(None),
            }
        },
        ForgeReleaseWrite::LocalTag {name,target_sha,message,signed} => {
            let exists=git(runner,cwd,vec!["show-ref".into(),"--verify".into(),"--quiet".into(),format!("refs/tags/{name}")],cancel).await?;
            if exists.truncated { return Err(ForgeError::Failed("The local tag observation was incomplete.".into())); }
            if exists.code==Some(1) { return Ok(None); }
            if !exists.success() { return Err(ForgeError::Failed("Cannot reconcile local tag.".into())); }
            let target=exact_output(git(runner,cwd,vec!["rev-parse".into(),"--verify".into(),format!("refs/tags/{name}^{{commit}}")],cancel).await?)?;
            if target!=*target_sha { return Err(ForgeError::Conflict("Local tag resolves to a different commit.".into())); }
            let object=exact_output(git(runner,cwd,vec!["rev-parse".into(),"--verify".into(),format!("refs/tags/{name}")],cancel).await?)?;
            let annotation=git(runner,cwd,vec!["cat-file".into(),"tag".into(),object.clone()],cancel).await?;
            if !annotation.success() || annotation.truncated { return Err(ForgeError::Conflict("Local tag is not the approved annotated tag.".into())); }
            let annotation=std::str::from_utf8(&annotation.stdout).map_err(|_|ForgeError::Failed("Invalid tag annotation.".into()))?;
            let body=annotation.split_once("\n\n").map(|(_,body)|body).ok_or_else(||ForgeError::Failed("Tag annotation is missing.".into()))?;
            let body=body.split("-----BEGIN PGP SIGNATURE-----").next().unwrap_or(body).split("-----BEGIN SSH SIGNATURE-----").next().unwrap_or(body).trim_end();
            if body!=message.trim_end() { return Err(ForgeError::Conflict("Local tag annotation differs from the approved message.".into())); }
            if *signed {
                let verified=git(runner,cwd,vec!["verify-tag".into(),"--".into(),object.clone()],cancel).await?;
                if !verified.success() { return Err(ForgeError::Conflict("Git could not verify the approved local tag signature. No unsigned fallback was made.".into())); }
            }
            Ok(Some(noli_ui_api::ForgeReleaseEvidence {native_id:object,tag:name.clone(),target_sha:target.clone(),asset_name:None,sha256:None,result:None}))
        },
        _=>Err(ForgeError::Input("This is not a local tag operation.".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CmdOutput, RunError};
    use std::sync::atomic::{AtomicBool, Ordering};

    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const URL: &str = "https://github.com/owner/repo.git";

    struct CappedRead { stage: &'static str, code: i32, seen: AtomicBool }
    impl CappedRead {
        fn new(stage: &'static str, code: i32) -> Self { Self { stage, code, seen: AtomicBool::new(false) } }
    }
    #[async_trait::async_trait]
    impl Runner for CappedRead {
        async fn run(&self, command: Cmd) -> std::result::Result<CmdOutput, RunError> {
            let stage = command.args[0].as_str();
            let (code, text) = match stage {
                "rev-parse" => (0, format!("{SHA}\n")),
                "remote" => (0, format!("{URL}\n")),
                "show-ref" => (0, String::new()),
                "cat-file" => (0, "header\n\nfixture\n".into()),
                "config" => (0, "user.name\nFixture\0".into()),
                "ls-remote" => (2, String::new()),
                "verify-tag" => (0, String::new()),
                _ => panic!("unexpected tag observation: {command:?}"),
            };
            let truncated = stage == self.stage;
            if truncated { self.seen.store(true, Ordering::Relaxed); }
            Ok(CmdOutput { code: Some(if truncated { self.code } else { code }),
                stdout: text.into_bytes(), truncated, ..Default::default() })
        }
    }

    #[tokio::test]
    async fn tag_readers_reject_partial_identity_and_absence_but_keep_signature_exit_status() {
        let cancel = CancellationToken::new();
        let local = ForgeReleaseWrite::LocalTag { name: "v1".into(), target_sha: SHA.into(), message: "fixture".into(), signed: false };
        for (stage, code) in [("rev-parse", 0), ("show-ref", 1), ("cat-file", 0)] {
            let runner = CappedRead::new(stage, code);
            assert!(reconcile(&runner, "/checkout", &local, &cancel).await.is_err());
            assert!(runner.seen.load(Ordering::Relaxed));
        }
        for (stage, code) in [("rev-parse", 0), ("show-ref", 1)] {
            let runner = CappedRead::new(stage, code);
            assert!(prepare(&runner, "/checkout", &local, &cancel).await.is_err());
            assert!(runner.seen.load(Ordering::Relaxed));
        }
        let push = ForgeReleaseWrite::PushTag { name: "v1".into(), target_sha: SHA.into(), object_sha: SHA.into(), remote: "origin".into(), remote_url: URL.into() };
        let runner = CappedRead::new("remote", 0);
        assert!(prepare(&runner, "/checkout", &push, &cancel).await.is_err());
        assert!(runner.seen.load(Ordering::Relaxed));
        for code in [0, 1] {
            let runner = CappedRead::new("config", code);
            assert!(signing_configuration_digest(&runner, "/checkout", &cancel).await.is_err());
            assert!(runner.seen.load(Ordering::Relaxed));
        }
        let runner = CappedRead::new("ls-remote", 2);
        assert!(remote_object(&runner, "/checkout", URL, "v1", &cancel).await.is_err());
        assert!(runner.seen.load(Ordering::Relaxed));
        let signed = ForgeReleaseWrite::LocalTag { name: "v1".into(), target_sha: SHA.into(), message: "fixture".into(), signed: true };
        let runner = CappedRead::new("verify-tag", 0);
        assert!(reconcile(&runner, "/checkout", &signed, &cancel).await.unwrap().is_some());
        assert!(runner.seen.load(Ordering::Relaxed), "signature verification uses exit status, not diagnostic completeness");
    }
}
