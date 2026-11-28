import assert from 'node:assert/strict';
import { mkdtemp, readFile, writeFile, chmod, rm, stat } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { connect } from 'node:net';
import { createProvider } from '../../src/provider/native_cli/codex.mjs';

// A process-level JSONL fixture, not a provider/network mock. Every response,
// callback, history item, quota, and credential mutation comes from this child.
// The driver separately qualifies the same contract with the official client.
async function fixtureMain() {
  const fs = await import('node:fs/promises');
  const { createServer } = await import('node:net');
  const { createInterface } = await import('node:readline');
  const path = await import('node:path');
  const args = process.argv.slice(2), mode = process.env.FIXTURE_MODE;
  const methods = ['thread/start', 'thread/inject_items', 'turn/start', 'turn/interrupt', 'thread/unsubscribe', 'model/list', 'account/read', 'account/login/start', 'account/login/cancel', 'account/rateLimits/read', 'item/tool/call', 'account/chatgptAuthTokens/refresh', 'rawResponseItem/completed', 'rawResponse/completed'];
  if (args.includes('generate-ts')) {
    const out = args[args.indexOf('--out') + 1];
    await fs.mkdir(path.join(out, 'v2'), { recursive: true });
    const events = ['rawResponseItem/completed', 'rawResponse/completed', 'item/started', 'item/completed',
      'item/agentMessage/delta', 'item/reasoning/summaryTextDelta', 'item/reasoning/textDelta', 'item/reasoning/summaryPartAdded']
      .filter(method => !(mode === 'missing-raw-capability' && method === 'rawResponse/completed')
        && !(mode === 'missing-live-capability' && method === 'item/agentMessage/delta'));
    await fs.writeFile(path.join(out, 'ServerNotification.ts'), `export type ServerNotification = ${events.map(method => `{ "method": "${method}"; params: unknown }`).join(' | ')};`);
    await fs.writeFile(path.join(out, 'v2', 'RawResponseCompletedNotification.ts'), 'export type RawResponseCompletedNotification = { threadId: string, turnId: string, responseId: string, usage: TokenUsageBreakdown | null };');
    await fs.writeFile(path.join(out, 'ResponseItem.ts'), 'export type ResponseItem = { type: "reasoning", encrypted_content?: string };');
    return;
  }
  if (args.includes('generate-json-schema')) {
    if (mode === 'missing-capability') methods.splice(methods.indexOf('thread/inject_items'), 1);
    await fs.writeFile(path.join(args[args.indexOf('--out') + 1], 'codex_app_server_protocol.schemas.json'), JSON.stringify({
      oneOf: methods.filter(method => !method.startsWith('rawResponse')).map(method => ({ properties: { method: { const: method } } })),
      properties: Object.fromEntries(['experimentalRawEvents', 'dynamicTools', 'allowProviderModelFallback'].map(k => [k, {}])),
      definitions: { auth: { enum: ['chatgptAuthTokens'] }, v2: { TurnStartParams: { properties: { serviceTier: {}, outputSchema: {} } },
        ThreadStartParams: { properties: { dynamicTools: {} } },
        JsonSchema: { type: 'object', properties: { enum: { type: 'array', items: {} }, const: {}, properties: { type: 'object' } } } } },
    }));
    return;
  }
  const home = process.env.CODEX_HOME, auditFile = process.env.FIXTURE_AUDIT;
  const audit = async value => fs.appendFile(auditFile, JSON.stringify({ pid: process.pid, ...value }) + '\n');
  const send = value => process.stdout.write(JSON.stringify(value) + '\n');
  const notify = (method, params) => send({ method, params });
  const config = {};
  for (let n = 0; n < args.length; n++) if (args[n] === '-c') {
    const entry = args[++n], split = entry.indexOf('='), keys = entry.slice(0, split).split('.');
    // Decode only the scalar/inline-table TOML the fixture receives from its
    // client. This models resolved config behavior instead of inspecting source.
    const value = JSON.parse(entry.slice(split + 1).replace(/"([^"\\]+)"\s*=/g, '"$1":'));
    let object = config;
    for (const key of keys.slice(0, -1)) object = object[key] ??= {};
    object[keys.at(-1)] = value;
  }
  let authAtLaunch = null;
  try { authAtLaunch = JSON.parse(await fs.readFile(path.join(home, 'auth.json'), 'utf8')); } catch {}
  await audit({ method: 'launch', home, cwd: process.cwd(), config, authAtLaunch, ambient: process.env.NOLI_TEST_AMBIENT });
  let threadId, turnId, counter = 0, responseNumber = 0, input = [], pending = new Map(), toolResults = [];
  let lateImportEchoes = [];
  let gateServer;
  const armGate = async release => {
    gateServer = createServer(socket => {
      socket.once('data', async () => {
        gateServer.close();
        try { await release(); socket.end('released'); }
        catch { socket.destroy(); process.exitCode = 1; }
      });
    });
    await new Promise((resolve, reject) => {
      gateServer.once('error', reject);
      gateServer.listen(0, '127.0.0.1', resolve);
    });
    await fs.writeFile(process.env.FIXTURE_LOGIN_GATE, String(gateServer.address().port));
  };
  const raw = item => notify('rawResponseItem/completed', { threadId, turnId, item });
  const complete = (items, done = true) => {
    for (const item of items) raw(item);
    notify('rawResponse/completed', { threadId, turnId, responseId: `native-response-${++responseNumber}`,
      usage: { inputTokens: 317, outputTokens: 29, totalTokens: 346, cachedInputTokens: 250, cacheWriteInputTokens: 11, reasoningOutputTokens: 9 },
      usageMetadata: { amount: '0.012', metadata: { native: 'opaque' } } });
    input.push(...items);
    if (done) notify('turn/completed', { threadId, turn: { id: turnId, status: 'completed', error: null } });
  };
  const message = text => ({ type: 'message', id: `native-message-${responseNumber}`, role: 'assistant', phase: 'final_answer',
    content: [{ type: 'output_text', text, annotations: [] }], encrypted_content: 'native-message-opaque' });
  const catalog = async () => JSON.parse(await fs.readFile(process.env.FIXTURE_CATALOG, 'utf8'));
  const lines = createInterface({ input: process.stdin, crlfDelay: Infinity });
  for await (const line of lines) {
    const request = JSON.parse(line);
    await audit({ ...request });
    if (request.method == null && request.id != null) {
      if (pending.has(request.id)) {
        const callId = pending.get(request.id);
        const parts = request.result.contentItems.map(part => part.type === 'inputText' ? { type: 'input_text', text: part.text }
          : part.type === 'inputImage' ? { type: 'input_image', image_url: part.imageUrl } : { type: 'input_audio', audio_url: part.audioUrl });
        const output = parts.length === 1 && parts[0].type === 'input_text' ? parts[0].text : parts;
        const echo = { type: 'function_call_output', call_id: mode === 'tools-wrong-echo-id' ? 'unknown-call' : callId,
          output: mode === 'tools-wrong-echo-output' ? 'NATIVE_CHANGED_THE_OMP_RESULT' : output };
        notify('rawResponseItem/completed', { threadId, turnId, item: echo });
        if (mode === 'tools-duplicate-echo') notify('rawResponseItem/completed', { threadId, turnId, item: echo });
        toolResults.push({ callId: pending.get(request.id), result: request.result }); pending.delete(request.id);
        if (!pending.size) {
          await audit({ method: 'native-tool-results', results: toolResults });
          complete([message('AFTER_EXACT_OMP_RESULTS')]);
        }
      }
      continue;
    }
    const p = request.params ?? {}, reply = result => send({ id: request.id, result });
    switch (request.method) {
      case 'initialize': reply({ userAgent: 'official-fixture' }); break;
      case 'initialized': break;
      case 'config/read': reply({ config: mode === 'unsafe-config' ? { ...config, features: { ...config.features, async_compaction: true } } : config }); break;
      case 'account/login/start':
        if (p.type === 'chatgptAuthTokens') { reply({ type: p.type }); break; }
        // A listening control socket is ready before progress can release it;
        // filesystem watch delivery is not a deterministic completion signal.
        await armGate(async () => {
          const credentials = { auth_mode: 'chatgpt', OPENAI_API_KEY: null, tokens: { access_token: 'signed-in-access', refresh_token: 'signed-in-refresh', account_id: 'signed-in-account', id_token: 'opaque-id-token' }, last_refresh: '2026-11-18T00:00:00Z' };
          await fs.writeFile(path.join(home, 'auth.json'), JSON.stringify(credentials), { mode: 0o600 });
          notify('account/login/completed', { loginId: 'native-login-id', success: true, error: null });
        });
        reply({ type: 'chatgptDeviceCode', loginId: 'native-login-id', verificationUrl: 'https://example.invalid/device', userCode: 'SYNTHETIC-CODE' });
        break;
      case 'account/login/cancel': gateServer?.close(); reply({ status: 'canceled' }); break;
      case 'account/read':
        if (p.refreshToken && mode === 'renewal-rejected') {
          send({ id: request.id, error: { code: -32603, codexErrorInfo: 'unauthorized', message: 'SECRET_REVOKED_REFRESH' } }); break;
        }
        if (p.refreshToken && mode === 'renewal-transport-error') {
          send({ id: request.id, error: { code: -32603, message: 'SECRET_TRANSPORT_OUTAGE' } }); break;
        }
        if (mode === 'renewal-unchanged') {
          reply({ account: { type: 'chatgpt', planType: 'pro' } }); break;
        }
        if (p.refreshToken) {
          const file = path.join(home, 'auth.json');
          const data = JSON.parse(await fs.readFile(file, 'utf8'));
          data.tokens.access_token = 'official-renewed-access'; data.tokens.refresh_token = 'official-renewed-refresh';
          await fs.writeFile(file, JSON.stringify(data));
          if (mode === 'renewal-account-error') {
            send({ id: request.id, error: { code: -32603, message: 'SYNTHETIC_ROUTING_OUTAGE' } }); break;
          }
        }
        reply({ account: { type: 'chatgpt', email: 'synthetic@example.invalid', planType: 'pro', workspaceName: 'Synthetic workspace', secret: 'MUST_NOT_ESCAPE' } });
        break;
      case 'model/list': {
        if (mode === 'renewal-discovery-error') {
          send({ id: request.id, error: { code: -32603, message: 'SYNTHETIC_CATALOG_OUTAGE' } }); break;
        }
        const source = await catalog();
        if (mode !== 'missing-fresh-catalog') await fs.writeFile(path.join(home, 'models_cache.json'), JSON.stringify({ fetched_at: new Date().toISOString(), identity: 'native-account-identity', client_version: 'native-fixture-version', models: source.models }));
        reply({ data: [...source.models.map(m => ({ id: m.slug, model: m.slug, displayName: m.display_name,
          supportedReasoningEfforts: [{ reasoningEffort: 'low', description: 'Native low' }, { reasoningEffort: 'high', description: 'Native high' }],
          inputModalities: ['text', 'image'], defaultReasoningEffort: 'low', serviceTiers: [{ id: 'native-tier' }] })),
          { id: 'bundled-only', model: 'bundled-only', displayName: 'Never advertise fallback' }], nextCursor: null });
        break;
      }
      case 'account/rateLimits/read':
        if (mode === 'renewal-quota-error') { send({ id: request.id, error: { code: -32603, message: 'SYNTHETIC_USAGE_OUTAGE' } }); break; }
        reply({ rateLimits: { primary: { usedPercent: 17, windowDurationMins: 300, resetsAt: 1234 } }, rateLimitsByLimitId: { native: { limitName: 'Codex' } } }); break;
      case 'thread/start':
        threadId = `thread-${process.pid}-${++counter}`;
        reply({ thread: { id: threadId }, model: p.model }); break;
      case 'thread/inject_items': {
        if (mode === 'invalid-import') { send({ id: request.id, error: { code: -32600, message: 'SECRET_INVALID_HISTORY' } }); break; }
        if (p.items.some(item => item.type === 'message' && !Array.isArray(item.content))) {
          send({ id: request.id, error: { code: -32600, message: 'Expected message content array' } }); break;
        }
        input.push(...p.items);
        const importTurn = `history-import-${++counter}`;
        notify('rawResponseItem/completed', { threadId, turnId: importTurn,
          item: { type: 'message', role: 'developer', content: [{ type: 'input_text', text: 'NATIVE_ENVIRONMENT_CONTEXT_NOT_GENERATED_OUTPUT' }] } });
        const echoed = p.items.map(item => ({ threadId, turnId: importTurn, item }));
        if (mode === 'large-import-echo') echoed.push({ threadId, turnId: importTurn,
          item: { type: 'message', role: 'developer', content: [{ type: 'input_text', text: 'E'.repeat(20 * 1024 * 1024) }] } });
        if (mode === 'late-import-echo') lateImportEchoes.push(...echoed);
        else for (const p of echoed) notify('rawResponseItem/completed', p);
        reply({}); break;
      }
      case 'thread/unsubscribe': reply({ status: 'unsubscribed' }); break;
      case 'turn/interrupt': reply({}); notify('turn/completed', { threadId, turn: { id: turnId, status: 'interrupted' } }); break;
      case 'turn/start': {
        turnId = `turn-${++counter}`;
        if (mode === 'hang-rpc') { notify('account/rateLimits/updated', { rateLimits: { syntheticBlocked: true } }); break; }
        reply({ turn: { id: turnId } }); notify('turn/started', { threadId, turn: { id: turnId } });
        for (const p of lateImportEchoes) notify('rawResponseItem/completed', p);
        lateImportEchoes = [];
        if (mode === 'image-tool-policy' && config.features?.image_generation !== false) {
          complete([{ type: 'function_call', name: 'imagegen', namespace: 'image_gen', call_id: 'forbidden-imagegen', arguments: '{}' }]); break;
        }
        if (mode === 'reasoning-control' || mode === 'wrong-reasoning-control') notify('rawResponseItem/completed', {
          threadId, turnId, item: { type: 'configuration_update', reasoning: { effort: mode === 'wrong-reasoning-control' ? 'low' : p.effort } },
        });
        if (mode === 'unexpected-late-raw') { notify('rawResponseItem/completed', { threadId, turnId: 'unknown-turn', item: { type: 'function_call_output', call_id: 'unknown-call', output: 'UNEXPECTED_NATIVE_ITEM' } }); break; }
        if (mode === 'hang') { notify('account/rateLimits/updated', { rateLimits: { syntheticBlocked: true } }); break; }
        if (mode === 'malformed') { process.stdout.write('not-json SECRET_HISTORY\n'); break; }
        if (mode === 'oversized') { process.stdout.write('x'.repeat(64 * 1024 * 1024 + 1)); break; }
        if (mode === 'oversized-line') { process.stdout.write('x'.repeat(64 * 1024 * 1024 + 1) + '\n'); break; }
        if (mode === 'oversized-generated') { complete([message('G'.repeat(16 * 1024 * 1024 + 1))]); break; }
        if (mode === 'auth-refresh') { send({ id: 'refresh-rpc', method: 'account/chatgptAuthTokens/refresh', params: { reason: 'unauthorized' } }); break; }
        if (mode === 'native-error') { process.stderr.write('SECRET_STDERR_TOKEN\n'); notify('error', { threadId, error: { message: 'SECRET_PROVIDER_BODY', codexErrorInfo: 'usageLimitExceeded' }, willRetry: false }); break; }
        if (mode === 'ambiguous-error') { notify('error', { threadId, error: { codexErrorInfo: 'usageLimitExceeded' }, willRetry: true }); break; }
        if (mode === 'encrypted-error') {
          notify('error', { threadId, turnId, willRetry: false, error: { codexErrorInfo: 'other',
            message: JSON.stringify({ error: { code: 'invalid_encrypted_content', message: 'SECRET_CIPHERTEXT_AND_PROMPT' } }) } }); break;
        }
        if (['summary-part-error', 'native-started-error', 'native-completed-error'].includes(mode)) {
          if (mode === 'summary-part-error') notify('item/reasoning/summaryPartAdded', { threadId, turnId, itemId: 'observed-reasoning', summaryIndex: 0 });
          else notify(mode === 'native-started-error' ? 'item/started' : 'item/completed', { threadId, turnId,
            item: { type: 'agentMessage', id: 'observed-message', text: 'NATIVE_GENERATION_OBSERVED', phase: 'final_answer' } });
          notify('error', { threadId, turnId, error: { codexErrorInfo: 'usageLimitExceeded' }, willRetry: false }); break;
        }
        if (['delta-quota-error', 'reasoning-auth-error', 'delta-auth-refresh'].includes(mode)) {
          if (mode !== 'reasoning-auth-error') notify('item/agentMessage/delta', { threadId, turnId, itemId: 'partial-message', delta: 'IRREVOCABLE_PARTIAL_OUTPUT' });
          else notify('item/reasoning/textDelta', { threadId, turnId, itemId: 'partial-reasoning', contentIndex: 0, delta: 'IRREVOCABLE_PARTIAL_REASONING' });
          if (mode === 'delta-auth-refresh') { send({ id: 'refresh-rpc', method: 'account/chatgptAuthTokens/refresh', params: { reason: 'unauthorized' } }); break; }
          notify('error', { threadId, turnId, error: { codexErrorInfo: mode === 'delta-quota-error' ? 'usageLimitExceeded' : 'unauthorized' }, willRetry: false }); break;
        }
        if (mode.startsWith('held-') && responseNumber === 0) {
          const reasoning = { type: 'reasoning', id: 'stream-reasoning', encrypted_content: 'EXACT_FINAL_CIPHERTEXT',
            summary: [{ type: 'summary_text', text: 'Native summary' }], content: [{ type: 'reasoning_text', text: 'Native reasoning' }],
            internal_chat_message_metadata_passthrough: { unchanged: ['opaque', 17] } };
          const answer = { ...message('Native answer'), id: 'stream-message', phase: 'final_answer',
            internal_chat_message_metadata_passthrough: { exact: true } };
          if (mode === 'held-tail') {
            reasoning.summary[0].text += ' plus tail'; reasoning.content[0].text += ' plus tail'; answer.content[0].text += ' plus tail';
          }
          if (mode === 'held-reconciled') answer.content[0].text = 'Authoritative corrected answer';
          if (mode === 'held-idless') { delete reasoning.id; delete answer.id; }
          if (mode === 'held-multipart') answer.content = [{ type: 'output_text', text: 'Native ', annotations: [] }, { type: 'output_text', text: 'answer', annotations: [] }];
          await armGate(() => complete([reasoning, answer]));
          notify('item/started', { threadId, turnId, item: { type: 'reasoning', id: 'stream-reasoning', summary: [], content: [] } });
          notify('item/reasoning/summaryPartAdded', { threadId, turnId, itemId: 'stream-reasoning', summaryIndex: 0 });
          notify('item/reasoning/summaryTextDelta', { threadId, turnId, itemId: 'stream-reasoning', summaryIndex: 0, delta: 'Native ' });
          notify('item/reasoning/summaryTextDelta', { threadId, turnId, itemId: 'stream-reasoning', summaryIndex: 0, delta: 'summary' });
          notify('item/reasoning/textDelta', { threadId, turnId, itemId: 'stream-reasoning', contentIndex: 0, delta: 'Native reasoning' });
          notify('item/started', { threadId, turnId, item: { type: 'agentMessage', id: 'stream-message', text: '', phase: 'final_answer' } });
          notify('item/agentMessage/delta', { threadId, turnId, itemId: 'stream-message', delta: 'Native ' });
          notify('item/agentMessage/delta', { threadId, turnId, itemId: 'stream-message', delta: 'answer' });
          notify('account/rateLimits/updated', { fixtureCompletionHeld: true }); break;
        }
        if (mode === 'quota-after-output') {
          notify('rawResponseItem/completed', { threadId, turnId, item: message('VISIBLE_BEFORE_ERROR') });
          notify('error', { threadId, error: { codexErrorInfo: 'usageLimitExceeded' }, willRetry: false }); break;
        }
        if (mode === 'native-compaction') { notify('item/started', { threadId, item: { type: 'contextCompaction', id: 'forbidden-compact' } }); break; }
        if (mode === 'native-reroute') { notify('model/rerouted', { threadId, fromModel: p.model, toModel: 'forbidden-fallback' }); break; }
        if (mode.startsWith('tools') && !input.some(i => i.type === 'function_call')) {
          const reasoning = { type: 'reasoning', id: 'native-reasoning', encrypted_content: 'opaque-signed-reasoning', summary: [{ type: 'summary_text', text: 'Actual native summary' }], internal_chat_message_metadata_passthrough: { opaque: 'preserve' } };
          const calls = [0, 1].map(n => ({ type: 'function_call', id: `native-item-${n}`, call_id: `native-call-${n}`, name: 'read', namespace: 'omp', arguments: JSON.stringify({ file: `file-${n}`, encoding: 'utf8' }), status: 'completed', encrypted_function_args: ['opaque-args'] }));
          complete([reasoning, ...calls], false);
          // Callback arrival order differs from model order and host result order.
          for (const n of [1, 0]) {
            const rpcId = `native-rpc-${n}`; pending.set(rpcId, `native-call-${n}`);
            send({ id: rpcId, method: 'item/tool/call', params: { threadId, turnId, callId: `native-call-${n}`, tool: 'read', namespace: 'omp', arguments: { encoding: 'utf8', file: `file-${n}` } } });
          }
          break;
        }
        notify('account/rateLimits/updated', { rateLimits: { primary: { usedPercent: 18 } } });
        complete([message('ACTUAL_NATIVE_REPLY')]); break;
      }
      default: if (request.id != null) send({ id: request.id, error: { code: -32601, message: 'SECRET_UNSUPPORTED' } });
    }
  }
  gateServer?.close();
}

const rawModel = (slug = 'gpt-fixture', context = 480000) => ({ slug, display_name: `Native ${slug}`, context_window: context,
  max_context_window: context * 2, auto_compact_token_limit: context - 1000, max_output_tokens: 6000,
  apply_patch_tool_type: 'freeform', experimental_supported_tools: ['shell'], tool_mode: 'code',
  supports_reasoning_summary_parameter: true, use_responses_lite: false, provider_opaque: { retain: ['ordered', 'facts'] } });
const nativeCredentials = account => ({ auth_mode: 'chatgpt', OPENAI_API_KEY: null,
  tokens: { access_token: `synthetic-access-${account}`, refresh_token: `synthetic-refresh-${account}`,
    account_id: account, id_token: `opaque-id-${account}`, oauth_provenance: { native: true } },
  last_refresh: '2026-11-18T00:00:00Z', unknown_native_field: { keep: true } });
const user = text => ({ type: 'message', role: 'user', content: [{ type: 'input_text', text }] });
const tools = [{ type: 'namespace', name: 'omp', description: 'Host tools', tools: [{ type: 'function', name: 'read',
  description: 'Exact OMP schema', parameters: { type: 'object', properties: { file: { type: 'string' }, encoding: { type: 'string' } }, required: ['file'], additionalProperties: false } }] }];
const body = (input = [user('Hello')], extra = {}) => ({ model: 'gpt-fixture', instructions: 'OMP owns every tool and all history.', input,
  tools, reasoning: { effort: 'high', summary: 'auto' }, store: false, stream: true,
  include: ['reasoning.encrypted_content'], parallel_tool_calls: true, ...extra });
const response = (events, id) => events.filter(e => e.type === 'sse' && e.id === id)
  .map(e => JSON.parse(e.data.split('\ndata: ')[1].trim())).find(e => e.type === 'response.completed')?.response;

async function fixture(t, mode = 'normal', options = {}) {
  const root = await mkdtemp(path.join(os.tmpdir(), 'noli-codex-'));
  let provider;
  t.after(async () => { await provider?.close(); await rm(root, { recursive: true, force: true }); });
  const executable = path.join(root, 'codex-fixture.mjs'), audit = path.join(root, 'audit.jsonl'), catalog = path.join(root, 'catalog.json'), gate = path.join(root, 'login-gate');
  await writeFile(executable, `#!${process.execPath}\nawait (${fixtureMain.toString()})();\n`, { mode: 0o700 });
  await chmod(executable, 0o700); await writeFile(audit, ''); await writeFile(catalog, JSON.stringify({ models: [rawModel()] })); await writeFile(gate, '');
  const events = [];
  provider = await createProvider({ executable, home: path.join(root, 'account'), cwd: path.join(root, 'empty-workspace'),
    env: { FIXTURE_MODE: mode, FIXTURE_AUDIT: audit, FIXTURE_CATALOG: catalog, FIXTURE_LOGIN_GATE: gate },
    emit: async event => { events.push(event); await options.emit?.(event); } });
  await provider.importCredentials({ format: 'codex', data: nativeCredentials('account-a'), allowRefresh: options.owner === true });
  const records = async () => (await readFile(audit, 'utf8')).trim().split('\n').filter(Boolean).map(JSON.parse);
  const releaseGate = async () => {
    const port = Number(await readFile(gate, 'utf8'));
    await new Promise((resolve, reject) => {
      const socket = connect({ host: '127.0.0.1', port });
      socket.once('error', reject);
      socket.once('connect', () => socket.write('complete'));
      socket.once('end', resolve);
      socket.resume();
    });
  };
  const infer = (id, requestBody = body(), extra = {}) => provider.infer({ id, session: 'omp-session', purpose: 'main', model: 'gpt-fixture', body: requestBody, ...extra });
  return { root, provider, events, records, infer, catalog, releaseGate };
}

test('native discovery is fresh, account-scoped, and never exports projected budgets', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  const first = await f.provider.discover({});
  assert.deepEqual(first.models.map(m => m.id), ['gpt-fixture']);
  assert.equal(first.models[0].contextWindow, 480000);
  assert.equal(first.models[0].maxOutputTokens, 6000);
  assert.deepEqual(first.models[0].efforts, ['low', 'high']);
  assert.equal(first.models[0].metadata.native.max_context_window, 960000);
  assert.equal(first.models[0].reasoning, true);
  assert.deepEqual(first.models[0].metadata.nativeControls, { max_tokens: false, temperature: false, top_p: false, stop: false, service_tier: true });
  assert.equal(first.account.secret, undefined);
  assert.equal(first.quota.rateLimits.primary.usedPercent, 17);
  const projection = JSON.parse(await readFile(path.join(f.root, 'account/.codex-omp-models.json'), 'utf8'));
  assert.equal(projection.models[0].context_window, null);
  assert.equal(projection.models[0].max_context_window, null);
  assert.equal(projection.models[0].auto_compact_token_limit, null);
  assert.equal(projection.models[0].apply_patch_tool_type, null);
  assert.deepEqual(projection.models[0].experimental_supported_tools, []);
  assert.deepEqual(projection.models[0].provider_opaque, rawModel().provider_opaque);
  await writeFile(f.catalog, JSON.stringify({ models: [rawModel('new-native-model', 777000)] }));
  const second = await f.provider.discover({});
  assert.deepEqual(second.models.map(m => [m.id, m.contextWindow]), [['new-native-model', 777000]]);
  const records = await f.records();
  assert.equal(records.filter(r => r.method === 'turn/start').length, 0);
  assert.equal(records.filter(r => r.method === 'model/list').length, 2);
  for (const launch of records.filter(r => r.method === 'launch')) {
    assert.equal(launch.authAtLaunch, null);
    assert.equal(launch.config.features.async_compaction, false);
    assert.equal(launch.config.model_post_turn_compact_threshold_percent, 0);
    assert.equal(launch.config.model_providers['noli-openai'].request_max_retries, 0);
    assert.equal(launch.config.model_providers['noli-openai'].base_url, undefined);
    assert.equal(launch.config.skills.include_instructions, false);
    // OMP runs every tool; Codex's own read-only sandbox must not be described to the model.
    assert.equal(launch.config.include_permissions_instructions, false);
  }
});

test('one actual native response preserves opaque items and exact per-generation accounting', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  await f.infer('one');
  const r = response(f.events, 'one');
  assert.equal(r.id, 'native-response-1');
  assert.equal(r.output[0].encrypted_content, 'native-message-opaque');
  assert.equal(r.output[0].content[0].text, 'ACTUAL_NATIVE_REPLY');
  assert.deepEqual(r.usage, { input_tokens: 317, output_tokens: 29, total_tokens: 346,
    input_tokens_details: { cached_tokens: 250, cache_write_tokens: 11 }, output_tokens_details: { reasoning_tokens: 9 } });
  assert.deepEqual(r.usage_metadata, { amount: '0.012', metadata: { native: 'opaque' } });
  assert.equal(f.events.filter(e => e.type === 'complete' && e.id === 'one').length, 1);
  const turns = (await f.records()).filter(r => r.method === 'turn/start');
  assert.equal(turns.length, 1); assert.deepEqual(turns[0].params.input, []);
  const start = (await f.records()).find(r => r.method === 'thread/start');
  assert.equal(start.params.allowProviderModelFallback, false);
  assert.deepEqual(start.params.environments, []);
  assert.deepEqual(start.params.dynamicTools[0].tools[0].inputSchema, tools[0].tools[0].parameters);
});

for (const purpose of ['main', 'subagent']) {
test(`${purpose} parallel callbacks pause generation and receive exact out-of-order OMP results`, { timeout: 10000 }, async t => {
  const f = await fixture(t, 'tools');
  const first = body([user('Call both host tools')]);
  await f.infer('calls', first, { purpose });
  const r = response(f.events, 'calls');
  assert.equal(r.output[0].encrypted_content, 'opaque-signed-reasoning');
  assert.equal(r.output[1].namespace, 'omp');
  assert.deepEqual(r.output[1].encrypted_function_args, ['opaque-args']);
  assert.equal((await f.records()).filter(r => r.method === 'native-tool-results').length, 0, 'no invented callback result');
  const results = [
    { type: 'function_call_output', call_id: 'native-call-1', output: [{ type: 'input_text', text: 'OMP_SECOND_RESULT\n' }, { type: 'input_image', image_url: 'data:image/png;base64,c3ludGhldGlj' }] },
    { type: 'function_call_output', call_id: 'native-call-0', output: 'OMP_FIRST_RESULT\n\u0000opaque' },
  ];
  await f.infer('after-tools', body([...first.input, ...r.output, ...results]), { purpose });
  assert.equal(response(f.events, 'after-tools').output[0].content[0].text, 'AFTER_EXACT_OMP_RESULTS');
  const records = await f.records(), supplied = records.find(r => r.method === 'native-tool-results').results;
  const byId = new Map(supplied.map(r => [r.callId, r.result]));
  assert.deepEqual(byId.get('native-call-1'), { success: true, contentItems: [{ type: 'inputText', text: 'OMP_SECOND_RESULT\n' }, { type: 'inputImage', imageUrl: 'data:image/png;base64,c3ludGhldGlj' }] });
  assert.equal(byId.get('native-call-0').contentItems[0].text, results[1].output);
  assert.equal(records.filter(r => r.method === 'turn/start').length, 1, 'continuation belongs to the next OMP request, not a hidden start');
});
}

test('incomplete parallel results are rejected before any callback is released', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'tools');
  const initial = body(); await f.infer('calls', initial);
  const r = response(f.events, 'calls');
  await assert.rejects(f.infer('bad', body([...initial.input, ...r.output, { type: 'function_call_output', call_id: 'native-call-0', output: 'ONLY_ONE' }])), { code: 'invalid_tool_continuation' });
  assert.equal((await f.records()).filter(r => r.method == null && r.result?.contentItems).length, 0);
});

test('append-only history keeps its native thread; replacement imports exact OMP history into a new one', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  const first = body([user('DISCARDED_HISTORY')]); await f.infer('first', first);
  const original = response(f.events, 'first');
  const appended = [...first.input, ...original.output, user('APPENDED')];
  await f.infer('second', body(appended));
  const retained = [{ type: 'reasoning', id: 'rs_retained', encrypted_content: 'OMP_RETAINED_OPAQUE', summary: [] }, user('OMP_OWNED_SUMMARY')];
  await f.infer('replacement', body(retained));
  const records = await f.records(), starts = records.filter(r => r.method === 'thread/start');
  assert.equal(starts.length, 2);
  const injections = records.filter(r => r.method === 'thread/inject_items');
  assert.deepEqual(injections.map(r => r.params.items), [first.input, [user('APPENDED')], retained]);
  assert.notEqual(injections[0].params.threadId, injections[2].params.threadId);
  assert.equal(records.filter(r => r.method === 'turn/start').length, 3);
  assert.equal(JSON.stringify(injections[2]).includes('DISCARDED_HISTORY'), false);
});

for (const purpose of ['main', 'subagent']) {
  for (const reasoning of [{ summary: 'auto' }, { effort: 'high' }, {}]) {
    test(`${purpose} clearing sticky reasoning ${JSON.stringify(reasoning)} replaces the native thread without losing history`, { timeout: 10000 }, async t => {
      const f = await fixture(t);
      const first = body([user('RETAIN_THIS_HISTORY')]);
      await f.infer('first', first, { purpose });
      const original = response(f.events, 'first');
      const input = [...first.input, ...original.output, user('CONTINUE_WITH_DEFAULTS')];
      await f.infer('cleared', body(input, { reasoning }), { purpose });
      assert.equal(response(f.events, 'cleared').output[0].content[0].text, 'ACTUAL_NATIVE_REPLY');
      const records = await f.records();
      const injections = records.filter(record => record.method === 'thread/inject_items');
      assert.notEqual(injections[0].params.threadId, injections[1].params.threadId);
      assert.deepEqual(injections[1].params.items, input);
      const turn = records.filter(record => record.method === 'turn/start').at(-1);
      assert.equal(turn.params.effort, reasoning.effort);
      assert.equal(turn.params.summary, reasoning.summary);
    });
  }
}

test('trusted compaction and auxiliary purposes never reuse main native histories', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  await f.infer('main');
  await f.infer('summary', body([user('OMP_SUMMARY_REQUEST')]), { purpose: 'compaction' });
  await f.infer('auxiliary', body([user('OMP_AUXILIARY_REQUEST')]), { purpose: 'auxiliary' });
  await f.infer('main-again', body([user('MAIN_REPLACEMENT')]));
  const records = await f.records(), starts = records.filter(r => r.method === 'thread/start');
  assert.equal(starts.length, 4);
  assert.equal(new Set(starts.map(r => r.pid)).size, 4);
  assert.equal(records.some(r => r.method === 'thread/compact/start'), false);
});

test('nonowner credentials stay private and external auth cannot rotate a refresh token', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'auth-refresh');
  await assert.rejects(f.infer('refresh-denied'), { code: 'refresh_required', class: 'auth' });
  await assert.rejects(f.provider.refresh({ force: true }), { code: 'refresh_required' });
  const exported = await f.provider.credentials({});
  assert.deepEqual(exported, { format: 'codex', data: nativeCredentials('account-a') });
  assert.equal((await stat(path.join(f.root, 'account/.codex-mesh-credentials.json'))).mode & 0o777, 0o600);
  const records = await f.records();
  for (const launch of records.filter(r => r.method === 'launch')) {
    assert.equal(launch.authAtLaunch, null);
    assert.ok(launch.home.endsWith('.codex-external'));
  }
  const imports = records.filter(r => r.method === 'account/login/start');
  assert.ok(imports.length > 0);
  for (const record of imports) {
    assert.equal(record.params.type, 'chatgptAuthTokens');
    assert.equal(record.params.refreshToken, undefined);
    assert.equal(JSON.stringify(record.params).includes('synthetic-refresh'), false);
  }
  assert.equal(f.events.some(e => JSON.stringify(e).includes('synthetic-refresh')), false);
});

test('fenced owner refresh uses native account/read without any model request and exports native mutation', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'normal', { owner: true });
  await f.provider.refresh({ force: true });
  const exported = await f.provider.credentials({});
  assert.equal(exported.data.tokens.access_token, 'official-renewed-access');
  assert.equal(exported.data.tokens.refresh_token, 'official-renewed-refresh');
  assert.deepEqual(exported.data.unknown_native_field, { keep: true });
  const records = await f.records();
  assert.equal(records.filter(r => r.method === 'account/read' && r.params.refreshToken).length, 1);
  assert.equal(records.filter(r => r.method === 'turn/start').length, 0);
  assert.equal(records.filter(r => r.method === 'account/login/start').length, 0);
});

test('separate OpenAI accounts never share CODEX_HOME, credentials, or native sessions', { timeout: 10000 }, async t => {
  const a = await fixture(t), b = await fixture(t);
  await b.provider.importCredentials({ format: 'codex', data: nativeCredentials('account-b'), allowRefresh: false });
  await a.infer('a'); await b.infer('b');
  assert.equal((await a.provider.credentials({})).data.tokens.account_id, 'account-a');
  assert.equal((await b.provider.credentials({})).data.tokens.account_id, 'account-b');
  const ah = new Set((await a.records()).filter(r => r.method === 'launch').map(r => r.home));
  for (const launch of (await b.records()).filter(r => r.method === 'launch')) assert.equal(ah.has(launch.home), false);
  const auth = (await b.records()).filter(r => r.method === 'account/login/start');
  assert.ok(auth.every(r => r.params.chatgptAccountId === 'account-b'));
});

test('login publishes bounded native progress but completes only after native authenticated status', { timeout: 10000 }, async t => {
  let progress;
  const signaled = new Promise(resolve => { progress = resolve; });
  const f = await fixture(t, 'normal', { emit: e => { if (e.type === 'login') progress(e); } });
  let completed = false;
  const login = f.provider.login({}).then(result => { completed = true; return result; });
  const event = await signaled;
  assert.equal(event.url, 'https://example.invalid/device'); assert.equal(event.code, 'SYNTHETIC-CODE');
  assert.equal(completed, false);
  await f.releaseGate();
  const result = await login;
  assert.equal(result.account.planType, 'pro');
  assert.equal((await f.provider.credentials({})).data.tokens.account_id, 'signed-in-account');
  assert.equal(f.events.some(e => JSON.stringify(e).includes('signed-in-refresh')), false);
});

for (const mode of ['native-compaction', 'native-reroute', 'malformed', 'unsafe-config']) {
  test(`${mode} fails visibly without an invisible inference fallback`, { timeout: 10000 }, async t => {
    const f = await fixture(t, mode);
    await assert.rejects(f.infer('unsupported'), { code: 'native_capability_unavailable' });
    assert.equal(f.events.some(e => e.type === 'complete'), false);
    assert.ok((await f.records()).filter(r => r.method === 'turn/start').length <= 1);
  });
}

test('native errors are typed and do not surface provider messages, stderr, or history', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'native-error');
  await assert.rejects(f.infer('error'), e => {
    assert.equal(e.code, 'quota_exceeded'); assert.equal(e.class, 'quota');
    assert.equal(e.message.includes('SECRET'), false); return true;
  });
  assert.equal(f.events.some(e => JSON.stringify(e).includes('SECRET')), false);
  assert.equal(f.events.some(e => e.type === 'complete'), false);
});

test('missing fresh discovery cannot silently advertise bundled models', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'missing-fresh-catalog');
  await assert.rejects(f.provider.discover({}), { code: 'discovery_unavailable' });
  assert.equal((await f.records()).some(r => r.method === 'turn/start'), false);
});

test('unsupported real generation controls are rejected before any native inference', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  for (const extra of [{ max_output_tokens: 150 }, { temperature: 0.5 }, { parallel_tool_calls: false }, { tool_choice: 'required' },
    { tools: [{ type: 'function', name: 'strict', strict: true, parameters: { type: 'object' } }] },
    { tools: [{ type: 'function', name: 'deferred', defer_loading: true, parameters: { type: 'object' } }] }]) {
    await assert.rejects(f.infer('unsupported', body(undefined, extra)), e => ['unsupported_request_option', 'unsupported_tool'].includes(e.code));
  }
  assert.equal((await f.records()).some(r => r.method === 'turn/start'), false);
});

for (const mode of ['hang', 'hang-rpc']) {
  test(`${mode} cancellation removes pending operations and closes the owned native process`, { timeout: 10000 }, async t => {
    let reached;
    const blocked = new Promise(resolve => { reached = resolve; });
    const f = await fixture(t, mode, { emit: e => { if (e.type === 'quota' && e.data.rateLimits?.syntheticBlocked) reached(); } });
    const controller = new AbortController();
    const pending = f.infer('cancel', body(), { signal: controller.signal });
    await blocked;
    controller.abort();
    await assert.rejects(pending, { code: 'cancelled' });
    await f.provider.close(); await f.provider.close();
    assert.equal(f.events.some(e => e.type === 'complete'), false);
    for (const launch of (await f.records()).filter(r => r.method === 'launch')) assert.throws(() => process.kill(launch.pid, 0), { code: 'ESRCH' });
  });
}

test('closing a paused inference rejects it rather than leaving a pending response', { timeout: 10000 }, async t => {
  let unblock;
  const blocked = new Promise(resolve => { unblock = resolve; });
  const f = await fixture(t, 'normal', { emit: async e => {
    if (e.type === 'sse') { unblock(); await new Promise(() => {}); }
  } });
  const pending = f.infer('backpressure');
  const rejected = assert.rejects(pending, { code: 'cancelled' });
  await blocked;
  await f.provider.close();
  await rejected;
  assert.equal(f.events.filter(e => e.type === 'sse').length, 1, 'output stops at backpressure rather than buffering a transcript');
});

test('a selected executable missing experimental history import is rejected by its actual schema', { timeout: 10000 }, async t => {
  await assert.rejects(fixture(t, 'missing-capability'), { code: 'native_capability_unavailable' });
});

test('multimodal retained history and native opaque metadata are injected without flattening', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  const history = [
    { type: 'reasoning', id: 'prior-native-reasoning', summary: [], encrypted_content: 'OPAQUE_PRIOR_HISTORY', internal_chat_message_metadata_passthrough: { opaque: 'native' } },
    { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'Inspect these native inputs' },
      { type: 'input_image', image_url: 'data:image/png;base64,c3ludGhldGlj', detail: 'original' },
      { type: 'input_image', file_id: 'native-file-id', detail: 'high' }, { type: 'input_audio', audio_url: 'data:audio/wav;base64,c3ludGhldGlj' }] },
  ];
  await f.infer('multimodal', body(history));
  assert.deepEqual((await f.records()).find(r => r.method === 'thread/inject_items').params.items, history);
});

test('oversized native JSONL output fails at the protocol bound without exposing its bytes', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'oversized');
  await assert.rejects(f.infer('oversized'), { code: 'native_data_limit' });
  assert.equal(f.events.some(e => e.type === 'complete'), false);
  assert.equal(f.events.some(e => e.type === 'sse'), false);
});

for (const action of ['abort', 'close']) {
  test(`native login ${action} cancels its own process and pending completion`, { timeout: 10000 }, async t => {
    let ready;
    const progress = new Promise(resolve => { ready = resolve; });
    const f = await fixture(t, 'normal', { emit: e => { if (e.type === 'login') ready(); } });
    const controller = new AbortController();
    const pending = f.provider.login({ signal: controller.signal });
    const rejected = assert.rejects(pending, { code: 'cancelled' });
    await progress;
    if (action === 'abort') controller.abort(); else await f.provider.close();
    await rejected;
    await f.provider.close();
    for (const launch of (await f.records()).filter(r => r.method === 'launch')) assert.throws(() => process.kill(launch.pid, 0), { code: 'ESRCH' });
  });
}

test('native registration retains host tool order, names, namespaces, and schemas', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  const ordered = [{ type: 'function', name: 'apply_patch', description: 'OMP-owned patch, not native patch',
    parameters: { type: 'object', properties: { patch: { type: 'string' } }, required: ['patch'] } }, ...tools];
  await f.infer('registration', body(undefined, { tools: ordered }));
  const registration = (await f.records()).find(r => r.method === 'thread/start').params.dynamicTools;
  assert.deepEqual(registration.map(t => [t.type, t.name]), [['function', 'apply_patch'], ['namespace', 'omp']]);
  assert.deepEqual(registration[0].inputSchema, ordered[0].parameters);
  assert.deepEqual(registration[1].tools[0].inputSchema, ordered[1].tools[0].parameters);
});

test('refresh-lease downgrade removes managed auth before the next native process starts', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'normal', { owner: true });
  await f.provider.refresh({ force: true });
  const renewed = await f.provider.credentials({});
  await f.provider.importCredentials({ ...renewed, allowRefresh: false });
  await assert.rejects(stat(path.join(f.root, 'account/.codex/auth.json')), { code: 'ENOENT' });
  await f.provider.discover({});
  const records = await f.records();
  const external = records.filter(r => r.method === 'launch' && r.home.endsWith('.codex-external'));
  assert.ok(external.length > 0);
  assert.ok(external.every(r => r.authAtLaunch === null));
  assert.deepEqual(await f.provider.credentials({}), renewed);
});

test('native lite models advertise and honor their fixed nonparallel tool policy', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  await writeFile(f.catalog, JSON.stringify({ models: [{ ...rawModel(), use_responses_lite: true }] }));
  const catalog = await f.provider.discover({});
  assert.equal(catalog.models[0].metadata.nativeCapabilities.parallel_tools, false);
  await assert.rejects(f.infer('parallel', body()), { code: 'unsupported_request_option' });
  await f.infer('serial', body(undefined, { parallel_tool_calls: false }));
  assert.equal(response(f.events, 'serial').output[0].content[0].text, 'ACTUAL_NATIVE_REPLY');
});

for (const purpose of ['main', 'subagent']) {
  test(`${purpose} imports complete tool results plus steering text and images without callback replay`, { timeout: 10000 }, async t => {
    const f = await fixture(t, 'tools');
    const initial = body(); await f.infer('calls', initial, { purpose });
    const generated = response(f.events, 'calls').output;
    const results = [1, 0].map(n => ({ type: 'function_call_output', call_id: `native-call-${n}`, output: `EXACT_OMP_RESULT_${n}` }));
    const steering = { type: 'message', role: 'user', content: [
      { type: 'input_text', text: 'STEERING_DURING_TOOL_EXECUTION' },
      { type: 'input_image', image_url: 'data:image/png;base64,c3ludGhldGlj', detail: 'original' },
    ] };
    const aside = { type: 'message', role: 'developer', content: [{ type: 'input_text', text: 'OMP_MID_WORK_ASIDE' }] };
    const retained = [...initial.input, ...generated, ...results, steering, aside];
    await f.infer('steered', body(retained), { purpose });
    assert.equal(response(f.events, 'steered').output[0].content[0].text, 'ACTUAL_NATIVE_REPLY');
    const records = await f.records();
    assert.equal(records.filter(r => r.method === 'thread/start').length, 2);
    assert.equal(records.filter(r => r.method === 'turn/start').length, 2, 'one generation per OMP inference');
    assert.equal(records.filter(r => r.method == null && r.result?.contentItems).length, 0, 'old native callbacks never release');
    assert.deepEqual(records.filter(r => r.method === 'thread/inject_items').at(-1).params.items, retained);
  });
}

test('steering cannot release an incomplete parallel result batch', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'tools');
  const initial = body(); await f.infer('calls', initial);
  const generated = response(f.events, 'calls').output;
  await assert.rejects(f.infer('incomplete-steering', body([...initial.input, ...generated,
    { type: 'function_call_output', call_id: 'native-call-0', output: 'ONE_ONLY' }, user('STEER')])), { code: 'invalid_tool_continuation' });
  const records = await f.records();
  assert.equal(records.filter(r => r.method === 'turn/start').length, 1);
  assert.equal(records.filter(r => r.method == null && r.result?.contentItems).length, 0);
});

for (const continuation of [false, true]) {
  test(`dispatch ACK fences ${continuation ? 'callback release' : 'turn start'} before native inference`, { timeout: 10000 }, async t => {
    let ack, reached;
    const gate = new Promise(resolve => { ack = resolve; });
    const boundary = new Promise(resolve => { reached = resolve; });
    t.after(() => ack());
    const requestId = continuation ? 'continue-fenced' : 'first-fenced';
    const f = await fixture(t, continuation ? 'tools' : 'normal', { emit: async e => {
      if (e.type === 'input_status' && e.id === requestId && e.status === 'dispatched') { reached(); await gate; }
    } });
    const initial = body();
    let next = initial;
    if (continuation) {
      await f.infer('initial', initial);
      next = body([...initial.input, ...response(f.events, 'initial').output,
        ...[1, 0].map(n => ({ type: 'function_call_output', call_id: `native-call-${n}`, output: `EXACT_${n}` }))]);
    }
    const pending = f.infer(requestId, next);
    await boundary;
    const before = await f.records();
    assert.equal(before.filter(r => r.method === 'turn/start').length, continuation ? 1 : 0);
    assert.equal(before.filter(r => r.method == null && r.result?.contentItems).length, 0);
    ack(); await pending;
    assert.ok(response(f.events, requestId));
    assert.deepEqual(f.events.filter(e => e.type === 'input_status' && e.id === requestId).map(e => e.status), ['dispatched']);
  });
}

for (const [mode, rejected] of [['native-error', true], ['auth-refresh', true], ['ambiguous-error', false], ['quota-after-output', false]]) {
  test(`${mode} ${rejected ? 'proves rejection' : 'retains dispatch fence'}`, { timeout: 10000 }, async t => {
    const f = await fixture(t, mode);
    await assert.rejects(f.infer('attempt'));
    assert.deepEqual(f.events.filter(e => e.type === 'input_status').map(e => e.status), rejected ? ['dispatched', 'rejected'] : ['dispatched']);
  });
}

test('unsupported request rejection never marks native inference dispatched', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  await assert.rejects(f.infer('unsupported-before-dispatch', body(undefined, { max_output_tokens: 7 })), { code: 'unsupported_request_option' });
  assert.equal(f.events.some(e => e.type === 'input_status'), false);
  assert.equal((await f.records()).some(r => r.method === 'turn/start'), false);
});

test('schema properties named enum do not prevent native client initialization', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  const result = await f.provider.discover({});
  assert.equal(result.models[0].id, 'gpt-fixture');
  await f.infer('schema-enum-property');
  assert.equal(response(f.events, 'schema-enum-property').output[0].content[0].text, 'ACTUAL_NATIVE_REPLY');
});

test('missing authoritative raw-event declarations fail before inference rather than synthesize output', { timeout: 10000 }, async t => {
  await assert.rejects(fixture(t, 'missing-raw-capability'), { code: 'native_capability_unavailable' });
});

test('native history echoes before and after turn start never become generated output or callback replay', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'late-import-echo');
  const history = [user('OMP_USER_HISTORY'),
    { type: 'reasoning', id: 'old-reasoning', encrypted_content: 'OPAQUE_HISTORY' },
    { type: 'function_call', name: 'read', namespace: 'omp', call_id: 'old-call', arguments: '{"file":"old"}' },
    { type: 'function_call_output', call_id: 'old-call', output: 'OMP_EXECUTED_ALREADY' },
    { type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'PAST_ASSISTANT_NOT_NEW_OUTPUT' }] }];
  await f.infer('import-echo', body(history));
  const generated = response(f.events, 'import-echo');
  assert.equal(generated.output.length, 1);
  assert.equal(generated.output[0].content[0].text, 'ACTUAL_NATIVE_REPLY');
  assert.equal(f.events.some(e => e.type === 'sse' && /PAST_ASSISTANT|OPAQUE_HISTORY|OMP_EXECUTED_ALREADY|NATIVE_ENVIRONMENT/.test(e.data)), false);
  const retained = [...history, ...generated.output, user('APPENDED_OMP_INPUT')];
  await f.infer('append-import-echo', body(retained));
  assert.equal(response(f.events, 'append-import-echo').output.length, 1);
  const records = await f.records();
  assert.equal(records.filter(r => r.method === 'thread/start').length, 1);
  assert.equal(records.filter(r => r.method === 'turn/start').length, 2);
  assert.equal(records.some(r => r.method === 'native-tool-results'), false);
});

test('unexpected raw items outside an authoritative history import remain capability failures', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'unexpected-late-raw');
  await assert.rejects(f.infer('unexpected'), { code: 'native_capability_unavailable' });
  assert.equal(f.events.some(e => e.type === 'complete'), false);
});

test('only attested OMP cache hints are accepted and native thread affinity remains stable', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  const initial = body([user('CACHE_AFFINITY_INPUT')], { prompt_cache_key: 'omp-session' });
  const original = JSON.stringify(initial);
  await assert.rejects(f.infer('explicit-key', initial), { code: 'unsupported_request_option' });
  await assert.rejects(f.infer('body-forged-attestation', { ...initial, omitOmpCacheKey: true }), { code: 'unsupported_request_option' });
  await assert.rejects(f.infer('nonboolean-attestation', initial, { omitOmpCacheKey: 'true' }), { code: 'unsupported_request_option' });
  await assert.rejects(f.infer('malformed-attested-key', { ...initial, prompt_cache_key: 9 }, { omitOmpCacheKey: true }), { code: 'unsupported_request_option' });
  await assert.rejects(f.infer('explicit-retention', { ...initial, prompt_cache_retention: '24h' }, { omitOmpCacheKey: true }), { code: 'unsupported_request_option' });
  await f.infer('attested-first', initial, { omitOmpCacheKey: true });
  assert.equal(JSON.stringify(initial), original, 'caller body remains byte-stable');
  const retained = [...initial.input, ...response(f.events, 'attested-first').output, user('NEXT_CACHE_AFFINITY_INPUT')];
  await f.infer('attested-second', body(retained, { prompt_cache_key: 'omp-session' }), { omitOmpCacheKey: true });
  const records = await f.records();
  const starts = records.filter(r => r.method === 'thread/start');
  const turns = records.filter(r => r.method === 'turn/start');
  assert.equal(starts.length, 1);
  assert.equal(turns.length, 2);
  assert.ok(turns.every(r => r.params.threadId === turns[0].params.threadId));
  assert.ok(records.filter(r => r.method === 'thread/start' || r.method === 'turn/start').every(r => !Object.hasOwn(r.params, 'prompt_cache_key')));
  assert.deepEqual(records.filter(r => r.method === 'thread/inject_items').map(r => r.params.items), [initial.input, [user('NEXT_CACHE_AFFINITY_INPUT')]]);
});

test('exact native reasoning control records are not generated output or token accounting', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'reasoning-control');
  await f.infer('reasoning-control');
  const generated = response(f.events, 'reasoning-control');
  assert.equal(generated.output.length, 1);
  assert.equal(generated.output[0].content[0].text, 'ACTUAL_NATIVE_REPLY');
  assert.equal(generated.usage.output_tokens, 29);
  assert.equal(f.events.some(e => e.type === 'sse' && e.data.includes('configuration_update')), false);
});

test('a native reasoning control override that differs from OMP fails visibly', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'wrong-reasoning-control');
  await assert.rejects(f.infer('wrong-reasoning-control'), { code: 'native_capability_unavailable' });
  assert.equal(f.events.some(e => e.type === 'complete'), false);
});

test('native image-generation availability is disabled rather than competing with OMP tools', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'image-tool-policy');
  await f.infer('image-policy');
  const generated = response(f.events, 'image-policy');
  assert.equal(generated.output.length, 1);
  assert.equal(generated.output[0].content[0].text, 'ACTUAL_NATIVE_REPLY');
  assert.equal((await f.records()).filter(r => r.method === 'turn/start').length, 1);
});

test('native callback result echoes acknowledge exact OMP inputs without duplicate output', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'tools');
  const initial = body(); await f.infer('calls-before-echo', initial);
  const generated = response(f.events, 'calls-before-echo').output;
  const results = [1, 0].map(n => ({ type: 'function_call_output', call_id: `native-call-${n}`, output: `EXACT_OMP_SUPPLIED_${n}` }));
  await f.infer('after-echo', body([...initial.input, ...generated, ...results]));
  const completion = response(f.events, 'after-echo');
  assert.deepEqual(completion.output.map(item => item.type), ['message']);
  assert.equal(completion.output[0].content[0].text, 'AFTER_EXACT_OMP_RESULTS');
  assert.equal(f.events.some(e => e.id === 'after-echo' && e.type === 'sse' && e.data.includes('EXACT_OMP_SUPPLIED')), false);
});

for (const mode of ['tools-wrong-echo-id', 'tools-wrong-echo-output', 'tools-duplicate-echo']) {
  test(`${mode} fails closed instead of acknowledging unsupplied native output`, { timeout: 10000 }, async t => {
    const f = await fixture(t, mode);
    const initial = body(); await f.infer('calls', initial);
    const generated = response(f.events, 'calls').output;
    const results = [1, 0].map(n => ({ type: 'function_call_output', call_id: `native-call-${n}`, output: `EXACT_${n}` }));
    await assert.rejects(f.infer('bad-echo', body([...initial.input, ...generated, ...results])), { code: 'native_capability_unavailable' });
    assert.equal(f.events.some(e => e.id === 'bad-echo' && e.type === 'complete'), false);
  });
}

const sseEvents = (events, id) => events.filter(e => e.type === 'sse' && e.id === id).map(e => JSON.parse(e.data.split('\ndata: ')[1].trim()));

test('adversarial live native deltas reach the consumer before held completion and reconcile exact final output', { timeout: 10000 }, async t => {
  let reached;
  const held = new Promise(resolve => { reached = resolve; });
  const f = await fixture(t, 'held-incremental', { emit: e => { if (e.type === 'quota' && e.data.fixtureCompletionHeld) reached(); } });
  const pending = f.infer('incremental');
  const settled = pending.then(() => true, () => true);
  await held;
  try {
    const live = sseEvents(f.events, 'incremental');
    assert.equal(live.filter(e => e.type === 'response.output_text.delta').map(e => e.delta).join(''), 'Native answer');
    assert.equal(live.filter(e => e.type === 'response.reasoning_summary_text.delta').map(e => e.delta).join(''), 'Native summary');
    assert.equal(live.filter(e => e.type === 'response.reasoning_text.delta').map(e => e.delta).join(''), 'Native reasoning');
    assert.equal(live.some(e => e.type === 'response.completed'), false);
  } finally { await f.releaseGate(); await settled; }
  await pending;
  const all = sseEvents(f.events, 'incremental'), final = response(f.events, 'incremental');
  assert.equal(all.filter(e => e.type === 'response.output_text.delta').map(e => e.delta).join(''), 'Native answer', 'raw completion must not replay streamed text');
  assert.equal(all.filter(e => e.type === 'response.reasoning_summary_text.delta').map(e => e.delta).join(''), 'Native summary');
  assert.equal(all.filter(e => e.type === 'response.reasoning_text.delta').map(e => e.delta).join(''), 'Native reasoning');
  assert.deepEqual(final.output[0], { type: 'reasoning', id: 'stream-reasoning', encrypted_content: 'EXACT_FINAL_CIPHERTEXT',
    summary: [{ type: 'summary_text', text: 'Native summary' }], content: [{ type: 'reasoning_text', text: 'Native reasoning' }],
    internal_chat_message_metadata_passthrough: { unchanged: ['opaque', 17] } });
  assert.deepEqual(final.output[1], { type: 'message', id: 'stream-message', role: 'assistant', phase: 'final_answer',
    content: [{ type: 'output_text', text: 'Native answer', annotations: [] }], encrypted_content: 'native-message-opaque',
    internal_chat_message_metadata_passthrough: { exact: true } });
  assert.deepEqual(all.filter(e => e.type === 'response.output_item.done').map(e => e.item), final.output);
  assert.deepEqual(final.usage, { input_tokens: 317, output_tokens: 29, total_tokens: 346,
    input_tokens_details: { cached_tokens: 250, cache_write_tokens: 11 }, output_tokens_details: { reasoning_tokens: 9 } });
  assert.deepEqual(final.usage_metadata, { amount: '0.012', metadata: { native: 'opaque' } });
  const retained = [...body().input, ...final.output, user('FOLLOW_UP')];
  await f.infer('reconciled-follow-up', body(retained));
  const records = await f.records();
  assert.equal(records.filter(r => r.method === 'thread/start').length, 1, 'authoritative raw items retain native thread affinity');
  assert.deepEqual(records.filter(r => r.method === 'thread/inject_items').map(r => r.params.items), [body().input, [user('FOLLOW_UP')]]);
});

for (const mode of ['delta-quota-error', 'reasoning-auth-error', 'delta-auth-refresh']) {
  test(`adversarial ${mode} cannot release dispatch after generation`, { timeout: 10000 }, async t => {
    const f = await fixture(t, mode);
    await assert.rejects(f.infer('generated-error'), { class: mode === 'delta-quota-error' ? 'quota' : 'auth' });
    assert.deepEqual(f.events.filter(e => e.type === 'input_status').map(e => e.status), ['dispatched']);
    assert.ok(sseEvents(f.events, 'generated-error').some(e => e.delta?.startsWith('IRREVOCABLE_PARTIAL')));
    assert.equal(f.events.some(e => e.type === 'complete'), false);
    assert.equal((await f.records()).filter(r => r.method === 'turn/start').length, 1);
  });
}

test('adversarial genuine pre-output quota rejection still permits safe recovery', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'native-error');
  await assert.rejects(f.infer('not-generated'), { class: 'quota' });
  assert.deepEqual(f.events.filter(e => e.type === 'input_status').map(e => e.status), ['dispatched', 'rejected']);
  assert.equal(sseEvents(f.events, 'not-generated').some(e => e.delta), false);
});

test('adversarial due refresh asks the official owner to renew rather than reread unchanged material', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'normal', { owner: true });
  await f.provider.refresh({ force: false });
  assert.equal((await f.records()).find(r => r.method === 'account/read').params.refreshToken, true);
  assert.equal((await f.provider.credentials({})).data.tokens.refresh_token, 'official-renewed-refresh');
});

test('adversarial unchanged native refresh is not reported as successful renewal', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'renewal-unchanged', { owner: true });
  const before = await f.provider.credentials({});
  await assert.rejects(f.provider.refresh({ force: false }), { code: 'native_refresh_unavailable', class: 'transient' });
  assert.deepEqual(await f.provider.credentials({}), before);
});

for (const mode of ['renewal-account-error', 'renewal-discovery-error', 'renewal-quota-error']) {
  test(`adversarial ${mode} preserves rotated native export without false auth rejection`, { timeout: 10000 }, async t => {
    const f = await fixture(t, mode, { owner: true });
    if (mode === 'renewal-account-error') await assert.rejects(f.provider.refresh({ force: true }), { class: 'transient' });
    else {
      await f.provider.refresh({ force: true });
      await assert.rejects(f.provider.discover({}), { class: 'transient' });
    }
    const exported = await f.provider.credentials({});
    assert.equal(exported.data.tokens.access_token, 'official-renewed-access');
    assert.equal(exported.data.tokens.refresh_token, 'official-renewed-refresh');
    assert.deepEqual(exported.data.unknown_native_field, { keep: true });
  });
}

for (const mode of ['held-tail', 'held-reconciled', 'held-idless', 'held-multipart']) {
  test(`adversarial ${mode} reconciles native final items without replaying live generation`, { timeout: 10000 }, async t => {
    let release;
    const held = new Promise(resolve => { release = resolve; });
    const f = await fixture(t, mode, { emit: e => { if (e.type === 'quota' && e.data.fixtureCompletionHeld) release(); } });
    const pending = f.infer('reconcile');
    await held;
    try {
      assert.equal(sseEvents(f.events, 'reconcile').filter(e => e.type === 'response.output_text.delta').map(e => e.delta).join(''), 'Native answer');
    } finally { await f.releaseGate(); }
    await pending;
    const events = sseEvents(f.events, 'reconcile'), final = response(f.events, 'reconcile');
    const text = events.filter(e => e.type === 'response.output_text.delta').map(e => e.delta).join('');
    assert.equal(text, mode === 'held-tail' ? 'Native answer plus tail' : 'Native answer');
    assert.equal(final.output[1].content.map(part => part.text).join(''), mode === 'held-reconciled' ? 'Authoritative corrected answer'
      : mode === 'held-tail' ? 'Native answer plus tail' : 'Native answer');
    assert.equal(final.output[0].encrypted_content, 'EXACT_FINAL_CIPHERTEXT');
    assert.deepEqual(events.filter(e => e.type === 'response.output_item.done').map(e => e.item), final.output);
    assert.equal(events.filter(e => e.type === 'response.output_item.added').length, 2);
    if (mode === 'held-idless') assert.ok(final.output.every(item => !Object.hasOwn(item, 'id')));
    if (mode === 'held-multipart') assert.equal(final.output[1].content.length, 2);
    if (mode === 'held-tail') {
      assert.equal(events.filter(e => e.type === 'response.reasoning_summary_text.delta').map(e => e.delta).join(''), 'Native summary plus tail');
      assert.equal(events.filter(e => e.type === 'response.reasoning_text.delta').map(e => e.delta).join(''), 'Native reasoning plus tail');
    }
  });
}

test('adversarial missing native incremental notifications fail before inference', { timeout: 10000 }, async t => {
  await assert.rejects(fixture(t, 'missing-live-capability'), { code: 'native_capability_unavailable' });
});

for (const mode of ['summary-part-error', 'native-started-error', 'native-completed-error']) {
  test(`adversarial ${mode} retains the fence before a raw item completes`, { timeout: 10000 }, async t => {
    const f = await fixture(t, mode);
    await assert.rejects(f.infer('observed-generation'), { class: 'quota' });
    assert.deepEqual(f.events.filter(e => e.type === 'input_status').map(e => e.status), ['dispatched']);
    assert.equal(f.events.some(e => e.type === 'complete'), false);
    assert.equal((await f.records()).filter(r => r.method === 'turn/start').length, 1);
  });
}

for (const historyMode of ['new', 'appended', 'replaced']) {
  test(`round2 large ${historyMode} history crosses actual Codex JSONL framing and import echo`, { timeout: 30000 }, async t => {
    const f = await fixture(t);
    const large = user('L'.repeat(20 * 1024 * 1024));
    let input = [large];
    if (historyMode !== 'new') {
      const first = body([user('ORIGINAL_SMALL_HISTORY')]);
      await f.infer('small', first);
      if (historyMode === 'appended') input = [...first.input, ...response(f.events, 'small').output, large];
    }
    const request = body(input), bytes = Buffer.byteLength(JSON.stringify(request));
    assert.ok(bytes > 16 * 1024 * 1024 && bytes < 32 * 1024 * 1024);
    await f.infer('large', request);
    assert.equal(response(f.events, 'large').output[0].content[0].text, 'ACTUAL_NATIVE_REPLY');
    assert.equal(f.events.filter(e => e.type === 'complete' && e.id === 'large').length, 1);
    assert.equal(f.events.some(e => e.type === 'sse' && e.data.includes('LLLLLLLL')), false, 'import echo is not generated output');
    const records = await f.records(), injections = records.filter(r => r.method === 'thread/inject_items');
    assert.deepEqual(injections.at(-1).params.items, historyMode === 'appended' ? [large] : input);
    assert.equal(records.filter(r => r.method === 'thread/start').length, historyMode === 'replaced' ? 2 : 1);
  });
}

test('round2 large inbound import echo is bounded independently of outbound input', { timeout: 30000 }, async t => {
  const f = await fixture(t, 'large-import-echo');
  await f.infer('large-echo');
  assert.equal(response(f.events, 'large-echo').output[0].content[0].text, 'ACTUAL_NATIVE_REPLY');
  assert.equal(f.events.some(e => e.type === 'sse' && e.data.includes('EEEEEEEE')), false);
});

test('round2 oversized retained input is rejected before native dispatch', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  await assert.rejects(f.infer('too-large', body([user('X'.repeat(32 * 1024 * 1024))])), { code: 'native_data_limit', class: 'invalid' });
  assert.equal((await f.records()).some(r => r.method === 'thread/inject_items' || r.method === 'turn/start'), false);
  assert.equal(f.events.some(e => e.type === 'input_status'), false);
});

for (const [mode, expected] of [
  ['renewal-rejected', { code: 'auth_required', class: 'auth' }],
  ['renewal-transport-error', { code: 'native_client_failed', class: 'transient' }],
]) {
  test(`round2 ${mode} preserves truthful refresh classification`, { timeout: 10000 }, async t => {
    const f = await fixture(t, mode, { owner: true });
    const before = await f.provider.credentials({});
    await assert.rejects(f.provider.refresh({ force: false }), expected);
    assert.deepEqual(await f.provider.credentials({}), before);
    assert.equal((await f.records()).some(r => r.method === 'turn/start'), false);
    assert.equal(f.events.some(e => JSON.stringify(e).includes('SECRET_')), false);
  });
}

test('round2 inference does not depend on an unrelated native quota read', { timeout: 10000 }, async t => {
  const f = await fixture(t, 'renewal-quota-error');
  await f.infer('without-quota');
  assert.equal(response(f.events, 'without-quota').output[0].content[0].text, 'ACTUAL_NATIVE_REPLY');
  assert.equal((await f.records()).filter(r => r.method === 'account/rateLimits/read').length, 0);
  await assert.rejects(f.provider.discover({}), { class: 'transient' });
});

for (const mode of ['oversized-line', 'oversized-generated']) {
  test(`round2 ${mode} retains its independent bounded rejection`, { timeout: 30000 }, async t => {
    const f = await fixture(t, mode);
    await assert.rejects(f.infer('bounded'), { code: 'native_data_limit', class: 'invalid' });
    assert.equal(f.events.some(e => e.type === 'complete'), false);
    assert.equal(f.events.some(e => e.type === 'sse' && e.data.includes('GGGGGGGG')), false);
    assert.deepEqual(f.events.filter(e => e.type === 'input_status').map(e => e.status), ['dispatched']);
  });
}

for (const [mode, code] of [['invalid-import', 'invalid_request'], ['encrypted-error', 'invalid_encrypted_content']]) {
  test(`Codex ${mode} fails without transient retries or private error text`, { timeout: 10000 }, async t => {
    const f = await fixture(t, mode);
    await assert.rejects(f.infer('invalid'), e => e.code === code && e.class === 'invalid' && !e.message.includes('SECRET_'));
    assert.equal(f.events.some(e => JSON.stringify(e).includes('SECRET_')), false);
    assert.equal((await f.records()).filter(r => r.method === 'turn/start').length, mode === 'invalid-import' ? 0 : 1);
  });
}

test('Codex shorthand messages import losslessly and keep caller history unchanged', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  const input = [
    { role: 'developer', content: 'Exact instructions' },
    { type: 'message', role: 'assistant', content: 'Exact progress', phase: 'commentary' },
    { role: 'user', content: '' },
  ];
  const original = JSON.stringify(input);
  await f.infer('shorthand', body(input));
  assert.equal(response(f.events, 'shorthand').output[0].content[0].text, 'ACTUAL_NATIVE_REPLY');
  assert.equal(JSON.stringify(input), original);
  assert.deepEqual((await f.records()).find(r => r.method === 'thread/inject_items').params.items, [
    { type: 'message', role: 'developer', content: [{ type: 'input_text', text: 'Exact instructions' }] },
    { type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'Exact progress' }], phase: 'commentary' },
    { type: 'message', role: 'user', content: [{ type: 'input_text', text: '' }] },
  ]);
});

test('Codex rejects unidentified encrypted reasoning before native inference', { timeout: 10000 }, async t => {
  const f = await fixture(t);
  await assert.rejects(f.infer('unbound', body([{ type: 'reasoning', summary: [], encrypted_content: 'synthetic' }])),
    { code: 'missing_reasoning_item_id', class: 'invalid' });
  assert.equal((await f.records()).some(r => r.method === 'thread/start' || r.method === 'turn/start'), false);
});
