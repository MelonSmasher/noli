#!/usr/bin/env node
// Linux disposable lab invocation (no installation or production profile access):
// node scripts/qualify-native-clients.mjs --lab=/ABS/cli-transport-20261118 \
//   --omp=/ABS/omp --server-test-bin=/ABS/noli_server_TEST_BINARY --node=/ABS/node \
//   --bridge=/ABS/changed-omp-noli-source --bun=/ABS/bun
// The server test binary must be built from this checkout by the integration owner.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { isDeepStrictEqual } from 'node:util';
import { mkdir, readFile, writeFile, readdir } from 'node:fs/promises';
import { spawn } from 'node:child_process';
import { createProvider as claudeProvider } from '../crates/noli-gateway/src/provider/native_cli/claude.mjs';
import { createProvider as codexProvider } from '../crates/noli-gateway/src/provider/native_cli/codex.mjs';
import { createBackend } from './native-client-fixtures/backend.mjs';
import { isolate, isolateMacKeychain, macKeychainIdentity, requireNamespace, run } from './native-client-fixtures/sandbox.mjs';
import { eventsFor, image, opaque, outputItems, requiredClaudeBetas, responseFor, sse, syntheticCredentials, toolFrom, toolsFrom, usage } from './native-client-fixtures/wire.mjs';
import { qualifyOmp } from './native-client-fixtures/omp.mjs';
import { selectedRuntime, startProductionGateway } from './native-client-fixtures/bridge.mjs';
import path from 'node:path';
import { createReadStream } from 'node:fs';
import { connect as connectTcp } from 'node:net';
import { crc32, deflateSync } from 'node:zlib';

// Five valid 1024px RGB images exceed 20MiB on the wire without representing
// millions of text tokens. Uncompressed PNG keeps the byte budget deterministic.
function largeHistoryPng(seed) {
  const width = 1024, stride = width * 3 + 1, pixels = Buffer.alloc(stride * width);
  let state = seed;
  for (let row = 0; row < width; row++) for (let column = 1; column < stride; column++) {
    state ^= state << 13; state ^= state >>> 17; state ^= state << 5;
    pixels[row * stride + column] = state & 255;
  }
  const chunk = (type, data) => {
    const result = Buffer.alloc(data.length + 12);
    result.writeUInt32BE(data.length); result.write(type, 4, 4, 'ascii'); data.copy(result, 8);
    result.writeUInt32BE(crc32(result.subarray(4, -4)), result.length - 4);
    return result;
  };
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width); header.writeUInt32BE(width, 4); header[8] = 8; header[9] = 2;
  return Buffer.concat([Buffer.from('89504e470d0a1a0a', 'hex'), chunk('IHDR', header),
    chunk('IDAT', deflateSync(pixels, { level: 0 })), chunk('IEND', Buffer.alloc(0))]).toString('base64');
}

function manualLoginProgress(getProvider, state) {
  return async event => {
    if (event.type !== 'login') return;
    if (event.url) state.authorizationState = new URL(event.url).searchParams.get('state');
    if (event.acceptsInput) {
      assert.ok(state.authorizationState, 'Official manual code prompt has no observed authorization state');
      await getProvider().loginInput({ code: `synthetic-code#${state.authorizationState}` });
      state.submitted = true;
    }
  };
}

async function qualifyMacKeychain() {
  assert.equal(process.platform, 'darwin'); assert.equal(process.arch, 'arm64');
  const root = process.env.NOLI_SYNTHETIC_MAC_ROOT, username = process.env.USER;
  assert.ok(root && process.env.HOME === root && process.cwd() === root);
  macKeychainIdentity(root, username, path.join(root, '.claude'));
  const selected = JSON.parse(await readFile(path.join(root, 'selection.json'), 'utf8'));
  const digest = async file => { const hash = createHash('sha256'); for await (const chunk of createReadStream(file)) hash.update(chunk); return hash.digest('hex'); };
  for (const [file, hash] of [['mac-cli', 'mac-cli-sha256'], ['mac-sdk', 'mac-sdk-sha256']]) {
    assert.equal(await digest(selected[file]), selected[hash], 'Selected public artifact bytes changed');
  }
  const sdkPackage = JSON.parse(await readFile(path.join(path.dirname(selected['mac-sdk']), 'package.json'), 'utf8'));
  assert.equal(sdkPackage.name, '@anthropic-ai/claude-agent-sdk'); assert.equal(sdkPackage.version, '0.3.327');
  // A documentation-only reserved address must be rejected by Seatbelt before
  // any connection is made. A timeout is not accepted as isolation evidence.
  await new Promise((resolve, reject) => {
    const socket = connectTcp({ host: '192.0.2.1', port: 443 });
    const timer = setTimeout(() => { socket.destroy(); reject(new Error('External-egress guard did not reject immediately')); }, 2000);
    socket.once('connect', () => { clearTimeout(timer); socket.destroy(); reject(new Error('External-egress guard permitted a connection')); });
    socket.once('error', error => { clearTimeout(timer); ['EPERM', 'EACCES'].includes(error.code) ? resolve() : reject(new Error('External-egress guard was not established')); });
  });
  const owned = new Set(), env = { PATH: '/usr/bin:/bin', HOME: root, USER: username, TMPDIR: root, NOLI_SYNTHETIC_MAC_ROOT: root };
  const register = async storage => {
    macKeychainIdentity(root, username, storage); owned.add(storage);
    await writeFile(path.join(root, 'owned-keychain.json'), JSON.stringify([...owned]), { mode: 0o600 });
  };
  const present = async storage => {
    const item = macKeychainIdentity(root, username, storage);
    const result = await run('/usr/bin/security', ['find-generic-password', '-a', item.account, '-s', item.service], { cwd: root, env, timeout: 10000 });
    record.lastOwnedKeychainExitCode = result.code;
    assert.ok(result.code === 0 || result.code === 44, 'Exact owned keychain item could not be inspected');
    return result.code === 0;
  };
  let backend, provider, stage = 'artifact_preflight';
  const record = { scenario: 'macOS K1 actual official login keychain lifecycle', status: 'failed',
    platform: 'darwin-arm64', physicalHosts: 1, liveProviderRequests: false,
    officialCli: { version: '2.1.327', sha256: selected['mac-cli-sha256'] },
    officialSdk: { version: sdkPackage.version, sha256: selected['mac-sdk-sha256'] } };
  try {
    stage = 'credential_store_preflight';
    const keychain = path.join(root, 'Library', 'Keychains', 'qualification.keychain-db');
    const originalSelections = new Map();
    for (const operation of ['default-keychain', 'list-keychains']) {
      const selection = await run('/usr/bin/security', [operation, '-d', 'user'], { cwd: root, env, timeout: 10000 });
      assert.equal(selection.code, 0);
      const paths = selection.stdout.trim().split('\n').map(line => JSON.parse(line.trim()));
      assert.deepEqual(paths, operation === 'default-keychain' ? [keychain] :
        [keychain, path.join(path.dirname(keychain), 'unrelated.keychain-db')], 'Use only disposable keychains');
      originalSelections.set(operation, selection.stdout);
    }
    record.nativeCredentialStore = 'disposable macOS keychain; no credential command shim';
    for (const operation of [() => readFile(selected.hostCanary), () => writeFile(selected.hostCanary, 'forbidden fixture write')]) {
      await assert.rejects(operation, error => ['EPERM', 'EACCES'].includes(error.code), 'Host home data must remain outside the native sandbox');
    }
    record.hostHomeGuard = 'kernel-denied synthetic read and write';
    const sentinelStorage = path.join(root, 'sentinel'); await register(sentinelStorage);
    assert.equal(await present(sentinelStorage), false);
    const sentinel = macKeychainIdentity(root, username, sentinelStorage);
    const sentinelValue = JSON.stringify(syntheticCredentials('claude', 'mac-unrelated-sentinel').data);
    assert.equal((await run('/usr/bin/security', ['add-generic-password', '-a', sentinel.account, '-s', sentinel.service,
      '-w', sentinelValue], { cwd: root, env, timeout: 10000 })).code, 0);
    backend = await createBackend({ root: path.join(root, 'fixture'), node: selected.node, claudeExecutable: selected['mac-cli'], allowedRoot: root });
    const version = await run(selected['mac-cli'], ['--version'], { cwd: root, env });
    assert.equal(version.code, 0); assert.match(version.stdout, /^2\.1\.327\b/);
    const home = root, cwd = path.join(root, 'workspace'), imports = path.join(home, 'native-credentials');
    const manual = {};
    provider = await claudeProvider({ executable: path.join(root, 'fixture', 'claude'), sdkModule: selected['mac-sdk'], home, cwd, env,
      emit: manualLoginProgress(() => provider, manual) });
    const loginStores = (await readdir(imports, { withFileTypes: true })).filter(item => item.isDirectory());
    assert.equal(loginStores.length, 1);
    const original = path.join(imports, loginStores[0].name);
    await register(original); assert.equal(await present(original), false, 'Fresh synthetic item already exists');
    stage = 'official_login'; await provider.login();
    assert.equal(backend.oauth.logins, 1, 'Official login must consume synthetic OAuth exactly once');
    const exported = await provider.credentials();
    assert.match(exported?.data?.claudeAiOauth?.accessToken ?? '', /^synthetic-claude-/);
    record.officialLoginCreatedOwnedKeychainItem = await present(original);
    assert.ok(record.officialLoginCreatedOwnedKeychainItem, 'Official sign-in must create real private-keychain credentials');
    stage = 'credential_replacement';
    await provider.importCredentials({ ...syntheticCredentials('claude', 'mac-replacement', 2), allowRefresh: true });
    record.loginItemSurvivesReplacement = await present(original);
    const importedStores = (await readdir(imports, { withFileTypes: true })).filter(item => item.isDirectory()).map(item => path.join(imports, item.name));
    assert.equal(importedStores.length, 1);
    for (const storage of importedStores) { await register(storage); assert.equal(await present(storage), false); }
    stage = 'official_imported_discovery'; await provider.discover();
    const afterImport = await provider.credentials(); assert.equal(afterImport.data.claudeAiOauth.refreshToken, 'synthetic-refresh-mac-replacement-2');
    record.importedDiscoveryCreatedOwnedItems = await Promise.all(importedStores.map(present));
    stage = 'provider_teardown'; await provider.close(); provider = undefined;
    record.itemsSurvivingProviderClose = await Promise.all([...owned].filter(storage => storage !== sentinelStorage).map(present));
    stage = 'fresh_profile_login';
    const freshHome = path.join(root, 'home-without-keychain'), freshImports = path.join(freshHome, 'native-credentials');
    await mkdir(freshHome, { mode: 0o700 });
    const freshEnv = { ...env, HOME: freshHome };
    const noKeychain = await run('/usr/bin/security', ['default-keychain', '-d', 'user'],
      { cwd: freshHome, env: freshEnv, timeout: 10000 });
    assert.notEqual(noKeychain.code, 0, 'Fresh production-style profile must have no configured keychain');
    const freshManual = {};
    provider = await claudeProvider({ executable: path.join(root, 'fixture', 'claude'), sdkModule: selected['mac-sdk'],
      home: freshHome, cwd: path.join(freshHome, 'workspace'), keychainHome: root, env: freshEnv,
      emit: manualLoginProgress(() => provider, freshManual) });
    for (const operation of ['default-keychain', 'list-keychains']) {
      const selection = await run('/usr/bin/security', [operation, '-d', 'user'],
        { cwd: freshHome, env: freshEnv, timeout: 10000 });
      assert.equal(selection.code, 0); assert.equal(JSON.parse(selection.stdout.trim()), keychain);
    }
    const freshStores = (await readdir(freshImports, { withFileTypes: true })).filter(item => item.isDirectory());
    assert.equal(freshStores.length, 1);
    const freshStorage = path.join(freshImports, freshStores[0].name); await register(freshStorage);
    await provider.login();
    assert.equal(backend.oauth.logins, 2, 'Fresh private profiles require actual native sign-in');
    const freshExport = await provider.credentials();
    assert.match(freshExport?.data?.claudeAiOauth?.accessToken ?? '', /^synthetic-claude-/);
    assert.equal(await present(freshStorage), true, 'Fresh private profile login must reach the selected keychain');
    stage = 'fresh_profile_teardown'; await provider.close(); provider = undefined;
    assert.equal(await present(freshStorage), false, 'Fresh-profile teardown must remove only its owned keychain item');
    record.freshProfileNativeLogin = true;
    record.officialOauthExchanges = backend.oauth.logins;
    backend.assertHealthy();
    const survivingSentinel = await run('/usr/bin/security', ['find-generic-password', '-a', sentinel.account, '-s', sentinel.service, '-w'],
      { cwd: root, env, timeout: 10000 });
    assert.equal(survivingSentinel.code, 0); assert.equal(survivingSentinel.stdout.trim(), sentinelValue);
    for (const [operation, before] of originalSelections) {
      const after = await run('/usr/bin/security', [operation, '-d', 'user'], { cwd: root, env, timeout: 10000 });
      assert.equal(after.code, 0); assert.equal(after.stdout, before, 'Private profile setup changed the source home selection');
    }
    record.sourceKeychainSelectionPreserved = true;
    record.unrelatedCredentialPreserved = true;
    assert.equal(record.loginItemSurvivesReplacement, false, 'Credential replacement left old synthetic keychain credentials');
    assert.ok(record.itemsSurvivingProviderClose.every(value => !value), 'Provider teardown left synthetic keychain credentials');
    record.status = 'passed'; record.externalEgressGuard = 'kernel-denied nonloopback connection';
  } catch (error) {
    delete record.state; record.failedStage = stage;
    record.reason = error?.code && error?.class ? { code: error.code, class: error.class } : 'Synthetic qualification assertion failed; raw native output withheld';
    process.exitCode = 1;
  } finally {
    try { await provider?.close(); } finally {
      try { await backend?.close(); } finally {
        console.log(JSON.stringify(record));
      }
    }
  }
}
const provenance = JSON.parse(await readFile(new URL('./native-client-fixtures/provenance.json', import.meta.url), 'utf8'));

if (process.argv[2] === '--mac-keychain') {
  await isolateMacKeychain(process.argv.slice(3));
} else if (process.argv[2] === '--mac-keychain-inside') {
  await qualifyMacKeychain();
} else if (process.argv[2] !== '--inside') {
  await isolate(process.argv.slice(2));
} else {
  await requireNamespace();
  const cases = [], profiles = new Set();
  let serial = 0, backend;
  const measure = event => console.log(JSON.stringify(event));
  const scenario = async (name, exercise) => {
    const selected = process.env.NOLI_NATIVE_QUALIFICATION_CASE;
    if (selected && !name.replaceAll(' ', '-').startsWith(selected) && name !== 'immutable-official-artifacts') return;
    const record = { scenario: name, status: 'failed' };
    const before = { requests: backend?.inference().length ?? 0, logins: backend?.oauth.logins ?? 0, refreshes: backend?.oauth.refreshes ?? 0 };
    cases.push(record);
    let error;
    try { Object.assign(record, await exercise()); }
    catch (failure) { error = failure; }
    // Consume only at the completed scenario boundary, after retaining failure.
    // A failed policy case must not poison unrelated later qualifications.
    const backendFailure = backend?.takeFailure();
    error ??= backendFailure;
    if (error) {
      // Do not print native stderr, request bodies, tokens or assertion diffs.
      record.code = /^[a-zA-Z0-9_]+$/.test(error?.code ?? '') ? error.code : error?.name ?? 'failure';
      record.detail = error?.qualificationDetail ?? 'A required measured native-client outcome did not complete.';
      record.nativeFailureLines = [...String(error?.stack ?? '').matchAll(/native_cli\/codex\.mjs:(\d+):\d+/g)].map(match => Number(match[1])).slice(0, 8);
      record.fixtureFailureLocations = [...String(error?.stack ?? '').matchAll(/(?:qualify-native-clients|native-client-fixtures\/omp)\.mjs:(\d+):\d+/g)].map(match => Number(match[1])).slice(0, 8);
      const violations = backend?.inference().slice(before.requests).map(request => request.wireViolation).filter(Boolean) ?? [];
      if (violations.length) record.upstreamRuleViolations = violations;
    }
    else record.status = 'passed';
    record.observed = { nativeInferenceRequests: (backend?.inference().length ?? 0) - before.requests,
      nativeOauthExchanges: (backend?.oauth.logins ?? 0) - before.logins, officialRefreshExchanges: (backend?.oauth.refreshes ?? 0) - before.refreshes };
    measure(record);
  };
  const bounded = async (operation, signal, ms = 60000) => {
    const timer = setTimeout(() => signal.abort(), ms);
    try { return await operation(); } finally { clearTimeout(timer); }
  };
  const open = async (kind, slot, { seed = true } = {}) => {
    const home = `/work/profiles/${kind}-${slot}-${++serial}`, cwd = `${home}/empty`;
    assert.ok(!profiles.has(home)); profiles.add(home);
    const events = [];
    const provider = await (kind === 'claude' ? claudeProvider : codexProvider)({
      executable: `/work/fixture/${kind}`, sdkModule: '/native/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs',
      home, cwd, env: { PATH: '/runtime:/usr/bin:/bin', USER: 'noli-synthetic' },
      emit: async event => { assert.ok(events.length < 20000, 'Native event bound'); events.push(event); },
    });
    if (seed) await provider.importCredentials({ ...syntheticCredentials(kind, slot), allowRefresh: false });
    return { provider, events, home, kind, slot };
  };
  const request = (kind, text, tools = []) => kind === 'claude'
    ? { model: 'claude-sonnet-4-6', max_tokens: 8192, system: 'EXACT_OMP_INSTRUCTIONS', stream: true,
      messages: [{ role: 'user', content: [{ type: 'text', text }] }], tools: tools.map(name => ({ name, description: 'OMP-owned fixture tool', input_schema: { type: 'object', properties: { value: { type: 'integer' } }, required: ['value'], additionalProperties: false } })) }
    : { model: 'gpt-6.1-sol', instructions: 'EXACT_OMP_INSTRUCTIONS', stream: true, store: false,
      input: [{ type: 'message', role: 'user', content: [{ type: 'input_text', text }] }],
      tools: tools.map(name => ({ type: 'function', name, description: 'OMP-owned fixture tool', parameters: { type: 'object', properties: { value: { type: 'integer' } }, required: ['value'], additionalProperties: false } })) };
  const infer = async (client, body, session = 'shared-session', purpose = 'main', signal = new AbortController()) => {
    const id = `qualify-${++serial}`, start = client.events.length, started = performance.now();
    await bounded(() => client.provider.infer({ id, session, purpose, body, model: body.model, signal: signal.signal }), signal);
    const elapsedMs = Math.round((performance.now() - started) * 100) / 100;
    const emitted = client.events.slice(start).filter(e => e.id === id);
    assert.equal(emitted.filter(e => e.type === 'complete').length, 1, 'Exactly one completed native boundary');
    const frames = emitted.filter(e => e.type === 'sse').flatMap(e => typeof e.data === 'string'
      ? [...e.data.matchAll(/^data: (.+)$/gm)].map(match => JSON.parse(match[1])) : [e.data]);
    const complete = frames.find(e => e.type === 'response.completed');
    const items = client.kind === 'codex' ? complete?.response.output
      : frames.filter(e => e.type === 'content_block_start').map(e => {
        const block = structuredClone(e.content_block), deltas = frames.filter(d => d.type === 'content_block_delta' && d.index === e.index);
        if (block.type === 'tool_use') block.input = JSON.parse(deltas.map(d => d.delta.partial_json ?? '').join('') || '{}');
        if (block.type === 'text') block.text = (block.text ?? '') + deltas.map(d => d.delta.text ?? '').join('');
        return block;
      });
    assert.ok(Array.isArray(items));
    const tokens = client.kind === 'codex' ? complete.response.usage
      : { ...frames.find(e => e.type === 'message_start')?.message.usage, ...frames.find(e => e.type === 'message_delta')?.usage };
    assert.equal(tokens.input_tokens, 101, 'Actual per-response input usage survives official transport');
    assert.equal(tokens.output_tokens, 17, 'Actual per-response output usage survives official transport');
    assert.equal(client.kind === 'codex' ? tokens.input_tokens_details?.cached_tokens : tokens.cache_read_input_tokens, 41, 'Actual cache-read usage survives');
    return { items, frames, tokens, elapsedMs };
  };
  const productionProbe = async (kind, mode) => {
    const gateway = await startProductionGateway(kind, `adversarial-${mode}`);
    const selectedModels = Object.values(gateway.projection.providers).flatMap(provider => provider.models.map(model => model.id));
    const selectedModel = kind === 'claude' ? 'sonnet' : 'gpt-6.1-sol';
    const nativeRequest = (text, tools = []) => ({ ...request(kind, text, tools), model: selectedModel });
    const root = '00000000-0000-4000-8000-000000000002';
    const lease = await gateway.call('bind', {}, root);
    await gateway.call('producer.session', { ompSessionId: root, parentOmpSessionId: null, agentKind: 'main', agentId: `${root}-agent`,
      epochEntryId: 'epoch', ompVersion: '18.19.0', systemPrefix: { sha256: '2e52cff0ad7fa9912ebbeb49bb277f061719ac664f95a3a741b74e180e29a5ba', len: 752 } }, root);
    let ordinal = 0, held, reader;
    const cancel = new AbortController(), deadline = setTimeout(() => cancel.abort(), 45000);
    const dispatch = async (body, expectedStatus = 200) => {
      const { requestReference } = await gateway.call('gateway.request.register', { ompSessionId: root, facts: {
        version: 1, producerSessionId: root, parentProducerSessionId: null, producerAgentId: `${root}-agent`, branchAnchor: `entry-${++ordinal}`,
        historyRevision: ordinal, requestClass: 'main', querySource: 'agent', firstEligible: { messageId: 'source-a', textBlockIndex: 0, sample: 'abc' },
        prompt: { id: '00000000-0000-4000-8000-000000000003', origin: 'human', position: { promptIndex: ordinal, turnIndex: ordinal } },
      } }, root);
      const response = await fetch(`${gateway.url}/v1/${kind === 'claude' ? 'messages' : 'responses'}`, { method: 'POST', signal: cancel.signal,
        headers: { authorization: `Bearer ${lease.token}`, 'content-type': 'application/json', 'x-noli-producer-session-id': root },
        body: JSON.stringify({ ...body, noli_request: { session: root, ref: requestReference, warm: false } }) });
      if (response.status !== expectedStatus) {
        const failure = await response.json().catch(() => ({}));
        throw Object.assign(new Error('Production native dispatch failed'), {
          qualificationDetail: `Native ${kind} ${mode} dispatch ${ordinal} returned HTTP ${response.status}; gateway error=${JSON.stringify({ type: failure.error?.type, code: failure.error?.code, message: failure.error?.message?.slice(0, 256) })}.`,
        });
      }
      return response;
    };
    const before = backend.inference().length;
    try {
      if (mode === 'tool-identity') {
        assert.equal(kind, 'claude');
        // Stock OMP canonicalizes builtin-like names before dispatch. Exercise
        // the native boundary separately; do not claim OMP emitted these names.
        const names = ['Bash', 'bash', 'Read', 'READ', 'read', 'mcp__omp__read', ...[54, 55, 64].map(length => 't'.repeat(length))];
        const source = nativeRequest('CASE_DISTINCT_NATIVE_TOOL_IDENTITY', names);
        const calls = names.map((name, index) => ({ type: 'tool_use', name, id: `case_${index}`, input: { value: index } }));
        backend.setMode(async (actualKind, body, number) => {
          assert.equal(actualKind, kind);
          assert.deepEqual(body.tools, source.tools, 'Official client preserves every exact original tool schema/name');
          assert.deepEqual(body.messages, source.messages, 'Official client preserves initial caller history');
          return responseFor(kind, body, calls, number);
        });
        const response = await dispatch(source);
        const frames = [...(await response.text()).matchAll(/^data: (.+)$/gm)].map(match => JSON.parse(match[1]));
        const emitted = frames.filter(event => event.type === 'content_block_start').map(event => {
          const block = structuredClone(event.content_block);
          if (block.type === 'tool_use') block.input = JSON.parse(frames.filter(delta => delta.type === 'content_block_delta' && delta.index === event.index).map(delta => delta.delta.partial_json ?? '').join('') || '{}');
          return block;
        });
        assert.deepEqual(emitted, calls, 'Production SSE preserves case, long names, callback IDs and arguments');
        const next = { ...source, messages: [...source.messages, { role: 'assistant', content: emitted },
          { role: 'user', content: emitted.map(block => ({ type: 'tool_result', tool_use_id: block.id, content: `CALLER_RESULT_${block.name}_${block.input.value}` })) }] };
        backend.setMode(async (actualKind, body, number) => {
          assert.equal(actualKind, kind);
          assert.deepEqual(body.tools, source.tools);
          assert.deepEqual(body.messages, next.messages, 'Only exact caller-supplied results complete native callbacks');
          return responseFor(kind, body, outputItems(kind, [], 'EXACT_NATIVE_TOOL_IDENTITIES_RETAINED'), number);
        });
        assert.ok((await (await dispatch(next)).text()).includes('EXACT_NATIVE_TOOL_IDENTITIES_RETAINED'));
        backend.assertHealthy();
        assert.equal(backend.inference().length - before, 2, 'Tool callbacks cannot run independent native inference');
        return { productionTransport: gateway.transport, originalNames: names, callerToolResultsRetained: true,
          officialInferenceRequests: 2, actualOmp: false, liveProviderRequests: 0 };
      }
      if (mode === 'large-history') {
        assert.equal(kind, 'claude');
        const signed = [{ type: 'thinking', thinking: 'large retained synthetic thought', signature: opaque }, { type: 'redacted_thinking', data: opaque }];
        const overflow = nativeRequest('CLAUDE_LARGE_TEXT_OVERFLOW:' + 'x'.repeat(20 * 1024 * 1024));
        const rejected = await dispatch(overflow, 400);
        assert.equal((await rejected.json()).error.type, 'invalid_request_error');
        assert.equal(backend.inference().length, before, 'Oversized text must retain the native pre-inference context guard');
        const content = (text, seed) => [{ type: 'text', text }, ...Array.from({ length: 5 }, (_, index) => ({
          type: 'image', source: { type: 'base64', media_type: 'image/png', data: largeHistoryPng(seed + index) },
        }))];
        const source = nativeRequest('CLAUDE_LARGE_HISTORY_SOURCE');
        source.messages = [{ role: 'user', content: content('CLAUDE_LARGE_HISTORY_SOURCE', 1) }];
        source.thinking = { type: 'adaptive' }; source.max_tokens = 2048;
        const sourceOutput = [...signed, { type: 'text', text: 'CLAUDE_LARGE_HISTORY_RESULT_new' }];
        backend.setMode(async (actualKind, body, number) => {
          assert.equal(actualKind, kind);
          assert.deepEqual(body.messages, source.messages, 'Official Claude receives the complete initial 20MiB history');
          return responseFor(kind, body, sourceOutput, number);
        });
        const first = await dispatch(source);
        const frames = [...(await first.text()).matchAll(/^data: (.+)$/gm)].map(match => JSON.parse(match[1]));
        const blocks = frames.filter(event => event.type === 'content_block_start').map(event => {
          const block = structuredClone(event.content_block), deltas = frames.filter(delta => delta.type === 'content_block_delta' && delta.index === event.index);
          if (block.type === 'thinking') { block.thinking = deltas.map(delta => delta.delta.thinking ?? '').join(''); block.signature = deltas.map(delta => delta.delta.signature ?? '').join(''); }
          if (block.type === 'text') block.text = (block.text ?? '') + deltas.map(delta => delta.delta.text ?? '').join('');
          return block;
        });
        assert.deepEqual(blocks, sourceOutput, 'Actual official Claude response retains signed/opaque blocks before large-history replay');
        const appended = { ...source, messages: [...source.messages, { role: 'assistant', content: blocks },
          { role: 'user', content: [{ type: 'text', text: 'CLAUDE_LARGE_HISTORY_appended' }] }] };
        const replaced = { ...source, messages: [
          { role: 'user', content: content('CLAUDE_REPLACEMENT_20MiB', 6) },
          { role: 'assistant', content: [{ type: 'text', text: 'AUTHORITATIVE_REPLACEMENT_REPLY' }] },
          { role: 'user', content: [{ type: 'text', text: 'CLAUDE_LARGE_HISTORY_replaced' }] },
        ] };
        const wireBytes = [Buffer.byteLength(JSON.stringify(source.messages))];
        for (const [historyMode, expected] of [['appended', appended], ['replaced', replaced]]) {
          const result = `CLAUDE_LARGE_HISTORY_RESULT_${historyMode}`;
          backend.setMode(async (actualKind, body, number) => {
            assert.equal(actualKind, kind);
            assert.deepEqual(body.messages, expected.messages, 'Actual official Claude preserves every retained history byte through initialize/session-store loading');
            const retained = body.messages.flatMap(message => Array.isArray(message.content) ? message.content : []);
            assert.deepEqual(retained.filter(block => ['thinking', 'redacted_thinking'].includes(block.type)), historyMode === 'appended' ? signed : [],
              'Signed/opaque history survives append and is absent after authoritative replacement');
            if (historyMode === 'replaced') assert.ok(!JSON.stringify(body.messages).includes('CLAUDE_LARGE_HISTORY_SOURCE'), 'Native session cannot resurrect the old 20MiB prefix');
            wireBytes.push(Buffer.byteLength(JSON.stringify(body.messages)));
            return responseFor(kind, body, outputItems(kind, [], result), number);
          });
          const response = await dispatch(expected);
          assert.ok((await response.text()).includes(result), `Unmodified official Claude completes ${historyMode} 20MiB history inference`);
        }
        assert.equal(backend.inference().length - before, 3, 'Large history cannot trigger hidden retries or native compaction');
        assert.ok(wireBytes.every(bytes => bytes > 20 * 1024 * 1024), 'Every accepted history retains the full 20MiB wire budget');
        backend.assertHealthy();
        return { largeNativeHistory: true, retainedHistoryBytes: wireBytes, historyModes: ['new', 'appended', 'replaced'], exactSignedHistory: true,
          largeTextRejectedBeforeInference: true, validPngImagesPerHistory: 5, imageDimensions: [1024, 1024],
          selectedRuntime: gateway.runtime, productionTransport: gateway.transport, physicalHosts: 1, liveProviderRequests: 0,
          limitation: 'Synthetic signatures and sealed Linux endpoints; no live-provider or macOS certification.' };
      }
      if (mode === 'catalog-history') {
        const nativeHeaders = [], selected = selectedModels;
        assert.ok(selected.length > 0, 'Actual catalog must offer at least one selectable model');
        backend.setMode(async (actualKind, body, number, record) => {
          assert.equal(actualKind, kind); nativeHeaders.push(record.nativeHeaders);
          if (kind === 'claude') {
            assert.match(body.model, /^claude-/, 'Actual official CLI must resolve selectable aliases before provider dispatch');
            const texts = body.system.map(block => block.text);
            assert.equal(texts.at(-1), 'EXACT_OMP_INSTRUCTIONS', 'OMP instruction text survives native custom prompt composition');
            assert.ok(texts.slice(0, -1).some(text => text.startsWith('x-anthropic-billing-header:')), 'Official client retains its generated billing prefix');
            assert.ok(texts.slice(0, -1).some(text => /You are Claude Code|Claude Agent SDK/.test(text)), 'Official client retains its generated identity prefix');
            assert.equal(typeof body.metadata?.user_id, 'string', 'Official client owns native request metadata');
          }
          return responseFor(kind, body, outputItems(kind, [], 'ACTUAL_DISCOVERED_MODEL_RESULT'), number);
        });
        for (const model of selected) {
          const body = { ...nativeRequest(`ACTUAL_DISCOVERED_MODEL_${ordinal}`), model };
          const response = await dispatch(body);
          if (response.status !== 200) {
            const failure = await response.json().catch(() => ({}));
            throw Object.assign(new Error('Selectable native model failed inference'), {
              qualificationDetail: `Actual selectable model ${model} returned HTTP ${response.status} after ${backend.inference().length - before} native requests; native model=${backend.inference().at(-1)?.body.model}; gateway error=${JSON.stringify({ type: failure.error?.type, code: failure.error?.code, message: failure.error?.message?.slice(0, 256) })}.`,
            });
          }
          const text = await response.text();
          assert.ok(text.includes('ACTUAL_DISCOVERED_MODEL_RESULT'), 'Every discovered selectable model must actually infer');
        }
        if (kind === 'claude') {
          const large = nativeRequest('ACTUAL_LARGE_BODY_NATIVE_DESCENDANT', ['fixture_tool']);
          large.tools[0].description = 'large native tool declaration '.repeat(8500);
          assert.ok(Buffer.byteLength(JSON.stringify(large)) > 200 * 1024);
          const response = await dispatch(large); assert.equal(response.status, 200); await response.text();
          const upstream = backend.inference().at(-1);
          assert.equal(toolsFrom(upstream.body)[0].description, large.tools[0].description, 'Actual native descendant receives complete large settings body');
          const systemBody = nativeRequest('ACTUAL_LARGE_SYSTEM_NATIVE_DESCENDANT');
          const longInstruction = 'native instruction text '.repeat(10000), finalInstruction = 'FINAL_ORDERED_OMP_INSTRUCTION';
          systemBody.system = [{ type: 'text', text: longInstruction, cache_control: { type: 'ephemeral', ttl: '1h' } },
            { type: 'text', text: finalInstruction, cache_control: { type: 'ephemeral' } }];
          backend.setMode(async (actualKind, body, number) => {
            const nativeText = body.system.map(block => block.text).join('\n');
            assert.ok(nativeText.includes(longInstruction), 'Large OMP instructions survive the actual native initialize transport');
            assert.ok(nativeText.indexOf(finalInstruction) > nativeText.indexOf(longInstruction), 'Native composition preserves instruction order');
            assert.ok(body.system.some(block => block.text.startsWith('x-anthropic-billing-header:')), 'Large custom prompts retain the official billing prefix');
            assert.equal(typeof body.metadata?.user_id, 'string', 'Native client owns metadata with large custom prompts');
            return responseFor(kind, body, outputItems(kind, [], 'ACTUAL_LARGE_SYSTEM_RESULT'), number);
          });
          const systemResponse = await dispatch(systemBody);
          assert.ok((await systemResponse.text()).includes('ACTUAL_LARGE_SYSTEM_RESULT'), 'Large custom-prompt inference completes');
          const signed = [{ type: 'thinking', thinking: 'synthetic retained thought', signature: opaque }, { type: 'redacted_thinking', data: opaque }];
          const firstBody = nativeRequest('NATIVE_SIGNED_HISTORY_SOURCE', ['fixture_tool']);
          firstBody.thinking = { type: 'adaptive' };
          firstBody.max_tokens = 2048;
          backend.setMode(async (actualKind, body, number) => responseFor(kind, body,
            [...signed, ...outputItems(kind, [{ ...toolFrom(body, 'fixture_tool'), id: 'signed_tool', arguments: { value: 1 } }])], number));
          const first = await dispatch(firstBody); assert.equal(first.status, 200);
          const frames = [...(await first.text()).matchAll(/^data: (.+)$/gm)].map(match => JSON.parse(match[1]));
          const blocks = frames.filter(event => event.type === 'content_block_start').map(event => {
            const block = structuredClone(event.content_block), deltas = frames.filter(delta => delta.type === 'content_block_delta' && delta.index === event.index);
            if (block.type === 'thinking') { block.thinking = deltas.map(delta => delta.delta.thinking ?? '').join(''); block.signature = deltas.map(delta => delta.delta.signature ?? '').join(''); }
            if (block.type === 'tool_use') block.input = JSON.parse(deltas.map(delta => delta.delta.partial_json ?? '').join('') || '{}');
            return block;
          });
          assert.deepEqual(blocks.filter(block => ['thinking', 'redacted_thinking'].includes(block.type)), signed, 'Actual downstream reasoning and signature survive official native response');
          let retained = false;
          backend.setMode(async (actualKind, body, number) => {
            const history = body.messages.flatMap(message => Array.isArray(message.content) ? message.content : []);
            assert.deepEqual(history.filter(block => ['thinking', 'redacted_thinking'].includes(block.type)), signed, 'Exact native signature and redacted bytes survive continuation');
            retained = true; return responseFor(kind, body, outputItems(kind), number);
          });
          const next = structuredClone(firstBody);
          next.messages.push({ role: 'assistant', content: blocks }, { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'signed_tool', content: 'OMP_SIGNED_TOOL_RESULT' }] });
          const continued = await dispatch(next); assert.equal(continued.status, 200); await continued.text(); assert.ok(retained);
          backend.setMode(async (actualKind, body, number) => {
            assert.ok(!JSON.stringify(body.messages).includes(opaque) && !JSON.stringify(body.messages).includes('NATIVE_SIGNED_HISTORY_SOURCE'), 'OMP replacement cannot resurrect native signed history');
            return responseFor(kind, body, outputItems(kind), number);
          });
          const replacement = await dispatch(nativeRequest('AUTHORITATIVE_COMPACTED_HISTORY')); assert.equal(replacement.status, 200); await replacement.text();
        }
        if (kind === 'codex') {
          let previousInput, retainedText;
          for (const historyMode of ['new', 'appended', 'replaced']) {
            const body = nativeRequest(`ACTUAL_LARGE_HISTORY_${historyMode}`);
            if (historyMode === 'appended') {
              body.input = [...previousInput, { type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'ACTUAL_LARGE_HISTORY_RESULT_new' }] }, ...body.input];
            } else {
              retainedText = `${historyMode}:` + 'x'.repeat(20 * 1024 * 1024);
              body.input = [{ type: 'message', role: 'user', content: [{ type: 'input_text', text: retainedText }] },
                { type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'RETAINED_HISTORY_REPLY' }] }, ...body.input];
            }
            previousInput = body.input;
            const expected = retainedText, result = `ACTUAL_LARGE_HISTORY_RESULT_${historyMode}`;
            backend.setMode(async (actualKind, actual, number) => {
              assert.ok(actual.input.some(item => item.content?.some(block => block.text === expected)), 'Official Codex receives complete retained history across native JSONL framing');
              return responseFor(kind, actual, outputItems(kind, [], result), number);
            });
            const response = await dispatch(body);
            assert.ok((await response.text()).includes(result), `Official Codex completes ${historyMode} large-history inference`);
          }
        }
        backend.assertHealthy();
        return { selectableModelsInferred: selected, nativeHeaders, largeNativeDescendant: kind === 'claude', largeNativeSystem: kind === 'claude', largeNativeHistory: kind === 'codex', exactSignedHistory: kind === 'claude',
          selectedRuntime: gateway.runtime, productionTransport: gateway.transport, physicalHosts: 1, liveProviderRequests: 0 };
      }
      let release, upstreamClosed;
      const closed = new Promise(resolve => { upstreamClosed = resolve; });
      backend.setMode(async (actualKind, body, number, record, req, res) => {
        assert.equal(actualKind, kind);
        const frames = eventsFor(kind, body.model, outputItems(kind, [], 'DOWNSTREAM_VISIBLE_BEFORE_COMPLETION'), `held_${number}`);
        const at = frames.findIndex(event => ['response.output_text.delta', 'content_block_delta'].includes(event.type));
        assert.ok(at >= 0);
        held = { record, res };
        release = () => { if (!res.destroyed) { res.end(sse(frames.slice(at + 1))); record.completed = true; } };
        res.once('close', () => upstreamClosed());
        res.writeHead(200, { 'content-type': 'text/event-stream' }); res.write(sse(frames.slice(0, at + 1)));
        return null;
      });
      const response = await dispatch(nativeRequest('ADVERSARIAL_DOWNSTREAM_OBSERVATION'));
      // The sealed fixture contains synthetic credentials only; expose status,
      // not response bodies or native stderr, when production admission rejects.
      if (response.status !== 200) throw Object.assign(new Error('Production admission rejected native inference'), {
        qualificationDetail: `Actual production admission returned HTTP ${response.status}; discovered models: ${gateway.models.map(model => model.id).join(', ')}.`,
      });
      reader = response.body.getReader();
      let downstream = '', timer;
      try {
        await Promise.race([new Promise((_, reject) => { timer = setTimeout(() => reject(Object.assign(new Error('Missing actual downstream delta'), {
          qualificationDetail: 'Official native upstream sent a delta but production downstream emitted no matching content before upstream completion.',
        })), 10000); }), (async () => {
          while (!downstream.includes('DOWNSTREAM_VISIBLE_BEFORE_COMPLETION')) {
            const item = await reader.read(); assert.equal(item.done, false, 'Downstream must stay open until the held upstream completes');
            downstream += new TextDecoder().decode(item.value); assert.ok(downstream.length < 1024 * 1024);
          }
        })()]);
      } finally { clearTimeout(timer); }
      assert.equal(held.record.completed, false, 'Observed content precedes upstream completion, not buffered HTTP replay');
      if (mode === 'cancel') {
        await reader.cancel(); cancel.abort();
        let closeTimer;
        try { await Promise.race([closed, new Promise((_, reject) => { closeTimer = setTimeout(() => reject(new Error('Actual downstream cancel did not stop upstream')), 5000); })]); }
        finally { clearTimeout(closeTimer); }
        assert.equal(held.record.completed, false);
        assert.equal(backend.inference().length, before + 1, 'Downstream cancellation cannot replay native inference');
      } else {
        release();
        for (;;) { const item = await reader.read(); if (item.done) break; downstream += new TextDecoder().decode(item.value); assert.ok(downstream.length < 1024 * 1024); }
        const deltas = [...downstream.matchAll(/^data: (.+)$/gm)].filter(match => match[1].trim() !== '[DONE]').map(match => JSON.parse(match[1]))
          .filter(event => kind === 'claude' ? event.type === 'content_block_delta' && event.delta.type === 'text_delta' : event.type === 'response.output_text.delta')
          .map(event => kind === 'claude' ? event.delta.text : event.delta).join('');
        assert.equal(deltas, 'DOWNSTREAM_VISIBLE_BEFORE_COMPLETION', 'Final authoritative reconciliation cannot duplicate visible text deltas');
      }
      return { downstreamDeltaBeforeUpstreamCompletion: true, downstreamCancel: mode === 'cancel', upstreamRequests: 1,
        selectedRuntime: gateway.runtime, productionTransport: gateway.transport, physicalHosts: 1, liveProviderRequests: 0 };
    } finally {
      clearTimeout(deadline); cancel.abort();
      if (held && !held.res.destroyed) held.res.destroy();
      await reader?.cancel().catch(() => {}); await gateway.close();
    }
  };
  try {
    backend = await createBackend();
    await scenario('adversarial claude upstream-rule-controls', async () => {
      // This independent HTTP-only oracle control never substitutes for native
      // qualification. Mutants prove that the synthetic endpoint really rejects.
      const control = await createBackend({ root: '/work/rule-controls' });
      const headers = { authorization: 'Bearer synthetic-claude-rule-controls-0', 'content-type': 'application/json', 'anthropic-beta': requiredClaudeBetas.join(',') };
      const cached = ttl => ({ type: 'ephemeral', ...(ttl ? { ttl } : {}) });
      const valid = request('claude', 'WIRE_RULE_CONTROL', ['x'.repeat(64)]);
      valid.tools[0].cache_control = cached('1h');
      valid.system = [{ type: 'text', text: 'SYSTEM_CONTROL', cache_control: cached('1h') }];
      valid.messages[0].content.push({ type: 'text', text: 'SHORT_CONTROL', cache_control: cached() },
        { type: 'text', text: 'SHORT_CONTROL_2', cache_control: cached('5m') });
      const controls = [
        { name: 'valid_four_ordered', body: valid, status: 200 },
        ...requiredClaudeBetas.map(beta => ({ name: `missing_${beta}`, body: valid,
          headers: { ...headers, 'anthropic-beta': requiredClaudeBetas.filter(value => value !== beta).join(',') }, status: 400, violation: 'missing_native_beta' })),
        { name: 'five_breakpoints', body: { ...valid, system: [...valid.system, { type: 'text', text: 'FIFTH', cache_control: cached('1h') }] }, status: 400, violation: 'too_many_cache_breakpoints' },
        { name: 'tool_before_long_system', body: { ...valid, tools: [{ ...valid.tools[0], cache_control: cached('5m') }] }, status: 400, violation: 'cache_ttl_order' },
        { name: 'short_system_before_long_message', body: { ...valid, system: [{ ...valid.system[0], cache_control: cached() }],
          messages: [{ role: 'user', content: [{ type: 'text', text: 'LONG_MESSAGE', cache_control: cached('1h') }] }] }, status: 400, violation: 'cache_ttl_order' },
        { name: 'long_message_after_short_message', body: { ...valid, messages: [{ role: 'user', content: [
          { type: 'text', text: 'SHORT', cache_control: cached('5m') }, { type: 'text', text: 'LONG', cache_control: cached('1h') }] }] }, status: 400, violation: 'cache_ttl_order' },
        { name: 'tool_name_65', body: { ...valid, tools: [{ ...valid.tools[0], name: 'x'.repeat(65) }] }, status: 400, violation: 'invalid_tool_name' },
      ];
      try {
        for (const item of controls) {
          const response = await fetch(`${control.origin}/v1/messages`, { method: 'POST', headers: item.headers ?? headers, body: JSON.stringify(item.body) });
          assert.equal(response.status, item.status, `Actual upstream HTTP oracle rejects ${item.name} only when invalid`);
          if (item.violation) assert.equal((await response.json()).error.message, item.violation);
          else await response.text();
        }
        control.assertHealthy();
        return { acceptedControls: 1, rejectedMutants: controls.length - 1, scope: 'synthetic upstream rule oracle; not official-client or live-provider certification' };
      } finally { await control.close(); }
    });
    for (const mode of ['wire-betas', 'wire-cache', 'wire-short-cache', 'wire-no-cache', 'wire-tools']) await scenario(`adversarial claude actual-omp-${mode}`, async () => qualifyOmp({ kind: 'claude', mode, backend }));
    await scenario('adversarial codex clearing-sticky-controls', async () => {
      const client = await open('codex', 'clearing-controls');
      const before = backend.inference().length;
      try {
        for (const purpose of ['main', 'subagent']) {
          for (const remaining of [{ summary: 'detailed' }, { effort: 'high' }, {}]) {
            const session = `clear-${purpose}-${Object.keys(remaining).join('-') || 'both'}`;
            const first = { ...request('codex', `RETAIN_${session}`), reasoning: { effort: 'high', summary: 'detailed' } };
            backend.setMode(async (kind, body, number) => {
              assert.equal(body.reasoning.effort, 'high');
              assert.equal(body.reasoning.summary, 'detailed');
              return responseFor(kind, body, outputItems(kind, [], 'CLEAR_CONTROL_FIRST'), number);
            });
            const result = await infer(client, first, session, purpose);
            const next = { ...first, reasoning: remaining, input: [...first.input, ...result.items,
              ...request('codex', `CONTINUE_${session}`).input] };
            backend.setMode(async (kind, body, number) => {
              const texts = body.input.flatMap(item => item.content ?? []).map(block => block.text);
              assert.ok(texts.includes(`RETAIN_${session}`), 'Replacing native control state must retain original OMP input');
              assert.ok(texts.includes('CLEAR_CONTROL_FIRST'), 'Replacing native control state must retain the completed assistant turn');
              assert.ok(texts.includes(`CONTINUE_${session}`), 'The next OMP input reaches the replacement thread');
              if (remaining.effort) assert.equal(body.reasoning?.effort, remaining.effort);
              else assert.notEqual(body.reasoning?.effort, 'high', 'Cleared effort must not remain sticky');
              if (remaining.summary) assert.equal(body.reasoning?.summary, remaining.summary);
              else assert.notEqual(body.reasoning?.summary, 'detailed', 'Cleared summary must not remain sticky');
              return responseFor(kind, body, outputItems(kind, [], 'CLEAR_CONTROL_COMPLETE'), number);
            });
            const completed = await infer(client, next, session, purpose);
            assert.ok(completed.items.some(item => item.content?.some(block => block.text === 'CLEAR_CONTROL_COMPLETE')));
          }
        }
        backend.assertHealthy();
        assert.equal(backend.inference().length - before, 12, 'Clearing controls cannot retry or duplicate native inference');
        return { purposes: ['main', 'subagent'], clearedControls: ['effort', 'summary', 'both'], officialInferenceRequests: 12,
          originalAndAssistantHistoryRetained: true, liveProviderRequests: 0 };
      } finally { await client.provider.close(); }
    });
    await scenario('adversarial claude overlong-tool-preflight', async () => {
      const client = await open('claude', 'overlong-tool'), before = backend.inference().length;
      try {
        await assert.rejects(() => infer(client, request('claude', 'OVERLONG_TOOL_MUST_NOT_DISPATCH', ['t'.repeat(65)])),
          error => error.code === 'unsupported_tool_name' && error.class === 'unsupported');
        assert.equal(backend.inference().length, before, 'An unrepresentable tool name must fail locally before official inference');
        assert.equal(client.events.filter(event => event.type === 'complete').length, 0);
        return { originalToolNameLength: 65, localCapabilityRejection: true, officialInferenceRequests: 0 };
      } finally { await client.provider.close(); }
    });
    for (const policy of ['allowed', 'hipaa', 'unavailable']) await scenario(`adversarial claude organization-policy-${policy}`, async () => {
      // Real native login/discovery only: never plant .claude policy caches,
      // taints, account metadata or SDK control responses to force this branch.
      backend.setPolicyMode(policy);
      const start = backend.records.length, before = backend.inference().length, logins = backend.oauth.logins;
      let client, discoveryFailure, inferFailure, nativeSubscriptionType, mixedCallerTextOccurrences, promptlessPolicyCache = [];
      const observations = () => backend.records.slice(start).filter(record => record.path === '/api/claude_code/policy_limits');
      const inspectNativePolicyCache = async () => {
        const files = await readdir(`${client.home}/.claude`, { withFileTypes: true }), evidence = [];
        for (const file of files.filter(file => file.isFile() && /^policy-limits(?:\.|$)/.test(file.name)).slice(0, 8)) {
          const bytes = await readFile(`${client.home}/.claude/${file.name}`);
          assert.ok(bytes.length <= 1024 * 1024, 'Synthetic native policy cache inspection remains bounded');
          let parsed; try { parsed = JSON.parse(bytes.toString('utf8')); } catch {}
          evidence.push({ file: file.name, bytes: bytes.length, sha256: createHash('sha256').update(bytes).digest('hex'),
            hipaaTaint: parsed?.compliance_taints?.includes('hipaa') === true });
        }
        return evidence;
      };
      try {
        client = await open('claude', `policy-${policy}`, { seed: false });
        const cancel = new AbortController();
        await bounded(() => client.provider.login({ signal: cancel.signal }), cancel, 30000);
        assert.equal(backend.oauth.logins, logins + 1, 'Organization policy uses a genuine official native sign-in, never an invented account/cache');
        const discoveryCancel = new AbortController();
        try {
          const discovered = await bounded(() => client.provider.discover({ signal: discoveryCancel.signal }), discoveryCancel);
          nativeSubscriptionType = discovered.account?.subscriptionType ?? discovered.quota?.subscription_type;
        }
        catch (error) { discoveryFailure = { code: error.code, class: error.class }; }
        promptlessPolicyCache = await inspectNativePolicyCache();
        assert.equal(discoveryFailure, undefined, 'Native policy handling must retain promptless discovery');
        const prompt = `ORG_POLICY_${policy}_OMP_HISTORY`, resultText = `OMP_POLICY_RESULT_${policy}`;
        const followup = `OMP_POLICY_FOLLOWUP_${policy}`;
        const body = request('claude', prompt, ['fixture_tool']);
        const call = { type: 'tool_use', id: `policy-${policy}-tool`, name: 'fixture_tool', input: { value: 7 } };
        const normalization = [];
        let expected = body, suppliedResult = false;
        backend.setMode(async (kind, actual, number) => {
          assert.equal(kind, 'claude');
          assert.equal(backend.inference().length - before, suppliedResult ? 2 : 1,
            'The official client cannot continue or replay without a new caller boundary');
          assert.deepEqual(toolsFrom(actual).map(tool => tool.name), ['fixture_tool'],
            'Policy normalization cannot advertise a competing native tool');
          const messages = JSON.stringify(actual.messages);
          assert.ok(messages.includes(prompt), 'Native composition must retain the OMP user input');
          normalization.push({ history: !isDeepStrictEqual(actual.messages, expected.messages),
            tools: !isDeepStrictEqual(toolsFrom(actual), body.tools) });
          if (policy === 'allowed') {
            assert.deepEqual(actual.messages, expected.messages, 'Unrestricted native policy retains exact OMP history');
            assert.deepEqual(toolsFrom(actual), body.tools, 'Unrestricted native policy retains exact OMP tools');
          }
          if (!suppliedResult) return responseFor(kind, actual, [call], number);
          const results = actual.messages.flatMap(message => Array.isArray(message.content) ? message.content : [])
            .filter(block => block.type === 'tool_result');
          assert.equal(results.length, 1, 'Only the caller-supplied tool result may continue inference');
          assert.equal(results[0].tool_use_id, call.id, 'Native normalization cannot change caller tool identity');
          assert.ok(JSON.stringify(results[0].content).includes(resultText), 'The real caller result must reach the next model request');
          mixedCallerTextOccurrences = messages.split(followup).length - 1;
          assert.equal(mixedCallerTextOccurrences, 1,
            'Import and streamed continuation must not duplicate or lose caller text accompanying a tool result');
          return responseFor(kind, actual, outputItems(kind, [], 'ORG_POLICY_TOOL_COMPLETE'), number);
        });
        try {
          const first = await infer(client, body, `policy-${policy}`);
          assert.deepEqual(first.items, [call], 'Native tool identity and arguments return to the caller, not a native executor');
          assert.equal(backend.inference().length - before, 1, 'The native process stops at the tool boundary');
          expected = { ...body, messages: [...body.messages, { role: 'assistant', content: first.items },
            { role: 'user', content: [{ type: 'tool_result', tool_use_id: call.id, content: resultText },
              { type: 'text', text: followup }] }] };
          suppliedResult = true;
          const completed = await infer(client, expected, `policy-${policy}`);
          assert.deepEqual(completed.items, [{ type: 'text', text: 'ORG_POLICY_TOOL_COMPLETE' }]);
          assert.equal(backend.inference().length - before, 2, 'Exactly one official request per caller inference boundary');
        } catch (error) { inferFailure = { code: error.code, class: error.class }; throw error; }
        // Display labels and cached policy are observations, not authorization.
        // Unavailable policy may dispatch under the explicitly approved contract.
        assert.ok(observations().some(record => record.completed && record.policyMode === policy),
          'Exercise the selected policy through a real official policy request, not a fabricated cache');
        backend.assertHealthy();
        return { syntheticPolicy: policy, nativeSubscriptionType, officialPolicyRequests: observations().length, realOfficialLogin: true,
          nativeNormalizationAccepted: true, observedNormalization: normalization, callerOwnedToolRoundTrip: true,
          mixedCallerTextExactlyOnce: true,
          officialInferenceRequests: 2, preDispatchPolicyGuarantee: false, discoveryFailure, inferFailure, promptlessPolicyCache,
          policyEvidence: policy === 'unavailable' ? 'unverified: official client dispatched despite policy unavailability' : 'synthetic endpoint observed by official client',
          physicalHosts: 1, liveProviderRequests: 0, limitation: 'No live policy, HIPAA compliance, all-policy exact fidelity, or macOS inference certification; tool caller is the boundary fixture.' };
      } catch (error) {
        // Preserve the actual synthetic upstream assertion, not its secondary
        // native HTTP-500 classification; request bodies remain withheld.
        try { backend.assertHealthy(); } catch (failure) { error = failure; }
        error.qualificationDetail = `Official organization policy ${policy}: nativeSubscriptionType=${nativeSubscriptionType ?? 'unknown'}; observedPolicyRequests=${observations().length}; nativeInferenceRequests=${backend.inference().length - before}; mixedCallerTextOccurrences=${mixedCallerTextOccurrences ?? 'unobserved'}; promptlessPolicyCache=${JSON.stringify(promptlessPolicyCache)}; discovery=${JSON.stringify(discoveryFailure ?? null)}; inference=${JSON.stringify(inferFailure ?? null)}; caller-owned normalization qualification did not complete.`;
        throw error;
      } finally { try { await client?.provider.close(); } finally { backend.setPolicyMode('unmodeled'); } }
    });
    await scenario('adversarial claude official-headless-manual-code-native-stdin', async () => {
      const home = '/work/headless-claude', cwd = `${home}/empty`;
      await mkdir(cwd, { recursive: true }); await backend.setBrowser(false);
      const before = backend.oauth.logins;
      const child = spawn('/work/fixture/claude', ['auth', 'login'], { cwd,
        env: { HOME: home, CLAUDE_CONFIG_DIR: `${home}/.claude`, PATH: '/runtime:/usr/bin:/bin', USER: 'noli-synthetic' }, stdio: ['pipe', 'pipe', 'pipe'], detached: true });
      let output = '', inputSubmitted = false, observedState, timer;
      const nativeExit = new Promise((resolve, reject) => {
        child.once('error', reject); child.once('close', code => resolve(code));
        const inspect = chunk => {
          output += chunk.toString();
          if (Buffer.byteLength(output) > 65536) { child.kill('SIGTERM'); return; }
          const urls = output.match(/https:\/\/[^\s\u001b]+/g) ?? [];
          for (const text of urls) { try { const url = new URL(text); if (url.searchParams.has('state')) observedState = url.searchParams.get('state'); } catch {} }
          if (!inputSubmitted && observedState && output.includes('Paste code here')) {
            inputSubmitted = true; child.stdin.write(`synthetic-code#${observedState}\n`);
          }
        };
        child.stdout.on('data', inspect); child.stderr.on('data', inspect);
      });
      child.stdin.on('error', () => {});
      try {
        const code = await Promise.race([nativeExit, new Promise((_, reject) => { timer = setTimeout(() => reject(Object.assign(new Error('Headless native login did not complete'), {
          qualificationDetail: `Actual official headless CLI did not complete manual-code login; promptStateObserved=${!!observedState}; inputSubmitted=${inputSubmitted}; raw output withheld.`,
        })), 30000); })]);
        assert.equal(code, 0); assert.ok(inputSubmitted);
        assert.equal(backend.oauth.logins, before + 1, 'Manual native code exchange, never seeded credentials or callback emulation');
        const saved = JSON.parse(await readFile(`${home}/.claude/.credentials.json`, 'utf8'));
        assert.match(saved.claudeAiOauth.refreshToken, /^synthetic-refresh-/);
        return { browserInjection: false, callbackRequests: 0, nativeStdinManualCode: true, officialOauthExchanges: 1, physicalHosts: 1,
          limitation: 'Remote browser code handoff simulated in one sealed physical host; not physical multi-host OAuth proof.' };
      } finally {
        clearTimeout(timer);
        const stop = signal => { if (child.pid) { try { process.kill(-child.pid, signal); } catch (error) { if (error.code !== 'ESRCH') throw error; } } };
        stop('SIGTERM'); const kill = setTimeout(() => stop('SIGKILL'), 2000);
        try { await nativeExit.catch(() => {}); } finally { clearTimeout(kill); await backend.setBrowser(true); }
      }
    });
    await scenario('adversarial claude fixture-manual-login-callback', async () => {
      let provider;
      const manual = {}, before = backend.oauth.logins, cancel = new AbortController();
      await backend.setBrowser(false);
      try {
        provider = await claudeProvider({ executable: '/work/fixture/claude', sdkModule: '/native/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs',
          home: '/work/fixture-manual-home', cwd: '/work/fixture-manual-workspace', env: { PATH: '/runtime:/usr/bin:/bin', USER: 'noli-synthetic' },
          emit: manualLoginProgress(() => provider, manual) });
        await bounded(() => provider.login({ signal: cancel.signal }), cancel, 30000);
        assert.equal(manual.submitted, true, 'Exercise the same manual-input callback used by macOS K1');
        assert.equal(backend.oauth.logins, before + 1, 'Official client must exchange the manual authorization code');
        return { sharedMacCallback: true, manualInputSubmitted: true, officialOauthExchanges: 1, keychainQualification: false };
      } finally { try { await provider?.close(); } finally { await backend.setBrowser(true); } }
    });
    await scenario('adversarial claude application-headless-native-input-roundtrip', async () => {
      let gateway;
      const logins = backend.oauth.logins, inference = backend.inference().length;
      await backend.setBrowser(false);
      try {
        gateway = await startProductionGateway('claude', 'application-headless');
        const accepted = await gateway.call('auth.login');
        assert.equal(accepted.phase.phase, 'starting', 'Application sign-in acknowledges before native login completion');
        const challenge = await gateway.until(frame => frame.event === 'login' && frame.data.login_id === accepted.login_id
          && frame.data.phase.phase === 'open_browser' && frame.data.phase.accepts_input === true);
        const state = new URL(challenge.data.phase.url).searchParams.get('state');
        assert.ok(state, 'Manual input belongs to the actual official authorization flow');
        await gateway.call('auth.input', { loginId: accepted.login_id, code: `synthetic-code#${state}` });
        const terminal = await gateway.until(frame => frame.event === 'login' && frame.data.login_id === accepted.login_id && ['done', 'failed'].includes(frame.data.phase.phase));
        assert.equal(terminal.data.phase.phase, 'done', 'Production AuthService/host/worker must deliver input to the exact native login child');
        assert.ok(terminal.data.phase.models > 0, 'Actual official discovery confirms authenticated application account activation');
        assert.equal(backend.oauth.logins, logins + 1);
        assert.equal(backend.inference().length, inference, 'Sign-in and discovery cannot issue inference');
        return { productionAuthService: true, browserInjection: false, nativeManualInput: true, officialOauthExchanges: 1,
          physicalHosts: 1, liveProviderRequests: 0, limitation: 'Remote browser handoff simulated on one sealed physical host.' };
      } finally { await gateway?.close(); await backend.setBrowser(true); }
    });
    await scenario('adversarial claude reconnect-policy-proxy-denial', async () => {
      let gateway;
      await backend.setBrowser(false);
      try {
        gateway = await startProductionGateway('claude', 'reconnect-proxy');
        const exchanges = backend.oauth.logins, rejected = backend.rejectedProxyRequests();
        const accepted = await gateway.call('auth.reconnect', { proxy: { kind: 'url', url: backend.blockedProxyURL } });
        assert.equal(accepted.phase.phase, 'starting');
        const challenge = await gateway.until(frame => frame.event === 'login' && frame.data.login_id === accepted.login_id
          && frame.data.phase.phase === 'open_browser' && frame.data.phase.accepts_input === true);
        const state = new URL(challenge.data.phase.url).searchParams.get('state');
        assert.ok(state);
        await gateway.call('auth.input', { loginId: accepted.login_id, code: `synthetic-code#${state}` });
        const terminal = await gateway.until(frame => frame.event === 'login' && frame.data.login_id === accepted.login_id && ['done', 'failed'].includes(frame.data.phase.phase));
        assert.equal(terminal.data.phase.phase, 'failed', 'Configured proxy denial cannot become successful direct sign-in');
        assert.ok(backend.rejectedProxyRequests() > rejected, 'Actual official OAuth must reach the account-configured proxy');
        assert.equal(backend.oauth.logins, exchanges, 'Rejected proxy traffic cannot fall back to the otherwise healthy synthetic provider');
        return { productionAuthService: true, officialOauthReachedConfiguredProxy: true, proxyDenialFailsClosed: true,
          bypassedOauthExchanges: 0, physicalHosts: 1, liveProviderRequests: 0 };
      } finally { try { await gateway?.close(); } finally { await backend.setBrowser(true); } }
    });
    await scenario('adversarial claude reconnect-policy-proxy-discovery', async () => {
      let gateway;
      await backend.setBrowser(false);
      try {
        gateway = await startProductionGateway('claude', 'reconnect-proxy-success');
        const exchanges = backend.oauth.logins, start = backend.records.length, inference = backend.inference().length;
        const accepted = await gateway.call('auth.reconnect', { proxy: { kind: 'url', url: backend.policyProxyURL } });
        assert.equal(accepted.phase.phase, 'starting');
        const challenge = await gateway.until(frame => frame.event === 'login' && frame.data.login_id === accepted.login_id
          && frame.data.phase.phase === 'open_browser' && frame.data.phase.accepts_input === true);
        const state = new URL(challenge.data.phase.url).searchParams.get('state');
        assert.ok(state);
        await gateway.call('auth.input', { loginId: accepted.login_id, code: `synthetic-code#${state}` });
        const terminal = await gateway.until(frame => frame.event === 'login' && frame.data.login_id === accepted.login_id && ['done', 'failed'].includes(frame.data.phase.phase));
        assert.equal(terminal.data.phase.phase, 'done');
        assert.equal(backend.oauth.logins, exchanges + 1);
        const observed = backend.records.slice(start);
        assert.equal(observed.find(record => record.body.grant_type === 'authorization_code')?.route, 'account-proxy', 'Official login uses the account proxy');
        const usage = observed.find(record => record.slot === `login-${exchanges + 1}` && record.path.endsWith('/usage'));
        if (!usage) throw Object.assign(new Error('Authenticated discovery usage was not observed'), {
          qualificationDetail: `Discovery warning=${terminal.data.phase.warning ?? 'none'}; synthetic routes=${JSON.stringify(observed.map(({ path, slot, route }) => ({ path, slot, route })).slice(0, 20))}`,
        });
        assert.equal(usage.route, 'account-proxy', 'Post-login discovery cannot bypass the configured account proxy');
        assert.equal(backend.inference().length, inference);
        return { productionAuthService: true, loginAndDiscoveryUseAccountProxy: true, officialOauthExchanges: 1, liveProviderRequests: 0 };
      } finally { try { await gateway?.close(); } finally { await backend.setBrowser(true); } }
    });
    await scenario('immutable-official-artifacts', async () => {
      const paths = {
        claude: '/native/production-claude-2.1.327/package/claude',
        codex: '/native/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex',
        sdk: '/native/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs',
      };
      const lock = JSON.parse(await readFile('/native/package-lock.json', 'utf8'));
      assert.equal(lock.packages['node_modules/@anthropic-ai/claude-agent-sdk'].version, '0.3.327');
      assert.equal(lock.packages['node_modules/@openai/codex'].version, '0.170.0');
      const identities = {};
      for (const [name, filename] of Object.entries(paths)) identities[name] = createHash('sha256').update(await readFile(filename)).digest('hex');
      for (const [name, identity] of Object.entries(identities)) assert.equal(identity, provenance.artifacts[name].sha256, 'Official artifact bytes differ from the inspected provenance');
      for (const [kind, expected] of [['claude', '2.1.327'], ['codex', '0.170.0']]) {
        const version = await run(paths[kind], ['--version'], { env: { HOME: '/work/home', PATH: '/runtime:/usr/bin:/bin' } });
        assert.equal(version.code, 0); assert.ok(version.stdout.includes(expected), 'Installed native version differs from provenance');
      }
      const packagedRuntimeSha256 = createHash('sha256').update(await readFile('/runtime/omp')).digest('hex');
      const companionSourceSha256 = createHash('sha256').update(await readFile('/bridge/src/index.ts')).digest('hex');
      return { versions: { claude: '2.1.327', sdk: '0.3.327', codex: '0.170.0' }, sha256: identities, packagedRuntimeSha256, companionEntrypointSha256: companionSourceSha256,
        claudePackage: '@anthropic-ai/claude-code-linux-x64@2.1.327', runtime: '/runtime/omp (same selected binary in BUN_BE_BUN worker mode)',
        network: 'unshared namespace; no external route', integration: 'production Rust transport, disposable exact official artifacts; omp-noli source checkout, not a deployed extension' };
    });
    for (const kind of ['claude', 'codex']) {
      for (const mode of ['stream', 'cancel', 'catalog-history', ...(kind === 'claude' ? ['large-history', 'tool-identity'] : [])]) await scenario(`adversarial ${kind} production-native-${mode}`, () => productionProbe(kind, mode));
      await scenario(`${kind}-official-login`, async () => {
        const client = await open(kind, 'official-login', { seed: false });
        const before = backend.oauth.logins, cancel = new AbortController();
        try {
          await bounded(() => client.provider.login({ signal: cancel.signal }), cancel, 30000);
          const exported = await client.provider.credentials({ signal: cancel.signal });
          assert.ok(exported?.data, 'Official login must write renewable native state');
          assert.equal(backend.oauth.logins, before + 1, 'Actual official OAuth exchange required');
          return { nativeOauthExchanges: backend.oauth.logins - before, seededCredentials: false };
        } finally { await client.provider.close(); }
      });
      await scenario(`adversarial ${kind} official-renewal-outcomes`, async () => {
        const outcomes = [];
        for (const outcome of ['temporarily_unavailable', 'invalid_grant']) {
          const client = await open(kind, `renewal-${outcome}`, { seed: false });
          const credentials = syntheticCredentials(kind, client.slot);
          if (kind === 'claude') credentials.data.claudeAiOauth.expiresAt = 1;
          else {
            for (const name of ['access_token', 'id_token']) {
              const parts = credentials.data.tokens[name].split('.');
              parts[1] = Buffer.from(JSON.stringify({ ...JSON.parse(Buffer.from(parts[1], 'base64url')), exp: 1 })).toString('base64url');
              credentials.data.tokens[name] = parts.join('.');
            }
            credentials.data.last_refresh = new Date(0).toISOString();
          }
          backend.setRefreshOutcome(outcome);
          const before = backend.oauth.refreshes, inferenceBefore = backend.inference().length, cancel = new AbortController();
          try {
            await client.provider.importCredentials({ ...credentials, allowRefresh: true });
            let failure;
            await assert.rejects(bounded(() => client.provider.refresh({ force: false, signal: cancel.signal }), cancel), error => {
              failure = error;
              return ['native_refresh_unavailable', 'native_discovery_failed', 'auth_required'].includes(error.code);
            });
            assert.ok(backend.oauth.refreshes > before, 'Actual official client must attempt OAuth renewal');
            assert.equal(backend.inference().length, inferenceBefore, 'Renewal cannot generate inference');
            const retained = await client.provider.credentials();
            if (outcome === 'temporarily_unavailable') {
              assert.notEqual(failure.code, 'auth_required', 'Transient native renewal failure cannot revoke the account');
              assert.deepEqual(kind === 'claude' ? retained?.data.claudeAiOauth : retained?.data.tokens,
                kind === 'claude' ? credentials.data.claudeAiOauth : credentials.data.tokens,
                'Transient issuer failure preserves existing native credential material');
            }
            outcomes.push({ issuerOutcome: outcome, code: failure.code, class: failure.class, retainedCredentials: retained !== null,
              officialRefreshExchanges: backend.oauth.refreshes - before });
          } finally { backend.setRefreshOutcome('success'); cancel.abort(); await client.provider.close(); }
        }
        return { outcomes, liveProviderRequests: 0 };
      });
      await scenario(`${kind}-parallel-boundary-and-actual-usage`, async () => {
        const client = await open(kind, 'tools');
        const before = backend.inference().length;
        let phase = 0;
        backend.setMode(async (actualKind, body, number) => {
          assert.equal(actualKind, kind);
          const declared = toolsFrom(body);
          assert.deepEqual(declared.map(t => t.name).sort(), ['fixture_tool'], 'No native builtin tools or subagents');
          if (phase++ === 0) {
            const tool = toolFrom(body, 'fixture_tool');
            return responseFor(kind, body, outputItems(kind, [1, 2].map(value => ({ ...tool, id: `call_${value}`, arguments: { value } })), undefined, kind === 'codex'), number);
          }
          const retained = JSON.stringify(kind === 'codex' ? body.input : body.messages);
          assert.ok(retained.includes('ACTUAL_OMP_RESULT_ONE') && retained.includes('ACTUAL_OMP_RESULT_TWO'), 'Only OMP-supplied results release native callbacks');
          if (kind === 'codex') assert.ok(retained.includes(opaque), 'Opaque response item retained on native continuation');
          return responseFor(kind, body, outputItems(kind), number);
        });
        try {
          const body = request(kind, 'PARALLEL_BOUNDARY', ['fixture_tool']);
          const first = await infer(client, body);
          assert.equal(first.items.filter(i => ['tool_use', 'function_call'].includes(i.type)).length, 2);
          await new Promise(resolve => setTimeout(resolve, 200));
          assert.equal(backend.inference().length, before + 1, 'No native autonomous next turn before actual OMP results');
          const next = structuredClone(body);
          if (kind === 'claude') next.messages.push({ role: 'assistant', content: first.items }, { role: 'user', content: [
            { type: 'tool_result', tool_use_id: 'call_2', content: 'ACTUAL_OMP_RESULT_TWO' }, { type: 'tool_result', tool_use_id: 'call_1', content: 'ACTUAL_OMP_RESULT_ONE' },
          ] });
          else next.input.push(...first.items, { type: 'function_call_output', call_id: 'call_2', output: 'ACTUAL_OMP_RESULT_TWO' }, { type: 'function_call_output', call_id: 'call_1', output: 'ACTUAL_OMP_RESULT_ONE' });
          const second = await infer(client, next);
          assert.equal(backend.inference().length, before + 2, 'Exactly one request per OMP boundary');
          return { upstreamRequests: 2, toolCalls: 2, nativeExecutedTools: 0, suppliedResults: 2, usage: first.tokens, nativeBoundaryMs: [first.elapsedMs, second.elapsedMs] };
        } finally { await client.provider.close(); }
      });
      if (kind === 'claude') await scenario('claude-image-document-tool-result-roundtrip', async () => {
        const client = await open(kind, 'multimodal-tools'), before = backend.inference().length;
        const content = [
          { type: 'text', text: 'ACTUAL_OMP_MULTIMODAL_RESULT' },
          { type: 'image', source: { type: 'base64', media_type: 'image/png', data: image } },
          { type: 'document', source: { type: 'text', media_type: 'text/plain', data: 'EXACT_OMP_DOCUMENT_TOOL_RESULT' }, title: 'OMP result document' },
        ];
        let phase = 0, exactResultObserved = false;
        backend.setMode(async (actualKind, body, number) => {
          assert.equal(actualKind, 'claude');
          if (phase++ === 0) return responseFor(kind, body, outputItems(kind, [{ ...toolFrom(body, 'fixture_tool'), id: 'multimodal_tool', arguments: { value: 1 } }]), number);
          const results = body.messages.flatMap(message => Array.isArray(message.content) ? message.content : []).filter(block => block.type === 'tool_result');
          assert.equal(results.length, 1, 'Only OMP supplied the actual native tool result');
          assert.equal(results[0].tool_use_id, 'multimodal_tool');
          assert.deepEqual(results[0].content, content, 'Image, document, metadata and text survive native result continuation unchanged');
          exactResultObserved = true;
          return responseFor(kind, body, outputItems(kind, [], 'MULTIMODAL_NATIVE_RESULT_VERIFIED'), number);
        });
        try {
          const body = request(kind, 'RETURN_MULTIMODAL_TOOL_RESULT', ['fixture_tool']);
          const first = await infer(client, body, 'multimodal-result-session');
          assert.equal(first.items.filter(item => item.type === 'tool_use').length, 1);
          const next = structuredClone(body);
          next.messages.push({ role: 'assistant', content: first.items }, { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'multimodal_tool', content }] });
          await infer(client, next, 'multimodal-result-session');
          assert.ok(exactResultObserved);
          assert.equal(backend.inference().length, before + 2, 'Native history restart cannot replay historical tools or add autonomous turns');
          return { upstreamRequests: 2, toolCalls: 1, nativeExecutedTools: 0, exactImageDocumentResult: true };
        } finally { await client.provider.close(); }
      });
      await scenario(`${kind}-multimodal-opaque-and-compaction-replacement`, async () => {
        const client = await open(kind, 'history');
        backend.setMode(async (actualKind, body, number) => responseFor(actualKind, body, outputItems(actualKind), number));
        try {
          const body = request(kind, 'OLD_HISTORY_SECRET');
          if (kind === 'claude') {
            body.messages[0].content.push({ type: 'image', source: { type: 'base64', media_type: 'image/png', data: image } },
              { type: 'document', source: { type: 'text', media_type: 'text/plain', data: 'OMP_DOCUMENT_BYTES' } });
            body.messages.push({ role: 'assistant', content: [{ type: 'thinking', thinking: 'synthetic retained thought', signature: opaque }, { type: 'redacted_thinking', data: opaque }, { type: 'text', text: 'RETAINED_ASSISTANT' }] }, { role: 'user', content: 'CURRENT_USER' });
          } else {
            body.input[0].content.push({ type: 'input_image', image_url: `data:image/png;base64,${image}` });
            body.input.push({ type: 'reasoning', id: 'rs_retained', summary: [], encrypted_content: opaque }, { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'CURRENT_USER' }] });
          }
          await infer(client, body);
          const retained = JSON.stringify(backend.inference().at(-1).body);
          assert.ok(retained.includes(image) && retained.includes(opaque), 'Multimodal bytes and signed/opaque history survive native import');
          for (const purpose of ['compaction', 'auxiliary']) await infer(client, request(kind, `SIDE_${purpose}`), 'shared-session', purpose);
          const replacement = request(kind, 'OMP_COMPACTED_ORCHID');
          await infer(client, replacement);
          const replaced = JSON.stringify(backend.inference().at(-1).body);
          assert.ok(replaced.includes('OMP_COMPACTED_ORCHID') && !replaced.includes('OLD_HISTORY_SECRET') && !replaced.includes('SIDE_compaction') && !replaced.includes('SIDE_auxiliary'), 'OMP history replacement excludes old and side-session state');
          return { multimodalPreserved: true, opaquePreserved: true, replacedHistory: true, independentNativeCompactions: backend.records.filter(r => r.path.endsWith('/compact')).length };
        } finally { await client.provider.close(); }
      });
      await scenario(`${kind}-account-and-session-isolation`, async () => {
        const count = kind === 'claude' ? 3 : 2, clients = [], discoveredModels = new Set(), nativeAccountMetadataKeys = new Set();
        let discoveries = 0;
        backend.setMode(async (actualKind, body, number) => responseFor(actualKind, body, outputItems(actualKind), number));
        try {
          for (let index = 0; index < count; index++) {
            const client = await open(kind, `isolated-${index}`); clients.push(client);
            const discoveryStart = backend.records.length, inferenceBeforeDiscovery = backend.inference().length, cancel = new AbortController();
            const discovery = await bounded(() => client.provider.discover({ signal: cancel.signal }), cancel);
            assert.ok(Array.isArray(discovery.models) && discovery.models.length > 0, 'The actual official client reports a nonempty model catalog');
            assert.ok(discovery.account && Object.keys(discovery.account).length > 0, 'The actual official client reports its native account metadata');
            for (const key of Object.keys(discovery.account)) nativeAccountMetadataKeys.add(key);
            if (discovery.account.email !== undefined) assert.equal(discovery.account.email, `isolated-${index}@example.invalid`, 'Discovered native account identity belongs to this isolated credential');
            const discoveryRequests = backend.records.slice(discoveryStart);
            assert.ok(discoveryRequests.filter(record => record.slot).every(record => record.slot === `isolated-${index}`), 'Authenticated discovery cannot borrow another account credential');
            for (const model of discovery.models) { assert.equal(typeof model.id, 'string'); assert.ok(model.id); discoveredModels.add(model.id); }
            if (kind === 'codex') {
              assert.deepEqual(discovery.models.map(model => model.id), ['gpt-6.1-sol'], 'Codex discovery exposes only the fresh synthetic account catalog, never bundled fallback models');
              assert.equal(discovery.models[0].contextWindow, 200000, 'Fresh native catalog retains provider-reported context metadata');
              assert.ok(discovery.models[0].metadata.unsupportedRequestOptions.includes('max_output_tokens'));
              assert.ok(discoveryRequests.some(record => record.path.endsWith('/models') && record.slot === `isolated-${index}`), 'Each account performs actual authenticated online model discovery');
            } else {
              if (!discoveryRequests.some(record => record.path.endsWith('/usage') && record.slot === client.slot)) {
                const exported = await client.provider.credentials();
                throw Object.assign(new Error('Actual exported profile grants did not permit native quota discovery'), {
                  qualificationDetail: JSON.stringify({ rateLimitsAvailable: discovery.quota?.rate_limits_available,
                    subscriptionType: discovery.quota?.subscription_type, scopes: exported?.data?.claudeAiOauth?.scopes,
                    account: discovery.account, paths: discoveryRequests.map(record => record.path).slice(0, 20) }),
                });
              }
              if (index === 0) {
                const granted = syntheticCredentials(kind, client.slot), narrowed = structuredClone(granted);
                narrowed.data.claudeAiOauth.scopes = ['user:inference'];
                await client.provider.importCredentials({ ...narrowed, allowRefresh: false });
                const narrowStart = backend.records.length;
                const narrowDiscovery = await bounded(() => client.provider.discover({ signal: cancel.signal }), cancel);
                assert.equal(narrowDiscovery.quota.rate_limits_available, false, 'Removing the actual profile grant removes quota eligibility');
                assert.equal(narrowDiscovery.quota.rate_limits, null, 'Cached quota cannot outlive its profile grant');
                assert.equal(backend.records.slice(narrowStart).some(record => record.path.endsWith('/usage')), false, 'Native quota requests cannot retain a previous profile grant');
                await client.provider.importCredentials({ ...granted, allowRefresh: false });
                const restoredStart = backend.records.length;
                const restoredDiscovery = await bounded(() => client.provider.discover({ signal: cancel.signal }), cancel);
                assert.equal(restoredDiscovery.quota.rate_limits_available, true, 'Restoring the actual profile grant restores quota eligibility');
                assert.equal(restoredDiscovery.quota.rate_limits?.five_hour?.utilization, 25, 'The official client may reuse its account-scoped usage snapshot');
                assert.ok(backend.records.slice(restoredStart).filter(record => record.slot).every(record => record.slot === client.slot), 'Restored discovery cannot borrow another account');
                discoveries += 2;
              }
            }
            assert.equal(backend.inference().length, inferenceBeforeDiscovery, 'Native catalog, account and quota discovery cannot run inference');
            discoveries++;
            await infer(client, request(kind, `ONLY_ACCOUNT_${index}`));
            const observed = backend.inference().at(-1);
            assert.equal(observed.slot, `isolated-${index}`, 'Routed account reaches official native request');
            for (let other = 0; other < count; other++) if (other !== index) assert.ok(!JSON.stringify(observed.body).includes(`ONLY_ACCOUNT_${other}`));
            await infer(client, request(kind, 'SECOND_ISOLATED_SESSION'), 'different-session');
            assert.ok(!JSON.stringify(backend.inference().at(-1).body).includes(`ONLY_ACCOUNT_${index}`), 'Session state cannot cross native session keys');
          }
          return { accounts: count, independentSessions: count * 2, independentPrivateProfiles: clients.length, nativeDiscoveries: discoveries, discoveryInferenceRequests: 0, nativeDiscoveredModelIds: [...discoveredModels].sort(), nativeAccountMetadataKeys: [...nativeAccountMetadataKeys].sort() };
        } finally { await Promise.all(clients.map(c => c.provider.close())); }
      });
      await scenario(`${kind}-quota-and-host-controlled-fallback`, async () => {
        const exhausted = await open(kind, 'exhausted'), available = await open(kind, 'available');
        const before = backend.inference().length;
        backend.setMode(async (actualKind, body, number, record) => record.slot === 'exhausted'
          ? { status: 429, headers: { 'content-type': 'application/json', 'retry-after': '0', 'anthropic-ratelimit-unified-status': 'rejected' }, body: JSON.stringify({ error: { type: kind === 'claude' ? 'rate_limit_error' : 'usage_limit_reached', code: 'usage_limit_reached', message: 'Synthetic quota exhausted', plan_type: 'pro', resets_at: 2000000000 } }) }
          : responseFor(actualKind, body, outputItems(actualKind), number));
        try {
          await assert.rejects(() => infer(exhausted, request(kind, 'FALLBACK_WITHOUT_TOOL_REPLAY')), error => error.class === 'quota');
          assert.equal(exhausted.events.filter(e => e.type === 'complete').length, 0);
          assert.equal(backend.inference().length, before + 1, 'No native hidden retry on exhaustion');
          await infer(available, request(kind, 'FALLBACK_WITHOUT_TOOL_REPLAY'));
          assert.equal(backend.inference().length, before + 2);
          return { rejectedAttempts: 1, successfulAttempts: 1, nativeRetries: 0, executedTools: 0, router: 'qualification host; production executor covered separately' };
        } finally { await exhausted.provider.close(); await available.provider.close(); }
      });
      await scenario(`${kind}-cancellation-and-no-replay`, async () => {
        const client = await open(kind, 'cancel'), cancel = new AbortController();
        const before = backend.inference().length;
        let streamSeen;
        const entered = new Promise(resolve => { streamSeen = resolve; });
        backend.setMode(async (actualKind, body, number, record, req, res) => {
          const events = eventsFor(actualKind, body.model, outputItems(actualKind, [], 'PARTIAL_BEFORE_CANCEL'), `cancel_${number}`);
          const at = events.findIndex(e => ['response.output_text.delta', 'content_block_delta'].includes(e.type));
          res.writeHead(200, { 'content-type': 'text/event-stream' }); res.write(sse(events.slice(0, at + 1)));
          streamSeen(); return null;
        });
        try {
          const pending = infer(client, request(kind, 'CANCEL_REQUEST'), 'cancel-session', 'main', cancel);
          await Promise.race([entered, pending]); cancel.abort();
          await assert.rejects(pending);
          assert.equal(client.events.filter(e => e.type === 'complete').length, 0);
          assert.equal(backend.inference().length, before + 1, 'Cancellation cannot replay native inference');
          return { cancelledStreams: 1, upstreamRequests: 1, completedResponses: 0, executedTools: 0 };
        } finally { cancel.abort(); await client.provider.close(); }
      });
      for (const mode of ['streaming', 'cancel', 'retry']) await scenario(`adversarial ${kind} actual-omp-downstream-${mode}`, async () => qualifyOmp({ kind, mode, backend }));
      for (const mode of ['manual', 'automatic']) await scenario(`${kind}-real-omp-${mode}-tools-skills-subagents-prewalk`, async () => qualifyOmp({ kind, mode, backend }));
    }
    await scenario('adversarial codex actual-omp-provider-websocket-preference', async () => {
      backend.setPreferWebsockets(true);
      try { return await qualifyOmp({ kind: 'codex', mode: 'transport', backend }); }
      finally { backend.setPreferWebsockets(false); }
    });
    for (const [family, test] of [['codex', 'official_login_crosses_encrypted_mesh_and_native_refresh_fences_revoked_peer'], ['claude', 'adversarial_claude_official_login_mesh_refresh_and_revocation']]) await scenario(`adversarial ${family}-connected-server-official-login-encrypted-sync-rotation-revocation`, async () => {
      backend.setMode(async (kind, body, number) => responseFor(kind, body, outputItems(kind), number));
      await writeFile('/work/fixture/mesh.json', JSON.stringify(await selectedRuntime()), { mode: 0o600 });
      const before = backend.oauth.logins, rotations = backend.oauth.refreshes;
      // The selected CLI renews during login and auth-status before exporting.
      // Both issuer-owned renewals stay short; the post-save owner renews again.
      backend.setLoginExpiresIn(family === 'claude' ? 5 : 3600, family === 'claude' ? 2 : 0);
      const result = await run('/runtime/server-tests', [`gateway::replica::native_cli_mesh_tests::${test}`, '--exact', '--ignored', '--nocapture', '--test-threads=1'], {
        timeout: 150000, env: { PATH: '/runtime:/usr/bin:/bin', HOME: '/work/home', SSL_CERT_FILE: '/work/fixture/ca.pem', SSL_CERT_DIR: '/work/fixture', OPENSSL_CONF: '/work/fixture/openssl.cnf', NOLI_NATIVE_QUALIFICATION_CONFIG: '/work/fixture/mesh.json', NOLI_SYNTHETIC_NAMESPACE: '1' },
      }).finally(() => backend.setLoginExpiresIn(3600));
      if (result.code !== 0) {
        const stage = [...result.stdout.matchAll(/native_mesh_stage:([a-z_]+)/g)].at(-1)?.[1] ?? 'before_runtime_entry';
        const locations = [...result.stderr.matchAll(/([A-Za-z0-9_./-]+\.rs):(\d+):\d+/g)].map(match => ({ file: match[1], line: Number(match[2]) })).slice(0, 8);
        throw Object.assign(new Error('Integrated mesh qualification failed'), { qualificationDetail: `Real server mesh regression stopped at ${stage}; source locations ${JSON.stringify(locations)}; native stdout/stderr bodies withheld.` });
      }
      assert.ok(result.stdout.includes('native_mesh_observed:'), 'A missing/filtered test is not mesh proof');
      assert.equal(backend.oauth.logins, before + 1, 'Exactly one real official native login feeds both server vaults');
      assert.ok(backend.oauth.refreshes > rotations, 'Actual official refresh endpoint rotation required');
      const line = result.stdout.split('\n').find(line => line.startsWith('native_mesh_observed:'));
      return { ...JSON.parse(line.slice('native_mesh_observed:'.length)), nativeOauthExchanges: backend.oauth.logins - before, officialRefreshExchanges: backend.oauth.refreshes - rotations };
    });
    backend.assertHealthy();
  } finally { await backend?.close(); }
  const required = ({ adversarial: 36, 'adversarial-claude-production-': 6, 'adversarial-codex-production-': 4,
    'adversarial-claude-actual-omp-': 9, 'adversarial-codex-actual-omp-': 5, 'adversarial-claude-reconnect-': 3,
    'adversarial-claude-fixture-manual-': 2, 'claude-account-': 2,
    'adversarial-claude-upstream-rule-controls': 2, 'adversarial-claude-actual-omp-wire-betas': 2,
    'adversarial-claude-actual-omp-wire-cache': 2, 'adversarial-claude-actual-omp-wire-tools': 2,
    'adversarial-claude-actual-omp-wire-short-cache': 2, 'adversarial-claude-actual-omp-wire-no-cache': 2,
    'adversarial-claude-overlong-tool-preflight': 2, 'adversarial-claude-production-native-large-history': 2,
    'adversarial-claude-production-native-tool-identity': 2,
    'adversarial-claude-organization-policy-': 4, 'adversarial-claude-organization-policy-allowed': 2,
    'adversarial-claude-organization-policy-hipaa': 2, 'adversarial-claude-organization-policy-unavailable': 2,
    'adversarial-codex-clearing-sticky-controls': 2,
    'adversarial-claude-actual-omp-wire-': 6 })[process.env.NOLI_NATIVE_QUALIFICATION_CASE] ?? 53;
  if (cases.length !== required || cases.some(record => record.status !== 'passed')) {
    measure({ qualification: 'failed', passed: cases.filter(c => c.status === 'passed').length, required,
      integration: 'disposable runtime plus checkout code; no installation, migration, restart or production requests' });
    process.exitCode = 1;
  } else console.log('native-client qualification passed');
}
