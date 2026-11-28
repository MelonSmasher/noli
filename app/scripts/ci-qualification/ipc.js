(() => {
  if (window.__TAURI_INTERNALS__) throw Error("CI fixture refuses a live desktop shell");
  const { base, capability } = window.__CI_BRIDGE__;
  if (new URL(base).hostname !== "127.0.0.1" || new URL(base).protocol !== "http:" || location.origin !== "http://127.0.0.1:5180") throw Error("Invalid private CI fixture origin");
  const callbacks = new Map(), listeners = new Map(), gates = new Map(), records = [], streams = new Map();
  let sequence = 1;
  function emit(event, payload) {
    for (const [id, handler] of listeners.get(event) || []) callbacks.get(handler)?.({ event, id, payload });
  }
  async function native(command, args) {
    const response = await fetch(base + "/invoke", { method: "POST", headers: { "content-type": "application/json", "x-noli-ci-fixture": capability }, body: JSON.stringify({ command, args }) });
    const result = await response.json();
    if (!result.ok) throw result.error;
    return result.value;
  }
  async function invoke(command, args = {}) {
    if (command === "plugin:event|listen") { const id = sequence++; if (!listeners.has(args.event)) listeners.set(args.event, new Map()); listeners.get(args.event).set(id, args.handler); return id; }
    if (command === "plugin:event|unlisten") { listeners.get(args.event)?.delete(args.eventId); return null; }
    if (command === "plugin:event|emit" || command === "plugin:event|emit_to") { emit(args.event, args.payload); return null; }
    if (command === "drafts_shutdown_ready" || command === "drafts_shutdown_complete") return null;
    const action = args.call?.command?.command ?? command;
    const request = args.call?.command;
    const record = { id: sequence++, command, action, started: Date.now(), completed: false, delivered: false };
    if (request?.command === "forge.approvals") {
      record.op = request.request.op;
      record.subject = structuredClone(request.subject);
      if (record.op === "prepare") record.proposal = structuredClone(request.request.proposal);
    }
    records.push(record);
    let result, succeeded = false;
    try {
      result = await native(command, args); succeeded = true;
      if (command === "client_open") {
        streams.set(result, { machineId: args.machineId, streamId: result, stream: args.stream.stream });
        record.stream = { ...streams.get(result) };
      }
      if (command === "client_close") streams.delete(args.streamId);
      if (request?.command === "forge.approvals" && result?.result?.op === "approval") {
        record.operationId = result.result.data.operation.identity.operation_id;
        record.approvalState = result.result.data.approval.state;
      }
      if (request?.command === "forge.approvals" && result?.result?.op === "decision") {
        record.operationId = result.result.data.binding.operation_id;
        record.approvalState = result.result.data.state;
      }
      // Observation only: the original batch continues to the production consumer unchanged.
      if (command === "client_next" && result) {
        record.batch = { seq: result.seq, frames: result.envelopes.flatMap((envelope, envelopeIndex) =>
          envelope.event.kind === "items" ? envelope.event.items.flatMap((item, itemIndex) => item.stream !== "server" ? [] : [{
            envelopeIndex, itemIndex, machineId: envelope.machine_id, streamId: envelope.stream_id,
            serverId: item.item.server_id, sourceRevision: item.item.source_revision, publication: item.item.publication,
            operationIds: (item.item.forge_approval_inputs ?? []).flatMap(input => input.body.kind === "input" && input.body.prompt.kind === "forge_approval" ? [input.body.prompt.approval.operation.identity.operation_id] : []),
          }]) : []) };
      }
    }
    catch (error) {
      result = error; record.error = error?.code; record.errorClass = error?.class;
      // Only these exact nonsecret production messages enter evidence; the native error is thrown unchanged.
      if (record.op === "prepare" && (error?.message === "The native repository did not confirm CI write access for this account." || error?.message === "Forge returned HTTP 404.")) record.errorMessage = error.message;
    }
    record.completed = true;
    record.outcome = succeeded ? "success" : "error";
    const gate = gates.get(action);
    if (gate) await gate.promise;
    record.delivered = true;
    if (!succeeded) throw result;
    return result;
  }
  const events = new WebSocket(base.replace("http:", "ws:") + "/events", capability);
  events.onmessage = ({ data }) => { const value = JSON.parse(data); emit(value.event, value.payload); };
  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { windowLabel: "main", label: "main" } },
    plugins: { path: { sep: "/", delimiter: ":" } }, convertFileSrc: path => path,
    transformCallback(callback, once = false) { const id = sequence++; callbacks.set(id, data => { if (once) callbacks.delete(id); callback?.(data); }); return id; },
    unregisterCallback: id => callbacks.delete(id), runCallback: (id, data) => callbacks.get(id)?.(data), callbacks, invoke,
  };
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: (event, id) => listeners.get(event)?.delete(id) };
  window.__ciFixture = {
    hold(action) { if (gates.has(action)) throw Error("Duplicate delivery gate"); let release; const promise = new Promise(resolve => { release = resolve; }); gates.set(action, { promise, release }); },
    release(action) { const gate = gates.get(action); if (!gate) throw Error("Missing delivery gate"); gates.delete(action); gate.release(); },
    releaseAll() { for (const gate of gates.values()) gate.release(); gates.clear(); },
    records: () => structuredClone(records),
    streams: () => Array.from(streams.values(), value => ({ ...value })),
    control: (action, args = {}) => native("fixture." + action, args),
    // A separate authenticated HTTP call bypasses renderer invoke/onprepared, not native permissions.
    controllerPrepare: proposal => native("fixture.controller_prepare", { proposal }),
    focusObservation() {
      const active = document.activeElement;
      return {
        href: location.href, x: scrollX, y: scrollY,
        active: { tag: active?.tagName, text: active?.textContent?.trim(), label: active?.getAttribute("aria-label"), operationId: active?.closest("[data-forge-operation]")?.getAttribute("data-forge-operation"), inQueue: !!active?.closest(".approval-queue") },
        scroll: Array.from(document.querySelectorAll(".approval-queue, .ci-explorer, main"), element => ({ className: element.className, top: element.scrollTop, left: element.scrollLeft })),
      };
    },
  };
})();
