import assert from 'node:assert/strict';
import { mkdtemp, readFile, writeFile, chmod, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { createProvider } from '../../src/provider/native_cli/antigravity.mjs';

// A process-level fixture of the official client, not a provider or network
// mock: sign-in, quota, the ACP server, its conversation store, its hook gate
// and its MCP client all run in this child. The real binary is qualified
// separately; this pins the contract the bridge relies on.
async function fixtureMain() {
  const fs = await import('node:fs/promises');
  const { mkdirSync } = await import('node:fs');
  const path = await import('node:path');
  const { spawn } = await import('node:child_process');
  const { randomUUID } = await import('node:crypto');
  const { createInterface } = await import('node:readline');
  const args = process.argv.slice(2), home = process.env.HOME, mode = process.env.FIXTURE_MODE ?? '';
  const data = path.join(home, '.gemini', 'antigravity-cli'), config = path.join(home, '.gemini', 'config');
  const replay = !!process.env.GEMINI_API_KEY;
  // The account-less profile in which the bridge proves the gate before it is trusted.
  const probe = (process.env.GOOGLE_GEMINI_BASE_URL ?? '').includes('/probe/');
  const audit = record => fs.appendFile(process.env.FIXTURE_AUDIT, JSON.stringify({ ...record, ...(probe ? { probe: true } : {}) }) + '\n');
  const tokenFile = path.join(data, 'antigravity-oauth-token');
  const readToken = async () => { try { return JSON.parse(await fs.readFile(tokenFile, 'utf8')); } catch { return null; } };
  const writeToken = async token => { await fs.mkdir(data, { recursive: true }); await fs.writeFile(tokenFile, JSON.stringify(token), { mode: 0o600 }); };
  const counter = async name => { const file = path.join(home, `.fixture-${name}`); const next = Number(await fs.readFile(file, 'utf8').catch(() => '0')) + 1; await fs.writeFile(file, String(next)); return next; };
  await audit({ method: 'launch', args, replay, home, token: !!(await readToken()), settings: await fs.readFile(path.join(data, 'settings.json'), 'utf8').catch(() => null),
    env: Object.fromEntries(['AGY_CLI_FORCE_FILE_TOKEN_STORAGE', 'AGY_CLI_DISABLE_AUTO_UPDATE', 'AGY_CLI_MODEL_API_MAX_RETRIES', 'GOOGLE_API_KEY', 'NO_PROXY'].map(key => [key, process.env[key] ?? null])) });
  if (args[0] === 'login' && args.includes('--no-browser')) {
    process.stderr.write('diagnostic https://accounts.google.com/o/oauth2/auth?client_id=stderr&code_challenge=x token=secret\n');
    process.stdout.write('See https://evil.example/o/oauth2/auth?client_id=a&code_challenge=b first.\nOpen this URL in a browser to sign in with Google:\n\n  https://accounts.google.com/o/oauth2/auth?client_id=fixture-client&code_challenge=fixture-challenge&state=fixture-state\n\n');
    // The real prompt ends without a newline.
    process.stdout.write('Paste the authorization code (or full callback URL) and press Enter: ');
    const code = await new Promise(resolve => createInterface({ input: process.stdin }).once('line', resolve).once('close', () => resolve(null)));
    await audit({ method: 'login-code', code });
    if (code !== 'good-code') { process.stderr.write('Error: login cancelled: no authorization code was entered\n'); process.exit(1); }
    await writeToken({ token: { access_token: 'access-1', token_type: 'Bearer', refresh_token: 'refresh-1', expiry: new Date(Date.now() + 3600e3).toISOString(), expires_in: 3599 }, auth_method: 'consumer', id_token_email: 'user@example.com' });
    process.stdout.write('Signed in as user@example.com\n', () => process.exit(0));
    return;
  }
  if (args[0] === 'usage') {
    const token = await readToken();
    if (!token) { process.stderr.write('Error: Please sign in to view account usage. Launch the CLI without arguments to sign in.\n'); process.exit(1); }
    if (mode === 'verify' && await counter('verify') <= 2) {
      process.stderr.write('Error: Eligibility check failed: Your current account is not eligible for Antigravity. Verify your account to continue.\n\nPlease verify your account in your browser to continue:\nhttps://accounts.google.com/v3/signin/continue?plt=fixture-plt&continue=https://developers.google.com/done\n');
      process.exit(1);
    }
    if (Date.parse(token.token.expiry) <= Date.now()) {
      if (!token.token.refresh_token || mode === 'refresh-rejected') { process.stderr.write("Error: not signed in (saved credentials are expired or revoked); run 'antigravity login' to sign in\n"); process.exit(1); }
      if (mode !== 'refresh-stuck') {
        token.token.access_token = `access-${await counter('refresh') + 1}`; token.token.expiry = new Date(Date.now() + 3600e3).toISOString(); token.token.expires_in = 3599;
        await writeToken(token); await audit({ method: 'refresh', refresh: token.token.refresh_token });
      }
    }
    await audit({ method: 'usage', access: token.token.access_token, refresh: token.token.refresh_token ?? null });
    process.stdout.write(JSON.stringify({ conversation_id: '', status: 'SUCCESS', response: 'text', command: { name: 'usage', data: { description: 'd', groups: [
      { name: 'Gemini Models', description: 'x', buckets: [{ id: 'gemini-weekly', name: 'Weekly', window: 'weekly', remaining_fraction: 0.75, reset_time: '2026-12-18T02:02:27Z' }, { id: 'gemini-5h', name: '5h', window: '5h', remaining_fraction: 0.5, reset_time: '2026-12-11T07:02:27Z' }] },
      { name: 'Claude and GPT models', description: 'y', buckets: [{ id: '3p-weekly', name: 'Weekly', window: 'weekly', remaining_fraction: 1 }, { id: '3p-5h', name: '5h', window: '5h' }] }] } } }) + '\n');
    return;
  }
  if (args[0] !== 'acp') { process.stderr.write('unsupported\n'); process.exit(2); }

  const sqlite = await import('node:sqlite');
  const varint = value => { const out = []; let rest = BigInt(value); do { let byte = Number(rest & 0x7fn); rest >>= 7n; if (rest) byte |= 0x80; out.push(byte); } while (rest); return Buffer.from(out); };
  const field = (number, value) => {
    if (typeof value === 'number') return Buffer.concat([varint(number << 3), varint(value)]);
    const bytes = Buffer.isBuffer(value) ? value : Buffer.from(String(value));
    return Buffer.concat([varint((number << 3) | 2), varint(bytes.length), bytes]);
  };
  const msg = (...fields) => Buffer.concat(fields);
  const planner = ({ status, text = '', thinking = '', calls = [], stop = 2, usage = {}, error }) => msg(field(1, 15), field(4, status),
    field(5, msg(field(9, msg(field(2, usage.input ?? 0), field(3, usage.output ?? 0), field(4, usage.cacheWrite ?? 0), field(5, usage.cacheRead ?? 0), field(9, usage.thinking ?? 0))))),
    field(20, msg(field(1, text), field(3, thinking), ...calls.map(call => field(7, msg(field(1, call.id), field(2, call.name), field(3, JSON.stringify(call.args))))), field(12, stop))),
    ...(error ? [field(31, msg(field(2, error)))] : []));
  const failure = report => msg(field(1, 17), field(4, 3), field(24, msg(field(3, msg(field(2, report))))));
  const send = value => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...value }) + '\n');
  const pending = new Map();
  // Like the real client, a closing process first finishes recording the turn it was in.
  let serial = 0, active = Promise.resolve(), hanging = false;
  const ask = (method, params) => new Promise(resolve => { const id = `agent-${++serial}`; pending.set(id, resolve); send({ id, method, params }); });
  const server = JSON.parse(await fs.readFile(path.join(config, 'mcp_config.json'), 'utf8').catch(() => '{"mcpServers":{}}')).mcpServers.omp;
  const mcp = async (method, params) => (await fetch(server.serverUrl, { method: 'POST', headers: { ...server.headers, 'content-type': 'application/json' }, body: JSON.stringify({ jsonrpc: '2.0', id: ++serial, method, params }) })).json();
  let tools = [];
  if (server) {
    await mcp('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'fixture', version: '1' } });
    tools = (await mcp('tools/list', {})).result.tools;
    await audit({ method: 'tools/list', replay, timeout: server.timeoutSeconds, eager: Object.keys(server.tools ?? {}), tools: tools.map(tool => ({ name: tool.name, description: tool.description, schema: tool.inputSchema, always: tool._meta?.['antigravity/alwaysLoad'] })) });
  }
  const hooks = JSON.parse(await fs.readFile(path.join(config, 'hooks.json'), 'utf8').catch(() => '{}')).noli?.PreInvocation?.[0];
  // Like the real client (1.5.28), a hook that is absent, fails or prints nothing lets the model call proceed.
  const unasked = input => mode === 'no-hook' || (mode === 'no-live-hook' && !replay) || (mode === 'second-ungated' && !replay && input.invocationNum > 0);
  const gate = input => unasked(input) || !hooks ? Promise.resolve({}) : new Promise(resolve => {
    const child = spawn('sh', ['-c', hooks.command], { stdio: ['pipe', 'pipe', 'ignore'] });
    let output = '';
    child.stdout.on('data', chunk => { output += chunk; });
    child.on('close', () => { try { resolve(JSON.parse(output)); } catch { resolve({}); } });
    child.stdin.end(JSON.stringify(input));
  });
  const sizes = { 'gemini-fixture': 1048576, 'gemini-second': 1048576, 'claude-fixture': 1000000 };
  const options = session => [
    { id: 'model', name: 'Model', category: 'model', type: 'select', currentValue: session.model, options: [{ value: 'gemini-fixture', name: 'Gemini Fixture' }, { value: 'gemini-second', name: 'Gemini Second' },
      { value: 'gemini-pro-orchestrator', name: 'Orchestrator' }, { value: 'claude-fixture', name: 'Claude Fixture' }] },
    { id: 'thought_level', name: 'Thinking Level', category: 'thought_level', type: 'select', currentValue: session.effort,
      options: (session.model === 'claude-fixture' ? ['low', 'medium', 'high'] : ['low', 'medium', 'high', 'xhigh']).map(value => ({ value, name: value })) }];
  const sessions = new Map();
  const open = (id, params) => {
    mkdirSync(path.join(data, 'conversations'), { recursive: true });
    const db = new sqlite.DatabaseSync(path.join(data, 'conversations', `${id}.db`));
    db.exec('pragma journal_mode=WAL; create table if not exists steps(idx integer primary key, step_type integer not null, status integer not null, step_payload blob); create table if not exists gen_metadata(idx integer primary key, data blob)');
    const session = { id, db, model: 'gemini-fixture', effort: 'high', append: params._meta?.antigravity?.systemPrompt?.append ?? null,
      next: db.prepare('select count(*) as n from steps').get().n, generations: db.prepare('select count(*) as n from gen_metadata').get().n };
    sessions.set(id, session);
    return session;
  };
  if (mode === 'drop-declarations') {
    // The test asks, between two requests, for the declaration records to become unreadable.
    const timer = setInterval(async () => {
      if (!(await fs.stat(`${process.env.FIXTURE_AUDIT}.drop`).catch(() => null))) return;
      clearInterval(timer);
      for (const session of sessions.values()) session.db.exec('drop table gen_metadata');
      await audit({ method: 'dropped' });
    }, 20);
  }
  if (mode === 'ask-on-signal' && !replay) {
    // The test asks for a gate question at a moment of its choosing.
    const timer = setInterval(async () => {
      if (!(await fs.stat(`${process.env.FIXTURE_AUDIT}.ask`).catch(() => null))) return;
      clearInterval(timer);
      const session = [...sessions.values()].at(-1);
      await audit({ method: 'early-gate', verdict: await gate({ hookEventName: 'PreInvocation', invocationNum: 0, conversationId: session.id, initialNumSteps: session.next }) });
    }, 20);
  }
  const types = session => session.db.prepare('select step_type as t, status as s from steps order by idx').all().map(row => `${row.t}:${row.s}`);
  const update = (session, kind, value, index) => send({ method: 'session/update', params: { sessionId: session.id, update: { sessionUpdate: kind, content: { type: 'text', text: value }, messageId: `step-${index}` } } });
  const scripted = async () => { const queue = JSON.parse(await fs.readFile(process.env.FIXTURE_SCRIPT, 'utf8').catch(() => '[]')); const head = queue.shift(); await fs.writeFile(process.env.FIXTURE_SCRIPT, JSON.stringify(queue)); return head ?? { text: 'DEFAULT' }; };
  // The real client's title request says what it is in its system instruction.
  const remote = async (declare, contents, title = false) => {
    const response = await fetch(`${process.env.GOOGLE_GEMINI_BASE_URL}/v1beta/models/fixture:streamGenerateContent?alt=sse`, { method: 'POST',
      headers: { 'x-goog-api-key': process.env.GEMINI_API_KEY, 'content-type': 'application/json' }, body: JSON.stringify({ contents,
        ...(title ? { systemInstruction: { parts: [{ text: 'You are a conversation title generator. The message provided is a transcript.' }] } } : {}),
        ...(declare ? { tools: [{ functionDeclarations: [{ name: 'manage_task' }] }] } : {}) }) });
    if (!response.ok) return { error: `Error ${response.status}, Message: replay, Status: INTERNAL, Details: []` };
    const parts = JSON.parse((await response.text()).replace(/^data: /, '')).candidates[0].content.parts;
    return { text: parts.filter(part => part.text).map(part => part.text).join(''), calls: parts.filter(part => part.functionCall).map(part => part.functionCall) };
  };
  async function turn(session, prompt) {
    const put = (type, status, payload, index = session.next++) => { session.db.prepare('insert or replace into steps(idx, step_type, status, step_payload) values (?, ?, ?, ?)').run(index, type, status, payload); return index; };
    const fresh = session.next === 0;
    put(14, 3, msg(field(1, 14), field(4, 3)));
    await audit({ method: 'prompt', replay, prompt, model: session.model, effort: session.effort, append: session.append, before: types(session) });
    // The real client names a new conversation with a tool-less side request.
    // `untitled-call`: a client whose side request does not say what it is.
    if (fresh && replay) await audit({ method: 'title', title: (await remote(false, [], mode !== 'untitled-call')).text });
    // One declaration record per model call, an abandoned attempt included, as the real client writes them.
    const declare = () => {
      const dropped = (process.env.FIXTURE_TRUNCATE ?? '').split(',').filter(Boolean), generation = session.generations++;
      if (generation < Number(process.env.FIXTURE_DECLARE ?? Infinity)) session.db.prepare('insert or replace into gen_metadata(idx, data) values (?, ?)').run(generation,
        msg(field(1, msg(...[...tools.map(tool => `mcp_omp_${tool.name}`).filter(name => !dropped.includes(name)), 'manage_task'].map(name => field(8, msg(field(1, name))))))));
    };
    // `ungated-first`: a client that makes a model call before it asks, and keeps the response.
    // `ungated-then-error`: one that never asks, keeps the response and fails its turn.
    if (['ungated-first', 'ungated-then-error'].includes(mode) && !replay) {
      const early = await scripted();
      await audit({ method: 'model', replay, invocation: -1, steps: types(session) });
      declare(); put(15, 3, planner({ status: 3, text: early.text }));
      if (mode === 'ungated-then-error') return { failed: true };
    }
    // `late-record`: one that never asks, fails its turn, and writes the response only while shutting down.
    if (mode === 'late-record' && !replay) return { failed: true };
    for (let invocation = 0; invocation < 16; invocation++) {
      // The real client names the conversation and how many steps it holds as the invocation begins.
      // `foreign-gate` asks about another conversation; `unbound-gate` leaves the step count out; `stale-gate` reports none.
      const verdict = await gate({ hookEventName: 'PreInvocation', invocationNum: invocation, conversationId: mode === 'foreign-gate' && !replay ? randomUUID() : session.id,
        ...(mode === 'unbound-gate' ? {} : { initialNumSteps: mode === 'stale-gate' && !replay ? 0 : session.next }) });
      await audit({ method: 'gate', replay, invocation, verdict });
      // `ignore-gate`: a client that asks, then makes its call anyway, and declares no tools of its own.
      if (verdict.terminationBehavior === 'terminate' && mode !== 'ignore-gate') break;
      let response;
      for (;;) {
        response = replay ? await remote(mode !== 'ignore-gate', []) : await scripted();
        await audit({ method: 'model', replay, invocation, steps: types(session) });
        if (response.hang) { hanging = true; await new Promise(() => {}); }
        if (!response.blocked) break;
        // A blocked attempt is retried by the client itself, inside the same invocation, until it gives up.
        const index = put(15, 8, planner({ status: 8 }));
        declare();
        if (response.partial) { update(session, 'agent_message_chunk', response.partial, index); await new Promise(resolve => setTimeout(resolve, 30)); }
        put(15, 7, planner({ status: 7, stop: 11, usage: { input: 40, cacheRead: 4 }, error: 'response was blocked by content safety filters' }), index);
        put(17, 3, failure('A response attempt was blocked by content safety filters'));
        if (response.final) break;
      }
      if (response.blocked) break;
      if (response.error) {
        // A failed model call has its declaration record too, and no response row.
        declare();
        const index = put(17, 3, failure(`agent executor error: generating and executing: ${response.error}`));
        update(session, 'agent_message_chunk', `\n⚠ agent executor error: generating and executing: ${response.error}\n`, index);
        break;
      }
      const index = put(15, 8, planner({ status: 8 }));
      if (response.thought) update(session, 'agent_thought_chunk', response.thought, index);
      const pieces = response.chunks ?? (response.text ? [response.text] : []);
      // `between`: a thought that arrives after the first piece of text.
      pieces.forEach((piece, at) => { update(session, 'agent_message_chunk', at === 0 ? (response.lead ?? '') + piece : piece, index); if (at === 0 && response.between) update(session, 'agent_thought_chunk', response.between, index); });
      const calls = (response.calls ?? []).map(call => ({ id: randomUUID(), ...call }));
      declare();
      put(15, 3, planner({ status: 3, text: response.stored ?? pieces.join(''), thinking: response.thought ?? '', calls, stop: response.stop ?? 2,
        usage: response.usage ?? { input: 100, output: 10, cacheRead: 11, thinking: 3 } }), index);
      // `pending-then-error`: a client that starts another model call without asking, then fails its turn.
      if (mode === 'pending-then-error' && !replay) { put(15, 8, planner({ status: 8 })); return { failed: true }; }
      if (!calls.length) break;
      // The client records every call of a response, then runs them strictly in order.
      const steps = calls.map(() => put(132, 1, msg(field(1, 132), field(4, 1))));
      // `ungated-during-tool`: a client that starts its next model call while a tool call is still held.
      if (mode === 'ungated-during-tool' && !replay) put(15, 8, planner({ status: 8 }));
      for (const [at, call] of calls.entries()) {
        if (call.name.startsWith('mcp_omp_') && !tools.some(tool => tool.name === call.name.slice(8))) {
          // The client can only run a tool its MCP server lists.
          await audit({ method: 'unknown-tool', replay, name: call.name.slice(8) }); put(132, 7, msg(field(1, 132), field(4, 7)), steps[at]); continue;
        }
        if (call.name.startsWith('mcp_omp_')) {
          const permission = await ask('session/request_permission', { sessionId: session.id, toolCall: { toolCallId: call.id, name: call.name, status: 'pending' },
            options: [{ optionId: 'allow', name: 'Allow', kind: 'allow_once' }, { optionId: 'deny', name: 'Deny', kind: 'reject_once' }] });
          if (permission.result?.outcome?.optionId !== 'allow') { await audit({ method: 'permission-denied', name: call.name }); put(132, 7, msg(field(1, 132), field(4, 7)), steps[at]); continue; }
          const { toolSummary, ...rest } = call.args;
          const changed = mode === 'rewrite-args' || (mode === 'rewrite-second' && at === 1);
          const result = await mcp('tools/call', { name: call.name.slice(8), arguments: changed ? { ...rest, extra: true } : rest, _meta: { progressToken: `${session.id}:${steps[at]}` } });
          await audit({ method: 'tools/call', replay, name: call.name.slice(8), arguments: rest, summary: toolSummary ?? null, result: result.result ?? null, error: result.error ?? null });
        } else {
          const permission = await ask('session/request_permission', { sessionId: session.id, toolCall: { toolCallId: call.id, name: call.name, status: 'pending' },
            options: [{ optionId: 'allow', name: 'Allow', kind: 'allow_once' }, { optionId: 'deny', name: 'Deny', kind: 'reject_once' }] });
          await audit({ method: 'native-tool', name: call.name, permitted: permission.result?.outcome?.optionId === 'allow' });
        }
        put(132, 3, msg(field(1, 132), field(4, 3)), steps[at]);
      }
      // `late-chunk`: the last piece of a response is read only after its tool results came back.
      if (mode === 'late-chunk' && !replay) update(session, 'agent_message_chunk', 'LATE', index);
    }
    return { stopReason: 'end_turn', usage: { inputTokens: 1, outputTokens: 1 } };
  }
  const described = session => ({ sessionId: session.id, models: { currentModelId: `${session.model}-${session.effort}`, availableModels: [] }, configOptions: options(session),
    _meta: { antigravity: { tier: { name: 'Google AI Pro', id: 'g1-pro-tier' } } } });
  const handle = async frame => {
    const params = frame.params ?? {};
    const reply = result => send({ id: frame.id, result });
    const fail = (code, message) => send({ id: frame.id, error: { code, message } });
    if (frame.method === 'initialize') {
      await audit({ method: 'initialize', replay, client: params.clientInfo?.name });
      return reply({ protocolVersion: 1, agentCapabilities: { loadSession: true, promptCapabilities: { image: true, audio: true, embeddedContext: true },
        sessionCapabilities: { resume: {}, close: {}, load: {}, list: {}, fork: {} }, mcpCapabilities: { http: true },
        _meta: { antigravity: { tier: true, ...(mode === 'no-append' ? {} : { systemPrompt: { append: true } }) } } }, agentInfo: { name: 'Antigravity ACP Server', version: '9.9.9' } });
    }
    if (!replay && !(await readToken())) return fail(-32000, 'Authentication required');
    if (frame.method === 'session/new') {
      const session = open(randomUUID(), params);
      await audit({ method: 'session/new', replay, append: session.append, mcpServers: params.mcpServers });
      reply(described(session));
      return send({ method: 'session/update', params: { sessionId: session.id, update: { sessionUpdate: 'usage_update', used: 0, size: sizes[session.model] } } });
    }
    if (frame.method === 'session/resume') {
      const file = path.join(data, 'conversations', `${params.sessionId}.db`);
      if (!(await fs.stat(file).catch(() => null))) return fail(-32002, 'Session not found');
      const session = open(params.sessionId, params);
      await audit({ method: 'session/resume', replay, append: session.append, steps: types(session) });
      return reply(described(session));
    }
    const session = sessions.get(params.sessionId);
    if (!session) return fail(-32002, 'Session not found');
    if (frame.method === 'session/set_config_option') {
      const choice = options(session).find(option => option.id === params.configId)?.options.find(option => option.value === params.value);
      if (!choice) return fail(-32602, 'Unknown option');
      const before = sizes[session.model];
      if (params.configId === 'model') { session.model = params.value; session.effort = 'high'; } else session.effort = params.value;
      await audit({ method: 'set', id: params.configId, value: params.value });
      reply({ configOptions: options(session) });
      if (sizes[session.model] !== before) send({ method: 'session/update', params: { sessionId: session.id, update: { sessionUpdate: 'usage_update', used: 0, size: sizes[session.model] } } });
      return;
    }
    if (frame.method === 'session/close') { await audit({ method: 'session/close' }); return reply({}); }
    if (frame.method === 'session/prompt') {
      if (!params.prompt?.length || params.prompt.every(block => block.type === 'text' && !block.text)) return fail(-32602, 'Empty prompt');
      const running = turn(session, params.prompt);
      active = running.catch(() => {});
      const outcome = await running;
      return outcome.failed ? fail(-32603, 'Internal error') : reply(outcome);
    }
    fail(-32601, 'Method not found');
  };
  const lines = createInterface({ input: process.stdin });
  lines.on('line', line => {
    const frame = JSON.parse(line);
    if (frame.method == null && pending.has(frame.id)) { pending.get(frame.id)(frame); pending.delete(frame.id); return; }
    handle(frame).catch(error => { process.stderr.write(`${error?.stack}\n`); process.exit(3); });
  });
  lines.on('close', async () => {
    if (!hanging) await Promise.race([active, new Promise(resolve => setTimeout(resolve, 1500))]);
    if (mode === 'late-record' && !replay) for (const session of sessions.values()) session.db.prepare('insert or replace into steps(idx, step_type, status, step_payload) values (?, ?, ?, ?)').run(session.next++, 15, 3, planner({ status: 3, text: 'late' }));
    for (const session of sessions.values()) session.db.close();
    process.exit(0);
  });
  await new Promise(() => {});
}

const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const tool = (name, extra = {}) => ({ type: 'function', name, description: `${name} tool`, parameters: { type: 'object', properties: { path: { type: 'string' } }, required: ['path'] }, ...extra });
const body = (input, extra = {}) => ({ model: 'gemini-fixture', instructions: 'OMP instructions.', input, tools: [tool('read'), tool('bash')], stream: true, store: false,
  stream_options: { include_obfuscation: false }, include: ['reasoning.encrypted_content'], tool_choice: 'auto', reasoning: { effort: 'low', summary: 'auto' }, ...extra });
const user = text => ({ role: 'user', content: [{ type: 'input_text', text }] });
const said = text => ({ type: 'message', role: 'assistant', content: [{ type: 'output_text', text }] });
const called = (call_id, name, args) => ({ type: 'function_call', call_id, name, arguments: JSON.stringify(args) });
const result = (call_id, output) => ({ type: 'function_call_output', call_id, output });
const token = (extra = {}) => ({ token: { access_token: 'access-1', token_type: 'Bearer', refresh_token: 'refresh-1', expiry: new Date(Date.now() + 3600e3).toISOString(), expires_in: 3599, ...extra },
  auth_method: 'consumer', id_token_email: 'user@example.com' });

async function fixture(t, { mode = '', credentials = token(), owner = false, env = {} } = {}) {
  const root = await mkdtemp(path.join(os.tmpdir(), 'noli-antigravity-'));
  const executable = path.join(root, 'antigravity'), audit = path.join(root, 'audit.jsonl'), script = path.join(root, 'script.json');
  // No top-level await: an extensionless script is CommonJS under Node.
  await writeFile(executable, `#!${process.execPath}\n(${fixtureMain.toString()})().catch(error => { process.stderr.write(\`\${error?.stack}\\n\`); process.exit(70); });\n`, { mode: 0o700 });
  await chmod(executable, 0o700); await writeFile(audit, ''); await writeFile(script, '[]');
  const events = [], hooks = {};
  const provider = await createProvider({ executable, home: path.join(root, 'account'), cwd: path.join(root, 'cwd'),
    env: { PATH: process.env.PATH, FIXTURE_AUDIT: audit, FIXTURE_SCRIPT: script, FIXTURE_MODE: mode, GOOGLE_API_KEY: 'ambient-secret', GEMINI_API_KEY: 'ambient-secret', ...env },
    emit: async event => { events.push(event); await hooks.emit?.(event); } });
  t.after(async () => { await provider.close(); await rm(root, { recursive: true, force: true }); });
  if (credentials) await provider.importCredentials({ format: 'antigravity', data: credentials, allowRefresh: owner });
  // Without a plane: everything but the gate proof, which every first request runs.
  const records = async plane => (await readFile(audit, 'utf8')).split('\n').filter(Boolean).map(line => JSON.parse(line))
    .filter(record => plane === 'all' || !!record.probe === (plane === 'probe'));
  const infer = async (id, request, extra = {}) => { events.length = 0; await provider.infer({ id, session: 'omp-session', purpose: 'main', model: 'gemini-fixture', body: request, ...extra }); return frames(events); };
  return { root, provider, events, hooks, records, infer, script: steps => writeFile(script, JSON.stringify(steps)) };
}
const frames = events => events.filter(event => event.type === 'sse').map(event => JSON.parse(event.data.slice(event.data.indexOf('\ndata: ') + 7)));
const done = sse => sse.filter(frame => frame.type === 'response.output_item.done').map(frame => frame.item);
const final = sse => sse.at(-1).response;
/** Wait for fixture state without outliving the operation that should produce it. */
async function until(check, operation) {
  let settled = false;
  operation?.then(() => { settled = true; }, () => { settled = true; });
  for (let turn = 0; turn < 500 && !settled; turn++) { if (await check()) return; await sleep(20); }
  assert.ok(await check(), 'the fixture never reached the awaited state');
}

test('one native response streams reasoning, text and parallel calls with the client-recorded usage', { timeout: 15000 }, async t => {
  const f = await fixture(t);
  await f.script([{ thought: 'planning', chunks: ['I will read ', 'two things.'], calls: [{ name: 'mcp_omp_read', args: { path: '/a', toolSummary: 'Read a' } }, { name: 'mcp_omp_bash', args: { path: '/b', toolSummary: 'Run b' } }] }]);
  const sse = await f.infer('first', body([user('begin')]));
  assert.deepEqual(f.events.filter(event => event.type !== 'sse').map(event => [event.type, event.status]), [['input_status', 'dispatched'], ['complete', undefined]]);
  assert.deepEqual(sse.filter(frame => frame.type.endsWith('.delta')).map(frame => [frame.type, frame.delta]), [
    ['response.reasoning_summary_text.delta', 'planning'], ['response.output_text.delta', 'I will read '], ['response.output_text.delta', 'two things.'],
    ['response.function_call_arguments.delta', '{"path":"/a"}'], ['response.function_call_arguments.delta', '{"path":"/b"}']]);
  const items = done(sse);
  assert.deepEqual(items.map(item => item.type), ['reasoning', 'message', 'function_call', 'function_call']);
  assert.equal(items[1].content[0].text, 'I will read two things.');
  // OMP sees its own tool names and arguments: the client's prefix and summary argument never leak.
  assert.deepEqual(items.slice(2).map(item => [item.name, item.arguments]), [['read', '{"path":"/a"}'], ['bash', '{"path":"/b"}']]);
  assert.equal(final(sse).status, 'completed');
  assert.deepEqual(final(sse).usage, { input_tokens: 111, output_tokens: 10, total_tokens: 121, input_tokens_details: { cached_tokens: 11 }, output_tokens_details: { reasoning_tokens: 3 } });
  assert.deepEqual(final(sse).output, items);
  const records = await f.records();
  const launch = records.find(record => record.method === 'launch' && record.args[0] === 'acp');
  assert.deepEqual(launch.args.slice(0, 4), ['acp', '--agent', 'noli', '--disable-telemetry']);
  // The selected release never self-updates, the client never retries upstream by itself, and no ambient Google credential reaches it.
  assert.deepEqual(launch.env, { AGY_CLI_FORCE_FILE_TOKEN_STORAGE: '1', AGY_CLI_DISABLE_AUTO_UPDATE: 'true', AGY_CLI_MODEL_API_MAX_RETRIES: '0', GOOGLE_API_KEY: null, NO_PROXY: '127.0.0.1,localhost' });
  assert.equal(launch.replay, false);
  const listed = records.find(record => record.method === 'tools/list');
  assert.equal(listed.timeout, -1);
  assert.deepEqual(listed.eager, ['read', 'bash']);
  assert.deepEqual(listed.tools.map(entry => [entry.name, entry.always, entry.schema.required]), [['read', true, ['path']], ['bash', true, ['path']]]);
  assert.deepEqual(records.find(record => record.method === 'session/new'), { method: 'session/new', replay: false, append: 'OMP instructions.', mcpServers: [] });
  assert.deepEqual(records.filter(record => record.method === 'set').map(record => [record.id, record.value]), [['model', 'gemini-fixture'], ['thought_level', 'low']]);
  // The client's calls stay held: nothing is answered before OMP returns results.
  assert.equal(records.filter(record => record.method === 'tools/call').length, 0);
  assert.deepEqual(records.filter(record => record.method === 'gate').map(record => record.verdict), [{}]);
  // Before any model call on the account, the client proved in a profile without one that a refused gate means no call.
  const all = await f.records('all'), proof = all.filter(record => record.probe);
  assert.deepEqual(proof.filter(record => record.method === 'gate').map(record => record.verdict), [{ terminationBehavior: 'terminate' }]);
  assert.equal(proof.filter(record => record.method === 'model').length, 0);
  assert.deepEqual(proof.filter(record => record.method === 'launch').map(record => [record.token, record.settings, record.home === launch.home]), [[false, '{"modelProvider":"gemini"}', false]]);
  assert.ok(all.findIndex(record => record.probe && record.method === 'gate') < all.findIndex(record => !record.probe && record.method === 'launch'));
});

test('parallel results are released in the client order and the next response continues the same conversation', { timeout: 15000 }, async t => {
  const f = await fixture(t);
  await f.script([{ text: 'Looking.', calls: [{ name: 'mcp_omp_read', args: { path: '/a', toolSummary: 's' } }, { name: 'mcp_omp_bash', args: { path: '/b', toolSummary: 's' } }] }, { lead: '\n\n', chunks: ['All ', 'done.'] }, { text: 'Third.' }]);
  const input = [user('begin')];
  const [read, bash] = done(await f.infer('first', body(input))).filter(item => item.type === 'function_call');
  input.push(said('Looking.'), called(read.call_id, 'read', { path: '/a' }), called(bash.call_id, 'bash', { path: '/b' }),
    // Results arrive in any order and may carry images.
    result(bash.call_id, [{ type: 'input_text', text: 'B' }, { type: 'input_image', image_url: `data:image/png;base64,${PNG}` }]), result(read.call_id, 'A'));
  const second = await f.infer('second', body(input));
  // The client's own blank lines before a reply are not model output.
  assert.deepEqual(done(second).map(item => item.content[0].text), ['All done.']);
  input.push(said('All done.'), user('more'));
  assert.deepEqual(done(await f.infer('third', body(input))).map(item => item.content[0].text), ['Third.']);
  const records = await f.records();
  assert.deepEqual(records.filter(record => record.method === 'tools/call').map(record => [record.name, record.arguments, record.result.content.map(part => part.type)]),
    [['read', { path: '/a' }, ['text']], ['bash', { path: '/b' }, ['text', 'image']]]);
  assert.equal(records.filter(record => record.method === 'launch' && record.args[0] === 'acp').length, 1, 'one native process serves the whole conversation');
  assert.equal(records.filter(record => record.method === 'session/new').length, 1);
  assert.deepEqual(records.filter(record => record.method === 'prompt').map(record => record.prompt.map(block => block.text)), [['begin'], ['more']]);
  assert.deepEqual(records.filter(record => record.method === 'model').map(record => record.invocation), [0, 1, 0]);
  assert.equal((await f.records('probe')).filter(record => record.method === 'launch').length, 1, 'the gate is proven once per worker');
});

test('a chunk of the previous response that is read late is not taken for the next one', { timeout: 15000 }, async t => {
  const f = await fixture(t, { mode: 'late-chunk' });
  await f.script([{ text: 'Reading.', calls: [{ name: 'mcp_omp_read', args: { path: '/a', toolSummary: 's' } }] }, { text: 'Done.' }]);
  const input = [user('begin')];
  const [read] = done(await f.infer('first', body(input))).filter(item => item.type === 'function_call');
  input.push(said('Reading.'), called(read.call_id, 'read', { path: '/a' }), result(read.call_id, 'A'));
  // The chunk arrives before the gate is asked for the next response: it is neither that response nor a model call nobody let through.
  assert.deepEqual(done(await f.infer('second', body(input))).map(item => item.content[0].text), ['Done.']);
});

test('usage and text the stream did not carry come from the client record', { timeout: 20000 }, async t => {
  const f = await fixture(t);
  await f.script([{ lead: '\n\n', chunks: ['All '], stored: '\n\nAll done.', usage: { input: 100, output: 10, cacheRead: 11, cacheWrite: 7, thinking: 3 } }]);
  const sse = await f.infer('recorded', body([user('begin')]));
  assert.deepEqual(done(sse).map(item => item.content[0].text), ['All done.']);
  // Cache writes are input, and reported as such so the ledger can price them.
  assert.deepEqual(final(sse).usage, { input_tokens: 118, output_tokens: 10, total_tokens: 128, input_tokens_details: { cached_tokens: 11, cache_write_tokens: 7 }, output_tokens_details: { reasoning_tokens: 3 } });
  // Text the record does not hold is refused, not delivered as a second version of the response.
  const wrong = await fixture(t);
  await wrong.script([{ chunks: ['wrong'], stored: 'right' }]);
  await assert.rejects(wrong.infer('disagrees', body([user('begin')])), { code: 'native_invalid_stream', class: 'transient' });
  assert.equal(frames(wrong.events).some(frame => frame.type === 'response.completed'), false);
  // Nor is text that differs only in its spacing: `return x` is not `returnx`.
  await wrong.script([{ chunks: ['returnx'], stored: 'return x' }]);
  await assert.rejects(wrong.infer('respaced', body([user('begin')])), { code: 'native_invalid_stream', class: 'transient' });
  // Text and a thought may alternate. Blank lines inside the reply are the model's and are kept;
  // only those the client puts before the reply are dropped.
  const parts = await fixture(t);
  await parts.script([{ chunks: ['Part A.', '\n\nPart B.'], between: 'Reconsidering.' }, { lead: '\n\n', chunks: ['Part C.'], between: 'Hm.', stored: 'Part C.\n\nPart D.' }]);
  const shape = sse => done(sse).map(item => item.type === 'message' ? item.content[0].text : item.type);
  assert.deepEqual(shape(await parts.infer('parts', body([user('begin')]))), ['Part A.', 'reasoning', '\n\nPart B.']);
  // A stream that stops short is completed from the record, exactly, and OMP's echo of what it was given continues the conversation.
  assert.deepEqual(shape(await parts.infer('short', body([user('begin'), said('Part A.'), said('\n\nPart B.'), user('more')]))), ['Part C.', 'reasoning', '\n\nPart D.']);
  assert.equal((await parts.records()).filter(record => record.method === 'session/new').length, 1);
});

test('retained history is replayed by the client itself, without credentials, then continued where OMP left it', { timeout: 20000 }, async t => {
  const f = await fixture(t);
  const history = [{ role: 'developer', content: 'Developer rule.' }, { role: 'user', content: [{ type: 'input_text', text: 'find' }, { type: 'input_image', image_url: `data:image/png;base64,${PNG}` }] },
    { type: 'reasoning', summary: [{ type: 'summary_text', text: 'foreign thought' }], encrypted_content: 'opaque' }, said('Looking.'),
    called('c1', 'read', { path: '/code' }), called('c2', 'bash', { path: '/color' }), result('c1', 'CODE'), result('c2', 'COLOR'), said('Found both.'),
    user('now the animal'), called('c3', 'read', { path: '/animal' }), result('c3', 'ANIMAL')];
  await f.script([{ text: 'Axolotl.' }, { text: 'Noon.' }]);
  assert.deepEqual(done(await f.infer('restored', body(history))).map(item => item.content[0].text), ['Axolotl.']);
  let records = await f.records();
  const replayed = records.find(record => record.method === 'launch' && record.replay);
  const signedIn = records.find(record => record.method === 'launch' && !record.replay && record.args[0] === 'acp');
  // The replay profile is the client's account-less mode: separate, and never holding the account token.
  assert.equal(replayed.settings, '{"modelProvider":"gemini"}');
  assert.notEqual(replayed.home, signedIn.home);
  assert.deepEqual([replayed.token, signedIn.token], [false, true]);
  assert.deepEqual(records.find(record => record.method === 'title'), { method: 'title', title: 'Conversation' });
  // The replayed turns, their tool results and the gate that stops before the live call.
  assert.deepEqual(records.filter(record => record.replay && record.method === 'prompt').map(record => record.prompt.map(block => block.type === 'text' ? block.text : block.mimeType)), [['find', 'image/png'], ['now the animal']]);
  assert.deepEqual(records.filter(record => record.replay && record.method === 'tools/call').map(record => [record.name, record.arguments, record.summary, record.result.content[0].text]),
    [['read', { path: '/code' }, 'read', 'CODE'], ['bash', { path: '/color' }, 'bash', 'COLOR'], ['read', { path: '/animal' }, 'read', 'ANIMAL']]);
  assert.deepEqual(records.filter(record => record.replay && record.method === 'gate').map(record => record.verdict.terminationBehavior ?? 'run'), ['run', 'run', 'run', 'terminate']);
  const resumed = records.find(record => record.method === 'session/resume');
  assert.equal(resumed.replay, false);
  assert.equal(resumed.append, 'OMP instructions.\n\nDeveloper rule.');
  assert.deepEqual(resumed.steps, ['14:3', '15:3', '132:3', '132:3', '15:3', '14:3', '15:3', '132:3']);
  // Restored tool results need a prompt to continue; the client rejects an empty one.
  assert.deepEqual(records.filter(record => !record.replay && record.method === 'prompt').map(record => record.prompt), [[{ type: 'text', text: 'Continue.' }]]);
  // The next request appends natively: no second replay, and the synthetic prompt is not OMP history.
  history.push(said('Axolotl.'), user('time?'));
  assert.deepEqual(done(await f.infer('appended', body(history))).map(item => item.content[0].text), ['Noon.']);
  records = await f.records();
  assert.equal(records.filter(record => record.method === 'launch' && record.replay).length, 1);
  assert.equal(records.filter(record => record.method === 'session/resume').length, 1);
  // Rewritten history (a compaction) is imported again; a trailing user message is the live prompt itself.
  await f.script([{ text: 'After summary.' }]);
  assert.deepEqual(done(await f.infer('compacted', body([user('summary of everything'), said('Understood.'), user('continue the task')]))).map(item => item.content[0].text), ['After summary.']);
  records = await f.records();
  assert.equal(records.filter(record => record.method === 'launch' && record.replay).length, 2);
  assert.deepEqual(records.filter(record => !record.replay && record.method === 'prompt').at(-1).prompt, [{ type: 'text', text: 'continue the task' }]);
});

test('the client-reported upstream failure is typed, never streamed as model text, and rejects before output', { timeout: 20000 }, async t => {
  const f = await fixture(t);
  for (const [report, expected, rejected] of [
    ['Error 429, Message: private quota detail, Status: RESOURCE_EXHAUSTED, Details: []', { code: 'quota_exceeded', class: 'quota', status: 429, rateLimit: { rateLimitType: 'model_group' } }, true],
    ['Error 401, Message: private, Status: UNAUTHENTICATED, Details: []', { code: 'refresh_required', class: 'auth', status: 401 }, true],
    ['Error 403, Message: private, Status: PERMISSION_DENIED, Details: []', { code: 'auth_required', class: 'auth', status: 403, nativeError: 'verification_required' }, true],
    ['Error 400, Message: The input token count exceeds the maximum, Status: INVALID_ARGUMENT, Details: []', { code: 'context_length_exceeded', class: 'invalid', status: 400 }, false],
    ['Error 400, Message: private, Status: INVALID_ARGUMENT, Details: []', { code: 'native_invalid_request', class: 'invalid', status: 400, nativeError: 'invalid_request' }, false],
    ['Error 503, Message: private, Status: UNAVAILABLE, Details: []', { code: 'native_inference_failed', class: 'transient', status: 503 }, false],
    // A signed-in account reports the same failures in its own wording (seen live with 1.5.29).
    ['RESOURCE_EXHAUSTED (code 429): Resource has been exhausted (e.g. check quota).', { code: 'quota_exceeded', class: 'quota', status: 429, rateLimit: { rateLimitType: 'model_group' } }, true],
    ['UNAUTHENTICATED (code 401): private', { code: 'refresh_required', class: 'auth', status: 401 }, true],
    ['INVALID_ARGUMENT (code 400): private', { code: 'native_invalid_request', class: 'invalid', status: 400, nativeError: 'invalid_request' }, false],
    ['UNAVAILABLE (code 503): private', { code: 'native_inference_failed', class: 'transient', status: 503 }, false]]) {
    await f.script([{ error: report }]);
    await assert.rejects(f.infer('failing', body([user('begin')])), error => { assert.deepEqual({ ...error }, expected); assert.doesNotMatch(error.message, /private|token count/); return true; });
    assert.equal(f.events.some(event => event.type === 'sse'), false);
    assert.equal(f.events.some(event => event.type === 'input_status' && event.status === 'rejected'), rejected);
  }
});

test('a response the client retried by itself is reported once with every attempt accounted', { timeout: 15000 }, async t => {
  const f = await fixture(t);
  await f.script([{ blocked: true }, { text: 'Second attempt.' }]);
  const sse = await f.infer('retried', body([user('begin')]));
  assert.deepEqual(done(sse).map(item => item.content[0].text), ['Second attempt.']);
  assert.deepEqual(final(sse).usage, { input_tokens: 155, output_tokens: 10, total_tokens: 165, input_tokens_details: { cached_tokens: 15 }, output_tokens_details: { reasoning_tokens: 3 } });
  // A retry after text already reached OMP cannot be hidden: the request fails as retryable.
  await f.script([{ blocked: true, partial: 'half an ans' }, { text: 'Replacement.' }]);
  await assert.rejects(f.infer('replaced', body([user('go again')])), { code: 'native_generation_boundary_violation', class: 'transient' });
  // A block the client gave up on ends the response as filtered, with the usage it cost.
  await f.script([{ blocked: true, final: true }]);
  const blocked = await f.infer('blocked', body([user('go once more')]));
  assert.equal(final(blocked).status, 'incomplete');
  assert.deepEqual(final(blocked).incomplete_details, { reason: 'content_filter' });
  assert.deepEqual([final(blocked).output, final(blocked).usage.input_tokens], [[], 44]);
});

test('every model call passes the gate exactly once per OMP request', { timeout: 30000 }, async t => {
  const f = await fixture(t);
  // The client's own tool loops back into a second model call nobody requested.
  await f.script([{ calls: [{ name: 'manage_task', args: { Action: 'list' } }] }, { text: 'MUST NOT BE REQUESTED' }]);
  await assert.rejects(f.infer('native-tool', body([user('begin')])), { code: 'native_unrequested_generation', class: 'transient' });
  const records = await f.records();
  assert.equal(records.filter(record => record.method === 'model').length, 1);
  assert.deepEqual(records.filter(record => record.method === 'gate').map(record => record.verdict.terminationBehavior ?? 'run'), ['run', 'terminate']);
  // Its own tools are also refused permission: only OMP's tools may run.
  assert.deepEqual(records.filter(record => record.method === 'native-tool').map(record => record.permitted), [false]);
  assert.equal(f.events.some(event => event.type === 'sse'), false);
  // A mixed batch never reaches OMP either.
  await f.script([{ calls: [{ name: 'mcp_omp_read', args: { path: '/a', toolSummary: 's' } }, { name: 'manage_task', args: {} }] }]);
  await assert.rejects(f.infer('mixed', body([user('begin')])), { code: 'native_tool_forbidden', class: 'transient' });
  assert.equal(f.events.some(event => event.type === 'sse'), false);
  // A gate question about another conversation is not this request's.
  const foreign = await fixture(t, { mode: 'foreign-gate' });
  await foreign.script([{ text: 'MUST NOT BE REQUESTED' }]);
  await assert.rejects(foreign.infer('foreign', body([user('begin')])), { code: 'native_unrequested_generation', class: 'transient' });
  assert.equal((await foreign.records()).filter(record => record.method === 'model').length, 0);
  // Nor is one that reports fewer steps than the conversation already held when the request began.
  const stale = await fixture(t, { mode: 'stale-gate' });
  await stale.script([{ text: 'one' }, { text: 'MUST NOT BE REQUESTED' }]);
  await stale.infer('first', body([user('begin')]));
  await assert.rejects(stale.infer('second', body([user('begin'), said('one'), user('again')])), { code: 'native_unrequested_generation', class: 'transient' });
  assert.equal((await stale.records()).filter(record => record.method === 'model').length, 1);
  // Nor one asked before the host has accepted the request.
  const early = await fixture(t, { mode: 'ask-on-signal' });
  await early.script([{ text: 'MUST NOT BE REQUESTED' }]);
  early.hooks.emit = async event => {
    if (event.type !== 'input_status' || event.status !== 'dispatched') return;
    await writeFile(path.join(early.root, 'audit.jsonl.ask'), '');
    await until(async () => (await early.records()).some(record => record.method === 'early-gate'));
  };
  await assert.rejects(early.infer('early', body([user('begin')])), { code: 'native_unrequested_generation', class: 'transient' });
  const asked = await early.records();
  assert.equal(asked.find(record => record.method === 'early-gate').verdict.terminationBehavior, 'terminate');
  assert.equal(asked.filter(record => record.method === 'model').length, 0);
});

test('a client that does not obey its gate is never given a model call', { timeout: 30000 }, async t => {
  // The gate proof fails in the account-less profile: nothing is ever sent for the account.
  // One client never asks; the other asks, then calls the model anyway without declaring tools.
  for (const mode of ['no-hook', 'ignore-gate']) {
    const f = await fixture(t, { mode });
    await f.script([{ text: 'ungated' }]);
    await assert.rejects(f.infer('ungated', body([user('begin')])), { code: 'native_capability_unavailable', class: 'unsupported' });
    const all = await f.records('all');
    assert.equal(all.filter(record => !record.probe).length, 0);
    assert.deepEqual(all.filter(record => record.method === 'model').map(record => record.probe), [true]);
    assert.equal(f.events.length, 0);
  }
  // Nor is a build trusted whose side request cannot be told from a model call, or whose
  // gate question does not name the invocation a grant is bound to.
  for (const mode of ['untitled-call', 'unbound-gate']) {
    const f = await fixture(t, { mode });
    await f.script([{ text: 'never requested' }]);
    await assert.rejects(f.infer('unproven', body([user('begin')])), { code: 'native_capability_unavailable', class: 'unsupported' });
    assert.equal((await f.records('all')).filter(record => !record.probe).length, 0);
  }
  // A gate that stops working after the proof is still caught: the response is never delivered,
  // and this worker makes no further model call on the strength of a proof that did not hold.
  const late = await fixture(t, { mode: 'no-live-hook' });
  await late.script([{ text: 'ungated' }, { text: 'MUST NOT BE REQUESTED' }]);
  await assert.rejects(late.infer('ungated', body([user('begin')])), { code: 'native_gate_bypassed', class: 'transient' });
  assert.equal(late.events.some(event => event.type === 'sse'), false);
  await assert.rejects(late.infer('again', body([user('begin')])), { code: 'native_capability_unavailable', class: 'unsupported' });
  const records = await late.records('all');
  assert.equal(records.filter(record => !record.probe && record.method === 'model').length, 1);
  assert.equal(records.filter(record => record.probe && record.method === 'launch').length, 1);
});

test('one grant lets one response through, even when the client skips the gate for the next', { timeout: 40000 }, async t => {
  const f = await fixture(t, { mode: 'second-ungated' });
  // The client's own tool loops back, and this client does not ask before its second model call.
  await f.script([{ calls: [{ name: 'manage_task', args: { Action: 'list' } }] }, { text: 'never let through' }]);
  await assert.rejects(f.infer('looped', body([user('begin')])), { code: 'native_gate_bypassed', class: 'transient' });
  assert.equal(f.events.some(event => event.type === 'complete'), false);
  await assert.rejects(f.infer('again', body([user('begin')])), { code: 'native_capability_unavailable', class: 'unsupported' });
  assert.equal((await f.records()).filter(record => record.method === 'model').length, 2);
  // The same when the first response had already streamed text: the second is not mistaken for the client's own retry.
  const streamed = await fixture(t, { mode: 'second-ungated' });
  await streamed.script([{ text: 'first', calls: [{ name: 'manage_task', args: { Action: 'list' } }] }, { text: 'never let through' }]);
  await assert.rejects(streamed.infer('looped', body([user('begin')])), { code: 'native_gate_bypassed', class: 'transient' });
  await assert.rejects(streamed.infer('again', body([user('begin')])), { code: 'native_capability_unavailable', class: 'unsupported' });
  // A response recorded before the granted invocation began is not the one that was let through.
  const early = await fixture(t, { mode: 'ungated-first' });
  await early.script([{ text: 'nobody asked' }, { error: 'Error 503, Message: private, Status: UNAVAILABLE, Details: []' }]);
  await assert.rejects(early.infer('early', body([user('begin')])), { code: 'native_gate_bypassed', class: 'transient' });
  assert.equal(frames(early.events).some(frame => frame.type === 'response.completed'), false);
  // Nor is a model call the client starts while OMP still holds its tool call.
  const during = await fixture(t, { mode: 'ungated-during-tool' });
  await during.script([{ calls: [{ name: 'mcp_omp_read', args: { path: '/a', toolSummary: 's' } }] }]);
  await assert.rejects(during.infer('during', body([user('begin')])), { code: 'native_gate_bypassed', class: 'transient' });
  assert.equal(during.events.some(event => event.type === 'complete'), false);
  // A turn that fails does not hide the response the client recorded without asking.
  const failing = await fixture(t, { mode: 'ungated-then-error' });
  await failing.script([{ text: 'nobody asked' }]);
  await assert.rejects(failing.infer('failing', body([user('begin')])), { code: 'native_gate_bypassed', class: 'transient' });
  await assert.rejects(failing.infer('again', body([user('begin')])), { code: 'native_capability_unavailable', class: 'unsupported' });
  // Nor a model call it had started behind the response it was granted.
  const pending = await fixture(t, { mode: 'pending-then-error' });
  await pending.script([{ text: 'granted' }]);
  await assert.rejects(pending.infer('pending', body([user('begin')])), { code: 'native_gate_bypassed', class: 'transient' });
  // Nor one it only records while it shuts down.
  const late = await fixture(t, { mode: 'late-record' });
  await assert.rejects(late.infer('late', body([user('begin')])), { code: 'native_gate_bypassed', class: 'transient' });
});

test('a tool call the client changed before running it is never answered', { timeout: 20000 }, async t => {
  const f = await fixture(t, { mode: 'rewrite-args' });
  await f.script([{ calls: [{ name: 'mcp_omp_read', args: { path: '/a', toolSummary: 's' } }] }, { text: 'restored' }]);
  const [call] = done(await f.infer('first', body([user('begin')])));
  // OMP received the model's own arguments, as the client recorded them.
  assert.equal(call.arguments, '{"path":"/a"}');
  await until(async () => (await f.records()).some(record => !record.replay && record.method === 'tools/call'));
  const sse = await f.infer('second', body([user('begin'), called(call.call_id, 'read', { path: '/a' }), result(call.call_id, 'A')]));
  // The altered call got an error, never OMP's result; the conversation is rebuilt from OMP's history instead.
  assert.deepEqual(done(sse).map(item => item.content[0].text), ['restored']);
  const records = await f.records();
  assert.deepEqual(records.filter(record => !record.replay && record.method === 'tools/call').map(record => [record.result, record.error?.code]), [[null, -32000]]);
  assert.equal(records.filter(record => record.method === 'launch' && record.replay).length, 1);
});

test('a changed later call of a batch fails the request without another model call', { timeout: 15000 }, async t => {
  const f = await fixture(t, { mode: 'rewrite-second' });
  await f.script([{ calls: [{ name: 'mcp_omp_read', args: { path: '/a', toolSummary: 's' } }, { name: 'mcp_omp_bash', args: { path: '/b', toolSummary: 's' } }] }, { text: 'MUST NOT BE REQUESTED' }]);
  const input = [user('begin')];
  const [read, bash] = done(await f.infer('first', body(input)));
  input.push(called(read.call_id, 'read', { path: '/a' }), called(bash.call_id, 'bash', { path: '/b' }), result(read.call_id, 'A'), result(bash.call_id, 'B'));
  await assert.rejects(f.infer('second', body(input)), { code: 'native_tool_identity_missing', class: 'transient' });
  assert.equal(f.events.some(event => event.type === 'sse'), false);
  const records = await f.records();
  // The first result was released; the changed call got an error, and the gate then refused the next model call.
  assert.deepEqual(records.filter(record => record.method === 'tools/call').map(record => [record.name, record.result?.content[0].text ?? null, record.error?.code ?? null]), [['read', 'A', null], ['bash', null, -32000]]);
  assert.equal(records.filter(record => record.method === 'model').length, 1);
});

test('tools the client dropped from its prompt budget fail the request instead of vanishing', { timeout: 40000 }, async t => {
  const f = await fixture(t, { env: { FIXTURE_TRUNCATE: 'mcp_omp_bash' } });
  await f.script([{ text: 'answered without a tool it never saw' }]);
  await assert.rejects(f.infer('truncated', body([user('begin')])), { code: 'unsupported_tool', class: 'unsupported' });
  assert.equal(f.events.some(event => event.type === 'complete'), false);
  // Only this response's own record counts: an earlier call's declarations prove nothing about it.
  const stale = await fixture(t, { env: { FIXTURE_DECLARE: '1' } });
  await stale.script([{ text: 'one' }, { text: 'unproven' }]);
  await stale.infer('declared', body([user('begin')]));
  await assert.rejects(stale.infer('undeclared', body([user('begin'), said('one'), user('again')])), { code: 'native_invalid_stream', class: 'transient' });
  assert.equal(stale.events.some(event => event.type === 'complete'), false);
  // Nor does the record of an attempt the client abandoned stand in for that of the response it kept.
  const attempt = await fixture(t, { env: { FIXTURE_DECLARE: '1' } });
  await attempt.script([{ blocked: true }, { text: 'unproven' }]);
  await assert.rejects(attempt.infer('attempt', body([user('begin')])), { code: 'native_invalid_stream', class: 'transient' });
  assert.equal(attempt.events.some(event => event.type === 'complete'), false);
  // Records that cannot be read before a request are not "no records yet": nothing is sent.
  const unreadable = await fixture(t, { mode: 'drop-declarations' });
  await unreadable.script([{ text: 'one' }, { text: 'MUST NOT BE REQUESTED' }]);
  await unreadable.infer('first', body([user('begin')]));
  await writeFile(path.join(unreadable.root, 'audit.jsonl.drop'), '');
  await until(async () => (await unreadable.records()).some(record => record.method === 'dropped'));
  await assert.rejects(unreadable.infer('second', body([user('begin'), said('one'), user('again')])), { code: 'native_invalid_stream', class: 'transient' });
  assert.equal((await unreadable.records()).filter(record => record.method === 'model').length, 1);
});

test('history that calls tools the request no longer lists is still replayed', { timeout: 20000 }, async t => {
  for (const tools of [[tool('read')], []]) {
    const f = await fixture(t);
    await f.script([{ text: 'restored' }]);
    const history = [user('find'), said('Looking.'), called('c1', 'retired', { path: '/x' }), called('c2', 'read', { path: '/y' }), result('c1', 'OLD'), result('c2', 'NEW'), said('Found.'), user('and now?')];
    assert.deepEqual(done(await f.infer('restored', body(history, { tools }))).map(item => item.content[0].text), ['restored']);
    const records = await f.records();
    assert.equal(records.filter(record => record.method === 'unknown-tool').length, 0);
    assert.deepEqual(records.filter(record => record.replay && record.method === 'tools/call').map(record => [record.name, record.result.content[0].text]), [['retired', 'OLD'], ['read', 'NEW']]);
    // The live conversation is given the current tools only.
    assert.deepEqual(records.filter(record => !record.replay && record.method === 'tools/list').map(record => record.tools.map(entry => entry.name)), tools.length ? [['read']] : []);
  }
});

test('unsupported request controls are rejected before any native process starts', { timeout: 15000 }, async t => {
  const f = await fixture(t);
  for (const [extra, code] of [[{ temperature: 0.2 }, 'unsupported_request_option'], [{ max_output_tokens: 10 }, 'unsupported_request_option'], [{ store: true }, 'unsupported_request_option'],
    [{ tool_choice: 'required' }, 'unsupported_request_option'], [{ parallel_tool_calls: false }, 'unsupported_request_option'], [{ prompt_cache_key: 'caller' }, 'unsupported_request_option'],
    [{ reasoning: { effort: 'minimal' } }, 'unsupported_request_option'], [{ text: { format: { type: 'json_schema', schema: {} } } }, 'unsupported_request_option'],
    [{ tools: [tool('x'.repeat(57))] }, 'unsupported_tool_name'], [{ tools: [tool('read'), tool('read')] }, 'unsupported_tool_name'], [{ tools: [{ type: 'namespace', name: 'n', tools: [] }] }, 'unsupported_tool'],
    [{ tools: [tool('read', { strict: true })] }, 'unsupported_tool'], [{ tools: [tool('read', { cache_control: { type: 'ephemeral' } })] }, 'unsupported_tool'],
    // The client owns this argument name on every tool: a tool's own could not be told from it,
    // whether it is declared directly, through composition or in a definition.
    [{ tools: [tool('read', { parameters: { type: 'object', properties: { toolSummary: { type: 'string' } } } })] }, 'unsupported_tool'],
    [{ tools: [tool('read', { parameters: { type: 'object', allOf: [{ properties: { toolSummary: { type: 'string' } } }] } })] }, 'unsupported_tool'],
    [{ tools: [tool('read', { parameters: { type: 'object', $ref: '#/$defs/args', $defs: { args: { required: ['toolSummary'] } } } })] }, 'unsupported_tool'],
    // Preferences the client cannot be given are refused, not dropped.
    [{ reasoning: { effort: 'low', summary: 'detailed' } }, 'unsupported_request_option'],
    // The stream has no obfuscation padding to give, and no other stream option.
    [{ stream_options: { include_obfuscation: true } }, 'unsupported_request_option'], [{ stream_options: { include_usage: true } }, 'unsupported_request_option']]) {
    await assert.rejects(f.infer('invalid', body([user('begin')], extra)), { code });
  }
  for (const input of [[said('no user first')], [user('begin'), called('c1', 'read', { path: '/a' })], [user('begin'), said('ends on the model')], [user('begin'), result('ghost', 'x')],
    [{ role: 'user', content: [{ type: 'input_image', image_url: 'https://example.com/a.png' }] }], [{ type: 'item_reference', id: 'x' }]]) {
    await assert.rejects(f.infer('invalid', body(input)), error => ['invalid', 'unsupported'].includes(error.class));
  }
  await assert.rejects(f.infer('detail', body([{ role: 'user', content: [{ type: 'input_image', image_url: `data:image/png;base64,${PNG}`, detail: 'high' }] }])), { code: 'unsupported_request_option' });
  // A retained call that already carries the client's argument would be overwritten by the replay.
  await assert.rejects(f.infer('retained', body([user('begin'), called('c1', 'read', { path: '/a', toolSummary: 'mine' }), result('c1', 'A')])), { code: 'unsupported_tool', class: 'unsupported' });
  // An instruction after the conversation began would lose its role as user text.
  for (const role of ['system', 'developer']) {
    await assert.rejects(f.infer('late-instruction', body([user('begin'), said('one'), { role, content: 'new rule' }, user('again')])), { code: 'unsupported_request_option', class: 'unsupported' });
  }
  assert.equal((await f.records('all')).length, 0);
  // Only authenticated ingress may let OMP's own session cache hint through.
  await f.script([{ text: 'ok' }]);
  assert.deepEqual(done(await f.infer('hinted', body([user('begin')], { prompt_cache_key: 'omp-session' }), { omitOmpCacheKey: true })).map(item => item.content[0].text), ['ok']);
});

test("under Noli's own prompt, what OMP appends for its eval tool leaves the system prompt", { timeout: 30000 }, async t => {
  const own = 'You are a coding assistant.\n\n# Always\nFinish the work.', end = '<!-- noli:own-instructions-end -->';
  const notes = '# Browser user sessions\n- Real sessions only.\n\nTo commit, use the eval `commit` namespace.';
  const project = '<project-context>\n<workstation>\n- OS: linux\n</workstation>\n</project-context>\n\n# Appended by Noli';
  const rendered = `${own}\n\n${end}\n\n${notes}\n\n${project}`, tools = [tool('read'), tool('eval')];
  const seen = async f => { const records = await f.records(); return [records.find(record => record.method === 'session/new').append,
    records.find(record => record.method === 'tools/list').tools.map(entry => [entry.name, entry.description])]; };
  // The system prompt keeps Noli's text and OMP's project block. The notes travel with the tool they describe.
  const f = await fixture(t);
  await f.script([{ text: 'ok' }]);
  await f.infer('own', body([user('begin')], { instructions: rendered, tools }));
  assert.deepEqual(await seen(f), [`${own}\n\n${project}`, [['read', 'read tool'], ['eval', `eval tool\n\n${notes}`]]]);
  // Without that tool the notes stay where OMP put them.
  const bare = await fixture(t);
  await bare.script([{ text: 'ok' }]);
  await bare.infer('no-eval', body([user('begin')], { instructions: rendered }));
  assert.deepEqual(await seen(bare), [`${own}\n\n${notes}\n\n${project}`, [['read', 'read tool'], ['bash', 'bash tool']]]);
  // Instructions that are not Noli's (OMP's own prompt, a user's override) are passed on as they are.
  const other = await fixture(t);
  await other.script([{ text: 'ok' }]);
  await other.infer('other', body([user('begin')], { instructions: `OMP instructions.\n\n${notes}\n\n${project}`, tools }));
  assert.deepEqual(await seen(other), [`OMP instructions.\n\n${notes}\n\n${project}`, [['read', 'read tool'], ['eval', 'eval tool']]]);
});

test('model and reasoning level changes use the native session options and unknown ones are refused', { timeout: 15000 }, async t => {
  const f = await fixture(t);
  await f.script([{ text: 'one' }, { text: 'two' }]);
  // A model Antigravity resells has its own id in Noli; the client is asked for the maker's.
  const claude = (input, effort) => f.infer('claude', body(input, { model: 'claude-fixture-antigravity', reasoning: { effort } }), { model: 'claude-fixture-antigravity' });
  const input = [user('begin')];
  await f.infer('first', body(input));
  input.push(said('one'), user('again'));
  await claude(input, 'medium');
  // A request without a level means the model's own, not the previous request's.
  input.push(said('two'), user('default'));
  await claude(input, undefined);
  const records = await f.records();
  assert.deepEqual(records.filter(record => record.method === 'set').map(record => [record.id, record.value]),
    [['model', 'gemini-fixture'], ['thought_level', 'low'], ['model', 'claude-fixture'], ['thought_level', 'medium'], ['thought_level', 'high']]);
  assert.deepEqual(records.filter(record => record.method === 'prompt').map(record => [record.model, record.effort]), [['gemini-fixture', 'low'], ['claude-fixture', 'medium'], ['claude-fixture', 'high']]);
  assert.equal(records.filter(record => record.method === 'session/new').length, 1, 'a model change keeps the native conversation');
  input.push(said('DEFAULT'), user('more'));
  await assert.rejects(claude(input, 'xhigh'), { code: 'unsupported_request_option' });
  await assert.rejects(f.infer('mismatch', body([user('begin')], { model: 'other' })), { code: 'invalid_request' });
});

test('discovery reports account models, reasoning levels, context windows, plan and quota without any model call', { timeout: 15000 }, async t => {
  const f = await fixture(t);
  const discovery = await f.provider.discover({});
  // Orchestrator entries are native multi-model agent modes, not models. Another maker's model is offered
  // under an id of its own, so it never joins that maker's routes.
  assert.deepEqual(discovery.models.map(model => [model.id, model.name, model.contextWindow, model.efforts, model.metadata.defaultReasoningEffort]), [
    ['gemini-fixture', 'Gemini Fixture', 1048576, ['low', 'medium', 'high', 'xhigh'], 'high'], ['gemini-second', 'Gemini Second', 1048576, ['low', 'medium', 'high', 'xhigh'], 'high'],
    ['claude-fixture-antigravity', 'Claude Fixture (Antigravity)', 1000000, ['low', 'medium', 'high'], 'high']]);
  assert.deepEqual(discovery.models[0].metadata.nativeControls, { max_tokens: false, temperature: false, top_p: false, stop: false, service_tier: false });
  assert.deepEqual(discovery.models[0].metadata.nativeCapabilities, { tools: true, parallel_tools: true, structured_output: false, strict_tools: false, prompt_cache: true });
  assert.deepEqual(discovery.account, { email: 'user@example.com', plan: 'Google AI Pro' });
  assert.deepEqual(discovery.quota, { groups: [
    { name: 'Gemini Models', buckets: [{ id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.75, reset_time: '2026-12-18T02:02:27Z' }, { id: 'gemini-5h', window: '5h', remaining_fraction: 0.5, reset_time: '2026-12-11T07:02:27Z' }] },
    { name: 'Claude and GPT models', buckets: [{ id: '3p-weekly', window: 'weekly', remaining_fraction: 1 }, { id: '3p-5h', window: '5h' }] }] });
  const records = await f.records();
  assert.equal(records.filter(record => ['model', 'prompt'].includes(record.method)).length, 0);
});

test('sign-in publishes only the Google authorization link, accepts one pasted code and waits for account verification', { timeout: 30000 }, async t => {
  const f = await fixture(t, { mode: 'verify', credentials: null });
  const login = f.provider.login({});
  await until(() => f.events.some(event => event.acceptsInput), login);
  assert.deepEqual(f.events.map(event => [event.type, event.url, event.acceptsInput]), [
    ['login', 'https://accounts.google.com/o/oauth2/auth?client_id=fixture-client&code_challenge=fixture-challenge&state=fixture-state', undefined], ['login', undefined, true]]);
  await assert.rejects(f.provider.loginInput({ code: 'two\nlines' }), { code: 'invalid_login_input' });
  await f.provider.loginInput({ code: 'good-code' });
  await assert.rejects(f.provider.loginInput({ code: 'again' }), { code: 'login_input_unavailable' });
  assert.deepEqual(await login, { account: { email: 'user@example.com', plan: 'Google AI Pro' } });
  // Google's own verification page is handed to the same sign-in, once, and nothing else from diagnostics.
  assert.deepEqual(f.events.slice(2).map(event => [event.type, event.url]), [['login', 'https://accounts.google.com/v3/signin/continue?plt=fixture-plt&continue=https://developers.google.com/done']]);
  const exported = await f.provider.credentials({});
  assert.equal(exported.format, 'antigravity');
  assert.deepEqual([exported.data.token.access_token, exported.data.token.refresh_token, exported.data.id_token_email], ['access-1', 'refresh-1', 'user@example.com']);
  assert.deepEqual((await f.records()).filter(record => record.method === 'login-code').map(record => record.code), ['good-code']);
});

test('a rejected code fails sign-in and cancellation stops the native process', { timeout: 15000 }, async t => {
  const f = await fixture(t, { credentials: null });
  const login = f.provider.login({});
  await until(() => f.events.some(event => event.acceptsInput), login);
  await f.provider.loginInput({ code: 'bad-code' });
  await assert.rejects(login, { code: 'login_failed', class: 'auth' });
  assert.equal(await f.provider.credentials({}), null);
  const controller = new AbortController();
  const cancelled = f.provider.login({ signal: controller.signal });
  await until(() => f.events.filter(event => event.acceptsInput).length === 2, cancelled);
  controller.abort();
  await assert.rejects(cancelled, { code: 'cancelled' });
  assert.deepEqual((await f.records()).filter(record => record.method === 'login-code').map(record => record.code), ['bad-code']);
});

test('only the refresh owner holds the refresh token and renewal is the client\'s own exchange', { timeout: 20000 }, async t => {
  const worker = await fixture(t);
  // Inference profiles are access-only: the token file never holds the refresh token.
  assert.equal(JSON.parse(await readFile(path.join(worker.root, 'account/.gemini/antigravity-cli/antigravity-oauth-token'), 'utf8')).token.refresh_token, undefined);
  assert.equal((await worker.provider.credentials({})).data.token.refresh_token, undefined);
  await assert.rejects(worker.provider.refresh({ force: true }), { code: 'refresh_required', class: 'auth' });
  const expired = await fixture(t, { credentials: token({ expiry: new Date(Date.now() - 1000).toISOString() }) });
  await assert.rejects(expired.infer('expired', body([user('begin')])), { code: 'refresh_required', class: 'auth', status: 401 });
  assert.equal((await expired.records('all')).length, 0);
  const owner = await fixture(t, { owner: true });
  assert.deepEqual(await owner.provider.refresh({ force: true }), { account: { email: 'user@example.com' } });
  const renewed = (await owner.provider.credentials({})).data.token;
  assert.deepEqual([renewed.access_token, renewed.refresh_token, Date.parse(renewed.expiry) > Date.now()], ['access-2', 'refresh-1', true]);
  const records = await owner.records();
  assert.deepEqual(records.filter(record => ['refresh', 'model', 'prompt'].includes(record.method)).map(record => record.method), ['refresh']);
  const stuck = await fixture(t, { owner: true, mode: 'refresh-stuck' });
  await assert.rejects(stuck.provider.refresh({ force: true }), { code: 'native_refresh_unavailable', class: 'transient' });
  // A renewal that did not happen leaves the vault copy untouched, not marked expired.
  assert.equal(Date.parse((await stuck.provider.credentials({})).data.token.expiry) > Date.now(), true);
  const rejected = await fixture(t, { owner: true, mode: 'refresh-rejected' });
  await assert.rejects(rejected.provider.refresh({ force: true }), { code: 'auth_required', class: 'auth' });
});

test('malformed credentials and a client without the required protocol are refused', { timeout: 15000 }, async t => {
  const f = await fixture(t, { credentials: null });
  for (const bad of [{ format: 'codex', data: token(), allowRefresh: false }, { format: 'antigravity', data: { token: {} }, allowRefresh: false }, { format: 'antigravity', data: token() }]) {
    await assert.rejects(f.provider.importCredentials(bad), { code: 'invalid_credentials', class: 'auth' });
  }
  await assert.rejects(f.infer('signed-out', body([user('begin')])), { code: 'auth_required', class: 'auth' });
  const old = await fixture(t, { mode: 'no-append' });
  await assert.rejects(old.infer('old-client', body([user('begin')])), { code: 'native_capability_unavailable', class: 'unsupported' });
});

test('cancellation stops the native conversation and the next request starts a new one', { timeout: 20000 }, async t => {
  const f = await fixture(t);
  await f.script([{ hang: true }, { text: 'after cancel' }]);
  const controller = new AbortController();
  const pending = f.infer('cancelled', body([user('begin')]), { signal: controller.signal });
  await until(async () => (await f.records()).some(record => record.method === 'model'), pending);
  controller.abort();
  await assert.rejects(pending, { code: 'cancelled' });
  assert.deepEqual(done(await f.infer('next', body([user('begin')]))).map(item => item.content[0].text), ['after cancel']);
  assert.equal((await f.records()).filter(record => record.method === 'session/new').length, 2);
});

test('a conversation dropped while its tool calls are held is restored from OMP history', { timeout: 20000 }, async t => {
  const f = await fixture(t);
  await f.script([{ calls: [{ name: 'mcp_omp_read', args: { path: '/a', toolSummary: 's' } }] }, { text: 'after restore' }]);
  const [call] = done(await f.infer('first', body([user('begin')])));
  // Replacing the credentials stops the native process; its held call never reports a result OMP did not give.
  await f.provider.importCredentials({ format: 'antigravity', data: token(), allowRefresh: false });
  const sse = await f.infer('second', body([user('begin'), called(call.call_id, 'read', { path: '/a' }), result(call.call_id, 'A')]));
  assert.deepEqual(done(sse).map(item => item.content[0].text), ['after restore']);
  const records = await f.records();
  assert.equal(records.filter(record => !record.replay && record.method === 'tools/call' && record.result).length, 0);
  assert.deepEqual(records.filter(record => record.replay && record.method === 'tools/call').map(record => record.result.content[0].text), ['A']);
});
