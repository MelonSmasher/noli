//! Control helpers for an explicitly instrumented, disposable real SDK process.
//! Existing ordinary OMP sessions cannot be retrofitted or impersonated with control files.
use std::{path::{Path,PathBuf},sync::Arc,time::Duration,os::unix::fs::{DirBuilderExt,PermissionsExt}};
use noli_ui_api::{ForgeReadToolIntent,ForgeReadToolPage,ForgeReadToolRequest};
use serde_json::{Value,json};
pub(crate) type Result<T,E=Box<dyn std::error::Error+Send+Sync>>=std::result::Result<T,E>;
    #[derive(Debug)]
    pub(crate) struct Launcher { bun: PathBuf, control: PathBuf, sdk: PathBuf, producer: PathBuf, driver: PathBuf, tools: &'static [&'static str] }
    #[async_trait::async_trait]
    impl noli_adapter_omp::Launcher for Launcher {
        async fn launch(&self, launch: noli_adapter_omp::LaunchCommand) -> std::result::Result<tokio::process::Child,noli_protocol::AgentError> {
            let mut command = tokio::process::Command::new(&self.bun);
            command.env_clear().env("BUN_BE_BUN","1").env("HOME",self.control.join("home"))
                .env("PATH","/usr/bin:/bin:/usr/sbin:/sbin").current_dir(&launch.working_dir);
            for key in launch.env_remove { command.env_remove(key); }
            for (key,value) in launch.env { command.env(key,value); }
            if launch.args.iter().any(|arg| arg=="rpc-ui") {
                command.arg("--no-env-file").arg(&self.driver).env("NOLI_READ_CONTROL",&self.control)
                    .env("NOLI_READ_SDK",&self.sdk).env("NOLI_READ_PRODUCER",&self.producer)
                    .env("NOLI_FORGE_SMOKE_TOOLS",serde_json::to_string(self.tools).expect("static tool names are serializable"));
            } else { command.args(launch.args); }
            command.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped()).kill_on_drop(true).spawn()
                .map_err(|error| noli_protocol::AgentError::Internal {message:error.to_string()})
        }
    }
    pub(crate) async fn observe(control: &Path, name: &str) -> Result<Value> {
        tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                if control.join("driver-error.json").exists() { return Err("Official SDK native read driver failed".into()); }
                match tokio::fs::read(control.join(name)).await {
                    Ok(bytes) => return Ok(serde_json::from_slice(&bytes)?),
                    Err(error) if error.kind()==std::io::ErrorKind::NotFound => tokio::time::sleep(Duration::from_millis(20)).await,
                    Err(error) => return Err(error.into()),
                }
            }
        }).await.map_err(|_| "Official SDK native callback deadline expired")?
    }
    pub(crate) async fn call(control: &Path, index: &mut usize, mode: &str, request: Value) -> Result<Value> {
        call_tool(control,index,mode,None,request).await
    }
    pub(crate) async fn call_tool(control: &Path, index: &mut usize, mode: &str, tool: Option<&str>, request: Value) -> Result<Value> {
        if !matches!(mode,"read"|"cancel") || tool.is_some_and(|name|!matches!(name,"noli_forge_read_v1"|"noli_forge_write_v1"|"noli_forge_write_status_v1")) {
            return Err("Select only a genuine registered native forge tool".into());
        }
        *index+=1;
        let temporary = control.join(format!("command{index}.json.tmp"));
        std::fs::write(&temporary,serde_json::to_vec(&json!({"mode":mode,"request":request,"tool_name":tool}))?)?;
        std::fs::set_permissions(&temporary,std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(temporary,control.join(format!("command{index}.json")))?;
        observe(control,&format!("result{index}.json")).await
    }
    pub(crate) fn page(proof: &Value, budget: usize) -> Result<ForgeReadToolPage> {
        if proof["ok"]!=true || proof["value"]["isError"]==true {
            let text=proof["error_message"].as_str().or_else(||proof["value"]["content"][0]["text"].as_str());
            if let Some(error)=text.and_then(|text|serde_json::from_str::<Value>(text).ok())
                .and_then(|value|serde_json::from_value::<noli_ui_api::UiError>(value["error"].clone()).ok()) {
                let code:String=error.code.chars().take(96).filter(|byte|byte.is_ascii_alphanumeric() || matches!(byte,'_'|'.'|'-')).collect();
                return Err(format!("Real native read denied: {:?} {code}; provider content omitted",error.class).into());
            }
            return Err("Real native read was denied without a typed prerequisite; provider content omitted".into());
        }
        let content = proof["value"]["content"].as_array().ok_or("Missing native text content")?;
        if content.len()!=1 || content[0]["type"]!="text" { return Err("Provider content must remain one untrusted text block".into()); }
        let text = content[0]["text"].as_str().ok_or("Native page missing")?;
        if text.len()>budget { return Err("Native serialized byte budget exceeded".into()); }
        let page: ForgeReadToolPage = serde_json::from_str(text)?;
        if page.version!=1 || page.trust!="untrusted_provider_content" || page.encoding!="application/json; utf-8; concatenate" { return Err("Native page trust/version contract changed".into()); }
        Ok(page)
    }
    pub(crate) async fn document(control: &Path, index: &mut usize, intent: ForgeReadToolIntent, budget: u32) -> Result<(Value,usize)> {
        let mut request = serde_json::to_value(ForgeReadToolRequest::Read {read:intent,byte_budget:budget})?;
        let mut content = String::new(); let mut pages=0;
        loop {
            let observed=call(control,index,"read",request).await?;
            let next=page(&observed,budget as usize)?; pages+=1;
            if next.offset!=content.len() || next.total_bytes>256*1024 { return Err("Invalid bounded document offsets".into()); }
            content.push_str(&next.content);
            if let Some(cursor)=next.next_cursor {
                request=serde_json::to_value(ForgeReadToolRequest::Continue {cursor,byte_budget:budget})?;
            } else {
                if content.len()!=next.total_bytes { return Err("Incomplete native document".into()); }
                return Ok((serde_json::from_str(&content)?,pages));
            }
            if pages>512 { return Err("Native continuation did not terminate".into()); }
        }
    }
    pub(crate) fn denied(proof: &Value) -> Result<()> {
        if proof["ok"]==false || proof["value"]["isError"]==true { Ok(()) } else { Err("Native authority violation returned success".into()) }
    }
    pub(crate) fn denied_code(proof: &Value, code: &str) -> Result<()> {
        denied(proof)?;
        let error:Value=if let Some(message)=proof["error_message"].as_str() {
            serde_json::from_str(message)?
        } else {
            let text=proof["value"]["content"][0]["text"].as_str().ok_or("Native denial lacks typed content")?;
            serde_json::from_str(text)?
        };
        let error:noli_ui_api::UiError=serde_json::from_value(error["error"].clone())?;
        if error.code!=code || (code=="peer.request_failed" && !matches!(error.class,noli_ui_api::ErrorClass::Auth|noli_ui_api::ErrorClass::Conflict)) {
            return Err(format!("Expected native denial {code}, not a transport or launcher failure").into());
        }
        Ok(())
    }
    pub(crate) async fn seed_native(root: &Path, bun: &Path, sdk: &Path, producer: &Path) -> Result<(Value,Arc<Launcher>)> {
        seed_native_tools(root,bun,sdk,producer,&["noli_forge_read_v1"]).await
    }
    pub(crate) async fn seed_native_tools(root: &Path, bun: &Path, sdk: &Path, producer: &Path, tools: &'static [&'static str]) -> Result<(Value,Arc<Launcher>)> {
        if tools.is_empty() || tools.len()>3 || tools.iter().any(|name|!matches!(*name,"noli_forge_read_v1"|"noli_forge_write_v1"|"noli_forge_write_status_v1")) {
            return Err("Scenario requests an unsupported native producer capability".into());
        }
        // Reject saved selections, artifacts and stale controls before creating anything.
        for name in ["managed-omp","bridge-releases","control"] {
            match std::fs::symlink_metadata(root.join(name)) {
                Err(error) if error.kind()==std::io::ErrorKind::NotFound => {},
                Err(error) => return Err(error.into()),
                Ok(_) => return Err("Native seed requires absent managed, bridge and control trees".into()),
            }
        }
        let staging=tempfile::Builder::new().prefix(".native-seed-").tempdir_in(root)?;
        let data=staging.path().join("data");
        let control=root.join("control");
        std::fs::DirBuilder::new().mode(0o700).create(&control)?;
        std::fs::DirBuilder::new().mode(0o700).create(control.join("home"))?;
        let seeded=tokio::process::Command::new(bun).arg("--no-env-file").arg(producer.join("scripts/smoke-forge-read.ts")).arg("--seed")
            .env_clear().env("BUN_BE_BUN","1").env("HOME",control.join("home")).env("PATH","/usr/bin:/bin")
            .env("NOLI_READ_SEED",json!({"data":data,"sdk":sdk,"bridge":producer}).to_string()).output().await?;
        if !seeded.status.success() { return Err("Immutable SDK/producer seed failed".into()); }
        let mut seed:Value=serde_json::from_slice(&seeded.stdout)?;
        let path=|name:&str,tree:&str| -> Result<PathBuf> {
            let source=Path::new(seed[name].as_str().ok_or("Artifact seed path missing")?);
            let relative=source.strip_prefix(data.join(tree))?;
            if relative.as_os_str().is_empty() || relative.components().any(|part|!matches!(part,std::path::Component::Normal(_))) {
                return Err("Artifact seed path escapes its adopted tree".into());
            }
            Ok(root.join(tree).join(relative))
        };
        let sdk=path("sdk_path","managed-omp")?;
        let producer=path("producer_path","bridge-releases")?;
        let driver=path("driver_path","bridge-releases")?;
        // Reserve both destinations exclusively. Only these new trees are populated;
        // the paired profile's Core, server identity, secrets and threads stay in place.
        for name in ["bridge-releases","managed-omp"] {
            std::fs::DirBuilder::new().mode(0o700).create(root.join(name))?;
        }
        for name in ["bridge-releases","managed-omp"] {
            for entry in std::fs::read_dir(data.join(name))? {
                let entry=entry?;
                std::fs::rename(entry.path(),root.join(name).join(entry.file_name()))?;
            }
        }
        // ManagedRuntime reads root/managed-omp/active.json, not the staging child.
        // A partial adoption returns an error and leaves targets that reject reuse.
        seed["sdk_path"]=json!(sdk); seed["producer_path"]=json!(producer); seed["driver_path"]=json!(driver);
        let launcher=Arc::new(Launcher {bun:bun.into(),control,sdk,producer,driver,tools});
        Ok((seed,launcher))
    }
