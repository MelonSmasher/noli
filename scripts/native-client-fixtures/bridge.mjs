import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { connect } from 'node:net';
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { writeFile } from 'node:fs/promises';

export async function selectedRuntime() {
  const selected = { runtime: '/runtime/omp', claude: '/work/fixture/claude', codex: '/work/fixture/codex', sdk: '/native/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs' };
  selected.digests = {};
  for (const path of Object.values(selected).filter(value => typeof value === 'string')) {
    const hash = createHash('sha256');
    for await (const chunk of createReadStream(path)) hash.update(chunk);
    selected.digests[path] = hash.digest('hex');
  }
  return selected;
}

// Starts a real Rust test-process transport. Only the control socket is a
// fixture: HTTP admission, routing, vault and native workers remain production.
export async function startProductionGateway(kind, slot) {
  const { syntheticCredentials } = await import('./wire.mjs');
  const config = `/work/fixture/gateway-${kind}-${slot}.json`, socketPath = `/work/fixture/gateway-${kind}-${slot}.sock`;
  await writeFile(config, JSON.stringify({ selected: await selectedRuntime(), family: kind === 'claude' ? 'anthropic' : 'open_ai',
    credentials: syntheticCredentials(kind, slot), socket: socketPath }), { mode: 0o600 });
  const child = spawn('/runtime/server-tests', ['gateway::native_cli_qualification_tests::adversarial_official_native_gateway_fixture', '--exact', '--ignored', '--nocapture', '--test-threads=1'], {
    cwd: '/work', env: { PATH: '/runtime:/usr/bin:/bin', HOME: '/work/home', SSL_CERT_FILE: '/work/fixture/ca.pem', SSL_CERT_DIR: '/work/fixture',
      OPENSSL_CONF: '/work/fixture/openssl.cnf', NOLI_NATIVE_QUALIFICATION_CONFIG: config, NOLI_SYNTHETIC_NAMESPACE: '1' }, stdio: ['ignore', 'pipe', 'pipe'],
  });
  let socket, serial = 0, stderrBytes = 0, stderrCarry = '', closed = false;
  const failureLocations = new Set();
  const pending = new Map();
  const events = [], waiters = new Set();
  const error = (operation = 'transport', code) => Object.assign(new Error('Production Rust qualification transport failed'), {
    qualificationDetail: `Production Rust fixture did not complete; operation=${operation}; code=${code ?? 'unavailable'}; exit=${child.exitCode}; signal=${child.signalCode}; stderrBytes=${stderrBytes}; locations=${JSON.stringify([...failureLocations])}; raw output withheld.`,
  });
  child.stderr.on('data', chunk => {
    stderrBytes += chunk.length;
    const text = stderrCarry + chunk.toString();
    for (const match of text.matchAll(/([A-Za-z0-9_./-]+\.rs):(\d+):\d+/g)) {
      if (failureLocations.size < 8) failureLocations.add(`${match[1]}:${match[2]}`);
    }
    stderrCarry = text.slice(-256);
  });
  const lines = createInterface({ input: child.stdout });
  const ready = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(error()), 45000);
    const fail = () => { clearTimeout(timer); reject(error()); };
    child.once('error', fail); child.once('exit', fail);
    lines.on('line', line => { if (line.startsWith('native_gateway_ready:')) {
      clearTimeout(timer); child.removeListener('exit', fail); child.removeListener('error', fail);
      resolve(JSON.parse(line.slice('native_gateway_ready:'.length)));
    } });
  }).catch(failure => { child.kill('SIGTERM'); throw failure; });
  socket = await new Promise((resolve, reject) => { const next = connect(socketPath); next.once('error', reject); next.once('connect', () => resolve(next)); });
  const replies = createInterface({ input: socket });
  replies.on('line', line => {
    assert.ok(Buffer.byteLength(line) <= 2 * 1024 * 1024);
    const frame = JSON.parse(line), item = pending.get(frame.id);
    if (frame.event) {
      assert.ok(events.length < 128, 'Bounded application login progress'); events.push(frame);
      for (const waiter of waiters) if (waiter.predicate(frame)) { clearTimeout(waiter.timer); waiters.delete(waiter); waiter.resolve(frame); }
      return;
    }
    if (item) { pending.delete(frame.id); clearTimeout(item.timer); frame.ok ? item.resolve(frame.result) : item.reject(error(item.method, frame.error?.code)); }
  });
  const fail = () => {
    for (const item of pending.values()) { clearTimeout(item.timer); item.reject(error()); } pending.clear();
    for (const item of waiters) { clearTimeout(item.timer); item.reject(error()); } waiters.clear();
  };
  socket.on('error', fail); socket.on('close', fail); child.on('exit', fail);
  const call = (method, params = {}, root = '') => new Promise((resolve, reject) => {
    const id = `rust_${++serial}`, timer = setTimeout(() => { pending.delete(id); reject(error(method, 'deadline')); }, 15000);
    pending.set(id, { resolve, reject, timer, method }); socket.write(JSON.stringify({ id, method, params, root }) + '\n');
  });
  return { ...ready, call, events,
    until(predicate) {
      const found = events.find(predicate); if (found) return Promise.resolve(found);
      return new Promise((resolve, reject) => { const waiter = { predicate, resolve, reject, timer: setTimeout(() => { waiters.delete(waiter); reject(error()); }, 45000) }; waiters.add(waiter); });
    },
    async close() {
      if (closed) return; closed = true;
      socket.end(JSON.stringify({ id: 'stop', method: 'stop' }) + '\n');
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => { child.kill('SIGKILL'); reject(error()); }, 5000);
        if (child.exitCode !== null || child.signalCode !== null) { clearTimeout(timer); reject(error()); return; }
        child.once('close', code => { clearTimeout(timer); code === 0 ? resolve() : reject(error()); });
      });
      replies.close(); lines.close(); fail();
    },
  };
}

// The controller forwards the actual companion control messages to the real
// Rust capability/registry. Its local maps label test observations only; they
// neither admit HTTP nor mint tokens/references nor shape dispatch requests.
export async function bindManagedBridge({ socketPath, bootstrap, signal, gateway }) {
  assert.ok(gateway, 'Actual Rust Gateway authority required');
  const sessions = new Map(), references = new Map(), brackets = new Map(), pending = new Map();
  let serial = 0, buffer = '', failure, root, processing = Promise.resolve();
  const observed = { sessions: 0, registrations: 0, compactions: 0, admissions: 0 };
  let closed = false;
  const diagnostic = (operation, error) => {
    const code = ['cancelled', 'ENOENT', 'ECONNREFUSED', 'EPIPE', 'ECONNRESET', 'ERR_ASSERTION', 'unauthorized', 'stale_session', 'not_ready', 'bad_request', 'internal', 'frame_too_large', 'capability_unavailable'].includes(error?.code) ? error.code : 'bridge_failure';
    return Object.assign(new Error('Actual managed bridge qualification failed'), {
      qualificationDetail: `Actual managed bridge boundary ${JSON.stringify({ operation, code, closed, observed })}`,
    });
  };
  const failBridge = error => {
    failure ??= diagnostic('transport', error);
    for (const item of pending.values()) { clearTimeout(item.timer); item.reject(diagnostic(item.operation, error)); }
    pending.clear();
  };
  const socket = await new Promise((resolve, reject) => {
    const deadline = Date.now() + 15000;
    let next, retry, stopped = false;
    const finish = (error, connected) => {
      if (stopped) return;
      stopped = true; clearTimeout(retry); signal?.removeEventListener('abort', abort);
      error ? reject(error) : resolve(connected);
    };
    const abort = () => { next?.destroy(); finish(diagnostic('connect', { code: 'cancelled' })); };
    const attempt = () => {
      if (stopped) return;
      next = connect(socketPath);
      const onError = error => {
        next.destroy();
        if (signal?.aborted) return;
        if (['ENOENT', 'ECONNREFUSED'].includes(error.code) && Date.now() < deadline) retry = setTimeout(attempt, 20);
        else finish(diagnostic('connect', error));
      };
      next.once('error', onError);
      next.once('connect', () => { next.removeListener('error', onError); finish(undefined, next); });
    };
    signal?.addEventListener('abort', abort, { once: true });
    if (signal?.aborted) abort(); else attempt();
  });
  const send = frame => socket.write(JSON.stringify(frame) + '\n');
  const call = (method, params, sessionId) => new Promise((resolve, reject) => {
    if (failure || closed) { reject(failure ?? diagnostic(method)); return; }
    const id = `controller_${++serial}`;
    const timer = setTimeout(() => { pending.delete(id); reject(diagnostic(method)); }, 10000);
    pending.set(id, { operation: method, resolve, reject, timer });
    send({ id, method, params, ...(sessionId ? { sessionId } : {}) });
  });
  const reverse = async frame => {
    const p = frame.params;
    let result;
    if (frame.method === 'gateway.bind') {
      root ??= p.sessionId; assert.equal(root, p.sessionId);
      result = await gateway.call('bind', {}, root);
    } else {
      result = await gateway.call(frame.method, p, root);
      if (frame.method === 'producer.session') { sessions.set(p.ompSessionId, p); observed.sessions++; }
      if (frame.method === 'gateway.request.register') {
        references.set(result.requestReference, { owner: p.ompSessionId, facts: p.facts }); observed.registrations++;
      }
      if (frame.method === 'producer.compaction') {
        if (p.phase === 'begin') { brackets.set(p.ompSessionId, p.facts); observed.compactions++; }
        else brackets.delete(p.ompSessionId);
      }
    }
    send({ type: 'response', id: frame.id, ok: true, result });
  };
  socket.on('data', chunk => {
    try {
      buffer += chunk.toString(); assert.ok(Buffer.byteLength(buffer) <= 2 * 1024 * 1024);
      for (;;) {
        const at = buffer.indexOf('\n'); if (at < 0) break;
        const frame = JSON.parse(buffer.slice(0, at)); buffer = buffer.slice(at + 1);
        if (frame.type === 'response' && pending.has(frame.id)) {
          const item = pending.get(frame.id); pending.delete(frame.id); clearTimeout(item.timer);
          frame.ok ? item.resolve(frame.result) : item.reject(diagnostic(item.operation, frame.error));
        } else if (frame.type === 'request') {
          processing = processing.then(() => reverse(frame)).catch(error => { failBridge(error); socket.destroy(); });
        }
      }
    } catch (error) { failBridge(error); socket.destroy(); }
  });
  socket.on('error', failBridge);
  const abortTransport = () => { closed = true; failBridge({ code: 'cancelled' }); socket.destroy(); };
  socket.on('close', () => { closed = true; signal?.removeEventListener('abort', abortTransport); failBridge(); });
  signal?.addEventListener('abort', abortTransport, { once: true });
  if (signal?.aborted) abortTransport();
  try {
    const hello = await call('hello', { token: bootstrap });
    root = hello.sessionId;
    await call('gateway.ready', {}, root);
  } catch (error) { socket.destroy(); throw error; }
  return {
    observed,
    observe(body, headers) {
      if (failure) throw failure;
      const tag = body.noli_request;
      let turn;
      try { turn = JSON.parse(headers['x-codex-turn-metadata'] ?? '{}').session_id; } catch {}
      const producer = headers['x-noli-producer-session-id'] ?? turn;
      const session = tag?.session ?? (sessions.has(producer) ? producer : root);
      const registered = tag?.ref ? references.get(tag.ref) : undefined;
      const ownerSide = typeof producer === 'string' && producer.startsWith(session + ':side:');
      const purpose = ownerSide && brackets.has(session) ? 'compaction' : producer === session && registered ? registered.facts.requestClass : 'auxiliary';
      const clean = { ...body }; delete clean.noli_request;
      observed.admissions++;
      return { body: clean, purpose, session, provenance: { observerOnly: true, rustAuthority: true, ownerRegistered: sessions.has(session),
        tagRegistered: !!tag && sessions.has(tag.session), referenceOwned: registered?.owner === session, transportIsOwner: producer === session,
        transportIsOwnerSide: ownerSide, ownerBracketOpen: brackets.has(session) } };
    },
    close() { closed = true; signal?.removeEventListener('abort', abortTransport); failBridge(); socket.destroy(); },
    assertHealthy() { if (failure) throw failure; assert.equal(brackets.size, 0, 'Every real compaction bracket closed'); },
  };
}
