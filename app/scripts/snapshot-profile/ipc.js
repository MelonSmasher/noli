// Browser-only Tauri adapter for EXACT snapshot-profile exports, not a fixture
// generator. serve.ts installs this before the unchanged production app scripts.
// For browser.open(init_scripts), fetch /__snapshot_profile/init.js as text first.
// window.__noliSnapshotProfile exposes report(), save(), verifyHistory(), ready.
// A fresh page reload is one repeat; timing records include click feedback,
// JSON.parse, and post-decode dispatch-to-double-rAF (a paint opportunity, not
// GPU/compositor completion). Use the browser tool for screenshots.
(() => {
  "use strict";
  if (window.__noliSnapshotProfile) return;
  const config = window.__NOLI_SNAPSHOT_PROFILE__;
  if (!config?.texts) throw new Error("Snapshot profile export texts are missing; use serve.ts /__snapshot_profile/init.js");
  const decodes = [], paints = [], clicks = [], historyCalls = [], errors = [], peripheralCalls = [], unhandled = [];
  const callbacks = new Map(), listeners = new Map(), streams = new Map();
  let callbackSeq = 1, listenerSeq = 1, streamSeq = 1, pendingPaints = 0;
  let lastOpenClick = null, lastHistoryClick = null, exported, finalIntegrity = null;
  const now = () => performance.now();
  function decode(label, text, phase) {
    const started = now();
    const result = JSON.parse(text);
    decodes.push({ label, phase, startMs: started, durationMs: now() - started, jsonCodeUnits: text.length });
    return result;
  }
  const fail = (message) => {
    errors.push(String(message));
    throw { class: "unavailable", code: "snapshot_profile.unsupported", message: String(message), correlation_id: "snapshot-profile", retry: { kind: "never" } };
  };
  const duplicateIds = (ids) => {
    const have = new Set(), duplicates = new Set();
    for (const id of ids) { if (have.has(id)) duplicates.add(id); have.add(id); }
    return [...duplicates];
  };
  function prepare() {
    const native = decode("native.json", config.texts.native, "export-inspection");
    const history = decode("history.json", config.texts.history, "export-inspection");
    const info = decode("info.json", config.texts.info, "export-inspection");
    const shell = decode("shell.json", config.texts.shell, "export-inspection");
    if (native.kind !== "items" || shell.kind !== "items") fail("native.json and shell.json must be native StreamEvent Items exports");
    const snapshots = native.items.filter(item => item.stream === "thread" && item.item.type === "snapshot");
    if (snapshots.length !== 1) fail("native.json must contain exactly one actual thread snapshot");
    const snapshot = snapshots[0].item.snapshot;
    if (!Array.isArray(snapshot.items) || snapshot.items.length > 500) fail("Actual initial snapshot violates the 500-item cap");
    if (history.command !== "threads.history" || !Array.isArray(history.result?.items) || history.result.before !== null) fail("history.json must be the actual terminal threads.history result");
    if (!snapshot.before || !history.result.items.length) fail("Export must include an initial older-history cursor and an earlier page");
    const shellSnapshot = shell.items.find(item => item.stream === "shell" && item.item.type === "snapshot")?.item;
    if (!shellSnapshot?.threads.some(thread => thread.id === snapshot.thread.id)) fail("Actual shell export does not list the exported thread");
    const initialIds = snapshot.items.map(item => item.id), olderIds = history.result.items.map(item => item.id);
    const expectedIds = [...olderIds, ...initialIds];
    if (expectedIds.some(id => typeof id !== "string") || duplicateIds(expectedIds).length) fail("Exported snapshot/history IDs are missing or duplicated");
    exported = { native, history, info, shell, snapshot, initialIds, olderIds, expectedIds };
    return exported;
  }
  const ready = Promise.resolve().then(prepare);
  // Only peripheral UI support is synthesized. ServerInfo, projects, summaries,
  // thread snapshot, sync markers and threads.history remain actual exports.
  const settings = {
    auto_settle_on_close: true, auto_settle_on_merge: true, refresh_interval_secs: 60, revision: 0,
    secret_store: { kind: "keychain", location: "Browser profiling adapter (no secrets)" },
    omp: { default_profile: "default", model_thinking: {}, profiles: [{ id: "default", name: "Default", enabled: true, source: { kind: "managed" } }] },
    default_workspace: "worktree", remote_branch_preferences: {}, task_dismissal: null,
  };
  function peripheral(name, value) { peripheralCalls.push(name); return value; }
  function machineViews() {
    const info = exported.info;
    return [{ machine: { id: "local", label: "Snapshot profile export", hostname: info.hostname, transport: { kind: "local" } }, state: {
      state: "connected", server: { arch: info.arch, os: info.os, hostname: info.hostname, label: "Snapshot profile export", server_id: info.server_id, server_version: info.server_version, wire_versions: [info.wire_version], auth: { methods: ["peer_credentials"] } },
      session: { method: "peer_credentials", scopes: ["read", "operate", "admin"], session_id: "snapshot-profile-browser" },
    } }];
  }
  function domEvidence() {
    const scroll = document.querySelector(".thread .scroll");
    return {
      selectedKey: document.querySelector("[data-thread-key].active")?.getAttribute("data-thread-key") ?? null,
      conversationPresent: !!document.querySelector(".thread"),
      mountedRowIds: [...document.querySelectorAll(".thread [data-row-id]")].map(row => row.getAttribute("data-row-id")),
      mountedTextCharacters: document.querySelector(".thread .rows")?.textContent?.length ?? document.querySelector(".thread .scroll")?.textContent?.length ?? 0,
      earlierButtonPresent: !!document.querySelector(".thread .older"),
      scroll: scroll ? { top: scroll.scrollTop, height: scroll.scrollHeight, viewport: scroll.clientHeight } : null,
      visibilityState: document.visibilityState,
    };
  }
  function paint(label, started, click) {
    pendingPaints++;
    requestAnimationFrame(() => requestAnimationFrame(() => {
      const completed = now();
      paints.push({ label, dispatchStartMs: started, durationMs: completed - started, clickToPaintMs: click ? completed - click.startMs : null, clickIndex: click?.index ?? null, dom: domEvidence() });
      pendingPaints--;
    }));
  }
  function emitEvent(name, text, label) {
    for (const [id, callbackId] of listeners.get(name) ?? []) {
      const callback = callbacks.get(callbackId);
      if (!callback) continue;
      const payload = decode(label, text, "ipc-delivery");
      const started = now();
      callback({ event: name, id, payload });
      if (label === "native.json") paint("snapshot", started, lastOpenClick);
    }
  }
  function emitStream(id, eventText, label) {
    const stream = streams.get(id);
    if (!stream) return;
    // Embed the original serialized event verbatim; only routing fields are new.
    const envelopeText = `{"machine_id":${JSON.stringify(stream.machineId)},"stream_id":${id},"event":${eventText}}`;
    emitEvent("noli://stream", envelopeText, label);
  }
  function openStream(machineId, request) {
    if (machineId !== "local") fail(`No export for machine ${machineId}`);
    if (request.stream === "thread" && request.thread_id !== exported.snapshot.thread.id) fail(`No actual transcript exported for thread ${request.thread_id}`);
    const id = streamSeq++;
    streams.set(id, { machineId, request });
    setTimeout(() => {
      try {
        if (!streams.has(id)) return;
        switch (request.stream) {
          case "shell": emitStream(id, config.texts.shell, "shell.json"); break;
          case "thread": emitStream(id, config.texts.native, "native.json"); break;
          case "server": emitStream(id, `{"kind":"items","items":[{"stream":"server","item":${config.texts.info}}]}`, "info.json"); break;
          case "settings": emitStream(id, JSON.stringify({ kind: "items", items: [{ stream: "settings", item: peripheral("settings stream", settings) }] }), "peripheral.settings"); break;
          case "workspace": emitStream(id, JSON.stringify({ kind: "items", items: [{ stream: "workspace", item: peripheral("workspace stream", { changes: [], checked_ms: exported.info.checked_ms, thread_id: request.thread_id }) }] }), "peripheral.workspace"); break;
          case "access": emitStream(id, JSON.stringify({ kind: "items", items: [{ stream: "access", item: peripheral("access stream", []) }] }), "peripheral.access"); break;
          default: unhandled.push(`stream:${request.stream}`); fail(`Unsupported browser profiling stream ${request.stream}`);
        }
      } catch (error) { errors.push(error?.message ?? String(error)); }
    }, 0);
    return id;
  }
  async function clientCall(args) {
    if (args.machineId !== "local") fail("Only the exported local machine is available");
    const command = args.call.command, name = command.command;
    const ok = result => ({ command: name, result });
    switch (name) {
      case "threads.history": {
        if (command.thread_id !== exported.snapshot.thread.id || command.before !== exported.snapshot.before) fail("threads.history request does not match the actual exported cursor/thread");
        if (command.limit != null && command.limit < exported.olderIds.length) fail("Exported page cannot be altered to satisfy a different history limit");
        // A separate task gives the production pending indicator a genuine paint
        // opportunity; this browser task delay is not server/network latency.
        await new Promise(resolve => setTimeout(resolve, 0));
        const result = decode("history.json", config.texts.history, "ipc-delivery");
        const started = now();
        historyCalls.push({ command: { ...command }, deliveredIds: result.result.items.map(item => item.id), before: result.result.before, dispatchStartMs: started });
        paint("history", started, lastHistoryClick);
        return result;
      }
      case "server.info": return decode("info.json", `{"command":"server.info","result":${config.texts.info}}`, "ipc-delivery");
      case "threads.mark_read": return peripheral(name, ok(exported.snapshot.thread));
      case "threads.bindings": return peripheral(name, ok({ binding_id: exported.snapshot.thread.binding_id, bindings: exported.snapshot.thread.binding_id ? [{ binding_id: exported.snapshot.thread.binding_id, created_ms: exported.snapshot.thread.created_ms, state: "active" }] : [], entries: [] }));
      case "settings.get": return peripheral(name, ok(settings));
      case "projects.icon": return peripheral(name, ok(null));
      case "session.commands": return peripheral(name, ok([]));
      case "agents.list": return peripheral(name, ok({ agents: [], capabilities: {}, definitions: [], discovery: { detail: "Browser profiling adapter", pending: [], restored: [], status: "none" } }));
      case "workspace.git": case "workspace.refresh_git": return peripheral(name, ok({ ahead: 0, behind: 0, branch: exported.snapshot.thread.workspace?.branch ?? null, checked_ms: exported.info.checked_ms, default_branch: null, dirty: false, has_commits: false, is_git: false, remotes: [] }));
      case "omp.control":
        if (command.request?.action === "workflow") return peripheral(name, ok({ kind: "workflow", data: { completion: true } }));
        break;
    }
    unhandled.push(`client_call:${name}`);
    fail(`No actual export/support for command ${name}`);
  }
  async function handle(command, args) {
    switch (command) {
      case "plugin:event|listen": {
        const id = listenerSeq++;
        if (!listeners.has(args.event)) listeners.set(args.event, new Map());
        listeners.get(args.event).set(id, args.handler);
        return id;
      }
      case "plugin:event|unlisten": listeners.get(args.event)?.delete(args.eventId); return null;
      case "plugin:event|emit": case "plugin:event|emit_to": emitEvent(args.event, JSON.stringify(args.payload ?? null), "peripheral.event"); return null;
      case "client_machines": return peripheral(command, machineViews());
      case "client_open": return openStream(args.machineId, args.stream);
      case "client_close": streams.delete(args.streamId); return null;
      case "client_call": return clientCall(args);
      case "dictation_status": return peripheral(command, { enabled: false, state: "disabled", models: [], download: null });
      case "mesh_status": return peripheral(command, { controllers: [], enabled: false, instance_id: "snapshot-profile", name: exported.info.hostname, pairings: [], peers: [], servers: [], state: "disabled" });
      case "editors_list": return peripheral(command, []);
      case "drafts_shutdown_ready": case "drafts_shutdown_complete": return peripheral(command, null);
    }
    unhandled.push(command);
    fail(`Unsupported browser profiling IPC ${command}`);
  }
  window.__TAURI_INTERNALS__ = Object.assign(window.__TAURI_INTERNALS__ || {}, {
    metadata: { currentWindow: { label: "main" }, currentWebview: { windowLabel: "main", label: "main" } },
    plugins: { path: { sep: "/", delimiter: ":" } },
    convertFileSrc: (path, protocol = "asset") => `${protocol}://localhost/${encodeURIComponent(path)}`,
    transformCallback(callback, once = false) {
      const id = callbackSeq++;
      callbacks.set(id, data => { if (once) callbacks.delete(id); return callback?.(data); });
      return id;
    },
    unregisterCallback(id) { callbacks.delete(id); },
    runCallback(id, data) { callbacks.get(id)?.(data); },
    callbacks,
    async invoke(command, args = {}) { await ready; return handle(command, args); },
  });
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = Object.assign(window.__TAURI_EVENT_PLUGIN_INTERNALS__ || {}, {
    unregisterListener(event, id) { listeners.get(event)?.delete(id); },
  });
  document.addEventListener("click", event => {
    const target = event.target instanceof Element ? event.target : null;
    const row = target?.closest("[data-thread-key]");
    if (row && target?.closest(".row-hit")) {
      lastOpenClick = { index: clicks.length, kind: "open", startMs: now(), trusted: event.isTrusted, key: row.getAttribute("data-thread-key"), feedbackMs: null };
      clicks.push(lastOpenClick);
    } else if (target?.closest(".thread .older")) {
      lastHistoryClick = { index: clicks.length, kind: "history", startMs: now(), trusted: event.isTrusted, feedbackMs: null };
      clicks.push(lastHistoryClick);
    }
  }, true);
  function feedback(click) {
    click.feedbackMs = now() - click.startMs;
    requestAnimationFrame(() => requestAnimationFrame(() => {
      click.feedbackPaintMs = now() - click.startMs;
    }));
  }
  function observeFeedback() {
    new MutationObserver(() => {
      if (lastOpenClick?.feedbackMs === null) {
        const row = [...document.querySelectorAll("[data-thread-key]")].find(row => row.getAttribute("data-thread-key") === lastOpenClick.key);
        if (row?.getAttribute("aria-busy") === "true" || row?.classList.contains("loading")) feedback(lastOpenClick);
      }
      if (lastHistoryClick?.feedbackMs === null && document.querySelector(".thread .older")?.disabled) feedback(lastHistoryClick);
    }).observe(document.documentElement, { subtree: true, childList: true, attributes: true, attributeFilter: ["class", "disabled", "aria-busy"] });
  }
  if (document.documentElement) observeFeedback();
  else document.addEventListener("DOMContentLoaded", observeFeedback, { once: true });
  // Observe, but never mutate, the production cache write. A previous repeat's
  // persisted full transcript must not make current history verification pass.
  const cacheWrites = [];
  const originalPut = IDBObjectStore.prototype.put;
  IDBObjectStore.prototype.put = function (...args) {
    const request = originalPut.apply(this, args);
    if (this.name === "threads" && this.transaction.db.name === "noli-thread-cache") {
      const key = args[1], value = args[0], started = now();
      const ids = value?.items?.map(item => item.id) ?? [];
      this.transaction.addEventListener("complete", () => {
        cacheWrites.push({ key, startedMs: started, completedMs: now(), ids, before: value?.before ?? null });
      }, { once: true });
    }
    return request;
  };
  window.addEventListener("error", event => errors.push(event.message));
  window.addEventListener("unhandledrejection", event => errors.push(event.reason?.message ?? String(event.reason)));
  function readActualCachedThread() {
    return new Promise((resolve, reject) => {
      const request = indexedDB.open("noli-thread-cache");
      request.onupgradeneeded = () => { request.transaction.abort(); reject(new Error("Production thread cache has not been created yet")); };
      request.onerror = () => reject(request.error);
      request.onsuccess = () => {
        const db = request.result;
        if (!db.objectStoreNames.contains("threads")) { db.close(); reject(new Error("Production threads store is missing")); return; }
        const transaction = db.transaction("threads", "readonly");
        const get = transaction.objectStore("threads").get(`local/${exported.snapshot.thread.id}`);
        transaction.oncomplete = () => { db.close(); resolve(get.result ?? null); };
        transaction.onerror = transaction.onabort = () => { db.close(); reject(transaction.error); };
      };
    });
  }
  function checkIntegrity(cached) {
    const actualIds = cached?.items?.map(item => item.id) ?? [], expected = new Set(exported.expectedIds), actual = new Set(actualIds);
    const missingIds = exported.expectedIds.filter(id => !actual.has(id)), extraIds = actualIds.filter(id => !expected.has(id)), duplicates = duplicateIds(actualIds);
    const ordered = actualIds.length === exported.expectedIds.length && actualIds.every((id, index) => id === exported.expectedIds[index]);
    const latestHistory = historyCalls.at(-1);
    const currentWrite = cacheWrites.findLast(write => write.key === `local/${exported.snapshot.thread.id}` && latestHistory && write.startedMs >= latestHistory.dispatchStartMs);
    return {
      ok: !!currentWrite && historyCalls.length > 0 && cached?.before === null && ordered && !missingIds.length && !extraIds.length && !duplicates.length && domEvidence().selectedKey === `local/${exported.snapshot.thread.id}` && domEvidence().conversationPresent,
      source: "Production IndexedDB thread-cache write; not an adapter-maintained transcript", expectedIds: exported.expectedIds, actualIds,
      initialCount: exported.initialIds.length, olderCount: exported.olderIds.length, loadedCount: actualIds.length,
      missingIds, extraIds, duplicateIds: duplicates, ordered, before: cached?.before ?? null, historyCalls: historyCalls.length,
      currentCacheWrite: currentWrite ?? null,
      dom: domEvidence(), virtualizationNote: "Only visible/grouped rows mount; persisted production transcript proves all IDs, not an impossible one-DOM-node-per-item assertion.",
    };
  }
  async function verifyHistory({ timeoutMs = 12000 } = {}) {
    await ready;
    const deadline = now() + timeoutMs;
    let lastError = null;
    do {
      try { finalIntegrity = checkIntegrity(await readActualCachedThread()); if (finalIntegrity.ok) return finalIntegrity; }
      catch (error) { lastError = error?.message ?? String(error); }
      await new Promise(resolve => setTimeout(resolve, 100));
    } while (now() < deadline);
    if (!finalIntegrity) finalIntegrity = checkIntegrity(null);
    throw new Error(`Actual UI history integrity failed: ${JSON.stringify({ ...finalIntegrity, cacheError: lastError })}`);
  }
  function historyProbes() {
    if (!exported) return [];
    // Exact earlier-page content for the parent's real conversation Find/scroll
    // probes and screenshots; no fabricated text and no DOM virtualization bypass.
    return exported.history.result.items.slice(0, 10).flatMap(item => {
      const body = item.body;
      const text = body.kind === "attachment" ? body.name
        : body.kind === "assistant" ? body.blocks.find(block => block.type === "text")?.text
        : body.kind === "prompt" || body.kind === "user_message" || body.kind === "marker" ? body.text
        : body.kind === "bash" ? body.command : null;
      return text ? [{ itemId: item.id, kind: body.kind, text: text.split("\n").find(line => line.trim()) ?? text }] : [];
    });
  }
  function report() {
    return {
      schemaVersion: 1, dataset: config.dataset, userAgent: navigator.userAgent,
      viewport: { width: innerWidth, height: innerHeight, devicePixelRatio },
      threadId: exported?.snapshot.thread.id ?? null, machineId: "local", threadSelector: exported ? `[data-thread-key="local/${CSS.escape(exported.snapshot.thread.id)}"] .row-hit` : null,
      exportedCounts: exported ? { snapshot: exported.initialIds.length, history: exported.olderIds.length, total: exported.expectedIds.length } : null,
      historyProbes: historyProbes(),
      decodes, paints, clicks, historyCalls, cacheWrites, pendingPaints, integrity: finalIntegrity, dom: domEvidence(), errors, unhandled,
      peripheralCalls: [...new Set(peripheralCalls)],
      caveats: ["Main snapshot/history/shell/server-info JSON is actual server/native-client output, not generated transcript data.", "Browser Tauri shim, peripheral settings/workspace/bindings/mesh/editor/dictation/access metadata, and authenticated machine routing are not a live native desktop WebView.", "Decode measurements exclude HTTP export fetch/preparation and distinguish export-inspection from IPC-delivery.", "Paint measures post-JSON.parse callback dispatch through double-rAF; compositor/GPU completion is not observable here.", "Click feedbackMs is pending-indicator DOM mutation latency; feedbackPaintMs is the next double-rAF paint opportunity and may include a snapshot already installed.", "History pending feedback includes an adapter setTimeout(0) task, not measured RPC/network latency.", "Full ID verification reads the unchanged production cache after its normal five-second save delay."],
    };
  }
  async function save() {
    await ready;
    const result = report();
    const response = await fetch("/__snapshot_profile/report", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(result) });
    if (!response.ok) throw new Error(`Saving profile failed: ${response.status} ${await response.text()}`);
    return response.json();
  }
  window.__noliSnapshotProfile = { ready, report, save, verifyHistory };
  ready.catch(error => errors.push(error?.message ?? String(error)));
})();
