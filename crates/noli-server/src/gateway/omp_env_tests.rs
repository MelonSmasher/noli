//! Opt-in exact-SDK regression through the production profile launcher.
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use noli_adapter_omp::{LaunchCommand, Launcher, LocalLauncher, ProfileLauncher};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use super::{ExistingRoutingKeys, overlay};

const DRIVER: &str = r#"
import {pathToFileURL} from 'node:url';
const input=JSON.parse(await new Response(Bun.stdin.stream()).text());
const load=p=>import(pathToFileURL(input.sdkRoot+'/src/'+p+'.ts').href);
const {setTransports}=await import(Bun.resolveSync('@oh-my-pi/pi-utils/logger',input.sdkRoot));
setTransports({file:false,console:false});
for(const method of ['log','info','warn','error','debug']) console[method]=()=>{};
const nativeFetch=globalThis.fetch;
let brokerRequests=0;
globalThis.fetch=async()=>{brokerRequests++;return new Response('{}',{status:401});};
const {Settings}=await load('config/settings');
const {ModelRegistry}=await load('config/model-registry');
const {discoverAuthStorage,resolveAuthBrokerConfig}=await load('session/auth-broker-config');
const {loadAuthBrokerAccountPool}=await import(Bun.resolveSync('@oh-my-pi/pi-ai/auth-broker/discover',input.sdkRoot));
const {executeBash,releaseShellSessions}=await load('exec/bash-executor');
const {filterAvailableModelsByEnabledPatterns}=await load('config/model-resolver');
const {cfgEnabledModels}=await load('config/model-settings');
const settings=await Settings.init();
const brokerDisabled=await resolveAuthBrokerConfig()===null;
const poolDisabled=await loadAuthBrokerAccountPool()===undefined;
const selectorsAbsent=['OMP','PI'].every(prefix=>['SMOL','SLOW','PLAN'].every(role=>process.env[prefix+'_'+role+'_MODEL']===undefined));
const auth=await discoverAuthStorage(input.agentDir);
const requests=[];
const registry=new ModelRegistry(auth,input.agentDir+'/models.yml',{
 settings,fetch:async url=>{requests.push(String(url));return new Response(JSON.stringify({object:'list',data:[{id:'direct',object:'model'}]}),{headers:{'content-type':'application/json'}});}
});
let gatewayRequests=0;let gatewayCompleted=false;
const gateway=Bun.serve({hostname:'127.0.0.1',port:0,fetch:request=>{
 if(new URL(request.url).pathname!=='/v1/chat/completions')return new Response('',{status:404});
 gatewayRequests++;
 const chunks=[{id:'fixture',object:'chat.completion.chunk',model:'stable',choices:[{index:0,delta:{role:'assistant',content:'GATEWAY_COLLISION_OK'},finish_reason:null}]},
 {id:'fixture',object:'chat.completion.chunk',model:'stable',choices:[{index:0,delta:{},finish_reason:'stop'}]}];
 return new Response(chunks.map(chunk=>'data: '+JSON.stringify(chunk)+'\n\n').join('')+'data: [DONE]\n\n',{headers:{'content-type':'text/event-stream'}});
}});
registry.registerProvider('noli-openai-chat',{baseUrl:gateway.url.href+'v1',api:'openai-completions',apiKey:'fixture-session-capability',models:[input.gatewayModel]},'noli-gateway');
await registry.refresh('online');
const available=registry.getAvailable();
const allowed=filterAvailableModelsByEnabledPatterns(available,cfgEnabledModels.get(settings),settings);
const selected=allowed.find(model=>model.provider==='noli-openai-chat'&&model.id==='stable');
if(selected){
 const {completeSimple}=await import(Bun.resolveSync('@oh-my-pi/pi-ai',input.sdkRoot));
 const reply=await completeSimple(selected,{messages:[{role:'user',content:'hello',timestamp:Date.now()}]},
 {apiKey:await registry.getApiKey(selected),fetch:nativeFetch,preferWebsockets:false,maxTokens:128});
 gatewayCompleted=reply.stopReason==='stop'&&reply.content.some(block=>block.type==='text'&&block.text==='GATEWAY_COLLISION_OK');
}
gateway.stop(true);
const processClean=!Object.values(process.env).some(value=>typeof value==='string'&&value.includes('dotenv-canary-'));
const bash=await executeBash("env; printf '\\nHOME_CHECK=%s\\n' \"$HOME\"; git config --global user.name; ssh -F \"$HOME/.ssh/config\" -G fixture 2>/dev/null",{cwd:input.cwd,timeout:15000,sessionKey:'dotenv-regression'});
releaseShellSessions('dotenv-regression');
const result={processClean,bashClean:!bash.output.includes('dotenv-canary-'),bashExit:bash.exitCode,brokerDisabled,poolDisabled,selectorsAbsent,brokerRequests,gatewayRequests,gatewayCompleted,
 homePreserved:bash.output.includes('HOME_CHECK='+process.env.HOME),gitPreserved:bash.output.includes('Noli dotenv fixture'),
 sshPreserved:bash.output.includes('user noli-dotenv-fixture'),servicePreserved:bash.output.includes('NOLI_ENV_SERVICE=service-value'),
 requests:requests.length,requestOrigins:requests.map(url=>new URL(url).origin),available:available.map(model=>model.provider),allowed:allowed.map(model=>model.provider)};
auth.close();settings.cancelPendingSaves();
process.stdout.write(JSON.stringify(result));process.exit(0);
"#;

// Exercise the SDK's real worker/daemon launchers, which omit parent execArgv.
// All output is aggregate booleans/counts: never emit the child environment.
const REENTRY_DRIVER: &str = r#"
const input=JSON.parse(await new Response(Bun.stdin.stream()).text());
const {pathToFileURL}=await import('node:url');
const load=p=>import(input.sdkRoot+'/src/'+p+'.ts');
const {setTransports}=await import(Bun.resolveSync('@oh-my-pi/pi-utils/logger',input.sdkRoot));
setTransports({file:false,console:false});
const {createWorkerSubprocess,resolveWorkerSpawnCmd,workerEnvFromParent}=await load('subprocess/worker-client');
const {createDaemonBrokerClient}=await load('launch/client');
async function probe(sdkRoot){
 const controls=['OMP_AUTH_BROKER_URL','PI_AUTH_BROKER_URL',...['OMP','PI'].flatMap(p=>['SMOL','SLOW','PLAN'].map(r=>p+'_'+r+'_MODEL'))];
 const secrets=['OPENAI_API_KEY','ANTHROPIC_API_KEY','AWS_SECRET_ACCESS_KEY','REVIEW_VENDOR_KEY','REVIEW_HEADER_KEY','REVIEW_MODEL_HEADER','REVIEW_OVERRIDE_HEADER','REVIEW_COLLISION_KEY','OMP_REVIEW_KEY','PI_REVIEW_KEY','OMP_REVIEW_HEADER','PI_REVIEW_HEADER','OMP_AUTH_BROKER_TOKEN','PI_AUTH_BROKER_TOKEN'];
 let brokerRequests=0,brokerCredentialInert=true,requestSecretFree=true;
 globalThis.fetch=async(url,options)=>{
  brokerRequests++;
  const request=new Request(url,options);
  brokerCredentialInert&&=request.headers.get('authorization')==='Bearer noli-gateway-managed';
  requestSecretFree&&=![request.url,...request.headers.values(),await request.text()].some(value=>value.includes('dotenv-canary-'));
  return new Response('{}',{status:401});
 };
 const {setTransports}=await import(Bun.resolveSync('@oh-my-pi/pi-utils/logger',sdkRoot));
 setTransports({file:false,console:false});
 const {resolveAuthBrokerConfig,discoverAuthStorage}=await import(sdkRoot+'/src/session/auth-broker-config.ts');
 const {loadAuthBrokerAccountPool}=await import(Bun.resolveSync('@oh-my-pi/pi-ai/auth-broker/discover',sdkRoot));
 const brokerDisabled=await resolveAuthBrokerConfig()===null;
 let authOpened=false;
 try{const auth=await discoverAuthStorage();auth.close();authOpened=true;}catch{}
 const shell=Bun.spawn(['/usr/bin/env'],{stdout:'pipe',stderr:'pipe'});
 const output=await new Response(shell.stdout).text();
 const shellExit=await shell.exited;
 return {brokerDisabled,brokerRequests,brokerCredentialInert,requestSecretFree,authOpened,poolDisabled:await loadAuthBrokerAccountPool()===undefined,
  controlsRestored:controls.every(key=>!!process.env[key]),
  processSecretsPinned:secrets.every(key=>process.env[key]==='noli-gateway-managed'),
  processSecretFree:Object.entries(process.env).every(([key,value])=>controls.includes(key)||!value?.includes('dotenv-canary-')),
  shellSecretsPinned:secrets.every(key=>output.includes(key+'=noli-gateway-managed\n')),shellExit,
  homePreserved:output.includes('HOME='+process.env.HOME+'\n'),servicePreserved:process.env.NOLI_ENV_SERVICE==='service-value'};
}
const code='console.log(JSON.stringify(await ('+probe.toString()+')('+JSON.stringify(input.sdkRoot)+')))';
const spawnCommand=resolveWorkerSpawnCmd('__omp_worker_js_eval_process');
const spawned=createWorkerSubprocess({spawnCommand,env:workerEnvFromParent(),exitLabel:'dotenv-reentry',reportCleanExit:true,unref:false});
const snapshot={cwd:input.cwd,sessionId:'dotenv-reentry'};
const texts=[];
const done=Promise.withResolvers();
spawned.errors.add(()=>done.reject(Error('worker failed')));
spawned.inbound.add(message=>{
 if(message.type==='ready') spawned.proc.send({type:'run',runId:'r',filename:'dotenv-reentry.ts',snapshot,code});
 if(message.type==='text') texts.push(message.chunk);
 if(message.type==='result') message.ok?done.resolve():done.reject(Error('cell failed'));
});
let worker;
try{
 spawned.proc.send({type:'init',snapshot});
 await Promise.race([done.promise,new Promise((_,reject)=>setTimeout(()=>reject(Error('worker timeout')),30000))]);
 worker=JSON.parse(texts.join(''));
}finally{spawned.intentionalExit.value=true;spawned.proc.kill();await spawned.proc.exited;}
// Use the real SDK Worker fallback entry, not a synthetic Bun thread.
const thread=new Worker(pathToFileURL(input.sdkRoot+'/src/eval/js/worker-entry.ts').href,{type:'module'});
const threadTexts=[],threadDone=Promise.withResolvers();
thread.onmessage=event=>{
 const message=event.data;
 if(message.type==='ready')thread.postMessage({type:'run',runId:'thread-r',filename:'dotenv-thread.ts',snapshot,code});
 if(message.type==='text')threadTexts.push(message.chunk);
 if(message.type==='result')message.ok?threadDone.resolve():threadDone.reject(Error('thread cell failed'));
};
thread.onerror=()=>threadDone.reject(Error('thread failed'));
let threadProbe;
try{
 thread.postMessage({type:'init',snapshot});
 await Promise.race([threadDone.promise,new Promise((_,reject)=>setTimeout(()=>reject(Error('thread timeout')),30000))]);
 threadProbe=JSON.parse(threadTexts.join(''));
}finally{await thread.terminate();}
const client=await createDaemonBrokerClient(input.cwd,{runtimeDir:input.cwd+'/dotenv-daemon',idleGraceMs:100});
async function daemon(name,application,args){
 await client.request({op:'start',spec:{name,application,args,env:{},cwd:input.cwd,pty:false,restart:'no',persist:false}});
 const exit=await client.request({op:'wait',name,for:'exit',timeoutMs:30000});
 if(exit.timedOut) throw Error('daemon timeout');
 const logs=await client.request({op:'logs',name,lines:1000,head:false,follow:false,timeoutMs:1000});
 return logs.text;
}
let daemonProbe,daemonSecretFree;
try{
 const output=await daemon('dotenv-env','/usr/bin/env',[]);
 // Only non-secret broker URLs and selectors may reappear in side processes.
 daemonSecretFree=output.split('\n').every(line=>/^(OMP|PI)_(AUTH_BROKER_URL|SMOL_MODEL|SLOW_MODEL|PLAN_MODEL)=/.test(line)||!line.includes('dotenv-canary-'));
 daemonProbe=JSON.parse(await daemon('dotenv-bun',process.execPath,['--eval',code]));
}finally{await client.request({op:'shutdown'});client.close();}
const {resolveAuthBrokerConfig}=await load('session/auth-broker-config');
const mainClean=await resolveAuthBrokerConfig()===null&&['OMP','PI'].every(p=>['SMOL','SLOW','PLAN'].every(r=>process.env[p+'_'+r+'_MODEL']===undefined));
process.stdout.write(JSON.stringify({worker,thread:threadProbe,daemon:daemonProbe,daemonSecretFree,mainClean,childHasPreload:spawnCommand.cmd.includes('--preload')}));
process.exit(0);
"#;

const USER_BUN_DRIVER: &str = r#"
const input=JSON.parse(await new Response(Bun.stdin.stream()).text());
const {setTransports}=await import(Bun.resolveSync('@oh-my-pi/pi-utils/logger',input.sdkRoot));
setTransports({file:false,console:false});
for(const method of ['log','info','warn','error','debug'])console[method]=()=>{};
const {Settings}=await import(input.sdkRoot+'/src/config/settings.ts');
const settings=await Settings.init();
const {executeBash,releaseShellSessions}=await import(input.sdkRoot+'/src/exec/bash-executor.ts');
const result=await executeBash('bun run probe',{cwd:input.project,timeout:15000,sessionKey:'user-bun-dotenv'});
releaseShellSessions('user-bun-dotenv');settings.cancelPendingSaves();
const line=result.output.split('\n').find(line=>line.startsWith('USER_BUN_RESULT='));
process.stdout.write(JSON.stringify({exit:result.exitCode,loaded:line?JSON.parse(line.slice('USER_BUN_RESULT='.length)):null}));
process.exit(0);
"#;

const CANARY_ENV: &str = "OPENAI_API_KEY=dotenv-canary-openai\nANTHROPIC_API_KEY=dotenv-canary-anthropic\nAWS_SECRET_ACCESS_KEY=dotenv-canary-aws\nREVIEW_VENDOR_KEY=dotenv-canary-custom\nREVIEW_HEADER_KEY=dotenv-canary-header\nREVIEW_MODEL_HEADER=dotenv-canary-model-header\nREVIEW_OVERRIDE_HEADER=dotenv-canary-override-header\nOMP_AUTH_BROKER_URL=http://127.0.0.1:19091\nPI_AUTH_BROKER_URL=http://127.0.0.1:19092\nOMP_AUTH_BROKER_ACCOUNT_POOL_FILE=/dotenv-canary-pool.json\nPI_AUTH_BROKER_ACCOUNT_POOL_FILE=/dotenv-canary-pool-alias.json\nOMP_SMOL_MODEL=noli-shadow/dotenv-canary-smol\nPI_SMOL_MODEL=noli-shadow/dotenv-canary-smol-alias\nOMP_SLOW_MODEL=noli-shadow/dotenv-canary-slow\nPI_SLOW_MODEL=noli-shadow/dotenv-canary-slow-alias\nOMP_PLAN_MODEL=noli-shadow/dotenv-canary-plan\nPI_PLAN_MODEL=noli-shadow/dotenv-canary-plan-alias\nNOLI_ENV_SERVICE=service-value\n";

async fn run(
    launcher: &dyn Launcher,
    args: Vec<String>,
    input: Value,
    cwd: &std::path::Path,
) -> Value {
    let reentry = args.iter().any(|arg| arg == REENTRY_DRIVER);
    let mut child = launcher
        .launch(LaunchCommand {
            binary: None,
            args,
            working_dir: cwd.into(),
            env: input["bridgeDir"]
                .as_str()
                .map(|dir| vec![("NOLI_BRIDGE_DIR".into(), dir.into())])
                .unwrap_or_default(),
            env_remove: vec![],
        })
        .await
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .await
        .unwrap();
    let output = tokio::time::timeout(Duration::from_secs(90), child.wait_with_output())
        .await
        .expect("native environment regression timed out")
        .unwrap();
    assert!(
        output.status.success(),
        "native environment regression host failed (reentry={reentry}, known_errors={:?})",
        [
            "worker failed",
            "cell failed",
            "worker timeout",
            "daemon timeout",
            "SyntaxError",
            "TypeError",
            "Module not found",
            "preload not found",
            "Failed to connect"
        ]
        .into_iter()
        .filter(|message| String::from_utf8_lossy(&output.stderr).contains(message))
        .collect::<Vec<_>>()
    );
    serde_json::from_slice(&output.stdout).expect("native environment regression result")
}

#[tokio::test]
#[ignore = "requires NOLI_TEST_OMP_SDK and NOLI_TEST_BUN; isolated subprocess"]
async fn managed_web_search_survives_gateway_projection() {
    let sdk = PathBuf::from(std::env::var_os("NOLI_TEST_OMP_SDK").expect("official SDK"));
    let binary = PathBuf::from(std::env::var_os("NOLI_TEST_BUN").expect("managed executable"));
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let agent = root.join("profiles/search-projection/agent");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::write(agent.join("noli-empty.yml"), "{}\n").unwrap();
    std::fs::write(agent.join("config.yml"), "modelRoles:\n  default: noli-anthropic/primary\n  web: web/firecrawl\nretry:\n  fallbackChains:\n    web: [web/duckduckgo]\n").unwrap();
    let mut launcher = ProfileLauncher { launcher: Arc::new(LocalLauncher::default()), binary, sdk_root: sdk.clone(), root: root.into(), profile: "search-projection".into(), config_files: vec![], tool_path: None, sdk: true };
    let input = json!({"sdkRoot":sdk,"agentDir":agent,"cwd":root});
    let mut write = input.clone();
    write["action"] = json!("write");
    write["changes"] = json!([{"key":"modelRoles.web","mode":"set","value":"web/searxng"}]);
    run(&launcher, vec!["--eval".into(), crate::native_schema::NATIVE_SETTINGS_DRIVER.into()], write, root).await;
    let mut read = input.clone();
    read["action"] = json!("routing_keys");
    let keys: ExistingRoutingKeys = serde_json::from_value(run(&launcher, vec!["--eval".into(), crate::native_schema::NATIVE_SETTINGS_DRIVER.into()], read, root).await).unwrap();
    let mut policy = noli_gateway::policy::RoutingPolicy::default();
    policy.roles.insert(noli_gateway::policy::RoleName::new("default"), noli_gateway::policy::RoleRoute { primary: noli_gateway::policy::ModelRef::new("primary"), effort: None, fallbacks: vec![] });
    let projected = overlay(&policy, &super::tests::catalog(), &keys);
    let overlay_file = root.join("gateway-overlay.yml");
    std::fs::write(&overlay_file, projected.to_string()).unwrap();
    launcher.config_files.push(overlay_file);
    let result = run(&launcher, vec!["--eval".into(), r#"
const input=JSON.parse(await new Response(Bun.stdin.stream()).text());
const load=p=>import(input.sdkRoot+'/src/'+p+'.ts');
const {setTransports}=await import(Bun.resolveSync('@oh-my-pi/pi-utils/logger',input.sdkRoot));
setTransports({file:false,console:false});for(const method of ['log','info','warn','error','debug'])console[method]=()=>{};
const {Settings}=await load('config/settings');
const settings=await Settings.init();
const nativeFetch=globalThis.fetch;let searches=0;
const server=Bun.serve({hostname:'127.0.0.1',port:0,fetch:request=>{
 const url=new URL(request.url);
 if(url.pathname!=='/search'||url.searchParams.get('q')!=='Noli search wiring'||url.searchParams.get('format')!=='json')return new Response('',{status:400});
 searches++;return Response.json({results:[{title:'Verified local search',url:'https://example.invalid/search-proof',content:'Search wiring reached the configured SearXNG endpoint.',engine:'fixture'}]});
}});
globalThis.fetch=(url,options)=>{if(new URL(String(url)).origin!==server.url.origin)throw Error('unexpected external request');return nativeFetch(url,options);};
const {cfgSearxngEndpoint}=await load('web/settings');cfgSearxngEndpoint.set(settings,server.url.origin);await settings.flush();
const {discoverAuthStorage}=await load('session/auth-broker-config');const auth=await discoverAuthStorage(input.agentDir);
const {ModelRegistry}=await load('config/model-registry');const registry=new ModelRegistry(auth,input.agentDir+'/models.yml',{settings});
const {runSearchQuery}=await load('web/search/index');const result=await runSearchQuery({query:'Noli search wiring',limit:1},{authStorage:auth,modelRegistry:registry});
const roles=settings.getModelRoles();const {orderedSettings}=await load('config/all-settings');const chains=orderedSettings().find(setting=>setting.id==='retry.fallbackChains').get(settings);
const output={web:roles.web,chat:roles.default,chain:chains.web,searches,error:result.details.error??null,provider:result.details.response.provider,urls:result.details.response.sources.map(source=>source.url)};
auth.close();settings.cancelPendingSaves();server.stop(true);process.stdout.write(JSON.stringify(output));process.exit(0);
"#.into()], input, root).await;
    assert_eq!(result["web"], "web/searxng");
    assert_eq!(result["chat"], "noli-anthropic/primary");
    assert_eq!(result["chain"], json!(["web/duckduckgo"]));
    assert_eq!(result["searches"], 1);
    assert_eq!(result["error"], Value::Null);
    assert_eq!(result["provider"], "searxng");
    assert_eq!(result["urls"], json!(["https://example.invalid/search-proof"]));
}

#[tokio::test]
#[ignore = "requires NOLI_TEST_OMP_SDK and NOLI_TEST_BUN; isolated subprocess"]
async fn managed_dotenv_isolation() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(".env"), CANARY_ENV).unwrap();
    std::fs::write(
        home.path().join(".gitconfig"),
        "[user]\nname = Noli dotenv fixture\n",
    )
    .unwrap();
    std::fs::create_dir(home.path().join(".ssh")).unwrap();
    std::fs::write(
        home.path().join(".ssh/config"),
        "Host fixture\n User noli-dotenv-fixture\n",
    )
    .unwrap();
    let original = std::fs::read(home.path().join(".env")).unwrap();
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--ignored",
            "--exact",
            "gateway::omp_projection::env_tests::managed_dotenv_worker",
            "--nocapture",
        ])
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("OMP_AUTH_BROKER_URL", "dotenv-canary-inherited-broker-url")
        .env(
            "OMP_AUTH_BROKER_FUTURE_TOKEN",
            "dotenv-canary-inherited-broker-token",
        )
        .env("PI_AUTH_BROKER_URL", "dotenv-canary-inherited-alias-url")
        .env(
            "PI_AUTH_BROKER_FUTURE_TOKEN",
            "dotenv-canary-inherited-alias-token",
        )
        .env("REVIEW_VENDOR_KEY", "dotenv-canary-inherited-custom")
        .env("REVIEW_HEADER_KEY", "dotenv-canary-inherited-header")
        .env(
            "REVIEW_MODEL_HEADER",
            "dotenv-canary-inherited-model-header",
        )
        .env(
            "REVIEW_OVERRIDE_HEADER",
            "dotenv-canary-inherited-override-header",
        )
        .env(
            "NOLI_TEST_OMP_SDK",
            std::env::var_os("NOLI_TEST_OMP_SDK").expect("exact SDK package"),
        )
        .env(
            "NOLI_TEST_BUN",
            std::env::var_os("NOLI_TEST_BUN").expect("official embedded Bun binary"),
        )
        .kill_on_drop(true);
    let status = tokio::time::timeout(Duration::from_secs(240), command.status())
        .await
        .unwrap()
        .unwrap();
    assert!(
        std::fs::read(home.path().join(".env")).unwrap() == original,
        "HOME dotenv changed"
    );
    assert!(status.success(), "managed dotenv regression failed");
    println!("MANAGED_DOTENV_ISOLATION_OK");
}

// Unix only: the SDK alias is a symbolic link.
#[cfg(unix)]
#[tokio::test]
#[ignore = "internal isolated subprocess; invoke managed_dotenv_isolation"]
async fn managed_dotenv_worker() {
    let sdk = PathBuf::from(std::env::var_os("NOLI_TEST_OMP_SDK").unwrap());
    let binary = PathBuf::from(std::env::var_os("NOLI_TEST_BUN").unwrap());
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    // Private SDK path quoting must survive the top-level preload.
    let sdk_alias = root.join("official SDK 'quoted'");
    std::os::unix::fs::symlink(&sdk, &sdk_alias).unwrap();
    let cwd = root.join("project");
    let agent = root.join("profiles/noli-env-test/agent");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir(&cwd).unwrap();
    std::fs::write(agent.join("noli-empty.yml"), "{}\n").unwrap();
    std::fs::write(agent.join("config.yml"), "bash:\n  direnv: off\n").unwrap();
    let model = json!({"id":"stable","name":"Fixture","reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":8192,"maxTokens":512});
    std::fs::write(agent.join("models.yml"), json!({"providers":{
        "openai":{"baseUrl":"http://127.0.0.1:9/v1","api":"openai-completions","apiKey":"OPENAI_API_KEY","discovery":{"type":"openai-models-list"},"models":[model.clone()]},
        "custom-direct":{"baseUrl":"http://127.0.0.1:9/v1","api":"openai-completions","apiKey":"REVIEW_VENDOR_KEY","authHeader":true,"headers":{"x-secret":"REVIEW_HEADER_KEY"},"modelOverrides":{"stable":{"headers":{"x-override":"REVIEW_OVERRIDE_HEADER"}}},"discovery":{"type":"openai-models-list"},"models":[{"headers":{"x-model":"REVIEW_MODEL_HEADER"},"id":"stable","name":"Fixture","reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":8192,"maxTokens":512}]},
        "noli-shadow":{"baseUrl":"http://127.0.0.1:9/shadow/v1","api":"openai-completions","apiKey":"REVIEW_VENDOR_KEY","discovery":{"type":"openai-models-list"},"models":[model.clone()]},
        "noli-shadow-official":{"baseUrl":"http://127.0.0.1:9/shadow-official/v1","api":"openai-completions","apiKey":"OPENAI_API_KEY","discovery":{"type":"openai-models-list"},"models":[model.clone()]},
        "custom-alias":{"baseUrl":"http://127.0.0.1:9/alias/v1","api":"openai-completions","apiKey":"OMP_REVIEW_KEY","headers":{"x-auth":"PI_REVIEW_HEADER"},"models":[model.clone()]},
        "noli-openai-chat":{"baseUrl":"http://127.0.0.1:9/collision/v1","api":"openai-completions","apiKey":"REVIEW_COLLISION_KEY","discovery":{"type":"openai-models-list"},"models":[model.clone()]}
    }}).to_string()).unwrap();
    let mut launcher = ProfileLauncher {
        launcher: Arc::new(LocalLauncher::default()),
        binary,
        root: root.clone(),
        profile: "noli-env-test".into(),
        config_files: vec![],
        tool_path: None,
        sdk: true,
        sdk_root: sdk.clone(),
    };
    let executable = run(
        &launcher,
        vec![
            "--eval".into(),
            "process.stdout.write(JSON.stringify({path:process.execPath}))".into(),
        ],
        Value::Null,
        &cwd,
    )
    .await;
    let tool_bin = root.join("tool-bin");
    crate::managed_omp::prepare_bun_command(
        std::path::Path::new(executable["path"].as_str().unwrap()),
        &tool_bin,
    )
    .unwrap();
    // Exercise quoted paths without changing upstream's native package root
    // (its native addon resolver does not support symlink aliases).
    let mut quoted = launcher.clone();
    quoted.sdk_root = sdk_alias;
    assert_eq!(run(&quoted, vec!["--eval".into(), "process.stdout.write(JSON.stringify({clean:process.env.OMP_AUTH_BROKER_URL===undefined}))".into()], Value::Null, &cwd).await, json!({"clean":true}));
    let mut input = json!({"sdkRoot":sdk,"agentDir":agent,"cwd":cwd,"gatewayModel":model});
    let keys = run(
        &launcher,
        vec![
            "--eval".into(),
            crate::native_schema::NATIVE_SETTINGS_DRIVER.into(),
        ],
        json!({"action":"routing_keys","sdkRoot":sdk,"agentDir":agent,"cwd":cwd}),
        &cwd,
    )
    .await;
    let keys: ExistingRoutingKeys = serde_json::from_value(keys).unwrap();
    let projection = overlay(
        &Default::default(),
        &serde_json::from_value(json!({"providers":{"noli-openai-chat":{"api":"openai-completions","protocol":"open_ai_chat","models":[model],"capabilities":{}}},"unavailable":{}})).unwrap(),
        &keys,
    );
    let overlay_file = root.join("gateway-overlay.yml");
    std::fs::write(&overlay_file, projection.to_string()).unwrap();
    launcher.config_files.push(overlay_file);
    let bridge = root.join("bridge");
    std::fs::create_dir(&bridge).unwrap();
    std::fs::write(
        bridge.join("gateway-providers.json"),
        r#"{"providers":{"noli-openai-chat":{}}}"#,
    )
    .unwrap();
    input["bridgeDir"] = json!(bridge);
    let home_env = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".env");
    let original_home = std::fs::read(&home_env).unwrap();
    // Every source must independently supply the controls: retaining HOME's
    // canaries would let another source's broken inheritance pass unnoticed.
    std::fs::write(&home_env, "NOLI_ENV_SERVICE=service-value\n").unwrap();
    for (source, file) in [
        ("HOME", home_env.clone()),
        ("config-root", root.join("profiles/noli-env-test/.env")),
        ("agent", agent.join(".env")),
        ("project", cwd.join(".env")),
    ] {
        let original = std::fs::read(&file).ok();
        // Native bash intentionally excludes project dotenv-only service values;
        // keep the preservation control in HOME while varying credential sources.
        let payload = if file == cwd.join(".env") {
            CANARY_ENV.replace("NOLI_ENV_SERVICE=service-value\n", "")
        } else {
            CANARY_ENV.to_owned()
        };
        std::fs::write(&file, payload).unwrap();
        std::fs::OpenOptions::new().append(true).open(&file).and_then(|mut output| {
            use std::io::Write;
            output.write_all(b"OMP_REVIEW_KEY=dotenv-canary-alias-key\nOMP_REVIEW_HEADER=dotenv-canary-alias-header\nREVIEW_COLLISION_KEY=dotenv-canary-collision\nOMP_AUTH_BROKER_TOKEN=dotenv-canary-broker-token\nPI_AUTH_BROKER_TOKEN=dotenv-canary-broker-alias-token\n")
        }).unwrap();
        let result = run(
            &launcher,
            vec!["--eval".into(), DRIVER.into()],
            input.clone(),
            &cwd,
        )
        .await;
        let reentry = run(
            &launcher,
            vec!["--eval".into(), REENTRY_DRIVER.into()],
            input.clone(),
            &cwd,
        )
        .await;
        assert_eq!(reentry["childHasPreload"], false);
        assert_eq!(reentry["daemonSecretFree"], true);
        assert_eq!(
            reentry["mainClean"], true,
            "side-process controls changed main routing"
        );
        for child in ["worker", "thread", "daemon"] {
            for field in [
                "brokerCredentialInert",
                "requestSecretFree",
                "poolDisabled",
                "controlsRestored",
                "processSecretsPinned",
                "processSecretFree",
                "shellSecretsPinned",
                "homePreserved",
                "servicePreserved",
            ] {
                assert_eq!(reentry[child][field], true, "{child} failed {field}");
            }
            assert_eq!(reentry[child]["brokerDisabled"], false);
            assert_eq!(reentry[child]["authOpened"], false);
            assert_eq!(
                reentry[child]["brokerRequests"], 1,
                "{child} broker probe was not exercised"
            );
            assert_eq!(reentry[child]["shellExit"], 0);
        }
        println!(
            "REENTRY_SOURCE={source}; MAIN_CONTROLS_CLEAN; SIDE_BROKER_REQUESTS=3; REAL_SECRET_LEAKS=0; BROKER_TOKENS_INERT"
        );
        assert_eq!(
            result["processClean"], true,
            "HOME dotenv refilled OMP provider credentials"
        );
        assert_eq!(
            result["bashClean"], true,
            "HOME dotenv refilled native bash provider credentials"
        );
        for field in ["brokerDisabled", "poolDisabled", "selectorsAbsent"] {
            assert_eq!(
                result[field], true,
                "dotenv restored managed control: {field}"
            );
        }
        assert_eq!(
            result["brokerRequests"], 0,
            "SDK attempted an auth broker request"
        );
        assert_eq!(result["bashExit"], 0);
        for preserved in [
            "homePreserved",
            "gitPreserved",
            "sshPreserved",
            "servicePreserved",
        ] {
            assert_eq!(
                result[preserved], true,
                "tool environment changed: {preserved}"
            );
        }
        assert_eq!(
            result["requests"], 0,
            "non-Gateway provider discovery was attempted: {}",
            result["requestOrigins"]
        );
        assert_eq!(result["available"], json!(["noli-openai-chat"]));
        assert_eq!(result["allowed"], json!(["noli-openai-chat"]));
        assert_eq!(
            result["gatewayRequests"], 1,
            "registered Gateway endpoint was not used"
        );
        assert_eq!(
            result["gatewayCompleted"], true,
            "Gateway completion failed after removing the collision"
        );
        assert_eq!(
            ProfileLauncher::provider_conflict_notes(&agent).unwrap(),
            [
                "A custom provider named noli-openai-chat conflicts with Noli's built-in name and was skipped in managed sessions."
            ]
        );
        let mut cli = launcher.clone();
        cli.sdk = false;
        let status = run(
            &cli,
            vec!["auth-broker".into(), "status".into(), "--json".into()],
            Value::Null,
            &cwd,
        )
        .await;
        assert_eq!(
            status,
            json!({"ok":false,"reason":"not_configured"}),
            "official CLI enabled a dotenv broker"
        );
        let roles = run(
            &cli,
            vec![
                "config".into(),
                "get".into(),
                "modelRoles".into(),
                "--json".into(),
            ],
            Value::Null,
            &cwd,
        )
        .await;
        assert!(
            !roles.to_string().contains("dotenv-canary-"),
            "official CLI accepted dotenv model selectors"
        );
        if let Some(bytes) = original {
            std::fs::write(&file, bytes).unwrap();
        } else {
            std::fs::remove_file(&file).unwrap();
        }
    }
    std::fs::write(&home_env, original_home).unwrap();
    let user_project = root.join("user-bun-project");
    std::fs::create_dir(&user_project).unwrap();
    std::fs::write(
        user_project.join("package.json"),
        r#"{"scripts":{"probe":"bun ./probe.ts"}}"#,
    )
    .unwrap();
    std::fs::write(
        user_project.join("probe.ts"),
        r#"
console.log('USER_BUN_RESULT='+JSON.stringify({
 base:process.env.REVIEW_BUN_BASE==='review-base',
 local:process.env.REVIEW_BUN_LOCAL==='review-local',
 development:process.env.REVIEW_BUN_MODE==='review-development',
 developmentLocal:process.env.REVIEW_BUN_DEVLOCAL==='review-devlocal',
 precedence:process.env.REVIEW_BUN_OVERRIDE==='local',
 noInjectedOptions:process.env.BUN_OPTIONS===undefined,
 providerPinned:process.env.OPENAI_API_KEY==='noli-gateway-managed',
 brokerPinned:process.env.OMP_AUTH_BROKER_TOKEN==='noli-gateway-managed'
}));
"#,
    )
    .unwrap();
    for (file, contents) in [
        (
            ".env",
            "REVIEW_BUN_BASE=review-base\nREVIEW_BUN_OVERRIDE=base\n",
        ),
        (
            ".env.development",
            "REVIEW_BUN_MODE=review-development\nREVIEW_BUN_OVERRIDE=development\nOPENAI_API_KEY=dotenv-canary-user-mode\n",
        ),
        (
            ".env.development.local",
            "REVIEW_BUN_DEVLOCAL=review-devlocal\n",
        ),
        (
            ".env.local",
            "REVIEW_BUN_LOCAL=review-local\nREVIEW_BUN_OVERRIDE=local\nOMP_AUTH_BROKER_TOKEN=dotenv-canary-user-local\n",
        ),
    ] {
        std::fs::write(user_project.join(file), contents).unwrap();
    }
    let mut user_launcher = launcher.clone();
    user_launcher.tool_path = Some(
        std::env::join_paths(std::iter::once(tool_bin).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )))
        .unwrap(),
    );
    let user_bun = run(
        &user_launcher,
        vec!["--eval".into(), USER_BUN_DRIVER.into()],
        json!({"sdkRoot":sdk,"project":user_project}),
        &cwd,
    )
    .await;
    assert_eq!(user_bun["exit"], 0, "user bash bun run failed");
    for field in [
        "base",
        "local",
        "development",
        "developmentLocal",
        "precedence",
        "noInjectedOptions",
        "providerPinned",
        "brokerPinned",
    ] {
        assert_eq!(
            user_bun["loaded"][field], true,
            "user Bun changed {field}: {}",
            user_bun["loaded"]
        );
    }
    println!("USER_BUN_DOTENV_MODES_OK");
    let broken_sdk = root.join("broken-sdk");
    std::fs::create_dir_all(broken_sdk.join("src")).unwrap();
    std::fs::write(
        broken_sdk.join("src/cli.ts"),
        "process.stdout.write('ENTRY_RAN')",
    )
    .unwrap();
    let utils = broken_sdk.join("node_modules/@oh-my-pi/pi-utils");
    std::fs::create_dir_all(&utils).unwrap();
    std::fs::write(
        utils.join("package.json"),
        r#"{"name":"@oh-my-pi/pi-utils","type":"module","exports":{"./env":"./missing.js"}}"#,
    )
    .unwrap();
    let mut broken = launcher.clone();
    broken.sdk_root = broken_sdk;
    let mut command = LaunchCommand {
        binary: None,
        args: vec!["--eval".into(), "process.stdout.write('ENTRY_RAN')".into()],
        working_dir: cwd.clone(),
        env: vec![],
        env_remove: vec![],
    };
    broken.apply(&mut command).unwrap();
    let child = broken.launcher.launch(command).await.unwrap();
    let output = child.wait_with_output().await.unwrap();
    assert!(
        !output.status.success(),
        "broken top-level preload did not fail closed"
    );
    assert!(output.stdout.is_empty(), "entry ran after broken preload");
    launcher.config_files.clear();
    let control = run(&launcher, vec!["--eval".into(), DRIVER.into()], input, &cwd).await;
    assert!(
        control["requests"].as_u64().unwrap() > 0,
        "discovery negative control did not attempt a request"
    );
    println!(
        "DOTENV_PROCESS_AND_BASH_CLEAN; REENTRY_SOURCES=4; SIDE_BROKER_REQUESTS=12; REAL_SECRET_LEAKS=0; GATEWAY_DISCOVERY_REQUESTS=0; CONTROL_REQUESTS={}",
        control["requests"]
    );
}

// Real selected-SDK sessions; no native binding or lifecycle method is
// replaced. A private D-Bus socket rejects authentication, so it observes
// native power-service contact without granting an inhibitor or reaching a
// host bus. Aggregate results only.
#[cfg(target_os = "linux")]
const POWER_DRIVER: &str = r#"
const input=JSON.parse(await new Response(Bun.stdin.stream()).text());
const load=p=>import(input.sdkRoot+'/src/'+p+'.ts');
const {setTransports}=await import(Bun.resolveSync('@oh-my-pi/pi-utils/logger',input.sdkRoot));
setTransports({file:false,console:false});
for(const method of ['log','info','warn','error','debug'])console[method]=()=>{};
const version=(await Bun.file(input.sdkRoot+'/package.json').json()).version;
const {Settings}=await load('config/settings');
const {orderedSettings}=await load('config/all-settings');
const {discoverAuthStorage}=await load('session/auth-broker-config');
const {ModelRegistry}=await load('config/model-registry');
const {createAgentSession}=await load('sdk');
const {SessionManager}=await load('session/session-manager');
// Reads global/profile, project and PI_CONFIG_FILES overlay layers.
const settings=await Settings.loadReadOnly({cwd:input.cwd,agentDir:input.agentDir});
const setting=id=>orderedSettings().find(s=>s.id===id).get(settings);
const effective={sleepPrevention:setting('power.sleepPrevention'),direnv:setting('bash.direnv'),scope:setting('session.worktreeScope')};
const auth=await discoverAuthStorage(input.agentDir);
const registry=new ModelRegistry(auth,input.agentDir+'/models.yml',{settings});
const requests=[];
const server=Bun.serve({hostname:'127.0.0.1',port:0,async fetch(request){
 if(new URL(request.url).pathname!=='/v1/chat/completions')throw Error('unexpected local path');
 requests.push(await request.json());
 const chunks=[{id:'power-fixture',object:'chat.completion.chunk',model:'power-fixture',choices:[{index:0,delta:{role:'assistant',content:'POWER_LIFECYCLE_OK'},finish_reason:null}]},
 {id:'power-fixture',object:'chat.completion.chunk',model:'power-fixture',choices:[{index:0,delta:{},finish_reason:'stop'}]}];
 return new Response(chunks.map(chunk=>'data: '+JSON.stringify(chunk)+'\n\n').join('')+'data: [DONE]\n\n',{headers:{'content-type':'text/event-stream'}});
}});
const nativeFetch=globalThis.fetch;
globalThis.fetch=(url,options)=>{
 const target=url instanceof Request?url.url:String(url);
 if(new URL(target).origin!==server.url.origin)throw Error('unexpected external request');
 return nativeFetch(url,options);
};
registry.registerProvider('power-local',{baseUrl:server.url.href+'v1',api:'openai-completions',apiKey:'power-fixture-only',models:[{
 id:'power-fixture',name:'Power fixture',reasoning:false,input:['text'],cost:{input:0,output:0,cacheRead:0,cacheWrite:0},contextWindow:8192,maxTokens:128
}]},'power-regression');
const model=registry.find('power-local','power-fixture');
if(!model)throw Error('local model missing');
let session;
const replies=[];
try{
 ({session}=await createAgentSession({cwd:input.cwd,agentDir:input.agentDir,settings,authStorage:auth,modelRegistry:registry,model,
  sessionManager:SessionManager.inMemory(input.cwd),toolNames:[],restrictToolNames:true,skills:[],rules:[],contextFiles:[],
  disableExtensionDiscovery:true,enableMCP:false,enableLsp:false,enableIrc:false,skipPythonPreflight:true,cacheWarming:false}));
 for(const prompt of ['power first turn','power second turn']){
  await session.prompt(prompt);
  const reply=session.agent.state.messages.findLast(message=>message.role==='assistant');
  replies.push(reply?.stopReason==='stop'&&reply.content.some(block=>block.type==='text'&&block.text==='POWER_LIFECYCLE_OK'));
 }
}finally{
 await session?.dispose();
 settings.cancelPendingSaves();auth.close();server.stop(true);
}
process.stdout.write(JSON.stringify({version,effective,replies,requests:requests.length,
 historyPreserved:requests.length===2&&requests[1].messages.some(message=>message.role==='assistant'&&JSON.stringify(message.content).includes('POWER_LIFECYCLE_OK')),
 promptsPreserved:requests.length===2&&['power first turn','power second turn'].every((prompt,index)=>requests[index].messages.some(message=>message.role==='user'&&JSON.stringify(message.content).includes(prompt))),
 modelPreserved:requests.every(request=>request.model==='power-fixture'),disposed:session?.isDisposed===true}));
process.exit(0);
"#;

/// Managed launches turn OMP sleep prevention off whatever the global,
/// project, trusted or Gateway layers say; unmanaged controls show that the
/// same real sessions contact the platform power service (#353).
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires NOLI_TEST_OMP_SDK and NOLI_TEST_BUN; run in a mount namespace without host D-Bus sockets"]
async fn managed_sleep_prevention_off_has_real_platform_control() {
    // An SDK that ignored DBUS_*_BUS_ADDRESS must not reach a host daemon:
    // run under an isolated mount namespace, not on a desktop session.
    for path in ["/run/dbus/system_bus_socket", "/var/run/dbus/system_bus_socket"] {
        assert!(!std::path::Path::new(path).exists(), "host system bus must be hidden: {path}");
    }
    // Short socket paths; the worker's HOME is the managed selectors' base.
    let home = tempfile::Builder::new().prefix("noli-power-").tempdir_in("/tmp").unwrap();
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--ignored", "--exact", "gateway::omp_projection::env_tests::managed_sleep_prevention_worker", "--nocapture"])
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("NOLI_TEST_OMP_SDK", std::env::var_os("NOLI_TEST_OMP_SDK").expect("selected SDK"))
        .env("NOLI_TEST_BUN", std::env::var_os("NOLI_TEST_BUN").expect("selected embedded Bun"))
        .kill_on_drop(true);
    let status = tokio::time::timeout(Duration::from_secs(900), command.status()).await.unwrap().unwrap();
    assert!(status.success(), "managed sleep prevention regression failed");
    println!("MANAGED_SLEEP_PREVENTION_OFF_REAL_PLATFORM_CONTROL_OK");
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "internal isolated subprocess; invoke managed_sleep_prevention_off_has_real_platform_control"]
async fn managed_sleep_prevention_worker() {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;

    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let sdk = PathBuf::from(std::env::var_os("NOLI_TEST_OMP_SDK").unwrap());
    let binary = PathBuf::from(std::env::var_os("NOLI_TEST_BUN").unwrap());
    // (label, managed, global power setting, project/trusted/Gateway conflicts)
    for (label, managed, global_power, conflicting) in [
        ("unmanaged-default", false, None, false),
        ("unmanaged-global-system", false, Some("system"), false),
        // Ignoring the global file would make this explicit off contact the bus.
        ("unmanaged-global-off", false, Some("\"off\""), false),
        ("unmanaged-overlays", false, Some("system"), true),
        ("managed-default", true, None, false),
        ("managed-global-system", true, Some("system"), false),
        ("managed-overlays", true, Some("system"), true),
    ] {
        let root = home.join(label);
        let cwd = root.join("project");
        let private = root.join(".omp");
        let agent = private.join("profiles/power-test/agent");
        let bridge = root.join("bridge");
        for directory in [&cwd, &agent, &bridge] {
            std::fs::create_dir_all(directory).unwrap();
        }
        // Unrelated non-default values prove the global and overlay layers
        // still apply around the managed policy.
        let config = match global_power {
            Some(power) => format!("bash:\n  direnv: \"off\"\npower:\n  sleepPrevention: {power}\n"),
            None => "bash:\n  direnv: \"off\"\n".into(),
        };
        std::fs::write(agent.join("config.yml"), &config).unwrap();
        std::fs::write(agent.join("noli-empty.yml"), "{}\n").unwrap();
        let project = cwd.join(".omp/config.yml");
        let overlay = "power:\n  sleepPrevention: idle\nsession:\n  worktreeScope: directory\n";
        let trusted = root.join("trusted.yml");
        let gateway = bridge.join("gateway-overlay.yml");
        if conflicting {
            std::fs::create_dir(project.parent().unwrap()).unwrap();
            std::fs::write(&project, "power:\n  sleepPrevention: system\n").unwrap();
            std::fs::write(&trusted, overlay).unwrap();
            std::fs::write(&gateway, overlay).unwrap();
        }
        let bus = root.join("bus.sock");
        let listener = tokio::net::UnixListener::bind(&bus).unwrap();
        let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
        let observer = tokio::spawn(async move {
            let mut attempts = 0;
            loop {
                // Drain already queued connections before the child-exit barrier.
                let (mut socket, _) = tokio::select! {
                    biased;
                    accepted = listener.accept() => accepted.unwrap(),
                    _ = &mut stopped => break,
                };
                attempts += 1;
                assert!(attempts <= 16, "unbounded native power-service retries");
                let mut greeting = Vec::new();
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !greeting.ends_with(b"\r\n") {
                        assert!(greeting.len() < 1024, "oversized D-Bus auth greeting");
                        greeting.push(socket.read_u8().await.unwrap());
                    }
                    assert!(greeting.starts_with(b"\0AUTH"), "native D-Bus auth was not observed");
                    // A protocol error ends the handshake before any login1 or
                    // ScreenSaver method, so no inhibitor can be requested.
                    socket.write_all(b"ERROR power-regression-rejected\r\n").await.unwrap();
                    socket.shutdown().await.unwrap();
                }).await.expect("native D-Bus auth handshake timed out");
            }
            attempts
        });
        let launcher = ProfileLauncher {
            launcher: Arc::new(LocalLauncher::default()), binary: binary.clone(),
            sdk_root: sdk.clone(), root: private.clone(), profile: "power-test".into(),
            config_files: if conflicting { vec![trusted.clone()] } else { vec![] },
            tool_path: None, sdk: true,
        };
        let bus_address = format!("unix:path={}", bus.display());
        let mut command = LaunchCommand {
            binary: Some(binary.clone()), args: vec!["--eval".into(), POWER_DRIVER.into()],
            working_dir: cwd.clone(), env_remove: vec![],
            env: vec![
                ("HOME".into(), home.to_str().unwrap().into()),
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("BUN_BE_BUN".into(), "1".into()),
                ("OMP_PROFILE".into(), "power-test".into()),
                ("PI_PROFILE".into(), "power-test".into()),
                ("OMP_CONFIG_DIR".into(), format!("{label}/.omp")),
                ("PI_CONFIG_DIR".into(), format!("{label}/.omp")),
                ("OMP_CODING_AGENT_DIR".into(), agent.to_str().unwrap().into()),
                ("PI_CODING_AGENT_DIR".into(), agent.to_str().unwrap().into()),
                ("DBUS_SYSTEM_BUS_ADDRESS".into(), bus_address.clone()),
                ("DBUS_SESSION_BUS_ADDRESS".into(), bus_address),
            ],
        };
        if conflicting {
            let paths = std::env::join_paths([&trusted, &gateway]).unwrap().into_string().unwrap();
            command.env.extend([
                ("NOLI_BRIDGE_DIR".into(), bridge.to_str().unwrap().into()),
                ("OMP_CONFIG_FILES".into(), paths.clone()),
                ("PI_CONFIG_FILES".into(), paths),
            ]);
        }
        if managed {
            launcher.apply(&mut command).unwrap();
        } else {
            command.args.insert(0, "--no-env-file".into());
        }
        let mut process = tokio::process::Command::new(command.binary.unwrap());
        process.args(command.args).current_dir(&command.working_dir).env_clear()
            .envs(command.env).stdin(Stdio::piped()).stdout(Stdio::piped())
            .stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = process.spawn().unwrap();
        child.stdin.take().unwrap().write_all(json!({"sdkRoot":sdk,"agentDir":agent,"cwd":cwd}).to_string().as_bytes()).await.unwrap();
        // Bounded diagnostics; on timeout the child is killed and reaped.
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let mut out = child.stdout.take().unwrap().take(65_537);
        let mut err = child.stderr.take().unwrap().take(65_537);
        let output = tokio::time::timeout(Duration::from_secs(90), async {
            tokio::join!(child.wait(), out.read_to_end(&mut stdout), err.read_to_end(&mut stderr))
        }).await;
        if output.is_err() {
            let _ = child.kill().await;
            child.wait().await.expect("power lifecycle child was not reaped");
        }
        let _ = stop.send(());
        let attempts = observer.await.expect("private power observer failed");
        let (status, out_read, err_read) = output.expect("real power lifecycle timed out");
        out_read.unwrap();
        err_read.unwrap();
        assert!(stdout.len() <= 65_536 && stderr.len() <= 65_536, "power lifecycle output exceeded cap");
        assert!(status.unwrap().success(), "{label}: real SDK power lifecycle failed: {}", String::from_utf8_lossy(&stderr));
        let result: Value = serde_json::from_slice(&stdout).expect("power lifecycle result");
        let expected_power = if managed || global_power == Some("\"off\"") {
            "off"
        } else if conflicting {
            "idle"
        } else {
            global_power.unwrap_or("idle")
        };
        assert_eq!(result["effective"]["sleepPrevention"], expected_power, "{label}");
        assert_eq!(result["effective"]["direnv"], "off", "{label}: global layer lost");
        assert_eq!(result["effective"]["scope"], if conflicting { "directory" } else { "repo" }, "{label}: overlay layer lost");
        assert_eq!(result["replies"], json!([true, true]), "{label}");
        assert_eq!(result["requests"], 2, "{label}");
        for field in ["historyPreserved", "promptsPreserved", "modelPreserved", "disposed"] {
            assert_eq!(result[field], true, "{label}: {field}");
        }
        if expected_power == "off" {
            assert_eq!(attempts, 0, "{label}: an off-policy session contacted a power service");
        } else {
            assert!(attempts > 0, "{label}: the positive control never contacted the private power socket");
        }
        assert_eq!(std::fs::read_to_string(agent.join("config.yml")).unwrap(), config, "{label}");
        if conflicting {
            assert_eq!(std::fs::read_to_string(&project).unwrap(), "power:\n  sleepPrevention: system\n");
            assert_eq!(std::fs::read_to_string(&trusted).unwrap(), overlay);
            assert_eq!(std::fs::read_to_string(&gateway).unwrap(), overlay);
        }
        println!("{label}: sdk={} sleepPrevention={expected_power} power_contacts={attempts}", result["version"]);
    }
}
