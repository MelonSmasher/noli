import assert from "node:assert/strict";

export default async function () {
  const root = process.env.NOLI_OMP_SDK_ROOT!;
  // Bind imports to the runtime-selected official SDK, not the test runner.
  const load = (path: string) => import(root + "/src/" + path + ".ts");
  const keys: string[] = JSON.parse(process.env.NOLI_OMP_STRIPPED_ENV!);
  assert(keys.every(key => process.env[key] === undefined), "main model process retained provider credentials");
  const { setTransports } = await import(Bun.resolveSync("@oh-my-pi/pi-utils/logger", root));
  setTransports({ file: false, console: false });
  const { getEnvApiKey } = await import(Bun.resolveSync("@oh-my-pi/pi-ai/env-api-key", root));
  assert.equal(getEnvApiKey("openai"), undefined);
  const { resolveAuthBrokerConfig } = await load("session/auth-broker-config");
  assert.equal(await resolveAuthBrokerConfig(), null);
  const { executeBash, releaseShellSessions } = await load("exec/bash-executor");
  const bash = await executeBash('test -z "${GITLAB_TOKEN+x}${HF_TOKEN+x}${AWS_ACCESS_KEY_ID+x}${AWS_SECRET_ACCESS_KEY+x}${OPENAI_API_KEY+x}${CUSTOM_MODEL_KEY+x}${CUSTOM_HEADER_KEY+x}${PRIVATE_COLLISION_KEY+x}${PRIVATE_COLLISION_HEADER+x}"', { cwd: process.cwd(), sessionKey: "tool-env", timeout: 10000 });
  releaseShellSessions("tool-env");
  assert.equal(bash.exitCode, 0, "native bash inherited credential pins");

  // This is the real evaluator protocol, not a subprocess standing in for it.
  const { createWorkerSubprocess, resolveWorkerSpawnCmd, workerEnvFromParent } = await load("subprocess/worker-client");
  const { workerHostEntry } = await import(Bun.resolveSync("@oh-my-pi/pi-utils/worker-host", root));
  assert(workerHostEntry()?.endsWith("noli-managed-cli.mjs"));
  const code = `
    const keys=JSON.parse(process.env.NOLI_OMP_STRIPPED_ENV);
    const child=Bun.spawn(['/usr/bin/env'],{stdout:'pipe',stderr:'pipe'});
    const text=await new Response(child.stdout).text();
    const childNoPins=!text.includes('=noli-gateway-managed');
    const childAbsent=keys.every(key=>!text.split('\\n').some(line=>line.startsWith(key+'=')));
    const childPrivateAbsent=!/dotenv-model-canary-(home|config|agent)/.test(text);
    const {completeSimple}=await import(Bun.resolveSync('@oh-my-pi/pi-ai',process.env.NOLI_OMP_SDK_ROOT));
    const model={id:'probe',name:'Probe',api:'openai-completions',provider:'openai',baseUrl:'http://127.0.0.1:9/v1',reasoning:false,input:['text'],cost:{input:0,output:0,cacheRead:0,cacheWrite:0},contextWindow:8192,maxTokens:32};
    let providerBlocked=false;
    try{await completeSimple(model,{messages:[{role:'user',content:'probe',timestamp:0}]},{maxTokens:8});}catch(error){providerBlocked=/No API key for provider/.test(String(error));}
    let nestedDaemonClean=true;
    if(!Bun.isMainThread){
      const {createDaemonBrokerClient}=await import(process.env.NOLI_OMP_SDK_ROOT+'/src/launch/client.ts');
      const client=await createDaemonBrokerClient(process.cwd(),{runtimeDir:process.cwd()+'/nested-daemon',idleGraceMs:100});
      try{
        await client.request({op:'start',spec:{name:'nested',application:'/usr/bin/env',args:[],env:{},cwd:process.cwd(),pty:false,restart:'no',persist:false}});
        const exit=await client.request({op:'wait',name:'nested',for:'exit',timeoutMs:10000});
        const logs=await client.request({op:'logs',name:'nested',lines:1000,head:false,follow:false,timeoutMs:1000});
        nestedDaemonClean=!exit.timedOut&&keys.every(key=>!logs.text.split('\\n').some(line=>line.startsWith(key+'=')));
      }finally{await client.request({op:'shutdown'});client.close();}
    }
    console.log(JSON.stringify({clean:keys.every(key=>process.env[key]===undefined),childNoPins,childAbsent,childPrivateAbsent,providerBlocked,nestedDaemonClean,exit:await child.exited}));
  `;
  const snapshot = { cwd: process.cwd(), sessionId: "tool-env" };
  for (const threaded of [false, true]) {
    const texts: string[] = [];
    const done = Promise.withResolvers<void>();
    const spawned = threaded ? undefined : createWorkerSubprocess({ spawnCommand: resolveWorkerSpawnCmd("__omp_worker_js_eval_process"), env: workerEnvFromParent(), exitLabel: "tool-env", reportCleanExit: true, unref: false });
    const thread = threaded ? new Worker(workerHostEntry()!, { type: "module", argv: ["__omp_worker_js_eval"] }) : undefined;
    const send = (message: unknown) => thread ? thread.postMessage(message) : spawned!.proc.send(message);
    const receive = (message: unknown) => {
      if (!message || typeof message !== "object" || !("type" in message)) return;
      if (message.type === "ready") send({ type: "run", runId: "r", filename: "probe.ts", snapshot, code });
      if (message.type === "text" && "chunk" in message && typeof message.chunk === "string") texts.push(message.chunk);
      if (message.type === "result" && "ok" in message) message.ok ? done.resolve() : done.reject(Error("native evaluator failed"));
    };
    if (thread) {
      thread.onmessage = event => receive(event.data);
      thread.onerror = () => done.reject(Error("native Worker failed"));
    } else {
      spawned!.inbound.add(receive);
      spawned!.errors.add(() => done.reject(Error("native subprocess failed")));
    }
    const deadline = Promise.withResolvers<void>();
    const timer = setTimeout(() => deadline.reject(Error("native evaluator timeout")), 30000);
    try {
      send({ type: "init", snapshot });
      await Promise.race([done.promise, deadline.promise]);
      const result = JSON.parse(texts.join(""));
      // Preserve Bun's ordinary project dotenv behavior only in a raw child
      // of a subprocess worker; it must never refill OMP's own model API.
      assert(result.clean && result.childNoPins && result.childPrivateAbsent && result.providerBlocked && result.nestedDaemonClean && result.exit === 0
        && ((!threaded && process.env.NOLI_TEST_ENV_SOURCE === "project") || result.childAbsent), JSON.stringify({ threaded, ...result }));
    } finally {
      clearTimeout(timer);
      if (thread) await thread.terminate();
      else { spawned!.intentionalExit.value = true; spawned!.proc.kill(); await spawned!.proc.exited; }
    }
  }

  const { createDaemonBrokerClient } = await load("launch/client");
  const client = await createDaemonBrokerClient(process.cwd(), { runtimeDir: process.cwd() + "/daemon", idleGraceMs: 100 });
  try {
    await client.request({ op: "start", spec: { name: "probe", application: "/usr/bin/env", args: [], env: {}, cwd: process.cwd(), pty: false, restart: "no", persist: false } });
    const exit = await client.request({ op: "wait", name: "probe", for: "exit", timeoutMs: 10000 });
    assert.equal(exit.timedOut, false);
    const logs = await client.request({ op: "logs", name: "probe", lines: 1000, head: false, follow: false, timeoutMs: 1000 });
    assert(keys.every(key => !logs.text.split("\n").some((line: string) => line.startsWith(key + "="))), "daemon retained provider credentials");
  } finally { await client.request({ op: "shutdown" }); client.close(); }

  // No env key may authenticate a direct model call. A Gateway capability still can.
  const { completeSimple } = await import(Bun.resolveSync("@oh-my-pi/pi-ai", root));
  let requests = 0;
  const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => {
    requests++;
    return new Response('data: {"id":"probe","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"gateway-ok"},"finish_reason":null}]}\n\ndata: {"id":"probe","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n', { headers: { "content-type": "text/event-stream" } });
  } });
  const model = { id: "probe", name: "Probe", api: "openai-completions", provider: "openai", baseUrl: server.url.href + "v1", reasoning: false, input: ["text"], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 8192, maxTokens: 128 };
  const context = { messages: [{ role: "user", content: "probe", timestamp: 0 }] };
  try {
    await assert.rejects(completeSimple(model, context, { maxTokens: 32 }), /No API key for provider/);
    assert.equal(requests, 0, "direct model authenticated from an ambient key");
    const gateway = await completeSimple({ ...model, provider: "noli-openai-chat" }, context, { apiKey: "fixture-gateway-capability", maxTokens: 32 });
    assert.equal(gateway.stopReason, "stop");
    assert(gateway.content.some((block: unknown) => block !== null && typeof block === "object" && "type" in block && block.type === "text" && "text" in block && block.text === "gateway-ok"));
    assert.equal(requests, 1);
  } finally { server.stop(true); }
  assert(keys.every(key => process.env[key] === undefined), "worker activity changed the main model environment");
  await Bun.write(Bun.stdout, "NATIVE_TOOL_ENV_OK\n");
  // Let OMP restore its extension-load process.exit guard before shutdown.
  setTimeout(() => process.exit(0), 0);
}
