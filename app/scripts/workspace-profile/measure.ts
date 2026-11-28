#!/usr/bin/env bun
// Real Unix RPC through the fixture's byte-transparent TCP bridge; only desktop IPC is shimmed.
import { chromium, type Page } from 'playwright';
import { resolve, join, sep, extname, dirname } from 'node:path';
import { existsSync, statSync, lstatSync, readFileSync, mkdirSync, writeFileSync, unlinkSync } from 'node:fs';
import assert from 'node:assert/strict';
interface ProfileLog { at: number; direction: string; message: { type: string; url?: string; items?: { stream: string }[]; request?: { command: { command: string; thread_id?: string; request?: { action: string; offline?: boolean } } } } }
interface ProfileReport { log: ProfileLog[]; counts: Record<string, number>; intervals: { at: number; ms: number }[]; tasks: { at: number; start: number; duration: number }[]; unsupported: string[]; streams: unknown[] }
declare global { interface Window { __workspaceProfile: { disconnect(): void; reset(): number; report(): ProfileReport }; __workspaceStore?: { workspaceGit: unknown; gitError: unknown; repositoryReferenceContext: unknown; open: unknown; openOffline: unknown; openThread(machineId: string, threadId: string): Promise<void> } } }
interface ResourceReply { id: number; machineId: string; threadId: string; action: string; offline: boolean; started: number; completed?: number; deliveredAt?: number; status: 'pending' | 'success' | 'error'; held: boolean; delivered: boolean; errorCode?: string; errorClass?: string; error?: string; bodyLength?: number; fetchedMs?: number }
interface ResourceFixture { a: string; b: string; resource: { link: string; body: string; ordinaryLinks: string[]; inlineLiterals: string[]; peer: { machineId: string; threadId: string } } }
declare global { interface Window { __workspaceResourceReplies: { hold(): void; resume(): void; release(): void; captureDestinations(enabled: boolean): void; destinations(): string[]; report(): ResourceReply[] }; __preferencesSmoke?: { calls: unknown[]; errors: unknown[]; consumer: string } } }

// --native-browser-url --resource-races-only uses the existing native Pool
// browser harness. Its fixture IDs and Markdown link must come from actual RPC
// and SDK history. The guarded IPC script delays real outcomes, not provider data.
async function exerciseResourceRaces(page: Page, fixture: ResourceFixture, out: string) {
 const resource=fixture.resource;
 assert(resource && resource.peer && resource.peer.machineId!=='local');
 assert(resource.ordinaryLinks.length>=2 && resource.inlineLiterals.length>0);
 const controlUrl=arg('resource-control-url',new URL('/__smoke__/forge',page.url()).href);
 const control=async(action:string)=>{const response=await page.request.post(controlUrl,{headers:{Origin:new URL(page.url()).origin},data:{action}});assert(response.ok(),`Real TLS fixture control ${action}: ${response.status()}`);return response.json();};
 const lifecycle=async(action:string)=>{const response=await page.request.post(new URL(`/__smoke__/${action}`,page.url()).href,{headers:{Origin:new URL(page.url()).origin}});assert(response.ok(),`Actual native lifecycle ${action}: ${response.status()}`);return response.json();};
 const reports=()=>page.evaluate(()=>window.__workspaceResourceReplies.report());
 const flushed=()=>page.evaluate(()=>new Promise<void>(resolve=>requestAnimationFrame(()=>requestAnimationFrame(()=>resolve()))));
 const row=(machineId:string,threadId:string)=>page.locator(`[data-thread-key=${JSON.stringify(machineId+'/'+threadId)}] .row-hit`);
 const select=async(machineId:string,threadId:string)=>{await row(machineId,threadId).evaluate(element=>{if(!(element instanceof HTMLElement))throw Error('Mounted sidebar row is not an HTML element');element.click();});await page.locator(`[data-thread-key=${JSON.stringify(machineId+'/'+threadId)}].active`).waitFor();};
 const chip=page.locator(`.md a[href=${JSON.stringify(resource.link)}]`).first();
 const details=page.locator('dialog.resource-details[open]');
 const scenarios:unknown[]=[];const viewport=page.viewportSize();let stopped=false;
 try{
  await row('local',fixture.b).waitFor({timeout:60000});
  if(await page.locator('dialog.omp-setup[open]').isVisible())await page.keyboard.press('Escape');
  await control('restore');await select('local',fixture.b);await chip.waitFor();
  await page.evaluate(()=>window.__workspaceResourceReplies.captureDestinations(true));
  const ordinaryBefore=(await reports()).length;
  for(const href of resource.ordinaryLinks){const link=page.locator(`.md a.forge-link[href=${JSON.stringify(href)}]`).first();await link.waitFor();assert.equal(await link.getAttribute('href'),href);assert.equal(await link.locator('svg').count(),1);await link.click();}
  for(const literal of resource.inlineLiterals){const code=page.locator('.md code').filter({hasText:literal}).first();await code.waitFor();assert.equal(await code.locator('a').count(),0);}
  assert.equal((await reports()).length,ordinaryBefore);
  assert.deepEqual(await page.evaluate(()=>window.__workspaceResourceReplies.destinations()),resource.ordinaryLinks);
  await page.evaluate(()=>window.__workspaceResourceReplies.captureDestinations(false));
  await chip.focus();await page.keyboard.press('Enter');await details.waitFor();
  await details.locator('.body').filter({hasText:resource.body}).waitFor();
  await page.waitForFunction(()=>document.querySelector('dialog.resource-details')?.contains(document.activeElement));
  await page.keyboard.press('Tab');assert(await details.evaluate(element=>element.contains(document.activeElement)));
  const online=await details.innerText();
  assert.equal(await details.locator('details pre').count(),0,'Collapsed details must not mount serialized provider data');
  await details.locator('details summary').click();await details.locator('details pre').waitFor();
  const expanded=JSON.parse(await details.locator('details pre').innerText());assert.equal(expanded.kind,'review');assert.equal(expanded.data.body,resource.body);
  await details.getByRole('button',{name:'Offline',exact:true}).click();
  await details.locator('[role="status"]').filter({hasText:'Stale. Fetched'}).waitFor();
  assert((await details.innerText()).includes('Checked'));
  assert.equal(await details.locator('details pre').count(),0,'A new read resets the raw disclosure to collapsed');
  const offline=await details.innerText();
  const initial=(await reports()).slice(ordinaryBefore);assert.equal(initial.length,2);
  assert.deepEqual(initial.map(record=>record.offline),[false,true]);
  assert(initial.every(record=>record.machineId==='local'&&record.threadId===fixture.b&&record.status==='success'));
  assert.equal(initial[0].fetchedMs,initial[1].fetchedMs);
  await page.screenshot({path:join(out,'native-resource-offline.png'),fullPage:true});
  await page.keyboard.press('Escape');await details.waitFor({state:'detached'});
  assert(await chip.evaluate(element=>element===document.activeElement),'Escape restores focus to the activated chip');
  scenarios.push({scenario:'ordinary-keyboard-online-offline',online,offline,initial});
  for(const outcome of ['success','error'] as const){
   for(const change of ['close','thread','machine','reconnect'] as const){
    await control('restore');await select('local',fixture.b);await chip.waitFor();
    if(outcome==='error')await control('error');
    await page.evaluate(()=>window.__workspaceResourceReplies.hold());const before=(await reports()).length;
    await chip.click();await details.waitFor();
    await page.waitForFunction(count=>window.__workspaceResourceReplies.report().slice(count).some(record=>record.held),before);
    const pending=(await reports()).slice(before);assert.equal(pending.length,1);
    const old=pending[0];assert.equal(old.status,outcome);assert.equal(old.machineId,'local');assert.equal(old.threadId,fixture.b);
    if(outcome==='error'){assert.equal(old.errorCode,'forge_failed');assert.equal(old.errorClass,'transport');}
    await details.locator('[role="status"]').filter({hasText:'Reading forge'}).waitFor();
    if(change==='reconnect'){
     await lifecycle('stop-native');stopped=true;
     await details.locator('[role="alert"]').filter({hasText:'Connect the owning machine'}).waitFor({timeout:60000});
     assert.equal(await details.locator('.body').count(),0);
     await control('restore');await page.evaluate(()=>window.__workspaceResourceReplies.resume());
     await lifecycle('resume-native');stopped=false;
     await details.locator('.body').filter({hasText:resource.body}).waitFor({timeout:60000});
     await page.waitForFunction(({id,threadId})=>window.__workspaceResourceReplies.report().some(record=>record.id>id&&record.threadId===threadId&&record.status==='success'&&record.delivered),{id:old.id,threadId:fixture.b});
     await page.evaluate(()=>window.__workspaceResourceReplies.release());
     await page.waitForFunction(id=>window.__workspaceResourceReplies.report().find(record=>record.id===id)?.delivered,old.id);await flushed();
     await details.locator('.body').filter({hasText:resource.body}).waitFor();assert.equal(await details.locator('[role="alert"]').count(),0);
     assert(!(await details.innerText()).includes('Stale.'));
     await details.getByRole('button',{name:'Close',exact:true}).click();await details.waitFor({state:'detached'});
    }else{
     if(change==='close')await details.getByRole('button',{name:'Close',exact:true}).click();
     else if(change==='thread')await select('local',fixture.a);
     else await select(resource.peer.machineId,resource.peer.threadId);
     await details.waitFor({state:'detached'});await page.evaluate(()=>window.__workspaceResourceReplies.release());
     await page.waitForFunction(id=>window.__workspaceResourceReplies.report().find(record=>record.id===id)?.delivered,old.id);await flushed();
     assert.equal(await page.locator('dialog.resource-details').count(),0);
     if(change==='close')assert(await chip.evaluate(element=>element===document.activeElement),'Close restores focus to the activated chip');
     assert.equal((await reports()).length-before,1,'Selection/disposal cannot retarget the captured handle');
    }
    scenarios.push({scenario:`${outcome}-${change}`,replies:(await reports()).slice(before)});
    await Bun.write(join(out,'native-resource-races.json'),JSON.stringify(scenarios,null,2));
   }
  }
  await control('large');await select('local',fixture.b);await page.setViewportSize({width:320,height:600});
  const started=await page.evaluate(()=>performance.now());const before=(await reports()).length;
  await chip.click();await details.waitFor();await page.waitForFunction(()=>document.querySelector('dialog.resource-details .body')?.textContent?.length===512*1024);await flushed();
  const layout=await details.evaluate(dialog=>{if(!(dialog instanceof HTMLDialogElement))throw Error('Mounted resource details is not a dialog');const body=dialog.querySelector('.body');if(!(body instanceof HTMLElement))throw Error('Mounted provider body missing');const rect=dialog.getBoundingClientRect();return{width:rect.width,left:rect.left,right:rect.right,height:rect.height,viewport:{width:innerWidth,height:innerHeight},body:{length:body.textContent?.length,clientWidth:body.clientWidth,scrollWidth:body.scrollWidth,clientHeight:body.clientHeight,scrollHeight:body.scrollHeight},elapsedMs:performance.now()};});
  assert(layout.left>=0&&layout.right<=layout.viewport.width+1);
  assert(layout.height<=layout.viewport.height*.85+40);
  assert(layout.body.scrollWidth<=layout.body.clientWidth+1);
  assert(layout.body.clientHeight<=layout.viewport.height*.45+2);
  const large=(await reports()).slice(before);assert.equal(large.length,1);assert.equal(large[0].bodyLength,512*1024);
  assert.equal(await details.locator('details pre').count(),0,'Large native body must not also mount collapsed JSON');
  await details.locator('details summary').click();await details.locator('details pre').waitFor();
  const expandedLarge=JSON.parse(await details.locator('details pre').innerText());assert.equal(expandedLarge.kind,'review');assert.equal(expandedLarge.data.body.length,512*1024);assert(expandedLarge.data.body.startsWith(resource.body));
  await details.locator('details summary').click();await details.locator('details pre').waitFor({state:'detached'});
  await page.screenshot({path:join(out,'native-resource-large-narrow.png'),fullPage:true});
  await details.getByRole('button',{name:'Close',exact:true}).click();await details.waitFor({state:'detached'});
  await Bun.write(join(out,'native-resources.json'),JSON.stringify({proof:'MOUNTED_NATIVE_FORGE_RESOURCES_OK',url:page.url(),fixture,scenarios,large,layout:{...layout,elapsedMs:layout.elapsedMs-started},native:await page.evaluate(()=>window.__preferencesSmoke),limits:['links_open destinations captured by explicit fixture control, not packaged navigation','latency includes real Pool/Runtime/provider transport and mounted rendering; it is not a percentile','native SDK main/session qualification is recorded separately']},null,2));
  console.log('MOUNTED_NATIVE_FORGE_RESOURCES_OK actualTypedRead staleOffline realSuccessError ownerMachineCloseReconnect keyboardFocus bounded512KiB narrow320');
 }finally{
  await page.evaluate(()=>{window.__workspaceResourceReplies.release();window.__workspaceResourceReplies.captureDestinations(false);});
  await control('restore');if(stopped)await lifecycle('resume-native');if(viewport)await page.setViewportSize(viewport);
 }
}
async function bootstrapNativeBrowser(page:Page,url:string,capabilityPath:string){
 const target=new URL(url);
 assert(target.protocol==='http:'&&target.hostname==='127.0.0.1'&&target.port&&target.pathname==='/'&&!target.search&&!target.hash&&!target.username&&!target.password,'Use the exact private fixture origin');
 assert(/^\/(private\/)?tmp\/noli-preferences-runtime-[^/]+\/frontend-capability$/.test(capabilityPath),'Use the private fixture capability file');
 const directory=lstatSync(dirname(capabilityPath)),file=lstatSync(capabilityPath);
 assert(directory.isDirectory()&&(directory.mode&0o777)===0o700&&file.isFile()&&(file.mode&0o777)===0o600&&directory.uid===process.getuid!()&&file.uid===directory.uid,'Fixture capability permissions are not private');
 const capability=readFileSync(capabilityPath,'utf8');assert(/^[a-f0-9]{64}$/.test(capability),'Invalid private fixture capability');
 let supplied=false;
 const intercept:Parameters<Page['route']>[1]=async route=>{
  const request=route.request(),headers={...request.headers()};delete headers['x-noli-fixture-bootstrap'];
  if(!supplied&&request.isNavigationRequest()&&request.frame()===page.mainFrame()&&request.url()===target.href&&!request.redirectedFrom()){
   supplied=true;headers['x-noli-fixture-bootstrap']=capability;
   try{const response=await route.fetch({headers,maxRedirects:0});if(response.status()!==200){await route.abort();return;}await route.fulfill({response});}
   catch{await route.abort().catch(()=>{});}
  }else await route.continue({headers});
 };
 await page.route('**/*',intercept);
 try{const response=await page.goto(target.href);assert(supplied&&response?.status()===200,'Private fixture bootstrap failed');}
 finally{await page.unroute('**/*',intercept);}
 assert((await page.context().cookies(target.href)).some(cookie=>cookie.name===`noli_preference_fixture_${target.port}`&&cookie.httpOnly&&cookie.sameSite==='Strict'),'Private fixture did not issue its protected session cookie');
}
const args=process.argv.slice(2);const arg=(name:string,fallback='')=>{const i=args.indexOf('--'+name);return i<0?fallback:args[i+1];};
const nativeBrowserUrl=arg('native-browser-url');
if(nativeBrowserUrl&&!args.includes('--resource-races-only'))throw Error('--native-browser-url requires --resource-races-only; native Pool evidence cannot use the legacy WebSocket profiler');
const build=resolve(arg('build')),fixturePath=resolve(arg('fixture')),out=resolve(arg('out'));
const duration=Number(arg('duration-ms','62000'));if(duration<60000)throw Error('Capture must be >=60 seconds');
const fixture=await Bun.file(fixturePath).json();mkdirSync(out,{recursive:true});
const server=Bun.serve({hostname:'127.0.0.1',port:0,fetch(req){const url=new URL(req.url),path=resolve(build,'.'+decodeURIComponent(url.pathname));if(!path.startsWith(build+sep)&&path!==build)return new Response('Not found',{status:404});const file=existsSync(path)&&!statSync(path).isDirectory()?path:join(build,'index.html');return new Response(Bun.file(file),{headers:{'cache-control':'no-store',...(extname(file)==='.js'?{'content-type':'text/javascript'}:{})}});}});
const browser=await chromium.launch({executablePath:arg('chromium','/usr/bin/chromium'),headless:!args.includes('--headed'),args:['--disable-background-timer-throttling','--disable-renderer-backgrounding','--disable-backgrounding-occluded-windows']});
const context=await browser.newContext({viewport:{width:1440,height:1000}});
if(!nativeBrowserUrl)await context.addInitScript({content:`window.__WORKSPACE_PROFILE_URL__=${JSON.stringify(`ws://127.0.0.1:${fixture.port}/ws`)};\n`+await Bun.file(join(import.meta.dir,'ipc.js')).text()});
const page=await context.newPage();const errors:string[]=[];page.on('pageerror',e=>errors.push(e.stack??e.message));page.on('console',m=>{if(m.type()==='error')errors.push(m.text());});
try{
if(nativeBrowserUrl)await bootstrapNativeBrowser(page,nativeBrowserUrl,arg('native-browser-capability'));
else await page.goto(`http://127.0.0.1:${server.port}`);
if(nativeBrowserUrl){await page.waitForFunction(()=>{if(!('__TAURI_INTERNALS__' in window))return false;const internals=window.__TAURI_INTERNALS__;return internals!==null&&typeof internals==='object'&&'invoke' in internals&&typeof internals.invoke==='function';});await page.addScriptTag({content:await Bun.file(join(import.meta.dir,'ipc.js')).text()});}
if(args.includes('--resource-races-only')){assert(nativeBrowserUrl,'Use the actual native Pool browser harness for resource-races-only');await exerciseResourceRaces(page,fixture,out);assert.equal(errors.length,0);}
else{
await page.locator(`[data-thread-key="local/${fixture.b}"] .row-hit`).waitFor({timeout:60000});
await page.waitForTimeout(2000);
if(await page.locator('dialog.omp-setup[open]').isVisible()) await page.keyboard.press('Escape');
await page.locator(`[data-thread-key="local/${fixture.b}"] .row-hit`).click();
await page.waitForTimeout(2500);
await page.screenshot({path:join(out,'selected-b-before.png'),fullPage:true});
const boot=await page.evaluate(()=>({text:document.body.innerText,report:window.__workspaceProfile.report()}));
await Bun.write(join(out,'bootstrap.json'),JSON.stringify(boot,null,2));
for(const mode of ['idle','background']){
 if(mode==='background')writeFileSync(join(fixture.root,'active'),'active\n');
 const started=await page.evaluate(()=>window.__workspaceProfile.reset());
 await page.waitForTimeout(duration);
 const ended=Date.now();const report=await page.evaluate(()=>window.__workspaceProfile.report());
 const logs=report.log;const workspaceFrames=logs.filter(l=>l.direction==='receive'&&l.message.type==='items'&&l.message.items?.some(i=>i.stream==='workspace')).length;
 const gitRequests=logs.filter(l=>l.direction==='send'&&l.message.type==='request'&&l.message.request?.command.command==='workspace.git').length;
 const shellFrames=logs.filter(l=>l.direction==='receive'&&l.message.type==='items'&&l.message.items?.some(i=>i.stream==='shell')).length;
 const sorted=report.intervals.map(i=>i.ms).sort((a,b)=>a-b);const pct=(p:number)=>sorted[Math.floor((sorted.length-1)*p)]??0;
 const summary={mode,started,ended,windowMs:ended-started,workspaceFrames,gitRequests,shellFrames,markdown:report.counts,frameIntervals:{count:sorted.length,p50:pct(.5),p95:pct(.95),max:sorted.at(-1)??0},longTasks:report.tasks,errors,unsupported:report.unsupported,selected:await page.locator('[data-thread-key].active').getAttribute('data-thread-key')};
 await Bun.write(join(out,mode+'.json'),JSON.stringify({summary,report},null,2));await page.screenshot({path:join(out,mode+'.png'),fullPage:true});console.log(JSON.stringify(summary));
 if(mode==='background')unlinkSync(join(fixture.root,'active'));
}
await Bun.write(join(out,'provenance.json'),JSON.stringify({build,fixture,chromium:browser.version(),duration,command:process.argv,excludes:['native Tauri shell','native OMP package/provider execution','WKWebView/WebView2','forge authentication and external network'],transport:'browser shim -> WebSocket byte proxy -> server Unix socket -> actual Core/runtime/Git -> real production store/UI',errors},null,2));
// --resources requires real server-seeded Markdown in selected B and a fixture
// resource contract { link, body, ordinaryLinks: string[], inlineLiterals: string[] }.
// The link must be the actual forge.resources response, not a fixture-made handle.
if(args.includes('--resources')){
 const resource=fixture.resource;
 assert(resource && typeof resource.link==='string' && typeof resource.body==='string');
 assert(Array.isArray(resource.ordinaryLinks) && resource.ordinaryLinks.length>=2);
 assert(Array.isArray(resource.inlineLiterals) && resource.inlineLiterals.length>0);
 await page.evaluate(()=>window.__workspaceProfile.reset());
 for(const href of resource.ordinaryLinks){
  const link=page.locator(`.md a.forge-link[href=${JSON.stringify(href)}]`).first();
  await link.waitFor();assert.equal(await link.getAttribute('href'),href);
  assert.equal(await link.locator('svg').count(),1);
  await link.click();
 }
 for(const literal of resource.inlineLiterals){
  const code=page.locator('.md code').filter({hasText:literal}).first();
  await code.waitFor();assert.equal(await code.locator('a').count(),0);
 }
 const ordinary=await page.evaluate(()=>window.__workspaceProfile.report());
 assert.equal(ordinary.log.filter(entry=>entry.direction==='send'&&entry.message.request?.command.command==='forge.resources').length,0);
 assert.deepEqual(ordinary.log.filter(entry=>entry.message.type==='links_open').map(entry=>entry.message.url),resource.ordinaryLinks);
 const chip=page.locator('.md a[href^="noli-forge:"]').first();
 assert.equal(await chip.getAttribute('href'),resource.link);
 await chip.click();const details=page.locator('dialog.resource-details[open]');
 await details.waitFor();await details.locator('.body').filter({hasText:resource.body}).waitFor();
 assert(!(await details.innerText()).includes('Stale.'));
 const online=await details.innerText();
 await details.getByRole('button',{name:'Offline',exact:true}).click();
 await details.locator('[role="status"]').filter({hasText:'Stale. Fetched'}).waitFor();
 assert((await details.innerText()).includes('Checked'));
 await details.locator('.body').filter({hasText:resource.body}).waitFor();
 const offline=await details.innerText();
 const reads=await page.evaluate(()=>window.__workspaceProfile.report());
 const calls=reads.log.filter(entry=>entry.direction==='send'&&entry.message.request?.command.command==='forge.resources');
 assert.equal(calls.length,2);
 assert.deepEqual(calls.map(entry=>entry.message.request?.command.request?.offline),[false,true]);
 assert(calls.every(entry=>entry.message.request?.command.thread_id===fixture.b));
 await page.screenshot({path:join(out,'resource-offline.png'),fullPage:true});
 // Change selection through the actual production store, not a copied component.
 await page.evaluate(async threadId=>{const store=window.__workspaceStore;if(!store)throw Error('Isolated production store instrumentation missing');await store.openThread('local',threadId);},fixture.a);
 await details.waitFor({state:'detached'});
 const selected=await page.evaluate(()=>window.__workspaceProfile.report());
 assert.equal(selected.log.filter(entry=>entry.direction==='send'&&entry.message.request?.command.command==='forge.resources').length,2);
 assert.equal(errors.length,0);
 await Bun.write(join(out,'resources.json'),JSON.stringify({proof:'MOUNTED_FORGE_RESOURCES_OK',online,offline,ordinary,reads,selected,errors,
  limits:['desktop links_open is a captured fixture IPC, not packaged navigation','server/native SDK provenance belongs to the separately recorded Runtime campaign']},null,2));
 console.log('MOUNTED_FORGE_RESOURCES_OK ordinaryDestinationOnly explicitTypedReadOffline capturedOwningThread');
}
if(args.includes('--scenarios')){
 writeFileSync(join(fixture.root,'active'),'active\n');const scenarios:unknown[]=[];
 for(const scenario of ['edit','same-numstat','branch','commit','remote','config','tool','failure','recover','git-hide','git-recover','offline','reconnect']){
  const begin=await page.evaluate(()=>window.__workspaceProfile.reset());
  if(scenario==='reconnect'){await page.reload();await page.locator(`[data-thread-key="local/${fixture.b}"] .row-hit`).waitFor();await page.waitForTimeout(2000);if(await page.locator('dialog.omp-setup[open]').isVisible())await page.keyboard.press('Escape');await page.locator(`[data-thread-key="local/${fixture.b}"] .row-hit`).click();}
  else if(scenario==='offline') await page.evaluate(()=>window.__workspaceProfile.disconnect());
  else {const child=Bun.spawn([process.execPath,join(import.meta.dir,'scenario.ts'),fixturePath,scenario],{stdout:'pipe',stderr:'pipe'});const stdout=await new Response(child.stdout).text(),stderr=await new Response(child.stderr).text();if(await child.exited!==0)throw Error(`${scenario}: ${stderr}`);await Bun.write(join(out,scenario+'-command.json'),JSON.stringify({stdout,stderr}));}
  if(scenario==='recover'){await page.locator(`[data-thread-key="local/${fixture.a}"] .row-hit`).click();await page.locator(`[data-thread-key="local/${fixture.b}"] .row-hit`).click();}
  await page.waitForTimeout(scenario==='tool'?2500:12000);
  const snapshot=await page.evaluate(()=>({text:document.body.innerText,report:window.__workspaceProfile.report(),store:(()=>{const value=window.__workspaceStore;return value?{git:value.workspaceGit,error:value.gitError,reference:value.repositoryReferenceContext,open:value.open,offline:value.openOffline}:null;})()}));
  scenarios.push({scenario,begin,end:Date.now(),snapshot});await Bun.write(join(out,'scenarios.json'),JSON.stringify(scenarios,null,2));await page.screenshot({path:join(out,'scenario-'+scenario+'.png'),fullPage:true});
 }
 unlinkSync(join(fixture.root,'active'));
}
if(args.includes('--resource-races'))await exerciseResourceRaces(page,fixture,out);
}
}finally{await browser.close();server.stop();}
