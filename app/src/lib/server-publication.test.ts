import { expect, test } from "bun:test";

// Other store suites install process-wide module mocks. A fresh process keeps the
// real API, StreamRouter, rune-backed store and global toast sink in this suite.
// Only desktop IPC, component props/lifetime and the focus target are seams.
const source = String.raw`
  import assert from "node:assert/strict";
  import { readFile } from "node:fs/promises";
  import { compileModule } from "svelte/compiler";
  import { mockIPC } from "@tauri-apps/api/mocks";
  const stage = name => console.log("PUBLICATION_STAGE " + name);
  stage("child-entry:static-dependencies-ready");

  const timers = new Map();
  let nextTimer = 0, nextStream = 1;
  globalThis.window = {
    crypto: globalThis.crypto,
    setTimeout(callback) { const id = ++nextTimer; timers.set(id, callback); return id; },
    clearTimeout(id) { timers.delete(id); },
  };
  const opens = [], closes = [], calls = [];
  mockIPC(async (command, args) => {
    if (command === "client_open") {
      const reply = Promise.withResolvers();
      const open = { id: nextStream++, machine: args.machineId, request: args.stream, reply };
      opens.push(open);
      // Hold server registration; unrelated streams have no content in this fixture.
      if (open.request.stream !== "server") reply.resolve(open.id);
      return reply.promise;
    }
    if (command === "client_close") { closes.push(args.streamId); return null; }
    if (command === "client_call") {
      const reply = Promise.withResolvers();
      calls.push({ machine: args.machineId, command: args.call.command, reply });
      return reply.promise;
    }
    throw new Error("Unexpected desktop IPC: " + command);
  });

  // These imports must follow IPC installation. Static imports would initialize
  // the singleton/API loading boundary before the shell seam exists.
  stage("store-import:start");
  const { store } = await import("./src/lib/store.svelte.ts");
  stage("store-import:done");
  stage("router-api-helper-imports:start");
  const { streamRouter } = await import("./src/lib/stream-router.ts");
  const { toasts } = await import("./src/lib/toasts.svelte.ts");
  const { clientCall } = await import("./src/lib/api.ts");
  const approvalHelpers = await import("@melonsmasher/noli-presentation/forge");
  const ciHelpers = await import("./src/lib/forge-ci.ts");
  const ciActions = await import("./src/lib/forge-ci-actions.ts");
  const internal = new URL("./node_modules/svelte/src/internal/client/index.js", "file://" + process.cwd() + "/").href;
  const { flush, tick } = await import(internal);
  const clientRuntime = new URL("./node_modules/svelte/src/index-client.js", "file://" + process.cwd() + "/").href;
  stage("router-api-helper-imports:done");

  const machineId = "local", serverId = "publication-server";
  const origin = "https://forge.example.test";
  const accountId = "019a12a0-0000-7000-8000-000000000001";
  const repository = { origin, id: { provider: "gitlab", project_id: "172" } };
  const subject = { kind: "repository_human", repository };
  const partition = { repository, account: accountId, authorization_generation: 1, binding_generation: 1, origin_revision: 1, ca_policy: null };
  const action = { action: "trigger_pipeline", git_ref: "main", sha: "a".repeat(40), variables: {} };
  const target = { origin, account: accountId, repository: repository.id, kind: "repository", resource: { type: "gitlab", id: "172", number: null }, web_url: origin + "/group/project" };
  const principal = { kind: "rpc", session_id: "preparing-session" };
  const owner = { server_id: serverId, machine_id: machineId, subject, controller: null, principal };
  const actor = { origin, account: accountId, user_id: "19", login: "actor", authorization_generation: 1, binding_generation: 1 };

  function approval(operationId = "local-operation", created = 2) {
    const now = Date.now();
    return {
      subject, created_ms: created,
      body: { kind: "input", request_id: "request-" + operationId, title: "CI approval", state: "live", answer: null, prompt: { kind: "forge_approval", approval: {
        grant_class: null,
        operation: { identity: { operation_id: operationId, command_id: "command-" + operationId, subject, owner: principal, actor, context: partition, target, payload: { kind: "ci", action }, payload_digest: "payload-" + operationId, precondition: { kind: "ci" } }, state: "prepared", revision: 1, created_ms: now, updated_ms: now, evidence: null, detail: null },
        approval: { binding: { operation_id: operationId, digest: "digest-" + operationId, owner, prepared_revision: 1, tier: "operation", created_ms: now, expires_ms: now + 600000 }, state: "pending", receipt: null, consumed_ms: null, authorization: null },
      } } },
    };
  }
  let nextApprovalHead = 1;
  function info(overrides = {}) {
    const value = {
      server_id: serverId, source_revision: "opaque-source", publication: "full",
      forge_approval_inputs: [], forge_approval_revision: nextApprovalHead++,
      forges: [{
        origin: { id: origin, provider: "gitlab", rest_base: origin + "/api/v4", web_base: origin, revision: 1, ca_policy: null },
        accounts: [{ id: accountId, origin, user_id: "19", login: "actor", authorization_generation: 1, state: "ready", method: "token", scope: "this_machine", scopes: [], installations: [], verified_ms: 1 }],
      }],
      model_catalogs: {}, omp_setup: { state: "ready" },
      checked_ms: 1, started_ms: 1, home: "/isolated", hostname: "first-host",
      os: "linux", arch: "x86_64", server_version: "fixture", wire_version: 1,
      ui_api_version: 1, agent_protocol_version: 1, agents: [],
      database: { head: 1, schema_version: 1 }, terminal_editors: [],
      ...overrides,
    };
    if (typeof value.forge_approval_revision === "number") nextApprovalHead = Math.max(nextApprovalHead, value.forge_approval_revision + 1);
    return value;
  }
  function serverState() {
    return { projects: {}, threads: {}, info: null, synced: false, infoReady: false, settingsReady: false, loadingError: null, generation: 0 };
  }
  function machine(connected = true) {
    return { machine: { id: machineId, label: "Fixture", transport: { kind: "local" } }, state: connected ? { state: "connected" } : { state: "reconnecting", reason: "held disconnect" } };
  }
  const server = () => store.servers[machineId];
  const currentInfo = () => server().info;
  const currentOpen = () => opens.filter(open => open.request.stream === "server").at(-1);
  const latestCall = (command, op) => {
    const held = calls.findLast(call => call.command.command === command && (op === undefined || call.command.request?.op === op));
    assert.ok(held, "Expected actual native request " + command + "/" + op);
    return held;
  };
  async function settle() {
    // Drain the fixed API/router/store await chain and client rune effects, no timers.
    for (let index = 0; index < 12; index++) { await Promise.resolve(); flush(); }
    await tick(); flush();
  }
  const event = (id, value) => streamRouter.route({ machine_id: machineId, stream_id: id, event: value });
  const publish = (value, id = currentOpen().id) => event(id, { kind: "items", items: [{ stream: "server", item: value }] });
  const interrupt = () => event(currentOpen().id, { kind: "interrupted", reason: "reconnect" });
  async function acquire(value = info()) {
    stage("acquisition:retry-startup");
    await store.retryStartup();
    stage("acquisition:open-reply-release");
    const open = currentOpen();
    open.reply.resolve(open.id);
    stage("acquisition:registration-and-rune-flush");
    await settle();
    stage("acquisition:publish-and-rune-flush");
    await publish(value, open.id); await settle();
    assert.equal(server().infoReady, true);
    stage("acquisition:ready");
    return open;
  }

  // Install a ready app's initial registry. retryStartup is the production public
  // acquisition route; no private method or publication reducer is reconstructed.
  store.booted = true;
  store.machines = [machine()];
  store.servers[machineId] = serverState();

  async function compileConsumer(file, startMarker, setup, expose) {
    stage(file + ":read-start");
    const text = await readFile("./src/lib/components/" + file, "utf8");
    stage(file + ":read-done");
    const start = text.indexOf(startMarker), end = text.indexOf("</script>", start);
    assert.ok(start >= 0 && end > start, "Actual consumer script boundary: " + file);
    const script = text.slice(start, end).replace(/^  export function /gm, "  function ");
    const code = 'import { tick as svelteTick, untrack } from "svelte"; export function mount(deps) { let api; const dispose = $effect.root(() => { const { store, clientCall, helpers, ciHelpers, ciActions, props, dock, destroy } = deps; const tick = deps.tick ?? svelteTick; '
      + setup + '\n' + script + '\n api = ' + expose + '; }); return { api, dispose }; }';
    stage(file + ":transpile-start");
    const js = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
    stage(file + ":compile-start");
    const compiled = compileModule(js, { filename: file + ".publication.svelte.js", generate: "client", dev: false }).js.code;
    stage(file + ":compile-done");
    const resolved = compiled.replace(/['"]svelte\/internal\/client['"]/g, JSON.stringify(internal)).replace(/['"]svelte['"]/g, JSON.stringify(clientRuntime));
    // Runtime compilation produces this data URL; a static import cannot name it.
    stage(file + ":module-import-start");
    const module = await import("data:text/javascript;base64," + Buffer.from(resolved).toString("base64"));
    stage(file + ":module-import-done");
    return module;
  }
  const queueModule = await compileConsumer("ForgeApprovalQueue.svelte", "  const scopeKey =",
    'const machineId = props.machineId, subject = props.subject, available = true; let actingAccount = $state(props.account); const { approvalSubjectKey, approvalUnavailable, oldestLiveInput } = helpers;',
    '{ reveal, answer, state: () => ({ available: context.available, oldest: oldest?.request_id ?? null, pending: pending.length, error }), attach() { dockElement = dock; }, account(value) { actingAccount = value; } }');
  const controlsModule = await compileConsumer("ForgeCiControls.svelte", "  let open =",
    'const { context, partition, freshness, onprepared } = props; const run = undefined, job = undefined, onchanged = undefined; const onDestroy = callback => destroy.push(callback); const { ciIdentity, ciSelection } = ciHelpers; const { ciApprovalSubject, ciControls } = ciActions; const { approvalSubjectKey } = helpers;',
    '{ inspect, propose, state: () => ({ busy, error, operation }) }');

  function mountQueue(holdFocus = false) {
    const focus = [], scroll = [];
    const focusGate = holdFocus ? Promise.withResolvers() : null;
    let mounted;
    const dock = {
      isConnected: true,
      querySelector() { const request = mounted.api.state().oldest; return request ? { focus(options) { focus.push({ request, options }); } } : null; },
      scrollIntoView(options) { scroll.push(options); },
    };
    mounted = queueModule.mount({ store, clientCall, helpers: approvalHelpers, props: { machineId, subject, account: accountId }, dock,
      async tick() { await tick(); if (focusGate) await focusGate.promise; },
    });
    mounted.api.attach();
    return { ...mounted, focus, scroll, dock,
      releaseFocus() { focusGate?.resolve(); },
    };
  }
  function mountControls(queue) {
    const destroy = [], revealed = [];
    const mounted = controlsModule.mount({ store, clientCall, helpers: approvalHelpers, ciHelpers, ciActions, destroy,
      props: { context: { machineId, owner: { type: "repository", repository, account: accountId }, selection: { git_ref: "main", sha: action.sha } }, partition, freshness: { state: "fresh" }, onprepared(id) { revealed.push(queue.api.reveal(id)); } },
    });
    return { ...mounted, revealed, dispose() { for (const callback of destroy) callback(); mounted.dispose(); } };
  }
  async function inspect(controls) {
    const waiting = controls.api.inspect();
    const held = latestCall("forge.ci_actions", "inspect");
    held.reply.resolve({ command: "forge.ci_actions", result: { target, policy: { pipeline_variables: {} }, workflow: null } });
    await waiting; await settle();
    assert.equal(controls.api.state().error, "");
  }
  async function scenario(name, run) {
    stage("scenario-start:" + name);
    // Fresh fixture owners isolate cases. All adoption, acquisition and answer
    // behavior below still runs through the unchanged production singleton.
    store.servers[machineId] = serverState(); store.machines = [machine()];
    nextApprovalHead = 1;
    try { await run(); console.log("PUBLICATION_CASE_PASS " + name); }
    catch (cause) { throw new Error(name, { cause }); }
  }

  await scenario("initial approval-only frame adopts full source", async () => {
    const value = info({ publication: "forge_approvals", hostname: "initial-approval-host", forge_approval_inputs: [approval("initial")] });
    await acquire(value);
    assert.equal(currentInfo().hostname, value.hostname);
    assert.equal(store.forgeApprovalInputs(machineId, subject)[0].body.request_id, "request-initial");
  });

  await scenario("current same-source approval publication changes exactly canonical fields", async () => {
    await acquire(info());
    const before = currentInfo(), forges = before.forges, forge = forges[0], account = forge.accounts[0];
    const unchanged = Object.fromEntries(Object.keys(before).filter(key => !["forge_approval_inputs", "forge_approval_revision"].includes(key)).map(key => [key, before[key]]));
    const incoming = info({ publication: "forge_approvals", forge_approval_revision: 2, forge_approval_inputs: [approval("remote")], hostname: "must-not-copy", checked_ms: 999, model_catalogs: { changed: {} }, omp_setup: { state: "changed" } });
    incoming.forges[0].accounts[0].login = "must-not-copy";
    await publish(incoming); await settle();
    assert.equal(currentInfo(), before);
    assert.equal(currentInfo().forges, forges); assert.equal(currentInfo().forges[0], forge); assert.equal(forge.accounts[0], account);
    for (const [key, value] of Object.entries(unchanged)) assert.equal(before[key], value, "Approval-only changed metadata: " + key);
    assert.equal(before.forge_approval_revision, 2);
    assert.equal(store.forgeApprovalInputs(machineId, subject)[0].body.request_id, "request-remote");
  });

  await scenario("Full and noncontinuous frames revoke raw source even with equal values", async () => {
    for (const change of ["full", "default", "empty", "missing", "different-source", "different-server", "missed-full"]) {
      await acquire(info());
      const before = currentInfo(), forges = before.forges, account = forges[0].accounts[0];
      const next = JSON.parse(JSON.stringify(before)); next.publication = "forge_approvals";
      if (change === "full") next.publication = "full";
      if (change === "default") delete next.publication;
      if (change === "empty") next.source_revision = "";
      if (change === "missing") delete next.source_revision;
      if (change === "different-source" || change === "missed-full") next.source_revision = "new-opaque-source";
      if (change === "different-server") next.server_id = "replacement-server";
      if (change === "missed-full") { next.hostname = "coalesced-host"; next.forges[0].accounts[0].login = "coalesced-account"; }
      await publish(next); await settle();
      assert.notEqual(currentInfo(), before, change);
      assert.notEqual(currentInfo().forges, forges, change);
      assert.notEqual(currentInfo().forges[0].accounts[0], account, change);
      assert.equal(currentInfo().hostname, next.hostname, change);
      assert.equal(currentInfo().forges[0].accounts[0].login, next.forges[0].accounts[0].login, change);
    }
    await acquire(info({ source_revision: "" }));
    const unstamped = currentInfo();
    await publish(info({ source_revision: "", publication: "forge_approvals" })); await settle();
    assert.notEqual(currentInfo(), unstamped, "Two empty tokens are not continuity");
  });

  await scenario("interruption reconnect and accepted-info mismatch fully adopt", async () => {
    await acquire(info());
    const before = currentInfo(), generation = server().generation;
    await interrupt(); await settle();
    assert.equal(server().infoReady, false); assert.ok(server().generation > generation);
    await publish(info({ publication: "forge_approvals", hostname: "reconnected" })); await settle();
    assert.notEqual(currentInfo(), before); assert.notEqual(currentInfo().forges, before.forges);
    assert.equal(currentInfo().hostname, "reconnected");
    const afterReconnect = currentInfo();
    await publish(info({ publication: "forge_approvals", forge_approval_revision: 2 })); await settle();
    assert.equal(currentInfo(), afterReconnect, "Continuity resumes only after first reconnect adoption");
    server().info = info();
    const externallyReplaced = currentInfo();
    await publish(info({ publication: "forge_approvals", hostname: "acquisition-mismatch" })); await settle();
    assert.notEqual(currentInfo(), externallyReplaced);
    assert.equal(currentInfo().hostname, "acquisition-mismatch");
    const previous = currentInfo();
    await acquire(info({ publication: "forge_approvals", hostname: "new-stream" }));
    assert.notEqual(currentInfo(), previous);
    assert.equal(currentInfo().hostname, "new-stream");
  });

  await scenario("raw ServerState replacement and disconnected frames cannot adopt", async () => {
    await acquire(info());
    const replacement = serverState(); replacement.info = info({ hostname: "replacement-owner" });
    store.servers[machineId] = replacement;
    const raw = currentInfo();
    await publish(info({ hostname: "obsolete-owner", forge_approval_revision: 999 })); await settle();
    assert.equal(currentInfo(), raw); assert.equal(currentInfo().hostname, "replacement-owner");
    await acquire(info());
    store.machines = [machine(false)];
    const offline = currentInfo();
    await publish(info({ hostname: "offline-frame", forge_approval_revision: 999 })); await settle();
    assert.equal(currentInfo(), offline);
    await event(currentOpen().id, { kind: "ended", end: { reason: "failed", error: { message: "obsolete-private-terminal", class: "internal", code: "fixture" } } }); await settle();
    assert.equal(toasts.items.some(item => item.message.includes("obsolete-private-terminal")), false);
    store.machines = [machine()];
    await acquire(info({ publication: "forge_approvals", hostname: "after-offline" }));
    assert.notEqual(currentInfo(), offline); assert.equal(currentInfo().hostname, "after-offline");
  });

  await scenario("held stream registration applies early frame only after router acquisition", async () => {
    await store.retryStartup();
    const open = currentOpen(), before = currentInfo();
    const routed = publish(info({ hostname: "early-frame" }), open.id);
    assert.ok(routed instanceof Promise);
    assert.equal(currentInfo(), before);
    open.reply.resolve(open.id);
    await routed; await settle();
    assert.equal(currentInfo().hostname, "early-frame");
  });

  await scenario("obsolete held open closes and cannot publish over current acquisition", async () => {
    await store.retryStartup();
    const old = currentOpen();
    const routed = publish(info({ hostname: "obsolete-held-frame", forge_approval_revision: 999 }), old.id);
    await acquire(info({ hostname: "current-acquisition" }));
    const current = currentInfo();
    old.reply.resolve(old.id);
    await routed; await settle();
    assert.ok(closes.includes(old.id));
    assert.equal(currentInfo(), current); assert.equal(currentInfo().hostname, "current-acquisition");
    await publish(info({ hostname: "closed-stream-frame" }), old.id); await settle();
    assert.equal(currentInfo(), current);
    const ended = currentOpen();
    await event(ended.id, { kind: "ended", end: { reason: "completed" } }); await settle();
    await publish(info({ hostname: "ended-stream-frame" }), ended.id); await settle();
    assert.equal(currentInfo(), current); assert.equal(server().infoReady, false);
  });

  await scenario("lower and missing canonical heads reject while equal-head expiry propagates", async () => {
    await acquire(info({ forge_approval_revision: 40, forge_approval_inputs: [approval("newer-head")] }));
    const inputs = currentInfo().forge_approval_inputs;
    for (const head of [39, undefined]) {
      const before = currentInfo();
      await publish(info({ publication: "forge_approvals", forge_approval_revision: head, forge_approval_inputs: [approval("obsolete-head")] })); await settle();
      assert.equal(currentInfo(), before); assert.equal(currentInfo().forge_approval_inputs, inputs); assert.equal(currentInfo().forge_approval_revision, 40);
      const authority = currentInfo();
      await publish(info({ publication: "full", hostname: "fresh-metadata", forge_approval_revision: head, forge_approval_inputs: [approval("obsolete-full-head")] })); await settle();
      assert.notEqual(currentInfo(), authority); assert.equal(currentInfo().hostname, "fresh-metadata");
      assert.equal(currentInfo().forge_approval_inputs, inputs); assert.equal(currentInfo().forge_approval_revision, 40);
    }
    const authority = currentInfo();
    await publish(info({ publication: "forge_approvals", forge_approval_revision: 40, forge_approval_inputs: [] })); await settle();
    assert.equal(currentInfo(), authority); assert.equal(currentInfo().forge_approval_revision, 40);
    assert.deepEqual(store.forgeApprovalInputs(machineId, subject), []);
    await publish(info({ server_id: "different-head-owner", forge_approval_revision: 1, forge_approval_inputs: [] })); await settle();
    assert.equal(currentInfo().forge_approval_revision, 1, "Different server cannot inherit previous canonical head");
  });

  await scenario("delayed rescan reply cannot overwrite newer watch metadata or journal", async () => {
    await acquire(info());
    const pending = store.rescan(machineId), held = latestCall("server.rescan");
    await publish(info({ source_revision: "after-rescan", hostname: "new-watch", forge_approval_revision: 50 })); await settle();
    await publish(info({ source_revision: "after-rescan", publication: "forge_approvals", hostname: "ignored-approval-host", forge_approval_revision: 51, forge_approval_inputs: [approval("new-watch-input")] })); await settle();
    const current = currentInfo(), forges = current.forges;
    held.reply.resolve({ command: "server.rescan", result: info({ hostname: "delayed-RPC-host", forge_approval_revision: 2 }) });
    await pending; await settle();
    assert.equal(currentInfo(), current); assert.equal(currentInfo().forges, forges);
    assert.equal(currentInfo().hostname, "new-watch"); assert.equal(currentInfo().forge_approval_revision, 51);
    assert.equal(store.forgeApprovalInputs(machineId, subject)[0].body.request_id, "request-new-watch-input");
  });

  for (const ordering of ["publication-first", "response-first"]) {
    await scenario(ordering + " actual local CI preparation reveals canonical FIFO without replacing authority", async () => {
      await acquire(info());
      const queue = mountQueue(true); await settle();
      const controls = mountControls(queue); await settle();
      try {
        await inspect(controls);
        const authority = currentInfo(), rawForge = authority.forges, rawAccount = rawForge[0].accounts[0];
        const preparing = controls.api.propose(action), held = latestCall("forge.approvals", "prepare");
        assert.deepEqual(held.command.subject, subject);
        const local = approval(), predecessor = approval("fifo-predecessor", 1);
        const frame = info({ publication: "forge_approvals", forge_approval_revision: 2, forge_approval_inputs: [local, predecessor] });
        if (ordering === "publication-first") {
          await publish(frame); await settle();
          assert.equal(queue.api.state().oldest, "request-fifo-predecessor");
          assert.deepEqual(queue.focus, [], "A watch publication alone has no local intent");
        }
        held.reply.resolve({ command: "forge.approvals", result: { op: "approval", data: local.body.prompt.approval } });
        await preparing;
        assert.equal(controls.api.state().error, "");
        assert.equal(controls.revealed.length, 1, "Actual preparation callback reaches the actual Queue");
        assert.deepEqual(queue.focus, [], "Focus must await the Queue's post-render tick");
        if (ordering === "response-first") {
          await settle();
          assert.deepEqual(queue.focus, [], "Reply cannot focus an unpublished local operation");
          await publish(frame);
        }
        await settle();
        assert.deepEqual(queue.focus, [], "Even published membership cannot focus before the held real tick completes");
        queue.releaseFocus(); await settle();
        assert.equal(await controls.revealed[0], true);
        assert.deepEqual(queue.focus, [{ request: "request-fifo-predecessor", options: { preventScroll: true } }]);
        assert.deepEqual(queue.scroll, [{ block: "nearest" }]);
        assert.equal(queue.api.state().pending, 2);
        assert.equal(currentInfo(), authority); assert.equal(currentInfo().forges, rawForge); assert.equal(rawForge[0].accounts[0], rawAccount);
      } finally { controls.dispose(); queue.dispose(); }
    });
  }

  await scenario("remote approval update never creates focus intent", async () => {
    await acquire(info());
    const queue = mountQueue(); await settle();
    try {
      const focusTick = store.composerFocusTick, view = store.view, selected = store.selectedKey;
      await publish(info({ publication: "forge_approvals", forge_approval_revision: 2, forge_approval_inputs: [approval("remote-only")] })); await settle();
      assert.equal(queue.api.state().oldest, "request-remote-only"); assert.equal(queue.api.state().pending, 1);
      assert.deepEqual(queue.focus, []); assert.deepEqual(queue.scroll, []);
      assert.equal(store.composerFocusTick, focusTick); assert.equal(store.view, view); assert.equal(store.selectedKey, selected);
    } finally { queue.dispose(); }
  });

  await scenario("Full disconnect actor replacement and unmount revoke a waiting local reveal", async () => {
    for (const boundary of ["full", "disconnect", "actor", "unmount"]) {
      stage("waiting-reveal:" + boundary + ":start");
      await acquire(info());
      const queue = mountQueue(); await settle();
      stage("waiting-reveal:" + boundary + ":queue-ready");
      const intent = queue.api.reveal("not-yet-published");
      stage("waiting-reveal:" + boundary + ":created");
      void intent.then(value => stage("waiting-reveal:" + boundary + ":intent-fulfilled=" + value));
      if (boundary === "full") await publish(info());
      if (boundary === "disconnect") store.machines = [machine(false)];
      if (boundary === "actor") queue.api.account("different-account");
      if (boundary === "unmount") queue.dispose();
      stage("waiting-reveal:" + boundary + ":boundary-applied");
      await settle();
      stage("waiting-reveal:" + boundary + ":settled-awaiting-intent");
      assert.equal(await intent, false, boundary);
      stage("waiting-reveal:" + boundary + ":intent-asserted-false");
      await publish(info({ publication: "forge_approvals", forge_approval_revision: currentInfo().forge_approval_revision + 1, forge_approval_inputs: [approval("not-yet-published")] })); await settle();
      assert.deepEqual(queue.focus, [], boundary);
      if (boundary !== "unmount") queue.dispose();
      store.machines = [machine()];
    }
  });

  await scenario("immediate disposal cancels the original reveal and refuses late callbacks without focus", async () => {
    await acquire(info());
    const queue = mountQueue(); await settle();
    const pending = queue.api.reveal("before-dispose");
    queue.dispose();
    const late = queue.api.reveal("after-dispose");
    assert.equal(await pending, false, "Same-batch disposal settles the original production promise");
    assert.equal(await late, false, "A retained component callback cannot create intent after disposal");
    await publish(info({ publication: "forge_approvals", forge_approval_inputs: [approval("before-dispose"), approval("after-dispose")] })); await settle();
    assert.equal(await queue.api.reveal("after-dispose"), false, "Published membership cannot revive a disposed callback");
    assert.deepEqual(queue.focus, []); assert.deepEqual(queue.scroll, []);
  });

  await scenario("same-batch reveal supersession settles the old intent and focuses only the current canonical FIFO", async () => {
    await acquire(info());
    const queue = mountQueue(true); await settle();
    try {
      const first = queue.api.reveal("superseded"), second = queue.api.reveal("current");
      let secondResult = "pending";
      void second.then(value => { secondResult = value; });
      assert.equal(await first, false, "Supersession must settle the replaced production promise");
      const earlier = approval("superseded", 1), current = approval("current", 2);
      await publish(info({ publication: "forge_approvals", forge_approval_inputs: [earlier] })); await settle();
      assert.equal(secondResult, "pending", "Only obsolete canonical membership cannot fulfil the new local intent");
      assert.deepEqual(queue.focus, []); assert.deepEqual(queue.scroll, []);
      await publish(info({ publication: "forge_approvals", forge_approval_inputs: [current, earlier] })); await settle();
      assert.deepEqual(queue.focus, [], "Current reveal still waits for the held real post-render tick");
      queue.releaseFocus(); await settle();
      assert.equal(await second, true);
      assert.equal(secondResult, true);
      assert.deepEqual(queue.focus, [{ request: "request-superseded", options: { preventScroll: true } }]);
      assert.deepEqual(queue.scroll, [{ block: "nearest" }]);
      assert.equal(await first, false, "Later publication cannot revive the replaced local intent");
    } finally { queue.releaseFocus(); queue.dispose(); }
  });

  await scenario("superseding a held post-render continuation cannot focus twice", async () => {
    const earlier = approval("earlier-held", 1), current = approval("current-held", 2);
    await acquire(info({ forge_approval_inputs: [current, earlier] }));
    const queue = mountQueue(true); await settle();
    try {
      const first = queue.api.reveal("earlier-held");
      await settle();
      assert.deepEqual(queue.focus, []);
      const second = queue.api.reveal("current-held");
      assert.equal(await first, false);
      queue.releaseFocus(); await settle();
      assert.equal(await second, true);
      assert.deepEqual(queue.focus, [{ request: "request-earlier-held", options: { preventScroll: true } }]);
      assert.deepEqual(queue.scroll, [{ block: "nearest" }]);
      assert.equal(await first, false);
    } finally { queue.releaseFocus(); queue.dispose(); }
  });

  function decisionReply(input, answer) {
    const record = structuredClone(input.body.prompt.approval.approval);
    record.state = answer.answer.decision.decision === "deny" ? "denied" : "consumed";
    record.receipt = { answer: answer.answer, user: { ...owner, principal: { kind: "rpc", session_id: "deciding-session" } }, decided_ms: Date.now() };
    return { command: "forge.approvals", result: { op: "decision", data: record } };
  }
  await scenario("actual store current failure reports through its global toast sink", async () => {
    const input = approval("current-error");
    await acquire(info({ forge_approval_inputs: [input] }));
    const answer = approvalHelpers.forgeDecision(input.body.prompt.approval, true, false, Date.now());
    const before = toasts.items.length;
    const pending = store.answerForgeApproval(machineId, subject, input.body.request_id, answer, () => true);
    const held = latestCall("forge.approvals", "decide");
    held.reply.reject(new Error("Current decision refusal"));
    assert.equal(await pending, false); await settle();
    assert.equal(toasts.items.length, before + 1);
    assert.ok(toasts.items.at(-1).message.includes("Current decision refusal"));
  });

  await scenario("store and Queue suppress stale decision success and errors across authority boundaries", async () => {
    for (const boundary of ["full", "server", "actor", "disconnect", "aba", "unmount", "binding"]) {
      for (const outcome of ["success", "error"]) {
        const input = approval(boundary + "-" + outcome);
        await acquire(info({ forge_approval_inputs: [input] }));
        const queue = mountQueue(); await settle();
        try {
          assert.equal(queue.api.state().available, true);
          const answer = approvalHelpers.forgeDecision(input.body.prompt.approval, true, false, Date.now());
          const pending = queue.api.answer(input.body.request_id, answer), held = latestCall("forge.approvals", "decide");
          const before = toasts.items.length;
          if (boundary === "full") await publish(info({ forge_approval_inputs: [input] }));
          if (boundary === "server") store.servers[machineId] = { ...serverState(), info: info({ forge_approval_inputs: [input] }) };
          if (boundary === "actor") queue.api.account("different-account");
          if (boundary === "disconnect") store.machines = [machine(false)];
          if (boundary === "aba") {
            const raw = currentInfo();
            await publish(info({ forge_approval_inputs: [input] })); await settle();
            server().info = raw;
          }
          if (boundary === "unmount") queue.dispose();
          if (boundary === "binding") {
            const changed = structuredClone(input); changed.body.prompt.approval.approval.binding.digest = "new-binding";
            await publish(info({ publication: "forge_approvals", forge_approval_revision: currentInfo().forge_approval_revision + 1, forge_approval_inputs: [changed] }));
          }
          await settle();
          if (outcome === "error") held.reply.reject(new Error("Obsolete private decision error"));
          else held.reply.resolve(decisionReply(input, answer));
          assert.equal(await pending, false, boundary + "/" + outcome); await settle();
          assert.equal(toasts.items.length, before, boundary + "/" + outcome);
          assert.equal(queue.api.state().error, ""); assert.deepEqual(queue.focus, []);
        } finally { if (boundary !== "unmount") queue.dispose(); store.machines = [machine()]; }
      }
    }
  });

  await scenario("store's own raw-owner and connectivity guards suppress obsolete global errors", async () => {
    for (const boundary of ["full", "server", "disconnect", "caller"]) {
      for (const outcome of ["success", "error"]) {
        const input = approval("direct-" + boundary + "-" + outcome);
        await acquire(info({ forge_approval_inputs: [input] }));
        const answer = approvalHelpers.forgeDecision(input.body.prompt.approval, true, false, Date.now());
        let current = true;
        const pending = store.answerForgeApproval(machineId, subject, input.body.request_id, answer, () => current);
        const held = latestCall("forge.approvals", "decide"), before = toasts.items.length;
        if (boundary === "full") await publish(info({ forge_approval_inputs: [input] }));
        if (boundary === "server") store.servers[machineId] = { ...serverState(), info: info({ forge_approval_inputs: [input] }) };
        if (boundary === "disconnect") store.machines = [machine(false)];
        if (boundary === "caller") current = false;
        await settle();
        if (outcome === "error") held.reply.reject(new Error("Obsolete direct store error"));
        else held.reply.resolve(decisionReply(input, answer));
        assert.equal(await pending, false, boundary + "/" + outcome); await settle();
        assert.equal(toasts.items.length, before, boundary + "/" + outcome);
        store.machines = [machine()];
      }
    }
  });

  await scenario("held post-render focus rejects Full owner disconnect actor and unmount replacement", async () => {
    for (const boundary of ["full", "server", "disconnect", "actor", "unmount"]) {
      const input = approval("post-render");
      await acquire(info({ forge_approval_inputs: [input] }));
      const queue = mountQueue(true); await settle();
      const intent = queue.api.reveal("post-render");
      await settle();
      assert.deepEqual(queue.focus, [], "Real tick completed but the focus continuation is held");
      if (boundary === "full") await publish(info({ forge_approval_inputs: [input] }));
      if (boundary === "server") store.servers[machineId] = { ...serverState(), info: info({ forge_approval_inputs: [input] }) };
      if (boundary === "disconnect") store.machines = [machine(false)];
      if (boundary === "actor") queue.api.account("different-account");
      if (boundary === "unmount") queue.dispose();
      await settle(); queue.releaseFocus(); await settle();
      assert.equal(await intent, false, boundary);
      assert.deepEqual(queue.focus, [], boundary); assert.deepEqual(queue.scroll, [], boundary);
      if (boundary !== "unmount") queue.dispose();
      store.machines = [machine()];
    }
  });

  await scenario("current exact approval and denial survive their own canonical removal", async () => {
    for (const approve of [true, false]) {
      const input = approval(approve ? "approve" : "deny");
      await acquire(info({ forge_approval_inputs: [input] }));
      const queue = mountQueue(); await settle();
      try {
        const answer = approvalHelpers.forgeDecision(input.body.prompt.approval, approve, false, Date.now());
        const before = toasts.items.length;
        const pending = queue.api.answer(input.body.request_id, answer), held = latestCall("forge.approvals", "decide");
        assert.deepEqual(held.command, { command: "forge.approvals", subject, request: { op: "decide", answer: answer.answer } });
        const authority = currentInfo();
        await publish(info({ publication: "forge_approvals", forge_approval_revision: currentInfo().forge_approval_revision + 1, forge_approval_inputs: [] })); await settle();
        assert.equal(currentInfo(), authority); assert.equal(queue.api.state().oldest, null);
        held.reply.resolve(decisionReply(input, answer));
        assert.equal(await pending, true); await settle();
        assert.equal(toasts.items.length, before); assert.deepEqual(queue.focus, []);
      } finally { queue.dispose(); }
    }
  });

  await scenario("current rejected server open remains visible in loadingError and the real global toast sink", async () => {
    await store.retryStartup();
    const open = currentOpen(), current = server(), before = toasts.items.length;
    assert.equal(current.loadingError, null); assert.equal(current.infoReady, false);
    open.reply.reject(new Error("Current server acquisition refusal"));
    await settle();
    assert.equal(server(), current);
    assert.equal(current.loadingError, "Current server acquisition refusal");
    assert.equal(toasts.items.length, before + 1);
    assert.ok(toasts.items.at(-1).message.includes("Open stream"));
    assert.ok(toasts.items.at(-1).message.includes("Current server acquisition refusal"));
    assert.equal(current.info, null, "A rejected acquisition cannot fabricate content");
  });

  await scenario("rejected old server open cannot report into a same-record raw ServerState replacement", async () => {
    await store.retryStartup();
    const open = currentOpen(), acquired = server();
    const replacement = { ...serverState(), generation: acquired.generation, loadingError: "Replacement owner status", info: info({ hostname: "replacement-owner", forge_approval_revision: 70, forge_approval_inputs: [approval("replacement-owner")] }) };
    // No retry or router guard: the production MachineStreams record is still
    // current, but its captured raw server is not the replacement owner.
    store.servers[machineId] = replacement;
    const current = server(), currentPublication = currentInfo(), forges = currentPublication.forges, before = toasts.items.length;
    open.reply.reject(new Error("Obsolete raw-owner server acquisition error"));
    await settle();
    assert.equal(server(), current); assert.equal(currentInfo(), currentPublication);
    assert.equal(currentInfo().forges, forges);
    assert.equal(currentInfo().hostname, "replacement-owner"); assert.equal(currentInfo().forge_approval_revision, 70);
    assert.equal(store.forgeApprovalInputs(machineId, subject)[0].body.request_id, "request-replacement-owner");
    assert.equal(current.loadingError, "Replacement owner status");
    assert.equal(toasts.items.length, before);
  });

  await scenario("rejected obsolete open after retry cannot damage a newer successful server acquisition", async () => {
    await store.retryStartup();
    const old = currentOpen(), sameRawServer = server();
    await acquire(info({ hostname: "newer-successful-acquisition", forge_approval_revision: 80, forge_approval_inputs: [approval("newer-successful-acquisition")] }));
    const current = server(), publication = currentInfo(), forges = publication.forges, before = toasts.items.length;
    assert.equal(current, sameRawServer, "Retry replaces acquisition without needing raw-server replacement");
    assert.notEqual(currentOpen(), old); assert.equal(current.infoReady, true);
    old.reply.reject(new Error("Obsolete retried server acquisition error"));
    await settle();
    assert.equal(server(), current); assert.equal(currentInfo(), publication); assert.equal(currentInfo().forges, forges);
    assert.equal(currentInfo().hostname, "newer-successful-acquisition"); assert.equal(currentInfo().forge_approval_revision, 80);
    assert.equal(store.forgeApprovalInputs(machineId, subject)[0].body.request_id, "request-newer-successful-acquisition");
    assert.equal(current.loadingError, null); assert.equal(current.infoReady, true);
    assert.equal(toasts.items.length, before);
  });

  await scenario("rejected server opens cannot escape disconnect or removed-owner boundaries", async () => {
    for (const boundary of ["disconnect", "removed-owner"]) {
      await store.retryStartup();
      const open = currentOpen(), acquired = server(), before = toasts.items.length;
      store.machines = boundary === "disconnect" ? [machine(false)] : [];
      if (boundary === "removed-owner") delete store.servers[machineId];
      open.reply.reject(new Error("Obsolete " + boundary + " acquisition error"));
      await settle();
      assert.equal(acquired.loadingError, null, boundary);
      assert.equal(toasts.items.length, before, boundary);
      if (boundary === "removed-owner") assert.equal(server(), undefined);
      else assert.equal(server(), acquired);
      store.machines = [machine()];
      if (!server()) store.servers[machineId] = serverState();
      await acquire(info({ hostname: "fresh-after-" + boundary }));
      assert.equal(currentInfo().hostname, "fresh-after-" + boundary);
      assert.equal(server().loadingError, null); assert.equal(server().infoReady, true);
    }
  });

  for (const toast of [...toasts.items]) toasts.dismiss(toast.id);
  timers.clear();
  stage("all-oracles-complete");
  console.log("SERVER_PUBLICATION_PRODUCTION_REGRESSIONS_PASS");
`;

test("production store, StreamRouter and rune consumers preserve publication authority, ordering and stale decision isolation", async () => {
  let lastStage = "child startup, preload or static dependency loading";
  const child = Bun.spawn([process.execPath, "--no-env-file", "--preload", "./test/svelte-runes.ts", "-e", source], {
    cwd: new URL("../..", import.meta.url).pathname,
    stdout: "pipe", stderr: "pipe",
    // This bounds a stuck subprocess, not test synchronization or a sleep.
    // Keep it inside Bun's unchanged 5000ms outer test deadline. Never reset it
    // on progress: a busy child must not evade its total lifetime bound.
    timeout: 3500, killSignal: "SIGKILL",
  });
  console.log("PUBLICATION_CHILD_SPAWN " + child.pid);
  async function drain(stream: ReadableStream<Uint8Array>, target: "stdout" | "stderr"): Promise<string> {
    const reader = stream.getReader(), decoder = new TextDecoder();
    let output = "", lines = "";
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        const text = decoder.decode(value, { stream: true });
        output += text;
        // Forward before EOF/exit so a stalled child cannot hide completed stages.
        process[target].write(text);
        if (target === "stdout") {
          lines += text;
          const complete = lines.split("\n");
          lines = complete.pop()!;
          for (const line of complete) if (line.startsWith("PUBLICATION_STAGE ")) lastStage = line.slice("PUBLICATION_STAGE ".length);
        }
      }
      const remaining = decoder.decode();
      if (remaining) { output += remaining; process[target].write(remaining); }
      return output;
    } finally { reader.releaseLock(); }
  }
  try {
    const [code, stdout, stderr] = await Promise.all([
      child.exited.then(code => { console.log("PUBLICATION_CHILD_EXIT " + code); return code; }),
      drain(child.stdout, "stdout"), drain(child.stderr, "stderr"),
    ]);
    expect({ code, stderr, stdout, lastStage, signal: child.signalCode }).toMatchObject({ code: 0, stderr: "" });
    expect(stdout).toContain("SERVER_PUBLICATION_PRODUCTION_REGRESSIONS_PASS");
  } finally {
    if (child.exitCode === null) child.kill("SIGKILL");
    await child.exited;
  }
});
