import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, mkdir, writeFile, rm, readFile, stat, realpath, readdir } from 'node:fs/promises';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { createProvider } from '../../src/provider/native_cli/claude.mjs';

// Protocol-level SDK harness: independent scripted native events and serialized
// MCP callbacks exercise the provider's real queue, admission and session logic.
// Production client qualification remains the parent's isolated native smoke.
const registry = new Map();
globalThis[Symbol.for('noli.claude.boundary.tests')] = registry;
const creds = token => ({ claudeAiOauth: { accessToken: token, refreshToken: 'synthetic-refresh',
  expiresAt: Date.now() + 3600000, scopes: ['user:inference'], subscriptionType: 'pro' } });
const user = content => ({ role: 'user', content });
const assistant = content => ({ role: 'assistant', content });
const tool = { name: 'read', description: 'Read exact bytes', input_schema: {
  type: 'object', properties: { path: { anyOf: [{ type: 'string' }, { type: 'null' }] } }, required: ['path'], additionalProperties: false,
}, cache_control: { type: 'ephemeral', ttl: '1h' } };
const body = (messages, extra = {}) => ({ model: 'native-advertised-model', max_tokens: 4096,
  system: [{ type: 'text', text: 'OMP instructions', cache_control: { type: 'ephemeral' } }], messages, ...extra });
const request = (provider, value, extra = {}) => provider.infer({ id: 'inference', session: 'producer', purpose: 'main', body: value, ...extra });
const wire = events => events.filter(event => event.type === 'sse').map(event => JSON.parse(event.data.split('\ndata: ')[1]));
const projection = query => JSON.parse(query.nativeSettings.env.CLAUDE_CODE_EXTRA_BODY);

class FakeQuery {
  constructor(harness, args) {
    this.harness = harness; this.args = args; this.frames = []; this.waiters = []; this.closed = false;
    this.input = this.readInput();
  }
  async readInput() {
    try {
      for await (const prompt of this.args.prompt) {
        this.harness.prompts.push(prompt);
        await this.harness.onPrompt?.(this, prompt);
      }
    } catch (error) { this.harness.inputError = error; }
  }
  [Symbol.asyncIterator]() { return this; }
  next() {
    if (this.frames.length) return Promise.resolve({ value: this.frames.shift(), done: false });
    if (this.closed) return Promise.resolve({ done: true });
    return new Promise(resolve => this.waiters.push(resolve));
  }
  push(frame) {
    if (this.closed) return;
    const waiter = this.waiters.shift();
    if (waiter) waiter({ value: frame, done: false }); else this.frames.push(frame);
  }
  event(event) { this.push({ type: 'stream_event', parent_tool_use_id: null, event }); }
  respond(content, { usage = { input_tokens: 11, output_tokens: 17 }, stop = 'end_turn' } = {}) {
    this.event({ type: 'message_start', message: { id: 'msg_native', type: 'message', role: 'assistant', model: 'native-advertised-model', content: [], usage: { input_tokens: usage.input_tokens, output_tokens: 1 } } });
    content.forEach((block, index) => {
      if (block.type === 'text') {
        this.event({ type: 'content_block_start', index, content_block: { type: 'text', text: '' } });
        this.event({ type: 'content_block_delta', index, delta: { type: 'text_delta', text: block.text } });
      } else if (block.type === 'tool_use') {
        this.event({ type: 'content_block_start', index, content_block: { ...block, input: {} } });
        this.event({ type: 'content_block_delta', index, delta: { type: 'input_json_delta', partial_json: JSON.stringify(block.input) } });
      } else this.event({ type: 'content_block_start', index, content_block: block });
      this.event({ type: 'content_block_stop', index });
    });
    this.event({ type: 'message_delta', delta: { stop_reason: stop, stop_sequence: null }, usage: { output_tokens: usage.output_tokens } });
    this.event({ type: 'message_stop' });
  }
  close() { this.closed = true; for (const resolve of this.waiters.splice(0)) resolve({ done: true }); }
  async supportedModels() { this.harness.controls.push('models'); return this.harness.models ?? [{ value: 'native-advertised-model', displayName: 'Native model', supportedEffortLevels: ['high'] }]; }
  async accountInfo() { this.harness.controls.push('account'); return { email: 'synthetic@example.invalid', subscriptionType: 'pro', accessToken: 'must-not-escape' }; }
  async getUsage(options) { this.harness.controls.push(options); return await this.harness.onUsage?.(this, options) ?? { rate_limits_available: true, rate_limits: { five_hour: { utilization: 25 } } }; }
}

async function setup(t, { onPrompt, emit, cliSource } = {}) {
  const root = await mkdtemp(path.join(tmpdir(), 'noli-claude-boundary-'));
  const id = root;
  const harness = { queries: [], prompts: [], controls: [], inputStatuses: [], onPrompt, results: [], callbackIds: [] };
  registry.set(id, harness);
  const sdkDir = path.join(root, 'sdk', 'node_modules', '@anthropic-ai', 'claude-agent-sdk');
  const dep = path.join(root, 'sdk', 'node_modules', '@modelcontextprotocol', 'sdk');
  await mkdir(sdkDir, { recursive: true });
  await mkdir(path.join(dep, 'server'), { recursive: true });
  await writeFile(path.join(dep, 'package.json'), JSON.stringify({ type: 'module', exports: { './server/mcp.js': './server/mcp.js', './types.js': './types.js' } }));
  await writeFile(path.join(dep, 'server', 'mcp.js'), `export class McpServer { constructor() { this.handlers = new Map(); this.server = { setRequestHandler: (schema, callback) => this.handlers.set(schema.method, callback) }; } async close() {} }`);
  await writeFile(path.join(dep, 'types.js'), `export const ListToolsRequestSchema={method:'list'}; export const CallToolRequestSchema={method:'call'};`);
  const module = path.join(sdkDir, 'sdk.mjs');
  harness.query = args => {
    const nativeSettings = args.options.settings;
    const query = new FakeQuery(harness, args);
    query.nativeSettings = nativeSettings;
    harness.queries.push(query);
    return query;
  };
  await writeFile(module, `const harness = globalThis[Symbol.for('noli.claude.boundary.tests')].get(${JSON.stringify(id)});
export const query = args => harness.query(args);
export class InMemorySessionStore { constructor(){this.rows=new Map()} async append(key, rows){this.rows.set(JSON.stringify(key), [...(this.rows.get(JSON.stringify(key))??[]), ...rows])} async load(key){return this.rows.get(JSON.stringify(key))??null} }`);
  const events = [];
  const home = path.join(root, 'account');
  const executable = cliSource ? path.join(root, 'official-client-fixture.mjs') : '/selected/official/claude';
  if (cliSource) await writeFile(executable, `#!${process.execPath}\n${cliSource}`, { mode: 0o700 });
  const provider = await createProvider({ executable, sdkModule: pathToFileURL(module).href,
    home, cwd: path.join(root, 'empty'), env: { PATH: '/usr/bin:/bin', USER: 'synthetic',
      ANTHROPIC_API_KEY: 'inherited-secret-must-not-escape', CLAUDE_CONFIG_DIR: '/wrong-account',
      CLAUDE_CODE_OAUTH_SCOPES: 'user:inference user:profile inherited:scope' },
    emit: async event => {
      if (event.type === 'input_status') harness.inputStatuses.push(event); else events.push(event);
      await emit?.(event);
    } });
  await provider.importCredentials({ format: 'claude-code', data: creds('synthetic-access'), allowRefresh: false });
  t.after(async () => { await provider.close(); registry.delete(id); await rm(root, { recursive: true, force: true }); });
  return { provider, harness, events, home, sdkModule: pathToFileURL(module).href };
}

async function call(query, id, input = { path: 'native.txt' }) {
  query.harness.callbackIds.push(id);
  return query.args.options.mcpServers.omp.instance.handlers.get('call')({ params: {
    name: 'read', arguments: input, _meta: { 'claudecode/toolUseId': id },
  } });
}

test('discovery uses native control requests without prompting or fabricated limits', async t => {
  const { provider, harness, events } = await setup(t);
  const result = await provider.discover();
  assert.deepEqual(harness.prompts, []);
  assert.deepEqual(harness.controls, ['models', 'account', { skip_behaviors: true }]);
  assert.equal(result.models[0].id, 'native-advertised-model');
  assert.equal(result.models[0].contextWindow, undefined);
  assert.deepEqual(result.models[0].metadata.nativeCapabilities, { tools: true, parallel_tools: true });
  assert.equal(result.models[0].metadata.nativeCapabilities.strict_tools, undefined);
  assert.equal(result.models[0].metadata.nativeCapabilities.structured_output, undefined);
  assert.equal(result.models[0].metadata.displayName, 'Native model');
  assert.equal(result.account.accessToken, undefined);
  assert.equal(result.quota.rate_limits.five_hour.utilization, 25);
  assert.deepEqual(events, []);
});

test('discovery exposes exact versions without listing native shortcuts or duplicating their resolutions', async t => {
  const { provider, harness } = await setup(t);
  harness.models = [
    { value: 'default', displayName: 'Default (recommended)', resolvedModel: 'claude-opus-5-5', description: 'Opus 5.5 · Recommended', supportedEffortLevels: ['medium'] },
    { value: 'opus', displayName: 'Opus', resolvedModel: 'claude-opus-5-5', description: 'Opus 5.5 · Complex tasks', supportedEffortLevels: ['high', 'max'] },
    { value: 'claude-opus-4-8', displayName: 'Opus', description: 'Earlier supported version', supportedEffortLevels: ['high'] },
    { value: 'fable', displayName: 'Fable', resolvedModel: 'claude-fable-5-2', description: 'Fable 5.2 · Complex reasoning' },
    { value: 'claude-fable-5-2', displayName: 'Fable 5.2', supportedEffortLevels: ['max'] },
  ];
  const { models } = await provider.discover();
  const visible = models.filter(model => model.metadata.visibility !== 'shortcut');
  assert.deepEqual(visible.map(model => model.id).sort(), ['claude-fable-5-2', 'claude-opus-4-8', 'claude-opus-5-5']);
  assert.deepEqual(visible.map(model => model.name).sort(), ['Claude Fable 5.2', 'Claude Opus 4.8', 'Claude Opus 5.5']);
  assert.deepEqual(visible.find(model => model.id === 'claude-opus-5-5').efforts, ['high', 'max']);
  assert.deepEqual(visible.find(model => model.id === 'claude-fable-5-2').efforts, ['max']);
  assert.equal(models.find(model => model.id === 'opus').metadata.visibility, 'shortcut', 'existing saved alias routes remain usable but are not picker choices');
  // Each shortcut names the listed model it resolves to, so every account serving that model serves it.
  assert.deepEqual(models.filter(model => model.metadata.visibility === 'shortcut').map(model => [model.id, model.metadata.variant_of]),
    [['default', 'claude-opus-5-5'], ['opus', 'claude-opus-5-5'], ['fable', 'claude-fable-5-2']]);
  assert.deepEqual(harness.prompts, []);
  assert.deepEqual(harness.controls, ['models', 'account', { skip_behaviors: true }]);

  harness.models = [{ value: 'opus', displayName: 'Opus', resolvedModel: 'claude-opus-6-0' }];
  const refreshed = await provider.discover();
  assert.deepEqual(refreshed.models.filter(model => model.metadata.visibility !== 'shortcut').map(model => [model.id, model.name]), [['claude-opus-6-0', 'Claude Opus 6.0']]);
});

test('discovery never guesses fixed model IDs from a native quick-pick description', async t => {
  const { provider, harness } = await setup(t);
  harness.models = [
    { value: 'default', displayName: 'Default (recommended)', description: 'Opus 9.9 · Recommended' },
    { value: 'opus[1m]', displayName: 'Opus extended', description: 'Opus 9.9 · More context' },
    { value: 'claude-sonnet-4-5-20250929', displayName: 'Sonnet' },
  ];
  const { models } = await provider.discover();
  assert.deepEqual(models.filter(model => model.metadata.visibility !== 'shortcut').map(model => [model.id, model.name]), [['claude-sonnet-4-5-20250929', 'Claude Sonnet 4.5 (20250929)']]);
  assert.ok(models.every(model => model.metadata.variant_of === undefined), 'an unresolved shortcut names no target');
  assert.deepEqual(harness.prompts, []);
});

test('imported native grants control quota discovery without inherited profile access', async t => {
  const { provider, harness, events } = await setup(t);
  let usageRequests = 0;
  // Selected CLI 2.1.327: th() -> Sx() uses this official token-mode
  // override or inference-only defaults; _Mr() fetches quota only when
  // Pt() && rf() confirm subscription inference and profile grants.
  harness.onUsage = query => {
    const scopes = query.args.options.env.CLAUDE_CODE_OAUTH_SCOPES?.split(/\s+/).filter(Boolean) ?? ['user:inference'];
    const available = scopes.includes('user:inference') && scopes.includes('user:profile');
    if (available) usageRequests++;
    return { rate_limits_available: available,
      rate_limits: available ? { five_hour: { utilization: 25 } } : null };
  };
  for (const [scopes, available] of [
    [['user:inference', 'user:profile'], true],
    [['user:inference'], false],
    [['unknown:native-grant'], false],
    [undefined, false],
    [[], false],
    [['user:inference', 'unknown user:profile'], false],
    [['user:inference', 'user:profile'], true],
  ]) {
    const data = creds('synthetic-granted-access');
    if (scopes === undefined) delete data.claudeAiOauth.scopes;
    else data.claudeAiOauth.scopes = scopes;
    await provider.importCredentials({ format: 'claude-code', data, allowRefresh: false });
    const quotaRequestsBefore = usageRequests;
    const result = await provider.discover();
    assert.equal(result.models[0].id, 'native-advertised-model');
    assert.equal(result.quota.rate_limits_available, available);
    assert.deepEqual(result.quota.rate_limits, available ? { five_hour: { utilization: 25 } } : null);
    assert.equal(usageRequests - quotaRequestsBefore, Number(available));
    if (scopes?.[0] === 'unknown:native-grant') {
      assert.equal(harness.queries.at(-1).args.options.env.CLAUDE_CODE_OAUTH_SCOPES, 'unknown:native-grant');
    }
    assert.deepEqual((await provider.credentials()).data, data);
  }
  assert.equal(usageRequests, 2);
  assert.deepEqual(harness.prompts, []);
  assert.deepEqual(events, []);
});

test('SSE preserves signed blocks and native usage once, ignores aggregate usage', async t => {
  const { provider, harness, events } = await setup(t, { onPrompt(query) {
    query.respond([{ type: 'thinking', thinking: 'native reasoning', signature: 'signed-native' }, { type: 'text', text: 'streamed token' }]);
    query.push({ type: 'result', subtype: 'success', usage: { output_tokens: 999999 }, modelUsage: { aggregate: 999999 } });
  } });
  await request(provider, body([user('hello')]));
  const stream = wire(events);
  assert.equal(stream.filter(event => event.type === 'message_delta').length, 1);
  assert.equal(stream.find(event => event.type === 'message_delta').usage.output_tokens, 17);
  assert.equal(stream.find(event => event.content_block?.type === 'thinking').content_block.signature, 'signed-native');
  assert.equal(events.filter(event => event.type === 'complete').length, 1);
  assert.equal(harness.queries[0].closed, true);
  assert.ok(!JSON.stringify(events).includes('999999'));
});

for (const purpose of ['main', 'subagent']) test(`${purpose}: parallel IDs admitted before serialized callbacks resume with exact OMP history`, async t => {
  const calls = [
    { type: 'tool_use', id: 'native-a', name: 'read', input: { path: 'a' } },
    { type: 'tool_use', id: 'native-b', name: 'read', input: { path: 'b' } },
  ];
  let callbackStarted;
  const started = new Promise(resolve => { callbackStarted = resolve; });
  let launches = 0;
  const { provider, harness, events } = await setup(t, { async onPrompt(query) {
    if (++launches === 1) {
      query.respond(calls, { stop: 'tool_use' });
      query.push({ type: 'result', subtype: 'error_max_turns', is_error: true });
      callbackStarted();
      harness.results.push(await call(query, 'native-a', calls[0].input));
      assert.fail('the old callback must not generate another native request');
    } else {
      const exact = projection(query);
      assert.deepEqual(exact.messages.at(-2).content, calls);
      assert.deepEqual(exact.messages.at(-1).content, [
        { type: 'tool_result', tool_use_id: 'native-b', content: [{ type: 'text', text: 'exact result b' }], is_error: true },
        { type: 'tool_result', tool_use_id: 'native-a', content: 'exact result a' },
      ]);
      query.respond([{ type: 'text', text: 'continued once' }]);
      query.push({ type: 'result', subtype: 'error_max_turns', is_error: true });
    }
  } });
  const first = body([user('read both')], { tools: [tool] });
  await request(provider, first, { purpose });
  await started;
  assert.deepEqual(harness.callbackIds, ['native-a']);
  const content = calls.map(block => ({ ...block, name: 'read' }));
  const resultBlocks = [{ type: 'text', text: 'exact result b' }];
  await request(provider, body([...first.messages, assistant(content), user([
    { type: 'tool_result', tool_use_id: 'native-b', content: resultBlocks, is_error: true },
    { type: 'tool_result', tool_use_id: 'native-a', content: 'exact result a' },
  ])], { tools: [tool] }), { id: 'continuation', purpose });
  assert.deepEqual(harness.callbackIds, ['native-a'], 'the second serialized callback must never replay after OMP history import');
  assert.deepEqual(harness.results, []);
  assert.equal(harness.queries[0].closed, true);
  assert.equal(harness.queries[1].args.options.resume, harness.queries[0].args.options.sessionId);
  assert.equal(wire(events).filter(event => event.type === 'message_stop').length, 2);
  assert.deepEqual(wire(events).filter(event => event.delta?.type === 'text_delta').map(event => event.delta.text), ['continued once']);
  assert.deepEqual(harness.inputStatuses, [
    { type: 'input_status', id: 'inference', status: 'dispatched' },
    { type: 'input_status', id: 'continuation', status: 'dispatched' },
  ]);
  assert.deepEqual(wire(events).filter(event => event.content_block?.type === 'tool_use').map(event => [event.content_block.id, event.content_block.name]), [['native-a', 'read'], ['native-b', 'read']]);
  const advertised = await harness.queries[0].args.options.mcpServers.omp.instance.handlers.get('list')();
  assert.deepEqual(advertised.tools[0].inputSchema, tool.input_schema);
});

test('successive tool boundaries refresh exact native history without reusing stale process overrides', async t => {
  let turn = 0;
  const expected = [];
  const { provider, harness, events } = await setup(t, { async onPrompt(query) {
    const current = turn++;
    const exact = projection(query);
    assert.deepEqual(exact.messages, expected[current]);
    if (current < 2) {
      const id = `native-${current}`;
      query.respond([{ type: 'tool_use', id, name: 'read', input: { path: id } }], { stop: 'tool_use' });
      await call(query, id);
      assert.fail('an old callback must not advance after a supplied result');
    } else query.respond([{ type: 'text', text: 'both exact results consumed' }]);
  } });
  const input = body([user('two stages')], { tools: [tool] });
  for (let index = 0; index < 3; index++) {
    expected.push(structuredClone(input.messages));
    await request(provider, structuredClone(input), { id: `turn-${index}` });
    if (index < 2) input.messages.push(assistant([{ type: 'tool_use', id: `native-${index}`, name: 'read', input: { path: `native-${index}` } }]),
      user([{ type: 'tool_result', tool_use_id: `native-${index}`, content: `exact OMP result ${index}` }]));
  }
  assert.deepEqual(harness.callbackIds, ['native-0', 'native-1']);
  assert.equal(harness.queries[1].args.options.resume, harness.queries[0].args.options.sessionId);
  assert.equal(harness.queries[2].args.options.resume, harness.queries[0].args.options.sessionId);
  assert.equal(wire(events).filter(event => event.type === 'message_stop').length, 3);
  assert.equal(events.filter(event => event.type === 'complete').length, 3);
});

test('retained import keeps images, historical tools, results and signed thinking without replay', async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'done' }]); } });
  const image = { type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'history-image' } };
  const retained = [user([image]), assistant([
    { type: 'thinking', thinking: 'retained', signature: 'opaque-signature' },
    { type: 'tool_use', id: 'old-id', name: 'read', input: { path: 'old' } },
  ]), user([{ type: 'tool_result', tool_use_id: 'old-id', content: [image] }]), assistant([{ type: 'text', text: 'old answer' }])];
  await request(provider, body([...retained, user('continue')], { tools: [tool] }));
  const query = harness.queries[0];
  const entries = [...query.args.options.sessionStore.rows.values()][0];
  assert.deepEqual(entries[0].message.content, [image]);
  assert.equal(entries[1].message.content[0].signature, 'opaque-signature');
  assert.equal(entries[1].message.content[1].name, 'read');
  assert.equal(entries[2].sourceToolAssistantUUID, entries[1].uuid);
  assert.deepEqual(entries[2].message.content[0].content, [image]);
  assert.equal(harness.prompts.length, 1);
  assert.equal(harness.prompts[0].message.content, 'continue');
  const exact = projection(harness.queries[0]);
  assert.deepEqual(exact.messages, [...retained, user('continue')]);
  assert.deepEqual(harness.callbackIds, []);
});

test('append-only history preserves native session, while replacement and purposes are isolated', async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'answer' }]); } });
  const initial = body([user('first')]);
  await request(provider, initial);
  const nativeId = harness.queries[0].args.options.sessionId;
  const appended = body([...initial.messages, assistant([{ type: 'text', text: 'answer' }]), user('next')], { max_tokens: 2000 });
  await request(provider, appended);
  assert.equal(harness.queries[1].args.options.resume, nativeId, 'generation controls restart the process, not retained native history');
  await request(provider, body([user('replacement')]));
  assert.notEqual(harness.queries[2].args.options.sessionId, nativeId);
  await request(provider, body([user('separate summary')]), { purpose: 'compaction' });
  assert.notEqual(harness.queries[3].args.options.sessionId, harness.queries[2].args.options.sessionId);
});

test('mid-conversation tool changes become the native tool list, never system history', async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'revived' }]); } });
  const write = { ...tool, name: 'write', defer_loading: true };
  const retained = [user('first'), assistant([{ type: 'text', text: 'answer' }])];
  const change = { role: 'system', content: [{ type: 'tool_addition', tool: { type: 'tool_reference', name: 'write' } },
    { type: 'tool_removal', tool: { type: 'tool_reference', name: 'read' } }] };
  await request(provider, body([...retained, change, user('after the device change')], { tools: [tool, write] }));
  const exact = projection(harness.queries[0]);
  assert.deepEqual(exact.messages, [...retained, user('after the device change')]);
  assert.deepEqual(exact.tools, [{ ...tool, name: 'write' }]);
  const entries = [...harness.queries[0].args.options.sessionStore.rows.values()][0];
  assert.ok(entries.every(entry => entry.type !== 'system'));
  const unknown = { role: 'system', content: [{ type: 'tool_addition', tool: { type: 'tool_reference', name: 'missing' } }] };
  await assert.rejects(request(provider, body([user('x'), unknown, user('y')], { tools: [tool] })), { code: 'invalid_tool_change' });
});

test('a trailing background notice is delivered as the user turn instead of failing', async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'resumed' }]); } });
  const retained = [user('start'), assistant([{ type: 'text', text: 'working' }])];
  const notice = { role: 'system', content: [{ type: 'text', text: '<system-notice>Background job bg_1 has completed.</system-notice>' }] };
  await request(provider, body([...retained, notice]));
  assert.equal(harness.prompts.length, 1);
  assert.deepEqual(harness.prompts[0].message, user([{ type: 'text', text: '<system-notice>Background job bg_1 has completed.</system-notice>' }]));
  assert.deepEqual(projection(harness.queries[0]).messages.slice(0, 2), retained);
});

test('an empty system message is dropped: it can neither end the request nor break the native session', async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'resumed' }]); } });
  const retained = [user('start'), assistant([{ type: 'text', text: 'working' }]), user('continue')];
  const reminder = { role: 'system', content: [{ type: 'text', text: '<system-reminder>state reset</system-reminder>' }] };
  const empty = { role: 'system', content: [] };
  // The first request after a compaction ended with this empty reminder (2026-11-24).
  await request(provider, body([...retained, reminder, empty]), { session: 'compacted' });
  assert.deepEqual(harness.prompts[0].message, user([{ type: 'text', text: '<system-reminder>state reset</system-reminder>' }]));
  // OMP keeps sending it in later history; the native session continues.
  await request(provider, body([...retained, empty]));
  const nativeId = harness.queries[1].args.options.resume;
  assert.ok(nativeId);
  await request(provider, body([...retained, empty, assistant([{ type: 'text', text: 'resumed' }]), user('next')]));
  assert.equal(harness.queries[2].args.options.resume, nativeId);
  assert.deepEqual(harness.prompts[2].message, user('next'));
});

test('nonowner expiry fails before creating a native process and import changes account-scoped access env', async t => {
  const { provider, harness, events, home } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'done' }]); } });
  const expired = creds('expired-secret'); expired.claudeAiOauth.expiresAt = 0;
  await provider.importCredentials({ format: 'claude-code', data: expired, allowRefresh: false });
  await assert.rejects(request(provider, body([user('do not send')])), { code: 'native_credentials_expired' });
  assert.equal(harness.queries.length, 0);
  assert.deepEqual(events, []);
  await provider.importCredentials({ format: 'claude-code', data: creds('new-access'), allowRefresh: false });
  await request(provider, body([user('send')]));
  const options = harness.queries[0].args.options;
  assert.equal(options.pathToClaudeCodeExecutable, '/selected/official/claude');
  assert.equal(options.env.CLAUDE_CODE_OAUTH_TOKEN, 'new-access');
  assert.equal(options.env.CLAUDE_CODE_OAUTH_REFRESH_TOKEN, undefined);
  assert.equal(options.env.ANTHROPIC_API_KEY, undefined);
  assert.equal(options.env.CLAUDE_CONFIG_DIR, path.join(home, '.claude'));
  assert.ok(options.env.CLAUDE_SECURESTORAGE_CONFIG_DIR.startsWith(path.join(home, 'native-credentials')));
  assert.equal((await stat(path.join(options.env.CLAUDE_SECURESTORAGE_CONFIG_DIR, '.credentials.json'))).mode & 0o777, 0o600);
  assert.equal((await provider.credentials()).data.claudeAiOauth.refreshToken, 'synthetic-refresh');
  assert.ok(!JSON.stringify(events).includes('new-access'));
});

test('owner credential export reads native renewal rather than stale imported refresh material', async t => {
  if (process.platform === 'darwin') return t.skip('macOS native keychain/file preference requires isolated official-client qualification');
  const { provider, harness } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'done' }]); } });
  await provider.importCredentials({ format: 'claude-code', data: creds('before-renewal'), allowRefresh: true });
  await request(provider, body([user('owner')]));
  const dir = harness.queries[0].args.options.env.CLAUDE_SECURESTORAGE_CONFIG_DIR;
  await writeFile(path.join(dir, '.credentials.json'), JSON.stringify(creds('renewed-by-official-cli')));
  assert.equal((await provider.credentials()).data.claudeAiOauth.accessToken, 'renewed-by-official-cli');
});

test('cancellation kills the pending native boundary and credential replacement cannot race an active request', async t => {
  let accepted;
  const ready = new Promise(resolve => { accepted = resolve; });
  const { provider, harness, events } = await setup(t, { onPrompt() { accepted(); } });
  const controller = new AbortController();
  const inference = request(provider, body([user('wait')]), { signal: controller.signal });
  await ready;
  await assert.rejects(provider.importCredentials({ format: 'claude-code', data: creds('racing-secret'), allowRefresh: false }), { code: 'busy' });
  controller.abort();
  await assert.rejects(inference, { code: 'cancelled' });
  assert.equal(harness.queries[0].closed, true);
  assert.equal(events.some(event => event.type === 'complete'), false);
});

test('native errors cannot leak stderr or trigger synthetic fallback responses', async t => {
  const { provider, harness, events } = await setup(t, { onPrompt(query) {
    query.args.options.stderr('raw stderr secret history token');
    query.push({ type: 'assistant', error: 'authentication_failed', message: { content: 'secret provider body' } });
  } });
  await assert.rejects(request(provider, body([user('private history')])), error => error.code === 'refresh_required' && !/secret|history|token/.test(error.message));
  assert.deepEqual(events, []);
  assert.equal(harness.queries[0].closed, true);
});

test('a usage-limit rejection carries its own rate-limit record without publishing it as quota', async t => {
  const info = { status: 'rejected', rateLimitType: 'seven_day_overage_included', resetsAt: 1794563940, overageDisabledReason: 'org_level_disabled' };
  const { provider, events } = await setup(t, { onPrompt(query) {
    query.push({ type: 'assistant', error: 'rate_limit', api_error_params: { rate_limit_info: info }, message: { content: 'limit' } });
  } });
  await assert.rejects(request(provider, body([user('fable')])), error => error.code === 'native_quota' && error.rateLimit === info);
  assert.equal(events.some(event => event.type === 'quota'), false);
});

test('native retry and incomplete stream fail visibly rather than completing or starting fallback', async t => {
  const { provider, harness, events } = await setup(t, { onPrompt(query) {
    query.push({ type: 'system', subtype: 'api_retry', error: 'synthetic' });
  } });
  await assert.rejects(request(provider, body([user('retry forbidden')])), { code: 'native_generation_boundary_violation', class: 'transient' });
  assert.equal(harness.queries.length, 1);
  assert.equal(events.length, 0);
  harness.onPrompt = query => { query.event({ type: 'message_start', message: { id: 'partial', content: [], usage: {} } }); query.close(); };
  await assert.rejects(request(provider, body([user('partial stream')])), { code: 'native_incomplete_response' });
  assert.equal(events.some(event => event.type === 'complete'), false);
});

// #148: a contract break while tool input was streaming became a permanent
// "model does not support" 400, so OMP ended the turn instead of retrying it.
test('a stream-contract break during tool input streaming is a retryable client failure', async t => {
  for (const [interrupt, code] of [
    [query => query.push({ type: 'system', subtype: 'api_retry', error: 'synthetic' }), 'native_generation_boundary_violation'],
    [query => query.event({ type: 'message_start', message: { id: 'second', content: [], usage: {} } }), 'native_duplicate_response'],
    [query => query.event({ type: 'content_block_delta', index: 7, delta: { type: 'text_delta', text: 'x' } }), 'native_invalid_stream'],
  ]) {
    const { provider, events } = await setup(t, { onPrompt(query) {
      query.event({ type: 'message_start', message: { id: 'msg_native', type: 'message', role: 'assistant', model: 'native-advertised-model', content: [], usage: { input_tokens: 1, output_tokens: 1 } } });
      query.event({ type: 'content_block_start', index: 0, content_block: { type: 'tool_use', id: 'toolu_partial', name: 'read', input: {} } });
      query.event({ type: 'content_block_delta', index: 0, delta: { type: 'input_json_delta', partial_json: '{"path":"' } });
      interrupt(query);
    } });
    await assert.rejects(request(provider, body([user('write a file')], { tools: [tool] })), { code, class: 'transient' });
    assert.ok(wire(events).some(event => event.type === 'content_block_delta'), 'the break happened after output was delivered');
    assert.equal(events.some(event => event.type === 'complete'), false);
  }
});

test('official runtime composes system text while OMP tools and history retain exact cache controls', async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'done' }]); } });
  const input = body([user('exact request')], { tools: [tool], tool_choice: { type: 'tool', name: 'read' },
    thinking: { type: 'enabled', budget_tokens: 1024 } });
  await request(provider, input);
  const options = harness.queries[0].args.options;
  const extra = projection(harness.queries[0]);
  assert.deepEqual(extra.messages, input.messages);
  assert.equal(Object.hasOwn(extra, 'system'), false, 'native billing and identity are never replaced');
  assert.equal(Object.hasOwn(extra, 'metadata'), false, 'native metadata remains client-owned');
  assert.deepEqual(options.systemPrompt, ['OMP instructions']);
  assert.deepEqual(extra.tools, [tool]);
  assert.deepEqual(extra.thinking, input.thinking);
  assert.equal(extra.tool_choice.name, 'read');
  assert.equal(options.env.CLAUDE_CODE_MAX_RETRIES, '0');
  assert.equal(options.maxTurns, 1);
  assert.equal(options.env.CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK, '1');
  assert.equal(options.env.DISABLE_COMPACT, '1');
  assert.deepEqual(options.tools, []);
  assert.deepEqual(options.settingSources, []);
  assert.equal(harness.queries[0].nativeSettings.syncClaudeAiSkills, false);
  assert.equal(options.extraArgs['disable-slash-commands'], null);
  assert.equal((await options.canUseTool('Bash', {})).behavior, 'deny');
  assert.equal((await options.canUseTool('read', { path: 'a' })).behavior, 'allow');
});

test('refresh requires owner authority and actual native credential renewal without paid inference', async t => {
  if (process.platform === 'darwin') return t.skip('native macOS credential storage is qualified by the parent with the official client');
  const { provider, harness } = await setup(t);
  await assert.rejects(provider.refresh({ force: true }), { code: 'refresh_required' });
  assert.equal(harness.queries.length, 0);
  await provider.importCredentials({ format: 'claude-code', data: creds('valid-native-access'), allowRefresh: true });
  await assert.rejects(provider.refresh({ force: true }), { code: 'native_refresh_unavailable' });
  assert.deepEqual(harness.prompts, []);
  const nearExpiry = creds('old-access'); nearExpiry.claudeAiOauth.expiresAt = Date.now() + 1000;
  await provider.importCredentials({ format: 'claude-code', data: nearExpiry, allowRefresh: true });
  harness.onUsage = async query => {
    const dir = query.args.options.env.CLAUDE_SECURESTORAGE_CONFIG_DIR;
    await writeFile(path.join(dir, '.credentials.json'), JSON.stringify(creds('renewed-native-access')));
  };
  const result = await provider.refresh({ force: false });
  assert.equal(result.account.subscriptionType, 'pro');
  assert.equal((await provider.credentials()).data.claudeAiOauth.accessToken, 'renewed-native-access');
  assert.deepEqual(harness.prompts, []);
});

test('same-session admission precedes asynchronous credential lookup', async t => {
  let accepted;
  const ready = new Promise(resolve => { accepted = resolve; });
  const { provider, harness } = await setup(t, { onPrompt() { accepted(); } });
  const controller = new AbortController();
  const first = request(provider, body([user('wait')]), { signal: controller.signal });
  const second = request(provider, body([user('racing request')]));
  await assert.rejects(second, { code: 'busy' });
  await ready;
  controller.abort();
  await assert.rejects(first, { code: 'cancelled' });
  assert.equal(harness.queries.length, 1);
});

test('a missing claudecode/toolUseId fails safely instead of inventing a callback ID', async t => {
  const { provider, events } = await setup(t, { async onPrompt(query) {
    await query.args.options.mcpServers.omp.instance.handlers.get('call')({ params: { name: 'read', arguments: {} } });
  } });
  await assert.rejects(request(provider, body([user('call')], { tools: [tool] })), { code: 'native_tool_identity_missing' });
  assert.deepEqual(events, []);
});

test('partial or duplicate parallel result batches cannot release any native callback', async t => {
  const calls = ['one', 'two'].map(id => ({ type: 'tool_use', id, name: 'read', input: { path: id } }));
  const { provider, harness } = await setup(t, { async onPrompt(query) {
    query.respond(calls, { stop: 'tool_use' });
    harness.results.push(await call(query, 'one'));
    harness.results.push(await call(query, 'two'));
  } });
  const first = body([user('parallel')], { tools: [tool] });
  await request(provider, first);
  const results = ['one', 'one'].map(tool_use_id => ({ type: 'tool_result', tool_use_id, content: 'duplicate' }));
  await assert.rejects(request(provider, body([...first.messages,
    assistant(calls.map(value => ({ ...value, name: 'read' }))), user(results)], { tools: [tool] })), { code: 'invalid_tool_results' });
  assert.deepEqual(harness.results, []);
});

test('sign-in runs the selected CLI in the private profile and completes only after authenticated native status', async t => {
  const cliSource = `import {writeFile,readFile} from 'node:fs/promises';
import path from 'node:path';
const marker=path.join(process.env.HOME,'signed-in.json');
if(process.argv[3]==='login') {
  if(process.env.ANTHROPIC_API_KEY) process.exit(9);
  process.stderr.write('raw stderr containing secret-token must never escape\\n');
  process.stdout.write('https://claude.com/cai/oauth/authorize?client_id=native&');
  await new Promise(resolve=>setTimeout(resolve,10));
  process.stdout.write('code_challenge=synthetic\\n');
  process.stdout.write('https://claude.ai/oauth/authorize?access_token=must-not-escape\\n');
  process.stdout.write('https://claude.com/cai/oauth/authorize?access_token=must-not-escape\\n');
  process.stdout.write('https://claude.com/oauth/not-authorize?client_id=native\\n');
  await writeFile(marker,JSON.stringify({home:process.env.HOME,config:process.env.CLAUDE_CONFIG_DIR,cwd:process.cwd()}));
} else if(process.argv[3]==='status') {
  await readFile(marker);
  console.log(JSON.stringify({loggedIn:true,email:'signed-in@example.invalid',accessToken:'secret-token'}));
} else process.exit(8);`;
  const { provider, events, home } = await setup(t, { cliSource });
  const result = await provider.login();
  assert.equal(result.account.email, 'signed-in@example.invalid');
  assert.equal(result.account.accessToken, undefined);
  assert.equal(events.length, 1);
  assert.equal(new URL(events[0].url).searchParams.get('code_challenge'), 'synthetic');
  assert.ok(!JSON.stringify(events).includes('must-not-escape'));
  assert.ok(!JSON.stringify(events).includes('secret-token'));
  const selected = JSON.parse(await readFile(path.join(home, 'signed-in.json'), 'utf8'));
  assert.equal(selected.home, home);
  assert.equal(selected.config, path.join(home, '.claude'));
  assert.equal(selected.cwd, await realpath(path.join(path.dirname(home), 'empty')));
});

test('sign-in cancellation terminates its owned native process without reporting success', async t => {
  const controller = new AbortController();
  const { provider, events } = await setup(t, {
    cliSource: `process.stdout.write('https://claude.ai/oauth/authorize?client_id=native\\n'); setInterval(()=>{},1000);`,
    emit(event) { if (event.type === 'login') controller.abort(); },
  });
  await assert.rejects(provider.login({ signal: controller.signal }), { code: 'cancelled' });
  assert.equal(events.length, 1);
});

test('native success exit without authenticated status does not become a completed login', async t => {
  const { provider } = await setup(t, { cliSource: `if(process.argv[3]==='status') console.log(JSON.stringify({loggedIn:false}));` });
  await assert.rejects(provider.login(), { code: 'login_failed' });
});

test('tool results plus new user context import into the same native session rather than racing a second native turn', async t => {
  let launches = 0;
  const nativeCall = { type: 'tool_use', id: 'mixed-result', name: 'read', input: { path: 'a' } };
  const { provider, harness } = await setup(t, { async onPrompt(query) {
    if (++launches === 1) {
      query.respond([nativeCall], { stop: 'tool_use' });
      await call(query, 'mixed-result');
    } else query.respond([{ type: 'text', text: 'new context honored' }]);
  } });
  const first = body([user('read')], { tools: [tool] });
  await request(provider, first);
  const combined = [{ type: 'tool_result', tool_use_id: 'mixed-result', content: 'OMP result' }, { type: 'text', text: 'New OMP user context' }];
  await request(provider, body([...first.messages, assistant([{ ...nativeCall, name: 'read' }]), user(combined)], { tools: [tool] }));
  assert.equal(harness.queries.length, 2);
  assert.equal(harness.queries[1].args.options.resume, harness.queries[0].args.options.sessionId);
  assert.deepEqual(harness.prompts[1].message.content, combined);
  assert.deepEqual(harness.results, []);
});

test('native callbacks cannot replay imported historical tools', async t => {
  const { provider } = await setup(t, { async onPrompt(query) { await call(query, 'historical'); } });
  await assert.rejects(request(provider, body([
    user('old request'), assistant([{ type: 'tool_use', id: 'historical', name: 'read', input: {} }]),
    user([{ type: 'tool_result', tool_use_id: 'historical', content: 'already executed' }]),
    assistant([{ type: 'text', text: 'old result recorded' }]), user('next request'),
  ], { tools: [tool] })), { code: 'native_historical_tool_replay', class: 'unsupported' });
});

test('explicit behavioral beta selection reaches the official SDK instead of being discarded', async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'done' }]); } });
  await request(provider, body([user('beta request')], { betas: ['context-1m-2025-08-07'] }));
  assert.equal(harness.queries[0].args.options.env.ANTHROPIC_BETAS, 'context-1m-2025-08-07');
});

test('native-only auto-mode beta controls fail visibly before inference instead of being stripped', async t => {
  const { provider, harness, events } = await setup(t);
  for (const selection of [
    { betas: ['AFK-MODE-2026-01-31'] },
    { anthropic_beta: 'other-feature,afk-mode-2026-01-31' },
  ]) {
    await assert.rejects(request(provider, body([user('must not send')], selection)), error =>
      error.code === 'unsupported_beta' && error.class === 'unsupported');
  }
  assert.equal(harness.queries.length, 0);
  assert.deepEqual(events, []);
});

test('access-only inference import does not require or reintroduce a refresh token', async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'access-only completion' }]); } });
  const accessOnly = creds('host-stripped-access');
  delete accessOnly.claudeAiOauth.refreshToken;
  await provider.importCredentials({ format: 'claude-code', data: accessOnly, allowRefresh: false });
  await request(provider, body([user('infer without refresh material')]));
  assert.equal(harness.queries[0].args.options.env.CLAUDE_CODE_OAUTH_TOKEN, 'host-stripped-access');
  assert.equal(harness.queries[0].args.options.env.CLAUDE_CODE_OAUTH_REFRESH_TOKEN, undefined);
  assert.deepEqual((await provider.credentials()).data, accessOnly);
});

test('nonadaptive Claude discovery never negates legacy signed-feed reasoning facts', async t => {
  const { provider, harness } = await setup(t);
  harness.models = [
    { value: 'legacy', displayName: 'Legacy thinking', resolvedModel: 'legacy-resolved', supportsAdaptiveThinking: false },
    { value: 'effort', displayName: 'Effort reasoning', supportsAdaptiveThinking: false, supportsEffort: true },
    { value: 'levels', displayName: 'Effort levels', supportsAdaptiveThinking: false, supportedEffortLevels: ['high'] },
    { value: 'adaptive', displayName: 'Adaptive reasoning', supportsAdaptiveThinking: true },
  ];
  const { models } = await provider.discover();
  assert.equal(models[0].reasoning, undefined);
  assert.equal(models[0].metadata.supportsAdaptiveThinking, false);
  assert.equal(models[0].metadata.resolvedModel, 'legacy-resolved');
  assert.deepEqual(['effort', 'levels', 'adaptive'].map(id => models.find(model => model.id === id).reasoning), [true, true, true]);
  assert.equal(models.find(model => model.id === 'legacy-resolved').reasoning, undefined);
});

for (const resultContent of [
  [{ type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aH9sAAAAASUVORK5CYII=' } }],
  [{ type: 'document', source: { type: 'text', media_type: 'text/plain', data: 'Exact document result' }, title: 'Result', citations: { enabled: true } }],
  [{ type: 'text', text: 'cache-controlled result', cache_control: { type: 'ephemeral' } }],
]) test(`native ${resultContent[0].type} tool result preserves full Anthropic representation outside MCP`, async t => {
  let launches = 0;
  const nativeCall = { type: 'tool_use', id: 'multimodal-result', name: 'read', input: { path: 'a' } };
  const { provider, harness } = await setup(t, { async onPrompt(query) {
    if (++launches === 1) {
      query.respond([nativeCall], { stop: 'tool_use' });
      await call(query, 'multimodal-result');
      assert.fail('non-MCP content must never release the previous native callback');
    } else query.respond([{ type: 'text', text: 'native result consumed' }]);
  } });
  const first = body([user('read')], { tools: [tool] });
  await request(provider, first);
  const result = { type: 'tool_result', tool_use_id: 'multimodal-result', content: resultContent, is_error: true };
  await request(provider, body([...first.messages, assistant([{ ...nativeCall, name: 'read' }]), user([result])], { tools: [tool] }));
  assert.equal(harness.queries.length, 2);
  assert.equal(harness.queries[0].closed, true);
  const resumed = harness.queries[1];
  assert.equal(resumed.args.options.resume, harness.queries[0].args.options.sessionId);
  assert.deepEqual(harness.prompts[1].message.content, [result]);
  const exact = projection(resumed);
  assert.deepEqual(exact.messages.at(-1).content, [result]);
  assert.deepEqual(exact.messages.at(-2).content, [nativeCall]);
  assert.deepEqual(harness.callbackIds, ['multimodal-result']);
});

test('dispatch acknowledgement gates the first native query and cancellation cannot slip past it', async t => {
  let accepted, release;
  const pending = new Promise(resolve => { accepted = resolve; });
  const ack = new Promise(resolve => { release = resolve; });
  const controller = new AbortController();
  const { provider, harness } = await setup(t, { emit: async event => {
    if (event.type === 'input_status' && event.status === 'dispatched') { accepted(); await ack; }
  } });
  const inference = request(provider, body([user('await host ack')]), { signal: controller.signal });
  await pending;
  assert.equal(harness.queries.length, 0);
  assert.equal(harness.prompts.length, 0);
  controller.abort();
  release();
  await assert.rejects(inference, { code: 'cancelled' });
  assert.equal(harness.queries.length, 0);
  assert.deepEqual(harness.inputStatuses.map(event => event.status), ['dispatched']);
});

for (const nativeError of ['authentication_failed', 'oauth_org_not_allowed', 'rate_limit', 'server_error']) {
  test(`${nativeError}: only definitive native auth/quota rejection releases dispatched-input fencing`, async t => {
    const { provider, harness } = await setup(t, { onPrompt(query) {
      query.push({ type: 'assistant', error: nativeError, message: { content: 'not user-facing' } });
    } });
    await assert.rejects(request(provider, body([user('provider rejection')])), error => Boolean(error.code));
    assert.deepEqual(harness.inputStatuses.map(event => event.status), nativeError === 'server_error' ? ['dispatched'] : ['dispatched', 'rejected']);
    assert.ok(harness.inputStatuses.every(event => event.id === 'inference'));
  });
}

test('native quota failure after partial SSE cannot release the dispatch fence', async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) {
    query.event({ type: 'message_start', message: { id: 'partial', content: [], usage: { input_tokens: 7 } } });
    query.push({ type: 'assistant', error: 'rate_limit', message: { content: 'failure after output' } });
  } });
  await assert.rejects(request(provider, body([user('partial')])), { code: 'native_quota' });
  assert.deepEqual(harness.inputStatuses.map(event => event.status), ['dispatched']);
});

test('missing selected SDK dependency cannot load an ancestor package', async t => {
  const root = await mkdtemp(path.join(tmpdir(), 'noli-sdk-confinement-'));
  const key = `noli.sdk.confinement.${root}`;
  t.after(async () => { delete globalThis[Symbol.for(key)]; await rm(root, { recursive: true, force: true }); });
  const selected = path.join(root, 'selected', 'node_modules', '@anthropic-ai', 'claude-agent-sdk');
  const ancestor = path.join(root, 'node_modules', '@modelcontextprotocol', 'sdk');
  await mkdir(selected, { recursive: true });
  await mkdir(path.join(ancestor, 'server'), { recursive: true });
  const canary = `globalThis[Symbol.for(${JSON.stringify(key)})] = true;`;
  await writeFile(path.join(selected, 'sdk.mjs'), `${canary} export const query = () => {}; export class InMemorySessionStore {}`);
  await writeFile(path.join(ancestor, 'package.json'), JSON.stringify({ type: 'module', exports: { './server/mcp.js': './server/mcp.js', './types.js': './types.js' } }));
  await writeFile(path.join(ancestor, 'server', 'mcp.js'), `${canary} export class McpServer {}`);
  await writeFile(path.join(ancestor, 'types.js'), `${canary} export const ListToolsRequestSchema = {}; export const CallToolRequestSchema = {};`);
  await assert.rejects(createProvider({ executable: '/selected/claude', sdkModule: path.join(selected, 'sdk.mjs'),
    home: path.join(root, 'home'), cwd: path.join(root, 'empty'), emit: async () => {} }), { code: 'native_capability_unavailable' });
  assert.equal(globalThis[Symbol.for(key)], undefined, 'no code runs before dependency confinement succeeds');
});

test('above-2MiB exact history reaches a spawned initialize consumer without settings files, argv or environment delivery', { timeout: 15000 }, async t => {
  const history = 'OMP_LARGE_HISTORY_'.repeat(196608);
  const input = body([user(history), assistant([{ type: 'thinking', thinking: 'retained', signature: 'large-history-signature' }]), user('current')]);
  const expected = JSON.stringify(input.messages);
  const expectedHash = createHash('sha256').update(expected).digest('hex');
  let measured;
  const { provider, harness, events, home } = await setup(t, { async onPrompt(query) {
    const options = query.args.options;
    assert.equal(options.env.CLAUDE_CODE_EXTRA_BODY, undefined);
    assert.ok(Buffer.byteLength(JSON.stringify(options.env)) < 16384);
    const script = `import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
assert.equal(process.env.CLAUDE_CODE_EXTRA_BODY,undefined);
let text='';
for await (const chunk of process.stdin) {text+=chunk;assert.ok(Buffer.byteLength(text)<16*1024*1024);}
const frame=JSON.parse(text);
assert.equal(frame.type,'control_request');assert.equal(frame.request.subtype,'initialize');
const settings=frame.request.settings;
assert.equal(typeof settings,'object','large settings must use the supported initialize object, not a native file path');
const body=JSON.parse(settings.env.CLAUDE_CODE_EXTRA_BODY);
const history=JSON.stringify(body.messages);
const sha256=createHash('sha256').update(history).digest('hex');
assert.equal(sha256,process.argv.at(-1));
assert.equal(body.messages[1].content[0].signature,'large-history-signature');
assert.equal(settings.disableAllHooks,true);assert.equal(settings.autoCompactEnabled,false);
console.log(JSON.stringify({accepted:true,bytes:Buffer.byteLength(history),sha256,argvBytes:Buffer.byteLength(JSON.stringify(process.argv))}));`;
    // The official SDK defaults to argv delivery even for settings objects.
    // Exercise that process boundary so omitting initialize delivery fails.
    const initialize = options.settingsDelivery === 'initialize';
    const args = ['--input-type=module', '-e', script,
      ...(!initialize ? [JSON.stringify(options.settings)] : []), expectedHash];
    const child = spawn(process.execPath, args, {
      cwd: options.cwd, env: options.env, stdio: ['pipe', 'pipe', 'ignore'],
    });
    t.after(() => child.kill('SIGKILL'));
    let output = '';
    child.stdout.on('data', chunk => { output += chunk; });
    child.stdin.on('error', () => {});
    child.stdin.end(JSON.stringify({ type: 'control_request', request: { subtype: 'initialize', settings: initialize ? options.settings : undefined } }) + '\n');
    await new Promise((resolve, reject) => {
      child.once('error', reject);
      child.once('close', code => code === 0 ? resolve() : reject(new Error('Native initialize consumer rejected exact history.')));
    });
    measured = JSON.parse(output);
    query.respond([{ type: 'text', text: 'large initialize request accepted' }]);
  } });
  await request(provider, input, { signal: AbortSignal.timeout(10000) });
  assert.equal(measured.accepted, true);
  assert.ok(measured.bytes > 2 * 1024 * 1024);
  assert.equal(measured.bytes, Buffer.byteLength(expected));
  assert.equal(measured.sha256, expectedHash);
  assert.ok(measured.argvBytes < 4096);
  assert.deepEqual(projection(harness.queries[0]).messages, input.messages);
  assert.equal(events.filter(event => event.type === 'complete').length, 1);
  assert.ok(!(await readdir(path.join(home, 'tmp'))).some(name => name.startsWith('native-settings-')));
});

test('failed initialize startup exposes only a safe error without creating private history settings files', async t => {
  const { provider, harness, home } = await setup(t);
  harness.query = () => { throw new Error('private native startup details'); };
  await assert.rejects(request(provider, body([user('private retained input')])), error =>
    error.code === 'native_inference_failed' && !error.message.includes('private'));
  assert.ok(!(await readdir(path.join(home, 'tmp'))).some(name => name.startsWith('native-settings-')));
});

test('initialize-backed native history rejects the reserved host identity before dispatch', async t => {
  const { provider, harness } = await setup(t);
  await assert.rejects(request(provider, body([user('do not weaken native identity')], { program_use_case_id: 'reserved' })), { code: 'unsupported_request_identity' });
  assert.deepEqual(harness.inputStatuses, []);
  assert.deepEqual(harness.queries, []);
});

test('tool responses stop native generation before backpressured terminal SSE is acknowledged', async t => {
  let terminalStarted, releaseTerminal;
  const started = new Promise(resolve => { terminalStarted = resolve; });
  const held = new Promise(resolve => { releaseTerminal = resolve; });
  let provider, harness, events;
  ({ provider, harness, events } = await setup(t, {
    onPrompt(query) {
      query.respond([{ type: 'tool_use', id: 'fenced-tool', name: 'read', input: { path: 'a' } }], { stop: 'tool_use' });
      query.push({ type: 'result', subtype: 'error_max_turns', is_error: true });
    },
    async emit(event) {
      if (event.type !== 'sse' || JSON.parse(event.data.split('\ndata: ')[1]).type !== 'message_stop') return;
      assert.equal(harness.queries[0].closed, true, 'native process stops before terminal transport backpressure');
      terminalStarted();
      await held;
    },
  }));
  const inference = request(provider, body([user('return one call')], { tools: [tool] }));
  await started;
  assert.equal(events.some(event => event.type === 'complete'), false);
  assert.equal(harness.queries[0].args.options.maxTurns, 1);
  releaseTerminal();
  await inference;
  assert.equal(events.filter(event => event.type === 'complete').length, 1);
});

for (const nativeError of ['invalid_request', 'model_not_found']) {
  test(`adversarial ${nativeError} stays deterministic without exposing native diagnostics`, async t => {
    const { provider, harness, events } = await setup(t, { onPrompt(query) {
      query.push({ type: 'assistant', error: nativeError, parent_tool_use_id: null,
        message: { content: [{ type: 'text', text: 'private provider diagnostics and retained history' }] } });
      query.push({ type: 'result', subtype: 'success', is_error: true, terminal_reason: 'api_error', api_error_status: 400 });
    } });
    await assert.rejects(request(provider, body([user('invalid native request')])), error => {
      assert.equal(error.class, 'invalid');
      assert.equal(error.status, 400);
      assert.equal(error.nativeError, nativeError, 'the official error enum names the rejection');
      assert.doesNotMatch(error.message, /private|diagnostics|retained history/);
      return true;
    });
    assert.equal(events.some(event => event.type === 'sse' || event.type === 'complete'), false);
    assert.equal(harness.queries.length, 1, 'deterministic errors cannot trigger a hidden native retry');
  });
}

test('a client anomaly after an invalid_request rejection keeps the permanent rejection', async t => {
  for (const anomaly of [
    query => query.push({ type: 'system', subtype: 'api_retry', error: 'synthetic' }),
    query => query.push({ type: 'assistant', parent_tool_use_id: null, message: { id: 'msg_fallback', stop_reason: 'end_turn', content: [] } }),
    query => query.event({ type: 'message_start', message: { id: 'msg_late', content: [], usage: {} } }),
  ]) {
    const { provider } = await setup(t, { onPrompt(query) {
      query.push({ type: 'assistant', error: 'invalid_request', parent_tool_use_id: null, message: { content: [] } });
      anomaly(query);
    } });
    await assert.rejects(request(provider, body([user('invalid then anomaly')])), { code: 'native_invalid_request', class: 'invalid', status: 400 });
  }
});

// Claude Code 2.1.330 reports a safeguard refusal (retry and fallback off) as a
// `model_refusal_no_fallback` frame, an assistant API error whose message
// stopped with "refusal", then the raw refusal delta and stop; its turn-end
// closer may instead stop the cut-off blocks with a stop-less delta.
const refusalStart = query => {
  query.event({ type: 'message_start', message: { id: 'msg_refused', type: 'message', role: 'assistant', model: 'native-advertised-model', content: [], usage: { input_tokens: 2, output_tokens: 8 } } });
  query.event({ type: 'content_block_start', index: 0, content_block: { type: 'thinking', thinking: '', signature: '' } });
};
const stopDetails = { type: 'refusal', category: 'cyber', explanation: 'Cyber safeguards flagged this message.' };
const refusalError = query => query.push({ type: 'assistant', error: 'invalid_request', parent_tool_use_id: null,
  message: { id: 'msg_refused', content: [{ type: 'text', text: 'private refusal banner' }], stop_reason: 'refusal', stop_details: stopDetails } });
const noFallback = query => query.push({ type: 'system', subtype: 'model_refusal_no_fallback', original_model: 'native-advertised-model',
  request_id: 'req_test', api_refusal_category: 'cyber', api_refusal_explanation: stopDetails.explanation });
const done = query => query.push({ type: 'result', subtype: 'success', is_error: true, terminal_reason: 'api_error', api_error_status: 400 });
const refusalDelta = { type: 'message_delta', delta: { stop_reason: 'refusal', stop_sequence: null, stop_details: stopDetails }, usage: { output_tokens: 20 } };
for (const [name, frames] of [
  ['reported only through frames', query => { refusalError(query); noFallback(query); done(query); }],
  ['before its raw delta', query => { noFallback(query); refusalError(query); query.event(refusalDelta); query.event({ type: 'message_stop' }); done(query); }],
  ['before the turn-end closer', query => {
    refusalError(query); noFallback(query);
    query.event({ type: 'content_block_stop', index: 0 });
    query.event({ type: 'message_delta', delta: { stop_reason: null, stop_sequence: null, stop_details: null }, usage: { output_tokens: 20 } });
    query.push({ type: 'stream_event', parent_tool_use_id: null, abandoned_blocks: { api_message_id: 'msg_refused', from_block_index: 0 }, event: { type: 'message_stop' } });
    done(query);
  }],
  ['after its raw delta', query => { query.event(refusalDelta); query.event({ type: 'message_stop' }); refusalError(query); noFallback(query); done(query); }],
]) test(`a safeguard refusal ${name} ends the response as a refusal, not a rejected request`, async t => {
  let turn = 0;
  const { provider, harness, events } = await setup(t, { onPrompt(query) {
    if (turn++) return query.respond([{ type: 'text', text: 'rephrased answer' }]);
    refusalStart(query);
    frames(query);
  } });
  const first = body([user('inspect the hosts')]);
  await request(provider, first);
  const sent = wire(events);
  assert.deepEqual(sent.map(event => event.type), ['message_start', 'content_block_start', 'message_delta', 'message_stop'],
    'the cut-off block stays open; nothing follows the refusal');
  assert.equal(sent[2].delta.stop_reason, 'refusal');
  assert.deepEqual(sent[2].delta.stop_details, stopDetails);
  // Only usage Claude Code reported reaches OMP; none is invented.
  assert.deepEqual(sent[2].usage, name === 'reported only through frames' ? undefined : { output_tokens: 20 });
  assert.equal(JSON.stringify(sent).includes('private refusal banner'), false);
  assert.deepEqual(events.filter(event => event.type === 'complete').length, 1);
  assert.equal(harness.queries.length, 1, 'a refusal never starts a hidden retry or fallback');
  // OMP drops the refused turn and sends its next message after the refused input.
  await request(provider, body([...first.messages, user('rephrased request')]));
  assert.equal(wire(events).at(-1).type, 'message_stop');
  assert.equal(events.filter(event => event.type === 'complete').length, 2);
});

for (const terminalReason of ['prompt_too_long', 'blocking_limit']) {
  test(`adversarial ${terminalReason} reaches the context-overflow contract`, async t => {
    const { provider, harness, events } = await setup(t, { onPrompt(query) {
      // SDK 0.3.327 exposes terminal_reason on both result variants. The
      // assistant's public error enum has no context-overflow member.
      query.push({ type: 'assistant', error: 'invalid_request', parent_tool_use_id: null,
        message: { content: [{ type: 'text', text: 'private native overflow explanation' }] } });
      query.push({ type: 'result', subtype: 'success', is_error: true, terminal_reason: terminalReason, api_error_status: 400 });
    } });
    await assert.rejects(request(provider, body([user('oversized retained context')])), {
      code: 'context_length_exceeded', class: 'invalid', status: 400,
    });
    assert.equal(events.some(event => event.type === 'complete'), false);
    assert.equal(harness.queries.length, 1);
  });
}

test('adversarial native terminal context rejection needs no synthetic assistant error', async t => {
  const { provider, events } = await setup(t, { onPrompt(query) {
    query.push({ type: 'result', subtype: 'success', is_error: true, terminal_reason: 'blocking_limit' });
  } });
  await assert.rejects(request(provider, body([user('native local context limit')])), {
    code: 'context_length_exceeded', class: 'invalid', status: 400,
  });
  assert.deepEqual(events, []);
});

test('adversarial deterministic rejection after native output cannot release dispatch fencing', async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) {
    query.event({ type: 'message_start', message: { id: 'partial-invalid', content: [], usage: { input_tokens: 7 } } });
    query.push({ type: 'assistant', error: 'invalid_request', parent_tool_use_id: null, message: { content: [] } });
    query.push({ type: 'result', subtype: 'success', is_error: true, terminal_reason: 'api_error', api_error_status: 400 });
  } });
  await assert.rejects(request(provider, body([user('partial invalid')])), { class: 'invalid', status: 400 });
  assert.deepEqual(harness.inputStatuses.map(event => event.status), ['dispatched']);
});

test('adversarial unknown SDK startup failure remains ambiguously dispatched', async t => {
  const { provider, harness, events } = await setup(t);
  harness.query = () => { throw new Error('private unstructured SDK failure, possibly after spawn'); };
  await assert.rejects(request(provider, body([user('do not replay uncertain startup')])), { class: 'transient' });
  assert.deepEqual(harness.inputStatuses.map(event => event.status), ['dispatched']);
  assert.deepEqual(events, []);
});

test('adversarial discovery transport failure is not provider authentication rejection', async t => {
  const { provider, harness, events } = await setup(t);
  harness.onUsage = () => { throw new Error('private upstream usage transport failure'); };
  await assert.rejects(provider.discover(), error => {
    assert.equal(error.class, 'transient');
    assert.doesNotMatch(error.message, /private|upstream usage/);
    return true;
  });
  assert.equal(harness.queries[0].closed, true);
  assert.deepEqual(harness.prompts, []);
  assert.deepEqual(events, []);
});

test('adversarial native credential rotation survives a subsequent discovery failure', async t => {
  if (process.platform === 'darwin') return t.skip('parent Linux lab exercises file storage; macOS requires an isolated keychain');
  const { provider, harness, events } = await setup(t);
  const old = creds('before-native-renewal'); old.claudeAiOauth.expiresAt = Date.now() + 1000;
  await provider.importCredentials({ format: 'claude-code', data: old, allowRefresh: true });
  const renewed = creds('after-native-renewal'); renewed.claudeAiOauth.refreshToken = 'rotated-native-refresh';
  harness.onUsage = async query => {
    await writeFile(path.join(query.args.options.env.CLAUDE_SECURESTORAGE_CONFIG_DIR, '.credentials.json'), JSON.stringify(renewed));
    throw new Error('private usage response failed after native rotation');
  };
  await provider.refresh({ force: false });
  assert.deepEqual(await provider.credentials(), { format: 'claude-code', data: renewed });
  assert.deepEqual(harness.prompts, [], 'renewal never sends paid inference');
  assert.deepEqual(events, []);
});

test('adversarial post-rotation cancellation leaves the authoritative native export recoverable', async t => {
  if (process.platform === 'darwin') return t.skip('parent Linux lab exercises file storage; macOS requires an isolated keychain');
  const { provider, harness } = await setup(t);
  await provider.importCredentials({ format: 'claude-code', data: creds('before-cancelled-renewal'), allowRefresh: true });
  const renewed = creds('after-cancelled-renewal'); renewed.claudeAiOauth.refreshToken = 'rotated-before-cancellation';
  const controller = new AbortController();
  harness.onUsage = async query => {
    await writeFile(path.join(query.args.options.env.CLAUDE_SECURESTORAGE_CONFIG_DIR, '.credentials.json'), JSON.stringify(renewed));
    controller.abort();
  };
  await assert.rejects(provider.refresh({ force: true, signal: controller.signal }), { code: 'cancelled' });
  assert.deepEqual(await provider.credentials(), { format: 'claude-code', data: renewed });
  assert.deepEqual(harness.prompts, []);
});

test('adversarial forced renewal does not fake expiry or claim unchanged native tokens rotated', async t => {
  if (process.platform === 'darwin') return t.skip('parent Linux lab exercises file storage; macOS requires an isolated keychain');
  const { provider, harness } = await setup(t);
  const unchanged = creds('far-future-rejected-native-token'); unchanged.claudeAiOauth.expiresAt = Date.now() + 86400000;
  await provider.importCredentials({ format: 'claude-code', data: unchanged, allowRefresh: true });
  await assert.rejects(provider.refresh({ force: true }), { code: 'native_refresh_unavailable' });
  assert.deepEqual(await provider.credentials(), { format: 'claude-code', data: unchanged });
  assert.deepEqual(harness.prompts, []);
});

test('adversarial failed discovery without rotation cannot claim authenticated renewal', async t => {
  if (process.platform === 'darwin') return t.skip('parent Linux lab exercises file storage; macOS requires an isolated keychain');
  const { provider, harness } = await setup(t);
  const unchanged = creds('unchanged-after-transport-failure');
  await provider.importCredentials({ format: 'claude-code', data: unchanged, allowRefresh: true });
  harness.onUsage = () => { throw new Error('private discovery transport failure'); };
  await assert.rejects(provider.refresh({ force: true }), { class: 'transient' });
  assert.deepEqual(await provider.credentials(), { format: 'claude-code', data: unchanged });
  assert.deepEqual(harness.prompts, []);
});

test('adversarial explicit authentication rejection remains quarantinable after native rotation', async t => {
  if (process.platform === 'darwin') return t.skip('parent Linux lab exercises file storage; macOS requires an isolated keychain');
  const { provider, harness } = await setup(t);
  await provider.importCredentials({ format: 'claude-code', data: creds('before-native-rejection'), allowRefresh: true });
  const rejected = creds('rotated-but-rejected-native-access');
  harness.onPrompt = async query => {
    await writeFile(path.join(query.args.options.env.CLAUDE_SECURESTORAGE_CONFIG_DIR, '.credentials.json'), JSON.stringify(rejected));
    query.push({ type: 'assistant', error: 'authentication_failed', parent_tool_use_id: null, message: { content: [] } });
  };
  await assert.rejects(request(provider, body([user('native rejects rotated access')])), { class: 'auth', status: 401 });
  assert.deepEqual(await provider.credentials(), { format: 'claude-code', data: rejected });
  assert.deepEqual(harness.inputStatuses.map(event => event.status), ['dispatched', 'rejected']);
});

test('adversarial manual native sign-in forwards one opaque line only after its real prompt', { timeout: 10000 }, async t => {
  const code = 'synthetic-authorization#synthetic-state';
  const cliSource = `import {writeFile,readFile} from 'node:fs/promises';
import {createInterface} from 'node:readline';
import path from 'node:path';
const marker=path.join(process.env.HOME,'manual-native-login');
if(process.argv[3]==='login') {
  process.stdout.write('https://claude.ai/oauth/authorize?client_id=native&state=synthetic-state\\n');
  process.stdout.write('Paste code he');
  await new Promise(resolve=>setTimeout(resolve,10));
  process.stdout.write('re if prompted > ');
  const input=createInterface({input:process.stdin});
  for await(const line of input) {
    if(line!==${JSON.stringify(code)}) process.exit(9);
    await writeFile(marker,'authenticated');
    input.close();break;
  }
} else if(process.argv[3]==='status') {
  if(await readFile(marker,'utf8')!=='authenticated') process.exit(8);
  console.log(JSON.stringify({loggedIn:true,email:'manual@example.invalid'}));
} else process.exit(7);`;
  let provider;
  const setupResult = await setup(t, { cliSource, async emit(event) {
    if (event.type !== 'login') return;
    if (event.url) await assert.rejects(provider.loginInput({ code }), { code: 'login_input_unavailable' });
    if (!event.acceptsInput) return;
    for (const invalid of ['', null, 'one\ntwo', 'one\rtwo', 'one\0two', 'x'.repeat(8193)]) {
      await assert.rejects(provider.loginInput({ code: invalid }), { code: 'invalid_login_input' });
    }
    await provider.loginInput({ code });
  } });
  provider = setupResult.provider;
  await assert.rejects(provider.loginInput({ code }), { code: 'login_input_unavailable' });
  const result = await provider.login();
  assert.equal(result.account.email, 'manual@example.invalid');
  assert.equal(setupResult.events.filter(event => event.acceptsInput === true).length, 1);
  assert.equal(JSON.stringify(setupResult.events).includes(code), false, 'opaque code never appears in progress');
  await assert.rejects(provider.loginInput({ code }), { code: 'login_input_unavailable' });
});

test('adversarial cancelled native login cannot accept a late code into another process', { timeout: 10000 }, async t => {
  const controller = new AbortController();
  let provider, refused;
  const setupResult = await setup(t, {
    cliSource: `process.stdout.write('Paste code here > ');setInterval(()=>{},1000);`,
    emit(event) {
      if (!event.acceptsInput) return;
      controller.abort();
      refused = assert.rejects(provider.loginInput({ code: 'late-synthetic#state' }), { code: 'login_input_unavailable' });
    },
  });
  provider = setupResult.provider;
  await assert.rejects(provider.login({ signal: controller.signal }), { code: 'cancelled' });
  await refused;
  await assert.rejects(provider.loginInput({ code: 'late-synthetic#state' }), { code: 'login_input_unavailable' });
  assert.equal(JSON.stringify(setupResult.events).includes('late-synthetic'), false);
});

test('adversarial discovery SDK startup failure cannot become authentication rejection', async t => {
  const { provider, harness, events } = await setup(t);
  harness.query = () => { throw new Error('private SDK startup error before discovery controls'); };
  await assert.rejects(provider.discover(), error => {
    assert.equal(error.class, 'transient');
    assert.doesNotMatch(error.message, /private|startup error/);
    return true;
  });
  assert.deepEqual(harness.prompts, []);
  assert.deepEqual(events, []);
});

test('adversarial deterministic native error without a result stays deterministic on close', async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) {
    query.push({ type: 'assistant', error: 'invalid_request', parent_tool_use_id: null, message: { content: [] } });
    query.close();
  } });
  await assert.rejects(request(provider, body([user('native closes after invalid request')])), { class: 'invalid', status: 400 });
  assert.deepEqual(harness.inputStatuses.map(event => event.status), ['dispatched']);
});

for (const failure of ['unreadable', 'malformed', 'oversized']) test(`R2-4 local credential store ${failure} is recoverable without provider rejection`, async t => {
  if (process.platform === 'darwin') return t.skip('file-only regression; no keychain operations, K1 remains separate');
  const { provider, harness, home, events } = await setup(t);
  const original = creds('healthy-native-account');
  await provider.importCredentials({ format: 'claude-code', data: original, allowRefresh: true });
  const directories = await readdir(path.join(home, 'native-credentials'));
  assert.equal(directories.length, 1);
  const file = path.join(home, 'native-credentials', directories[0], '.credentials.json');
  if (failure === 'unreadable') {
    await rm(file);
    await mkdir(file); // EISDIR / not-a-regular-file, independent of runner privileges.
  } else await writeFile(file, failure === 'malformed' ? '{private-synthetic-corruption' : 'x'.repeat(1024 * 1024 + 1));
  await assert.rejects(provider.refresh(), error => {
    assert.equal(error.class, 'transient');
    assert.equal(error.code, 'credential_store_unavailable');
    assert.equal(error.status, undefined);
    assert.doesNotMatch(error.message, /private-synthetic|healthy-native|EISDIR/);
    return true;
  });
  assert.equal(harness.queries.length, 0, 'local export failure never reaches the native client');
  await rm(file, { recursive: true });
  await writeFile(file, JSON.stringify(original));
  assert.deepEqual(await provider.credentials(), { format: 'claude-code', data: original });
  await provider.discover();
  assert.deepEqual(harness.prompts, []);
  assert.deepEqual(events, []);
});

for (const error of ['authentication_failed', 'oauth_org_not_allowed']) test(`R2-5 definitive native ${error} remains an authentication rejection`, async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) {
    query.push({ type: 'assistant', error, parent_tool_use_id: null, message: { content: [] } });
  } });
  await assert.rejects(request(provider, body([user('explicit native rejection')])), { class: 'auth', status: 401 });
  assert.deepEqual(harness.inputStatuses.map(event => event.status), ['dispatched', 'rejected']);
});

test('R2-5 auth-like unstructured discovery errors are not native authentication evidence', async t => {
  const { provider, harness } = await setup(t);
  harness.onUsage = () => { throw Object.assign(new Error('authentication_failed invalid_grant 401 private-message'), { status: 401 }); };
  await assert.rejects(provider.discover(), error => {
    assert.equal(error.class, 'transient');
    assert.equal(error.status, undefined);
    assert.doesNotMatch(error.message, /invalid_grant|private-message/);
    return true;
  });
});

test('R2-4 synthetic keychain I/O failure is recoverable without any keychain operations', { timeout: 10000 }, async t => {
  const { home, sdkModule } = await setup(t);
  const script = `import assert from 'node:assert/strict';
import childProcess from 'node:child_process';
import { syncBuiltinESMExports } from 'node:module';
import { EventEmitter } from 'node:events';
import { PassThrough } from 'node:stream';
let exitCode=36, output='private-synthetic-keychain-error', calls=0;
// The subprocess has no path to the real security binary: every spawn is
// intercepted before loading the production module's named import.
childProcess.spawn=(command,args)=>{
  assert.equal(command,'/usr/bin/security');
  assert.ok(['find-generic-password','delete-generic-password'].includes(args[0]));
  calls++;
  const child=new EventEmitter();
  child.stdout=new PassThrough(); child.stderr=new PassThrough(); child.kill=()=>true;
  const code=args[0]==='delete-generic-password'?0:exitCode;
  setImmediate(()=>{ child.stdout.end(code===0?output:''); child.stderr.end(); child.emit('close',code); });
  return child;
};
syncBuiltinESMExports();
Object.defineProperty(process,'platform',{value:'darwin'});
globalThis[Symbol.for('noli.claude.boundary.tests')]=new Map();
const {createProvider}=await import(${JSON.stringify(new URL('../../src/provider/native_cli/claude.mjs', import.meta.url).href)});
const provider=await createProvider({executable:'/never/spawn/official-client',sdkModule:${JSON.stringify(sdkModule)},home:${JSON.stringify(path.join(home, 'synthetic-keychain'))},cwd:${JSON.stringify(path.join(home, 'synthetic-keychain-cwd'))},env:{USER:'synthetic'},emit:async()=>{}});
try {
  for(const code of [36,1,0]) {
    exitCode=code;
    await assert.rejects(provider.credentials(),error=>{
      assert.equal(error.class,'transient'); assert.equal(error.code,'credential_store_unavailable');
      assert.equal(error.status,undefined); assert.doesNotMatch(error.message,/private-synthetic/); return true;
    });
  }
  exitCode=44;
  assert.equal(await provider.credentials(),null);
  exitCode=0; output=JSON.stringify({claudeAiOauth:{accessToken:'synthetic-recovered'}});
  assert.equal((await provider.credentials()).data.claudeAiOauth.accessToken,'synthetic-recovered');
  assert.equal(calls,6);
} finally { await provider.close(); }
console.log('synthetic-only-recovery');`;
  const child = spawn(process.execPath, ['--input-type=module', '-e', script], {
    env: { PATH: '/usr/bin:/bin' }, stdio: ['ignore', 'pipe', 'pipe'],
  });
  t.after(() => child.kill('SIGKILL'));
  let output = '', diagnostics = '';
  child.stdout.on('data', chunk => { output += chunk; });
  child.stderr.on('data', chunk => { diagnostics += chunk; });
  const code = await new Promise((resolve, reject) => { child.once('error', reject); child.once('close', resolve); });
  assert.equal(code, 0, diagnostics);
  assert.equal(output.trim(), 'synthetic-only-recovery');
});

for (const [system, expected] of [
  [undefined, ''], ['', ''], [[], ''], ['  literal OMP text\nnext instruction\n', '  literal OMP text\nnext instruction\n'],
  [[{ type: 'text', text: 'First instruction\n', cache_control: { type: 'ephemeral', ttl: '1h' } },
    { type: 'text', text: '\nSecond instruction — exact whitespace', cache_control: { type: 'ephemeral', ttl: '5m' } }],
  ['First instruction\n', '\nSecond instruction — exact whitespace']],
]) test(`native custom prompt preserves OMP instruction text/order: ${JSON.stringify(system)}`, async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'native-composed answer' }]); } });
  const input = body([user('current input')], { system });
  const retained = structuredClone(input);
  await request(provider, input);
  const query = harness.queries[0];
  assert.deepEqual(query.args.options.systemPrompt, expected);
  assert.equal(Object.hasOwn(projection(query), 'system'), false);
  assert.equal(Object.hasOwn(projection(query), 'metadata'), false);
  assert.deepEqual(projection(query).messages, input.messages);
  assert.deepEqual(input, retained, 'native composition does not mutate caller content/cache controls');
  assert.deepEqual(query.args.options.tools, []);
  assert.deepEqual(query.args.options.agents, {});
  assert.deepEqual(query.args.options.plugins, []);
  assert.deepEqual(query.args.options.settingSources, []);
});

for (const system of [
  null, 42, {}, ['text is not an Anthropic system block'],
  [{ type: 'image', source: { type: 'base64', data: 'unsupported' } }],
  [{ type: 'text', text: 42 }], [{ type: 'text' }],
  [{ type: 'text', text: 'do not discard citations', citations: [] }],
  [{ type: 'text', text: 'do not discard unknown controls', future_control: true }],
  '__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__',
  [{ type: 'text', text: 'before\n __SYSTEM_PROMPT_DYNAMIC_BOUNDARY__ \nafter' }],
]) test(`unrepresentable native system prompt fails visibly before dispatch: ${JSON.stringify(system)}`, async t => {
  const { provider, harness, events } = await setup(t);
  await assert.rejects(request(provider, body([user('must not dispatch')], { system })), {
    code: 'unsupported_system_prompt', class: 'unsupported',
  });
  assert.equal(harness.queries.length, 0);
  assert.deepEqual(harness.inputStatuses, []);
  assert.deepEqual(events, []);
});

for (const metadata of [{ user_id: 'caller-identity' }, { custom: 'caller-data' }, {}, null]) {
  test(`caller metadata is visibly unsupported, never dropped or native-identity overriding: ${JSON.stringify(metadata)}`, async t => {
    const { provider, harness, events } = await setup(t);
    await assert.rejects(request(provider, body([user('must not dispatch')], { metadata })), {
      code: 'unsupported_metadata', class: 'unsupported',
    });
    assert.equal(harness.queries.length, 0);
    assert.deepEqual(harness.inputStatuses, []);
    assert.deepEqual(events, []);
  });
}

test('attested exact OMP session metadata permits native inference without overriding client-owned metadata', async t => {
  const { provider, harness, events } = await setup(t, { onPrompt(query) {
    query.respond([{ type: 'text', text: 'continued native answer' }]);
  } });
  const input = body([
    user('previous request'),
    assistant([{ type: 'thinking', thinking: 'retained reasoning', signature: 'retained-signature' },
      { type: 'redacted_thinking', data: 'retained-opaque-data' },
      { type: 'tool_use', id: 'retained-tool-id', name: 'read', input: { path: 'exact path' } }]),
    user([{ type: 'tool_result', tool_use_id: 'retained-tool-id', content: 'exact result' }]),
  ], { tools: [tool], metadata: { user_id: JSON.stringify({ session_id: 'producer' }) } });
  const retained = structuredClone(input);
  await request(provider, input, { omitOmpSessionMetadata: true });
  assert.equal(harness.queries.length, 1);
  const query = harness.queries[0];
  const extra = projection(query);
  assert.equal(Object.hasOwn(extra, 'metadata'), false, 'OMP hints cannot override the official client metadata');
  assert.equal(Object.hasOwn(extra, 'system'), false);
  assert.deepEqual(query.args.options.systemPrompt, ['OMP instructions']);
  assert.deepEqual(extra.messages, input.messages, 'attestation does not change signed history or tool identity');
  assert.deepEqual(extra.tools, [tool]);
  assert.deepEqual(input, retained, 'the caller request remains unchanged');
  assert.deepEqual(wire(events).filter(event => event.delta?.type === 'text_delta').map(event => event.delta.text), ['continued native answer']);
  assert.equal(events.filter(event => event.type === 'complete').length, 1);
});

for (const [name, privateOptions, bodyOptions] of [
  ['missing private attestation', {}, {}],
  ['explicitly denied attestation', { omitOmpSessionMetadata: false }, {}],
  ['nonboolean private value', { omitOmpSessionMetadata: 'true' }, {}],
  ['camel-case caller flag', {}, { omitOmpSessionMetadata: true }],
  ['snake-case caller flag', {}, { omit_omp_session_metadata: true }],
]) test(`exact OMP metadata cannot authorize its own omission: ${name}`, async t => {
  const { provider, harness, events } = await setup(t);
  const input = body([user('must not dispatch')], {
    metadata: { user_id: JSON.stringify({ session_id: 'producer' }) }, ...bodyOptions,
  });
  await assert.rejects(request(provider, input, privateOptions), { code: 'unsupported_metadata', class: 'unsupported' });
  assert.equal(harness.queries.length, 0);
  assert.deepEqual(harness.inputStatuses, []);
  assert.deepEqual(events, []);
});

for (const metadata of [
  undefined, null, [], {}, 'caller-metadata', { custom: 'caller-data' },
  { user_id: null }, { user_id: 42 }, { user_id: { session_id: 'producer' } }, { user_id: 'malformed-json' },
  ...[null, [], 'producer', {}, { session_id: '' }, { session_id: null }, { session_id: 42 },
    { session_id: 'producer', account_uuid: 'caller-account' },
    { session_id: 'producer', device_id: 'caller-device' },
    { session_id: 'producer', future_field: true },
  ].map(hint => ({ user_id: JSON.stringify(hint) })),
  { user_id: JSON.stringify({ session_id: 'producer' }), account_uuid: 'caller-account' },
  { user_id: JSON.stringify({ session_id: 'producer' }), device_id: 'caller-device' },
  { user_id: JSON.stringify({ session_id: 'producer' }), future_field: true },
]) test(`private attestation never permits malformed or additional metadata: ${JSON.stringify(metadata)}`, async t => {
  const { provider, harness, events } = await setup(t);
  const input = body([user('must not dispatch')], { metadata });
  const retained = structuredClone(input);
  await assert.rejects(request(provider, input, { omitOmpSessionMetadata: true }), {
    code: 'unsupported_metadata', class: 'unsupported',
  });
  assert.deepEqual(input, retained);
  assert.equal(harness.queries.length, 0);
  assert.deepEqual(harness.inputStatuses, []);
  assert.deepEqual(events, []);
});

test('attested session metadata cannot bypass the reserved native system boundary rejection', async t => {
  const { provider, harness, events } = await setup(t);
  await assert.rejects(request(provider, body([user('must not dispatch')], {
    metadata: { user_id: JSON.stringify({ session_id: 'producer' }) },
    system: 'before\n __SYSTEM_PROMPT_DYNAMIC_BOUNDARY__ \nafter',
  }), { omitOmpSessionMetadata: true }), { code: 'unsupported_system_prompt', class: 'unsupported' });
  assert.equal(harness.queries.length, 0);
  assert.deepEqual(harness.inputStatuses, []);
  assert.deepEqual(events, []);
});

test('native system caching is client-owned while instruction changes and retained history keep explicit session boundaries', async t => {
  const { provider, harness } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'answer' }]); } });
  const initial = body([user('first')], { system: [
    { type: 'text', text: 'Stable OMP instruction', cache_control: { type: 'ephemeral', ttl: '1h' } },
  ] });
  await request(provider, initial);
  const nativeId = harness.queries[0].args.options.sessionId;
  const appended = body([...initial.messages, assistant([{ type: 'text', text: 'answer' }]), user('next')], {
    system: [{ type: 'text', text: 'Stable OMP instruction', cache_control: { type: 'ephemeral', ttl: '5m' } }],
  });
  await request(provider, appended);
  assert.equal(harness.queries[1].args.options.resume, nativeId, 'ignored caller TTL changes do not reset native prompt affinity');
  assert.deepEqual(harness.queries[1].args.options.systemPrompt, ['Stable OMP instruction']);
  assert.deepEqual(projection(harness.queries[1]).messages, appended.messages);
  const changed = body([...appended.messages, assistant([{ type: 'text', text: 'answer' }]), user('new instructions')], {
    system: [{ type: 'text', text: 'Changed OMP instruction' }],
  });
  await request(provider, changed);
  assert.notEqual(harness.queries[2].args.options.sessionId, nativeId, 'changed instructions cannot reuse a recorded old prompt');
  assert.deepEqual(harness.queries[2].args.options.systemPrompt, ['Changed OMP instruction']);
  assert.deepEqual(projection(harness.queries[2]).messages, changed.messages);
  assert.equal(harness.results.length, 0);
});

test('corrections12 F1 caller betas use additive native subscription composition, never EXTRA_BODY identity overrides', { timeout: 5000 }, async t => {
  const { provider, harness, events } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'beta composition accepted' }]); } });
  const input = body([user('high effort')], { betas: ['effort-2025-11-24'],
    anthropic_beta: ['extended-cache-ttl-2025-04-11', 'effort-2025-11-24'], output_config: { effort: 'high' } });
  const retained = structuredClone(input);
  await request(provider, input);
  const query = harness.queries[0];
  assert.equal(query.args.options.env.ANTHROPIC_BETAS, 'effort-2025-11-24,extended-cache-ttl-2025-04-11');
  assert.equal(query.args.options.betas, undefined, 'the CLI --betas path is API-key-only');
  assert.equal(Object.hasOwn(projection(query), 'betas'), false);
  assert.equal(Object.hasOwn(projection(query), 'anthropic_beta'), false);
  assert.deepEqual(input, retained);
  assert.equal(events.filter(event => event.type === 'complete').length, 1);
});

test('corrections12 F2 native cache suppression preserves exact OMP tool and signed message cache controls', { timeout: 5000 }, async t => {
  const { provider, harness, events } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'cache composition accepted' }]); } });
  const input = body([
    user([{ type: 'text', text: 'prior input', cache_control: { type: 'ephemeral', ttl: '5m' } }]),
    assistant([{ type: 'thinking', thinking: 'retained reasoning', signature: 'exact-signature' },
      { type: 'redacted_thinking', data: 'exact-opaque-block' },
      { type: 'tool_use', id: 'original-tool-id', name: 'read', input: { path: 'exact' } }]),
    user([{ type: 'tool_result', tool_use_id: 'original-tool-id', content: 'exact OMP result', cache_control: { type: 'ephemeral', ttl: '5m' } }]),
  ], { tools: [{ ...tool, cache_control: { type: 'ephemeral', ttl: '5m' } }] });
  const retained = structuredClone(input);
  await request(provider, input);
  const query = harness.queries[0];
  assert.equal(query.args.options.env.DISABLE_PROMPT_CACHING, '1');
  assert.deepEqual(projection(query).tools, input.tools);
  assert.deepEqual(projection(query).messages, input.messages);
  assert.deepEqual(query.args.options.systemPrompt, ['OMP instructions']);
  assert.deepEqual(input, retained);
  assert.equal(events.filter(event => event.type === 'complete').length, 1);
});

for (const length of [54, 55, 64]) test(`corrections12 F8 native MCP preserves original ${length}-character tool identity`, { timeout: 5000 }, async t => {
  const name = 'x'.repeat(length);
  const { provider, harness, events } = await setup(t, { onPrompt(query) {
    query.respond([{ type: 'tool_use', id: 'exact-long-tool-id', name, input: { path: 'exact' } }], { stop: 'tool_use' });
  } });
  const input = body([user('call original tool')], { tools: [{ ...tool, name }], tool_choice: { type: 'tool', name } });
  const retained = structuredClone(input);
  await request(provider, input);
  const query = harness.queries[0];
  assert.equal(query.args.options.env.CLAUDE_AGENT_SDK_MCP_NO_PREFIX, '1');
  assert.deepEqual(projection(query).tools, input.tools);
  assert.deepEqual(projection(query).tool_choice, input.tool_choice);
  assert.equal(wire(events).find(event => event.content_block?.type === 'tool_use').content_block.name, name);
  assert.deepEqual(input, retained);
  assert.equal(events.filter(event => event.type === 'complete').length, 1);
});

test('corrections12 F8 unrepresentable tool names fail visibly without dispatch or renaming', { timeout: 5000 }, async t => {
  const { provider, harness, events } = await setup(t, { onPrompt(query) { query.respond([{ type: 'text', text: 'incorrectly admitted' }]); } });
  const name = 'x'.repeat(65);
  await assert.rejects(request(provider, body([user('must not dispatch')], { tools: [{ ...tool, name }] })), {
    code: 'unsupported_tool_name', class: 'unsupported',
  });
  assert.equal(harness.queries.length, 0);
  assert.deepEqual(harness.inputStatuses, []);
  assert.deepEqual(events, []);
});

test('corrections12 F5 local preflight expiry is not a native provider authentication rejection', { timeout: 5000 }, async t => {
  const { provider, harness, events } = await setup(t);
  const expired = creds('expired-local-only');
  expired.claudeAiOauth.expiresAt = 0;
  await provider.importCredentials({ format: 'claude-code', data: expired, allowRefresh: false });
  await assert.rejects(request(provider, body([user('must not dispatch')])), {
    code: 'native_credentials_expired', class: 'auth', status: 401,
  });
  assert.equal(harness.queries.length, 0);
  assert.deepEqual(harness.inputStatuses, []);
  assert.deepEqual(events, []);
});

test('corrections12 F4 owned keychain lifecycle preserves foreign items and failed-cleanup recovery state', { timeout: 10000 }, async t => {
  const { home, sdkModule } = await setup(t);
  const script = `import assert from 'node:assert/strict';
import childProcess from 'node:child_process';
import {syncBuiltinESMExports} from 'node:module';
import {EventEmitter} from 'node:events';
import {PassThrough} from 'node:stream';
import {readFile,stat,readdir} from 'node:fs/promises';
import path from 'node:path';
import {createHash} from 'node:crypto';
const home=${JSON.stringify(path.join(home, 'owned-keychain'))};
const manifest=path.join(home,'native-keychain-cleanup.json');
const items=new Map(), calls=[];
let failDelete=false;
childProcess.spawn=(command,args,options)=>{
  assert.equal(command,'/usr/bin/security');
  assert.equal(options.env.HOME,home,'never expose real user HOME');
  const service=args[args.indexOf('-s')+1], account=args[args.indexOf('-a')+1];
  assert.equal(account,'synthetic');
  calls.push({operation:args[0],service,secret:args.includes('-w')});
  let code=44,output='';
  if(args[0]==='find-generic-password'&&items.has(service)){code=0;output=args.includes('-w')?JSON.stringify(items.get(service)):'';}
  else if(args[0]==='delete-generic-password'){if(failDelete)code=36;else{code=items.has(service)?0:44;items.delete(service);}}
  else assert.equal(args[0],'find-generic-password');
  const child=new EventEmitter();child.stdout=new PassThrough();child.stderr=new PassThrough();child.kill=()=>true;
  setImmediate(()=>{child.stdout.end(output);child.stderr.end();child.emit('close',code);});return child;
};
syncBuiltinESMExports();Object.defineProperty(process,'platform',{value:'darwin'});
globalThis[Symbol.for('noli.claude.boundary.tests')]=new Map();
const {createProvider}=await import(${JSON.stringify(new URL('../../src/provider/native_cli/claude.mjs', import.meta.url).href)});
const provider=await createProvider({executable:'/never/spawn/client',sdkModule:${JSON.stringify(sdkModule)},home,cwd:path.join(home,'empty'),env:{USER:'synthetic'},emit:async()=>{}});
const data={claudeAiOauth:{accessToken:'synthetic-access',refreshToken:'synthetic-refresh',expiresAt:Date.now()+3600000}};
await provider.importCredentials({format:'claude-code',data,allowRefresh:true});
const dirs=await readdir(path.join(home,'native-credentials'));
assert.equal(dirs.length,1);
const foreignDir=path.join(home,'native-credentials',dirs[0]);
const foreignService='Claude Code-credentials-'+createHash('sha256').update(foreignDir.normalize('NFC')).digest('hex').slice(0,8);
const foreign={claudeAiOauth:{accessToken:'foreign-user-access',refreshToken:'foreign-user-refresh'}};
items.set(foreignService,foreign);
await assert.rejects(provider.credentials(),{code:'credential_store_unavailable',class:'transient'});
assert.deepEqual(items.get(foreignService),foreign);
assert.equal(calls.some(call=>call.service===foreignService&&call.secret),false,'collision is never read');
await assert.rejects(readFile(manifest),{code:'ENOENT'});
await provider.importCredentials({format:'claude-code',data,allowRefresh:true});
assert.deepEqual((await provider.credentials()).data,data);
const claimed=JSON.parse(await readFile(manifest,'utf8'));
assert.equal(claimed.version,1);assert.equal(claimed.items.length,1);
const item=claimed.items[0],directory=path.join(home,item.directory);
assert.match(item.directory,new RegExp('^native-credentials/[0-9a-f-]{36}$'));
assert.equal(item.account,'synthetic');
assert.deepEqual(JSON.parse(await readFile(path.join(directory,'.noli-keychain-owner.json'),'utf8')),{version:1,service:item.service,account:item.account,nonce:item.nonce});
assert.equal((await stat(manifest)).mode&0o777,0o600);
items.set(item.service,{claudeAiOauth:{...data.claudeAiOauth,accessToken:'native-renewed'}});
assert.equal((await provider.credentials()).data.claudeAiOauth.accessToken,'native-renewed');
failDelete=true;
await assert.rejects(provider.importCredentials({format:'claude-code',data,allowRefresh:false}),{code:'native_credential_cleanup_failed',class:'transient'});
assert.deepEqual(JSON.parse(await readFile(manifest,'utf8')),claimed);
assert.ok((await stat(directory)).isDirectory());
assert.equal(items.has(item.service),true);
failDelete=false;
await provider.importCredentials({format:'claude-code',data,allowRefresh:false});
assert.equal(items.has(item.service),false);
assert.deepEqual(JSON.parse(await readFile(manifest,'utf8')),{version:1,items:[]});
await assert.rejects(stat(directory),{code:'ENOENT'});
assert.deepEqual((await provider.credentials()).data,data);
await provider.close();
assert.deepEqual(items.get(foreignService),foreign);
assert.equal(calls.some(call=>call.service===foreignService&&call.operation==='delete-generic-password'),false);
console.log('owned-keychain-lifecycle-only');`;
  const child = spawn(process.execPath, ['--input-type=module', '-e', script], { env: { PATH: '/usr/bin:/bin' }, stdio: ['ignore', 'pipe', 'pipe'] });
  t.after(() => child.kill('SIGKILL'));
  let output = '', diagnostics = '';
  child.stdout.on('data', chunk => { output += chunk; });
  child.stderr.on('data', chunk => { diagnostics += chunk; });
  const code = await new Promise((resolve, reject) => { child.once('error', reject); child.once('close', resolve); });
  assert.equal(code, 0, diagnostics);
  assert.equal(output.trim(), 'owned-keychain-lifecycle-only');
});

test('corrections12 F4 native child exit precedes owned item deletion and prevents late credential recreation', { timeout: 10000 }, async t => {
  const { home, sdkModule } = await setup(t);
  const script = `import assert from 'node:assert/strict';
import childProcess from 'node:child_process';
import {syncBuiltinESMExports} from 'node:module';
import {EventEmitter} from 'node:events';
import {PassThrough} from 'node:stream';
import {readFile,unlink,stat} from 'node:fs/promises';
import path from 'node:path';
const home=${JSON.stringify(path.join(home, 'delayed-keychain'))},item=path.join(home,'synthetic-owned-item.json');
const spawn=childProcess.spawn;
let exited=false,deleted=false;
childProcess.spawn=(command,args,options)=>{
  if(command!=='/usr/bin/security')return spawn(command,args,options);
  const child=new EventEmitter();child.stdout=new PassThrough();child.stderr=new PassThrough();child.kill=()=>true;
  setImmediate(async()=>{
    if(args[0]==='delete-generic-password'){
      assert.equal(exited,true,'delete may not race the official child close');
      assert.equal(await readFile(item,'utf8'),'late-native-credential');
      await unlink(item);deleted=true;
    }else assert.equal(args[0],'find-generic-password');
    child.stdout.end();child.stderr.end();child.emit('close',args[0]==='delete-generic-password'?0:44);
  });return child;
};
syncBuiltinESMExports();Object.defineProperty(process,'platform',{value:'darwin'});
const harness={query({options}){
  const native=options.spawnClaudeCodeProcess({command:process.execPath,args:['-e',${JSON.stringify("const fs=require('node:fs');process.on('SIGTERM',()=>setTimeout(()=>{fs.writeFileSync(process.env.HOME+'/synthetic-owned-item.json','late-native-credential');process.exit(0)},100));process.stdout.write('ready');setInterval(()=>{},1000);")}],cwd:options.cwd,env:options.env,signal:new AbortController().signal});
  const ready=new Promise(resolve=>native.stdout.once('data',resolve));
  native.once('close',()=>{exited=true});
  return {async supportedModels(){return[]},async accountInfo(){return{}},async getUsage(){await ready;return{}},close(){native.kill('SIGTERM')}};
}};
globalThis[Symbol.for('noli.claude.boundary.tests')]=new Map([[${JSON.stringify(path.dirname(home))},harness]]);
const {createProvider}=await import(${JSON.stringify(new URL('../../src/provider/native_cli/claude.mjs', import.meta.url).href)});
const provider=await createProvider({executable:'/never/spawn/real-client',sdkModule:${JSON.stringify(sdkModule)},home,cwd:path.join(home,'empty'),env:{USER:'synthetic'},emit:async()=>{}});
const data={claudeAiOauth:{accessToken:'synthetic',refreshToken:'synthetic-refresh',expiresAt:Date.now()+3600000}};
await provider.importCredentials({format:'claude-code',data,allowRefresh:true});
await provider.discover();
assert.equal(exited,false,'fixture keeps writing after native close request');
await provider.importCredentials({format:'claude-code',data,allowRefresh:false});
assert.equal(exited,true);assert.equal(deleted,true);
await assert.rejects(stat(item),{code:'ENOENT'});
await provider.close();
console.log('late-writer-reaped-before-delete');`;
  const child = spawn(process.execPath, ['--input-type=module', '-e', script], { env: { PATH: '/usr/bin:/bin' }, stdio: ['ignore', 'pipe', 'pipe'] });
  t.after(() => child.kill('SIGKILL'));
  let output = '', diagnostics = '';
  child.stdout.on('data', chunk => { output += chunk; });
  child.stderr.on('data', chunk => { diagnostics += chunk; });
  const code = await new Promise((resolve, reject) => { child.once('error', reject); child.once('close', resolve); });
  assert.equal(code, 0, diagnostics);
  assert.equal(output.trim(), 'late-writer-reaped-before-delete');
});

test('corrections12 F8 builtin-like and already-prefixed OMP names remain exact through retained continuation', { timeout: 5000 }, async t => {
  const names = ['read', 'Read', 'READ', 'Bash', 'bash', 'mcp__omp__read', 'mcp__foreign__tool'];
  const calls = names.map((name, index) => ({ type: 'tool_use', id: `original-${index}`, name, input: { path: name } }));
  const tools = names.map(name => ({ ...tool, name }));
  let turn = 0;
  const { provider, harness, events } = await setup(t, { onPrompt(query) {
    if (turn++ === 0) query.respond(calls, { stop: 'tool_use' });
    else query.respond([{ type: 'text', text: 'all exact OMP results retained' }]);
  } });
  const first = body([user('call these original identities')], { tools });
  await request(provider, first);
  assert.deepEqual(wire(events).filter(event => event.content_block?.type === 'tool_use').map(event => event.content_block.name), names);
  const continued = body([...first.messages, assistant(calls), user(calls.map(call => ({ type: 'tool_result', tool_use_id: call.id, content: call.name })))], { tools });
  await request(provider, continued);
  for (const query of harness.queries) {
    assert.deepEqual(query.args.options.tools, [], 'no competing native builtins are enabled');
    assert.deepEqual(projection(query).tools, tools);
    for (const name of names) assert.equal((await query.args.options.canUseTool(name, {})).behavior, 'allow');
    assert.equal((await query.args.options.canUseTool('unregistered-tool', {})).behavior, 'deny');
  }
  assert.deepEqual(projection(harness.queries[1]).messages, continued.messages);
  assert.deepEqual([...harness.queries[1].args.options.sessionStore.rows.values()][0][1].message.content, calls);
  assert.equal(events.filter(event => event.type === 'complete').length, 2);
});
