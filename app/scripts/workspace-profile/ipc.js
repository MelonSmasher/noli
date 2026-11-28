(() => {
  // Delay delivery of actual IPC outcomes without changing requests, results or
  // store state. A native browser bridge remains the delegate when present.
  function installResourceReplies(internals) {
    if (window.__workspaceResourceReplies) return;
    const invoke = internals.invoke.bind(internals), records = [], held = new Map(), destinations = [];
    let holding = false, captureDestinations = false, next = 1;
    internals.invoke = (command, args = {}) => {
      if (command === 'links_open' && captureDestinations) { destinations.push(args.url); return Promise.resolve(null); }
      if (command !== 'client_call' || args.call?.command?.command !== 'forge.resources') return invoke(command, args);
      const request = args.call.command;
      const record = { id: next++, machineId: args.machineId, threadId: request.thread_id,
        action: request.request.action, offline: request.request.offline, started: Date.now(), status: 'pending', held: false, delivered: false };
      records.push(record);
      function finish(ok, result) {
        record.completed = Date.now(); record.status = ok ? 'success' : 'error';
        if (!ok) { record.error = result?.message ?? String(result); record.errorCode = result?.code; record.errorClass = result?.class; }
        else { const snapshot = result?.result?.snapshot; record.fetchedMs = snapshot?.fetched_ms; record.bodyLength = snapshot?.resource?.data?.data?.body?.length; }
        const deliver = () => { record.held = false; record.delivered = true; record.deliveredAt = Date.now(); if (!ok) throw result; return result; };
        if (!holding) return deliver();
        record.held = true;
        return new Promise(resolve => held.set(record.id, resolve)).then(deliver);
      }
      return invoke(command, args).then(result => finish(true, result), error => finish(false, error));
    };
    window.__workspaceResourceReplies = {
      hold() { holding = true; },
      resume() { holding = false; },
      release() { holding = false; for (const resolve of held.values()) resolve(); held.clear(); },
      captureDestinations(enabled) { captureDestinations = enabled; },
      destinations() { return [...destinations]; },
      report() { return records.map(record => ({ ...record })); },
    };
  }
  if (window.__TAURI_INTERNALS__) { installResourceReplies(window.__TAURI_INTERNALS__); return; }
  const callbacks=new Map(), listeners=new Map(), pending=new Map(), streams=new Map(); let seq=1, callbackSeq=1;
  const log=[], counts={}; const hit=name=>counts[name]=(counts[name]||0)+1;
  window.__noliBackground={hit};
  const ws=new WebSocket(window.__WORKSPACE_PROFILE_URL__);
  let welcome; const ready=new Promise(resolve=>welcome=resolve);
  const send=message=>{log.push({at:Date.now(),direction:'send',message});ws.send(JSON.stringify(message));};
  function emit(name,payload){for(const [id,handler] of listeners.get(name)||[])callbacks.get(handler)?.({event:name,id,payload});}
  ws.onopen=()=>send({type:'hello',wire_version:1,client:{name:'workspace-profile-renderer',version:'1',device:'isolated'},credential:null,features:[]});
  ws.onmessage=({data})=>{const m=JSON.parse(data);log.push({at:Date.now(),direction:'receive',message:m});
    if(m.type==='welcome')welcome(m);
    if(m.type==='ping')send({type:'pong',nonce:m.nonce});
    if(m.type==='result'){const p=pending.get(m.id);pending.delete(m.id);if(m.outcome.status==='ok')p.resolve(m.outcome.result);else p.reject(m.outcome.error);}
    if(m.type==='items'){const s=streams.get(m.id);if(s){emit('noli://stream',{machine_id:'local',stream_id:m.id,event:{kind:'items',items:m.items}});send({type:'credit',id:m.id,frames:1});}}
    if(m.type==='end')emit('noli://stream',{machine_id:'local',stream_id:m.id,event:{kind:'ended',end:m.end}});
  };
  ws.onclose=()=>{log.push({at:Date.now(),direction:'transport',message:{type:'closed'}});emit('noli://machines',[{machine:{id:'local',label:'Isolated real server',hostname:'profile',transport:{kind:'local'}},state:{state:'reconnecting'}}]);};
  const intervals=[]; let last; function frame(t){if(last)intervals.push({at:Date.now(),ms:t-last});last=t;requestAnimationFrame(frame);}requestAnimationFrame(frame);
  const tasks=[];new PerformanceObserver(list=>tasks.push(...list.getEntries().map(e=>({at:Date.now(),start:e.startTime,duration:e.duration})))).observe({type:'longtask',buffered:true});
  const unsupported=[];
  async function invoke(cmd,args={}){
    if(cmd==='plugin:event|listen'){const id=seq++;if(!listeners.has(args.event))listeners.set(args.event,new Map());listeners.get(args.event).set(id,args.handler);return id;}
    if(cmd==='plugin:event|unlisten'){listeners.get(args.event)?.delete(args.eventId);return null;}
    if(cmd==='plugin:event|emit'||cmd==='plugin:event|emit_to'){emit(args.event,args.payload);return null;}
    if(cmd==='client_machines'){const m=await ready;return [{machine:{id:'local',label:'Isolated real server',hostname:m.server.hostname,transport:{kind:'local'}},state:{state:'connected',server:m.server,session:m.session}}];}
    if(cmd==='client_call' && (args.call.command.command==='session.native' || (args.call.command.command==='omp.control' && ['settings','runtime_paths','content_status','resources','read_resource','sync_status','apply','write_resource','workflow','sync_resolve'].includes(args.call.command.request.action)))){await ready;const id=seq++;return new Promise((resolve,reject)=>{pending.set(id,{resolve,reject});send({type:'request',id,trace_id:null,timeout_ms:null,request:{command_id:null,expected:null,command:args.call.command}});});}
    if(cmd==='client_call'){await ready;const id=seq++;const command=args.call.command;const readonly=new Set(['settings.get','server.info','server.rescan','workspace.git','workspace.refresh_git','workspace.search_files','workspace.context','workspace.diff','threads.history','threads.bindings','threads.binding_history','threads.list_archived','threads.refresh_remote','projects.icon','session.commands','session.models','projects.branches','context.forge','context.forge_search','context.reference_status','forge.resources','commands.status','fs.list_folders','sources.lookup','attachments.read','agents.list','agents.output','terminal.read','omp.update_check','bridge.update_check']);const isReadOnly=readonly.has(command.command)||(command.command==='forge.mutations'&&command.request.op==='list');const command_id=isReadOnly?null:crypto.randomUUID();return new Promise((resolve,reject)=>{pending.set(id,{resolve,reject});send({type:'request',id,trace_id:null,timeout_ms:null,request:{command_id,expected:isReadOnly?null:args.call.expected??null,command}});});
    }
    if(cmd==='client_open'){await ready;const id=seq++;streams.set(id,args.stream);setTimeout(()=>send({type:'open',id,stream:args.stream,credit:256}),0);return id;}
    if(cmd==='client_close'){streams.delete(args.streamId);send({type:'cancel',id:args.streamId});return null;}
    if(cmd==='editors_list')return [];
    if(cmd==='dictation_status')return {enabled:false,state:'disabled',models:[],download:null};
    if(cmd==='mesh_status')return {controllers:[],enabled:false,instance_id:'isolated-profile',name:'Profile',pairings:[],peers:[],servers:[],state:'disabled'};
    if(cmd==='drafts_shutdown_ready'||cmd==='drafts_shutdown_complete')return null;
    if(cmd==='links_open'){log.push({at:Date.now(),direction:'desktop-fixture',message:{type:'links_open',url:args.url}});return null;}
    unsupported.push(cmd);throw new Error('Unsupported desktop IPC: '+cmd);
  }
  window.__TAURI_INTERNALS__={metadata:{currentWindow:{label:'main'},currentWebview:{windowLabel:'main',label:'main'}},plugins:{path:{sep:'/',delimiter:':'}},convertFileSrc:path=>path,transformCallback(callback,once=false){const id=callbackSeq++;callbacks.set(id,data=>{if(once)callbacks.delete(id);callback?.(data);});return id;},unregisterCallback:id=>callbacks.delete(id),runCallback:(id,data)=>callbacks.get(id)?.(data),callbacks,invoke};
  window.__TAURI_EVENT_PLUGIN_INTERNALS__={unregisterListener:(event,id)=>listeners.get(event)?.delete(id)};
  installResourceReplies(window.__TAURI_INTERNALS__);
  window.__workspaceProfile={log,counts,intervals,tasks,unsupported,streams,disconnect(){ws.close();},reset(){for(const key of Object.keys(counts))delete counts[key];log.length=0;intervals.length=0;tasks.length=0;return Date.now();},report(){return {log,counts,intervals,tasks,unsupported,streams:[...streams]};}};
})();
