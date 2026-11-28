// Load AFTER ipc.js in the SAME Playwright init script to guarantee ordering.
(() => {
  'use strict';
  const perf = window.__noliPerf;
  const { streams, listeners, threads, remoteThreads, REMOTE, emitItems } = perf.backend;
  const counters = Object.create(null), timings = Object.create(null);
  let timingBase = Object.create(null);
  let base = Object.create(null), sourceBase = 0, resetAt = performance.now();
  let deliveries = 0, envelopes = 0, sourceRows = 0, timer = null, run = null;
  const samples = [], inputFrames = [], interactionEvents = [], sidebarDom = { added: 0, removed: 0, records: 0 };
  const dispatchCosts = [], calls = [];
  let sidebarBase = { ...sidebarDom }, interactionId = null;
  window.__noliBackground = {
    hit(name) { counters[name] = (counters[name] ?? 0) + 1; },
    // Wraps one instrumented call site (prepare.ts): same arguments, `this` and result; records inclusive duration.
    timed(name, self, fn) {
      return (...args) => {
        counters[name] = (counters[name] ?? 0) + 1;
        // Qualification-only control: discarding the known chain must fail
        // the selected-child incremental byte budget for the same workload.
        if (name === 'children.readHistory' && perf.children.fullRead) args[3] = undefined;
        const start = performance.now();
        try { return fn.apply(self, args); } finally {
          const ms = performance.now() - start;
          calls.push({ name, start, ms, bytes: typeof args[0] === 'string' ? args[0].length : null });
          // Per-name totals for qualification reports (report().timings).
          const t = timings[name] ??= { count: 0, ms: 0, max: 0 };
          t.count++; t.ms += ms; t.max = Math.max(t.max, ms);
        }
      };
    },
    calls(from = resetAt) { return calls.filter(call => call.start >= from); },
    // Trusted event → next animation frame, per event (keydown covers the contenteditable composer, which cancels `input`).
    interactionFrames() { return [...inputFrames]; },
    reset() {
      resetAt = perf.reset(); base = { ...counters }; sourceBase = sourceRows;
      timingBase = Object.fromEntries(Object.entries(timings).map(([name, t]) => [name, { ...t }]));
      for (const t of Object.values(timings)) t.max = 0;
      samples.length = 0; inputFrames.length = 0; interactionEvents.length = 0;
      dispatchCosts.length = 0; calls.length = 0;
      sidebarBase = { ...sidebarDom }; deliveries = 0; envelopes = 0;
      run = null;
      return resetAt;
    },
    armInteraction(id) { interactionId = id; },
    subscriptions() {
      const active = [...streams].map(([id, s]) => ({ id, machine: s.machineId, kind: s.request.stream, thread: s.request.thread_id ?? null }));
      return { active, total: active.length, thread: active.filter(s => s.kind === 'thread').length, workspace: active.filter(s => s.kind === 'workspace').length, shell: active.filter(s => s.kind === 'shell').length, listeners: [...listeners].map(([event, entries]) => ({ event, count: entries.size })) };
    },
    summary(machine, id, patch = {}, revision = 'increment') {
      const table = machine === REMOTE ? remoteThreads : threads;
      const current = table[id];
      if (!current) throw new Error(`Unknown summary ${machine}/${id}`);
      const next = { ...current, ...patch, revision: revision === 'same' ? current.revision : revision === 'older' ? current.revision - 1 : current.revision + 1 };
      if (revision !== 'older') table[id] = next;
      let sent = 0;
      for (const [streamId, stream] of streams) if (stream.machineId === machine && stream.request.stream === 'shell') {
        const before = performance.now();
        emitItems(streamId, [{ stream: 'shell', item: { type: 'thread', position: 1001 + sourceRows, thread: next } }]);
        dispatchCosts.push(performance.now() - before);
        envelopes++; sent++;
      }
      sourceRows++; deliveries += sent;
      return next;
    },
    start({ mode = 'identical', remote = false, activeThreads = 1, hz = 30, burst = 1, durationMs = 4000 }) {
      this.stop();
      const table = remote ? remoteThreads : threads, machine = remote ? REMOTE : perf.MACHINE;
      const ids = Object.keys(table).filter(id => id.startsWith(remote ? 'thread-remote-' : 'thread-bg-')).slice(0, activeThreads);
      if (!ids.length) throw new Error('No background threads');
      const begin = performance.now(), period = 1000 / hz;
      run = { mode, machine, ids, hz, burst, durationMs, begin, ticks: 0, plannedTicks: Math.floor(durationMs / period), lateness: [], ended: null };
      let sequence = 0, tick = 0;
      const pump = () => {
        const now = performance.now();
        if (now - begin >= durationMs) { run.ended = now; timer = null; return; }
        run.lateness.push(Math.max(0, now - (begin + (tick + 1) * period)));
        for (let n = 0; n < burst; n++) for (const id of ids) {
          sequence++;
          const current = table[id];
          const status = mode === 'status' || mode === 'same-revision-status';
          const activity = ['starting', 'running', 'idle', 'needs_input', 'failed', 'settling'][sequence % 6];
          const patch = status ? { activity, preview: `Background update ${sequence}`, unread: sequence % 2 === 0, needs_attention: sequence % 3 === 0, attention_reason: sequence % 3 === 0 ? 'Synthetic background outcome' : null } : {};
          this.summary(machine, id, patch, mode === 'identical' || mode === 'same-revision-status' ? 'same' : 'increment');
        }
        run.ticks++; tick++;
        samples.push({ t: performance.now(), count: sourceRows - sourceBase });
        timer = setTimeout(pump, Math.max(0, begin + (tick + 1) * period - performance.now()));
      };
      timer = setTimeout(pump, period);
      return begin;
    },
    stop() { clearTimeout(timer); timer = null; if (run && run.ended === null) run.ended = performance.now(); },
    report() {
      const duration = performance.now() - resetAt;
      const diff = Object.fromEntries(Object.entries(counters).map(([name, value]) => [name, value - (base[name] ?? 0)]));
      const summarize = values => {
        const sorted = [...values].sort((a, b) => a - b), pct = p => sorted[Math.floor((sorted.length - 1) * p)] ?? 0;
        return { count: sorted.length, p50: pct(.5), p95: pct(.95), max: sorted.at(-1) ?? 0 };
      };
      const dispatchSummary = { ...summarize(dispatchCosts), totalMs: dispatchCosts.reduce((sum, value) => sum + value, 0) };
      const timed = Object.fromEntries(Object.entries(timings).map(([name, t]) => [name, { count: t.count - (timingBase[name]?.count ?? 0), ms: Math.round((t.ms - (timingBase[name]?.ms ?? 0)) * 10) / 10, maxMs: Math.round(t.max * 10) / 10 }]));
      return { ...perf.report(resetAt), counters: diff, timings: timed, actualMarkdownParses: (diff['markdown.parse'] ?? 0) + (diff['markdown.parser'] ?? 0), instrumentationAvailable: Object.keys(counters).some(name => name.startsWith('markdown.') || name === 'instrumentation.markdown' || name.startsWith('store.')), summary: { sourceRows: sourceRows - sourceBase, envelopes, deliveries, rowsPerSecond: (sourceRows - sourceBase) * 1000 / duration, envelopeHz: envelopes * 1000 / duration, serializationDispatchMs: dispatchSummary, schedule: run ? { ...run, lateness: summarize(run.lateness) } : null, samples }, subscriptions: this.subscriptions(), inputToFrame: summarize(inputFrames.filter(e => e.type === 'input').map(e => e.ms)), clickToFrame: summarize(inputFrames.filter(e => e.type === 'click').map(e => e.ms)), trustedEvents: interactionEvents, interactionFrames: inputFrames, sidebarDom: Object.fromEntries(Object.entries(sidebarDom).map(([name, value]) => [name, value - sidebarBase[name]])) };
    },
    inspectRow(machine, id) {
      const row = document.querySelector(`[data-thread-key="${machine}/${id}"]`);
      return row ? { text: row.textContent, classes: row.className, html: row.innerHTML } : null;
    },
  };
  for (const type of ['keydown', 'input', 'click']) document.addEventListener(type, event => {
    if (!event.isTrusted) return;
    const now = performance.now(), id = interactionId;
    interactionEvents.push({ id, type, timestamp: event.timeStamp, dispatchDelayMs: Math.max(0, now - event.timeStamp), start: now, backgroundActive: run !== null && now >= run.begin && now < run.begin + run.durationMs && timer !== null });
    // keydown is timed too: the contenteditable composer handles beforeinput
    // itself, so a typed key need not produce a trusted `input` event.
    requestAnimationFrame(() => inputFrames.push({ id, type, ms: performance.now() - event.timeStamp }));
  }, true);
  const observe = () => new MutationObserver(records => {
    for (const record of records) {
      const target = record.target instanceof Element ? record.target : record.target.parentElement;
      if (!target?.closest('#inbox-sidebar')) continue;
      sidebarDom.records++;
      for (const node of record.addedNodes) if (node instanceof Element) sidebarDom.added += node.querySelectorAll('[data-thread-key]').length + Number(node.matches('[data-thread-key]'));
      for (const node of record.removedNodes) if (node instanceof Element) sidebarDom.removed += node.querySelectorAll('[data-thread-key]').length + Number(node.matches('[data-thread-key]'));
    }
  }).observe(document.documentElement, { subtree: true, childList: true, characterData: true, attributes: true });
  if (document.documentElement) observe(); else document.addEventListener('readystatechange', observe, { once: true });
})();
