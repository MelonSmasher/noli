import { spawn } from 'node:child_process';
import { constants } from 'node:fs';
import { chmod, mkdir, mkdtemp, open, rename, rm } from 'node:fs/promises';
import path from 'node:path';
import { isDeepStrictEqual } from 'node:util';

// Only the selected official app-server speaks to OpenAI. There is deliberately
// no HTTP transport, OAuth implementation, tool executor, or fallback model here.
// A retained ingress body is at most 32 MiB; JSONL RPC/import-echo envelopes
// need headroom independently of the generated-response presentation budget.
const MAX_FRAME = 64 * 1024 * 1024;
const MAX_OUTPUT = 16 * 1024 * 1024;
const MAX_HISTORY = 32 * 1024 * 1024;
const MAX_CREDENTIALS = 1024 * 1024;
const MAX_SESSIONS = 32;
const RPC_TIMEOUT = 30000;
const PROVIDER = 'noli-openai';
const safeErrors = new WeakSet();
const error = (code, message, kind = 'unsupported') => {
  const value = Object.assign(new Error(message), { code, class: kind });
  safeErrors.add(value);
  return value;
};
const safeError = value => safeErrors.has(value) ? value : error('native_client_failed', 'The official Codex client could not complete the operation.', 'transient');
const aborted = () => error('cancelled', 'Codex operation cancelled.', 'transient');
const unsupported = () => error('native_capability_unavailable', 'The selected Codex client cannot provide the required OMP inference boundary.');
const checkSignal = signal => { if (signal?.aborted) throw aborted(); };
const json = value => JSON.stringify(value);
const same = (a, b) => json(a) === json(b);
const deferred = () => {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  // Notifications can fail before the caller reaches its await.
  promise.catch(() => {});
  return { promise, resolve, reject };
};
const toml = value => Array.isArray(value) ? `[${value.map(toml).join(', ')}]`
  : value && typeof value === 'object' ? `{ ${Object.entries(value).map(([k, v]) => `${json(k)} = ${toml(v)}`).join(', ')} }`
    : json(value);

function nativeError(value) {
  const info = value?.codexErrorInfo ?? value?.error?.codexErrorInfo ?? value?.data?.codexErrorInfo;
  const kind = typeof info === 'string' ? info : Object.keys(info ?? {})[0];
  if (kind === 'unauthorized') return error('auth_required', 'Sign in to the selected Codex account.', 'auth');
  if (['usageLimitExceeded', 'rateLimitExceeded', 'sessionBudgetExceeded'].includes(kind)) {
    return error('quota_exceeded', 'The selected Codex account has reached its usage limit.', 'quota');
  }
  if (kind === 'contextWindowExceeded') return error('context_length_exceeded', 'OMP history exceeds the model context window.', 'invalid');
  if (value?.code === -32600 || kind === 'badRequest') return error('invalid_request', 'The official Codex client rejected the request format.', 'invalid');
  // Codex reports this upstream JSON error as `other`. Inspect only its bounded
  // code; never expose the native message, which may echo private input.
  if (kind === 'other' && typeof value?.message === 'string' && value.message.length <= 65536) {
    let code;
    try { code = JSON.parse(value.message)?.error?.code; } catch { /* Not a structured provider error. */ }
    if (code === 'invalid_encrypted_content') return error(code, 'Codex rejected the encrypted reasoning history. Its original response item IDs must be preserved.', 'invalid');
  }
  if (value?.code === -32601 || value?.code === -32602) return unsupported();
  return error('native_client_failed', 'The official Codex client could not complete the operation.', 'transient');
}

async function readText(file, limit) {
  const handle = await open(file, constants.O_RDONLY | constants.O_NOFOLLOW);
  try {
    const stat = await handle.stat();
    if (!stat.isFile() || stat.size > limit) throw error('native_data_limit', 'Codex native data exceeded its size limit.', 'invalid');
    const buffer = Buffer.alloc(stat.size + 1);
    let used = 0;
    while (used < buffer.length) {
      const { bytesRead } = await handle.read(buffer, used, buffer.length - used, used);
      if (!bytesRead) break;
      used += bytesRead;
    }
    if (used > stat.size) throw error('native_data_limit', 'Codex native data changed while reading.', 'invalid');
    return buffer.subarray(0, used).toString('utf8');
  } finally { await handle.close(); }
}

async function readJson(file, limit) {
  const text = await readText(file, limit);
  try { return JSON.parse(text); } catch { throw unsupported(); }
}

async function writeJson(file, data) {
  const bytes = json(data);
  if (Buffer.byteLength(bytes) > MAX_HISTORY) throw error('native_data_limit', 'Codex native data exceeded its size limit.', 'invalid');
  const temp = `${file}.tmp`;
  const handle = await open(temp, constants.O_WRONLY | constants.O_CREAT | constants.O_TRUNC | constants.O_NOFOLLOW, 0o600);
  try { await handle.writeFile(bytes); await handle.chmod(0o600); } finally { await handle.close(); }
  await rename(temp, file);
}

function safeAccount(account) {
  if (!account || account.type !== 'chatgpt') return undefined;
  const result = { type: 'chatgpt' };
  for (const key of ['email', 'planType', 'workspaceName']) {
    if (typeof account[key] === 'string' && account[key].length <= 512) result[key] = account[key];
  }
  return result;
}

function nativeConfig(catalog) {
  return {
    // The built-in openai entry ignores retry overrides. This is a native
    // provider definition, with NO endpoint, headers, or identity overrides:
    // Codex itself selects its subscription route from official managed auth.
    model_provider: PROVIDER,
    [`model_providers.${PROVIDER}`]: { name: 'OpenAI', wire_api: 'responses', requires_openai_auth: true,
      request_max_retries: 0, stream_max_retries: 0, supports_websockets: false },
    approval_policy: 'never', sandbox_mode: 'read-only', web_search: 'disabled',
    // The read-only sandbox only stops Codex executing tools itself; OMP runs
    // every tool. Codex would describe that sandbox to the model as the task's
    // policy, and models then refuse authorized writes: never send it.
    include_permissions_instructions: false,
    'tools.update_plan.enabled': false, 'tools.experimental_request_user_input.enabled': false,
    'features.shell_tool': false, 'features.view_image': false, 'features.multi_agent': false,
    'features.image_generation': false,
    'features.multi_agent_v2': false, 'agents.enabled': false, 'features.goals': false,
    'features.apps': false, 'features.code_mode': { enabled: false, direct_only_tool_namespaces: [] },
    'features.code_mode_only': false, 'features.code_mode_only_strict_3p_tools': false,
    'features.request_permissions_tool': false, 'features.token_budget': false,
    'features.current_time_reminder': false, 'features.sleep_tool': false,
    'features.tool_suggest': false, 'features.hooks': false, 'features.memories': false,
    'features.enable_request_compression': false, 'features.unbounded_connection_retries': false,
    'features.async_compaction': false, model_post_turn_compact_threshold_percent: 0,
    'skills.include_instructions': false, 'skills.bundled.enabled': false,
    project_doc_max_bytes: 0, 'analytics.enabled': false, 'feedback.enabled': false,
    cli_auth_credentials_store: 'file', check_for_update_on_startup: false,
    ...(catalog ? { model_catalog_json: catalog } : {}),
  };
}

/** One bounded JSONL connection. emit backpressure stops reads from stdout. */
function connection(executable, args, cwd, env, notify) {
  // Inherit the JSONL worker's process group. Rust owns bounded whole-tree
  // teardown even if this process or one of its children ignores stdin EOF.
  const child = spawn(executable, args, { cwd, env, stdio: ['pipe', 'pipe', 'pipe'] });
  let stopped = false, exited = false, failure, failureKillTimer, serial = 0, closePromise, writeChain = Promise.resolve();
  const pending = new Map();
  const ended = deferred(), stopping = deferred();
  const kill = signal => {
    if (!child.pid || exited) return;
    try { child.kill(signal); } catch (e) { if (e.code !== 'ESRCH') throw e; }
  };
  const fail = reason => {
    if (failure) return;
    failure = reason;
    for (const p of pending.values()) { clearTimeout(p.timer); p.reject(reason); }
    pending.clear();
    notify({ method: '$failure', params: reason }).catch(() => {});
    kill('SIGTERM');
    if (!exited) failureKillTimer = setTimeout(() => kill('SIGKILL'), 1500);
  };
  child.once('error', () => { fail(error('native_client_unavailable', 'The selected Codex executable could not start.', 'transient')); ended.resolve(); });
  child.once('exit', () => { exited = true; clearTimeout(failureKillTimer); if (!stopped) fail(error('native_client_exited', 'The official Codex client exited.', 'transient')); ended.resolve(); });
  child.stdin.on('error', () => fail(error('native_client_exited', 'The official Codex client closed its input.', 'transient')));
  // Drain but never retain, log, or surface native stderr.
  child.stderr.on('data', () => {});
  const send = message => {
    const line = json(message) + '\n';
    if (Buffer.byteLength(line) - 1 > MAX_FRAME) return Promise.reject(error('native_data_limit', 'Codex JSONL frame exceeded its size limit.', 'invalid'));
    const next = writeChain.then(() => new Promise((resolve, reject) => {
      if (failure || stopped || !child.stdin.writable) { reject(failure ?? aborted()); return; }
      child.stdin.write(line, err => err ? reject(error('native_client_exited', 'Codex native input failed.', 'transient')) : resolve());
    }));
    writeChain = next.catch(() => {});
    return next;
  };
  const rpc = (method, params, signal) => {
    checkSignal(signal);
    if (failure || stopped) return Promise.reject(failure ?? aborted());
    if (pending.size >= 64) return Promise.reject(error('native_busy', 'Too many pending Codex operations.', 'transient'));
    const id = ++serial;
    const result = deferred();
    const cancel = () => fail(aborted());
    signal?.addEventListener('abort', cancel, { once: true });
    const timer = setTimeout(() => fail(error('native_timeout', 'The official Codex client did not answer in time.', 'transient')), RPC_TIMEOUT);
    pending.set(id, { ...result, timer });
    send({ id, method, params }).catch(fail);
    return result.promise.finally(() => { signal?.removeEventListener('abort', cancel); });
  };
  const reader = (async () => {
    let parts = [], bytes = 0;
    try {
      for await (const chunk of child.stdout) {
        let start = 0, end;
        while ((end = chunk.indexOf(10, start)) !== -1) {
          const part = chunk.subarray(start, end); start = end + 1;
          bytes += part.length;
          if (bytes > MAX_FRAME) throw error('native_data_limit', 'Codex JSONL frame exceeded its size limit.', 'invalid');
          if (!bytes) continue;
          // Retain bounded slices and assemble once per frame, not once per
          // pipe chunk (which copies a large history quadratically).
          const line = parts.length ? Buffer.concat([...parts, part], bytes) : part;
          parts = []; bytes = 0;
          let message;
          try { message = JSON.parse(line.toString('utf8')); } catch { throw unsupported(); }
          if (message.id != null && message.method == null) {
            const p = pending.get(message.id);
            if (p) { pending.delete(message.id); clearTimeout(p.timer); message.error ? p.reject(nativeError(message.error)) : p.resolve(message.result); }
          } else await Promise.race([notify(message), stopping.promise]);
        }
        const rest = chunk.subarray(start);
        bytes += rest.length;
        if (bytes > MAX_FRAME) throw error('native_data_limit', 'Codex JSONL frame exceeded its size limit.', 'invalid');
        if (rest.length) parts.push(rest);
      }
      if (bytes && !stopped) throw unsupported();
    } catch (e) { if (!stopped) fail(e?.code ? e : unsupported()); }
  })();
  const close = () => closePromise ??= (async () => {
    stopped = true; stopping.resolve();
    for (const p of pending.values()) { clearTimeout(p.timer); p.reject(aborted()); }
    pending.clear();
    child.stdin.destroy(); kill('SIGTERM');
    const timer = setTimeout(() => { kill('SIGKILL'); child.stdout.destroy(); child.stderr.destroy(); }, 1500);
    try { await ended.promise; await reader; } finally { clearTimeout(timer); }
  })();
  return { rpc, send, close, abort: fail, get failure() { return failure; } };
}

function request(body, model, omitOmpCacheKey) {
  if (!body || typeof body !== 'object' || Array.isArray(body)) throw error('invalid_request', 'Expected an OpenAI Responses request.', 'invalid');
  if (Buffer.byteLength(json(body)) > MAX_HISTORY) throw error('native_data_limit', 'OMP history exceeded the native transport limit.', 'invalid');
  const allowed = new Set(['model', 'instructions', 'input', 'tools', 'reasoning', 'text', 'service_tier', 'store', 'stream', 'include', 'parallel_tool_calls', 'tool_choice']);
  // Only trusted ingress can attest that this is OMP's incidental session hint,
  // not an explicit caller cache constraint. Native stable threads retain cache
  // affinity; no request/history bytes are rewritten or forwarded as overrides.
  if (omitOmpCacheKey === true && typeof body.prompt_cache_key === 'string') allowed.add('prompt_cache_key');
  if (Object.keys(body).some(k => !allowed.has(k) && body[k] != null)) throw error('unsupported_request_option', 'The selected Codex app-server cannot represent an option in this Responses request.');
  if (body.store === true || body.stream === false || (body.tool_choice != null && body.tool_choice !== 'auto')
    || (body.include ?? []).some(k => k !== 'reasoning.encrypted_content')) throw error('unsupported_request_option', 'The selected Codex app-server cannot represent the requested Responses controls.');
  if (body.instructions != null && typeof body.instructions !== 'string') throw error('unsupported_request_option', 'Codex requires string base instructions.');
  if (!model || (body.model && body.model !== model)) throw error('invalid_request', 'Codex request model does not match the routed model.', 'invalid');
  const tools = (body.tools ?? []).map(tool => {
    const fn = t => {
      if (t.type !== 'function' || typeof t.name !== 'string' || !t.parameters || t.strict === true || t.defer_loading === true
        || Object.keys(t).some(k => !['type', 'name', 'description', 'parameters', 'strict', 'defer_loading'].includes(k))) throw error('unsupported_tool', 'Codex requires host-owned non-strict function tools.');
      return { type: 'function', name: t.name, description: t.description ?? '', inputSchema: t.parameters, deferLoading: t.defer_loading ?? false };
    };
    if (tool.type === 'namespace') return { type: 'namespace', name: tool.name, description: tool.description ?? '', tools: tool.tools.map(fn) };
    return fn(tool);
  });
  const reasoning = body.reasoning ?? {};
  if (Object.keys(reasoning).some(k => !['effort', 'summary'].includes(k))) throw error('unsupported_request_option', 'Codex cannot represent these reasoning controls.');
  const text = body.text ?? {};
  if (Object.keys(text).some(k => !['format', 'verbosity'].includes(k))) throw error('unsupported_request_option', 'Codex cannot represent these text controls.');
  let outputSchema;
  if (text.format && text.format.type !== 'text') {
    if (text.format.type !== 'json_schema' || text.format.strict !== true || !text.format.schema) throw error('unsupported_request_option', 'Codex requires a strict JSON output schema.');
    outputSchema = text.format.schema;
  }
  const source = body.input ?? [];
  if (typeof source !== 'string' && !Array.isArray(source)) throw error('invalid_request', 'Expected retained Responses input items.', 'invalid');
  const input = typeof source === 'string' ? [{ type: 'message', role: 'user', content: [{ type: 'input_text', text: source }] }]
    : source.map(item => {
      if (item?.type === 'reasoning' && typeof item.encrypted_content === 'string' && (typeof item.id !== 'string' || !item.id)) {
        throw error('missing_reasoning_item_id', 'Codex encrypted reasoning requires its original response item ID. Update the Noli OMP bridge before resuming.', 'invalid');
      }
      if (item?.role && (!item.type || item.type === 'message')) {
        if (typeof item.content === 'string') return { type: 'message', ...item,
          content: [{ type: item.role === 'assistant' ? 'output_text' : 'input_text', text: item.content }] };
        if (!item.type) return { type: 'message', ...item };
      }
      return item;
    });
  const config = text.verbosity == null ? {} : { model_verbosity: text.verbosity };
  return { model, input, tools, instructions: body.instructions ?? '', config,
    effort: reasoning.effort, summary: reasoning.summary, outputSchema, serviceTier: body.service_tier };
}

function toolResult(item) {
  const output = item.output;
  const contentItems = typeof output === 'string' ? [{ type: 'inputText', text: output }]
    : Array.isArray(output) ? output.map(part => {
      if (part.type === 'input_text') return { type: 'inputText', text: part.text };
      if (part.type === 'input_image' && Object.keys(part).every(k => ['type', 'image_url'].includes(k))) return { type: 'inputImage', imageUrl: part.image_url };
      if (part.type === 'input_audio' && Object.keys(part).every(k => ['type', 'audio_url'].includes(k))) return { type: 'inputAudio', audioUrl: part.audio_url };
      throw error('unsupported_tool_result', 'Codex cannot losslessly represent this OMP tool result.');
    }) : null;
  if (!contentItems) throw error('unsupported_tool_result', 'Codex requires native text, image, or audio tool results.');
  return { contentItems, success: true };
}

async function codexProvider({ executable, home, cwd, env = {}, emit }) {
  if (![executable, home, cwd].every(p => typeof p === 'string' && path.isAbsolute(p)) || typeof emit !== 'function') throw error('invalid_configuration', 'Codex requires resolved private executable and profile paths.', 'invalid');
  await mkdir(home, { recursive: true, mode: 0o700 }); await chmod(home, 0o700);
  await mkdir(cwd, { recursive: true, mode: 0o700 });
  const managedHome = path.join(home, '.codex');
  const externalHome = path.join(home, '.codex-external');
  const exportFile = path.join(home, '.codex-mesh-credentials.json');
  const projectionFile = path.join(home, '.codex-omp-models.json');
  const sessions = new Map(), owned = new Set();
  const shutdown = deferred();
  const nativeControls = { max_tokens: false, temperature: false, top_p: false, stop: false, service_tier: false };
  // Native retained threads own prompt-cache affinity. Explicit caller keys and
  // retention overrides still reject; only authenticated OMP hints may be omitted.
  const protocolCapabilities = { tools: false, structured_output: false, strict_tools: false, prompt_cache: true, output_modalities: ['text'] };
  let closed = false, allowRefresh = false, imported, catalog, catalogAt = 0, administrative = false, closePromise;
  const nativeEnv = nativeHome => ({ ...env, HOME: home, CODEX_HOME: nativeHome,
    XDG_CONFIG_HOME: path.join(home, '.config'), XDG_CACHE_HOME: path.join(home, '.cache'),
    XDG_DATA_HOME: path.join(home, '.local', 'share'), TERM: 'dumb', NO_COLOR: '1' });
  const live = () => { if (closed) throw error('provider_closed', 'Codex provider is closed.', 'transient'); };
  const publish = async event => { live(); await Promise.race([emit(event), shutdown.promise]); };
  const release = async client => { if (client) { try { await client.close(); } finally { owned.delete(client); } } };
  const dropSessions = async () => { await Promise.all([...sessions.values()].map(s => release(s.client))); sessions.clear(); };
  const credentialData = async () => {
    if (!allowRefresh && imported) return imported;
    try { return await readJson(path.join(managedHome, 'auth.json'), MAX_CREDENTIALS); } catch (e) { if (e.code !== 'ENOENT') throw e; }
    try { return await readJson(exportFile, MAX_CREDENTIALS); } catch (e) { if (e.code !== 'ENOENT') throw e; }
    return null;
  };
  const externalTokens = async () => {
    const data = await credentialData();
    const tokens = data?.tokens;
    if (!tokens?.access_token || !tokens.account_id) throw error('auth_required', 'Sign in to the selected Codex account.', 'auth');
    return { type: 'chatgptAuthTokens', accessToken: tokens.access_token, chatgptAccountId: tokens.account_id };
  };

  // Probe the selected executable's actual protocol, not a release allowlist.
  const probeDirectory = await mkdtemp(path.join(home, '.codex-schema-'));
  try {
    for (const command of ['generate-json-schema', 'generate-ts']) {
      const probe = spawn(executable, ['app-server', command, '--experimental', '--out', probeDirectory],
        { cwd, env: nativeEnv(externalHome), stdio: ['ignore', 'ignore', 'ignore'] });
      const result = deferred();
      probe.once('error', () => result.reject(unsupported()));
      probe.once('exit', code => code === 0 ? result.resolve() : result.reject(unsupported()));
      const timer = setTimeout(() => { probe.kill('SIGKILL'); result.reject(unsupported()); }, RPC_TIMEOUT);
      try { await result.promise; } finally { clearTimeout(timer); }
    }
    const schema = await readJson(path.join(probeDirectory, 'codex_app_server_protocol.schemas.json'), MAX_HISTORY);
    const strings = new Set();
    const properties = new Set();
    const visit = value => {
      if (!value || typeof value !== 'object') return;
      if (typeof value.const === 'string') strings.add(value.const);
      // Property maps can themselves contain a property named "enum"; only a
      // JSON Schema enum array is iterable capability evidence.
      for (const v of Array.isArray(value.enum) ? value.enum : []) if (typeof v === 'string') strings.add(v);
      for (const k of Object.keys(value.properties ?? {})) properties.add(k);
      for (const v of Object.values(value)) if (v && typeof v === 'object') visit(v);
    };
    visit(schema);
    // The official JSON exporter deliberately excludes these raw notifications.
    // Probe the same executable's TypeScript declarations instead; absence is a
    // real capability failure, never a reason to synthesize opaque native output.
    const declaration = async (...parts) => {
      try { return await readText(path.join(probeDirectory, ...parts), MAX_OUTPUT); }
      catch (e) { if (e.code === 'ENOENT') throw unsupported(); throw e; }
    };
    const notifications = await declaration('ServerNotification.ts');
    for (const method of ['rawResponseItem/completed', 'rawResponse/completed', 'item/started', 'item/completed',
      'item/agentMessage/delta', 'item/reasoning/summaryTextDelta', 'item/reasoning/textDelta', 'item/reasoning/summaryPartAdded']) {
      if (!notifications.includes(`"method": "${method}"`)) throw unsupported();
      strings.add(method);
    }
    const rawCompleted = await declaration('v2', 'RawResponseCompletedNotification.ts');
    const responseItems = await declaration('ResponseItem.ts');
    if (!/\bresponseId\??\s*:\s*string\b/.test(rawCompleted) || !/\busage\??\s*:/.test(rawCompleted)
      || !/\bencrypted_content\??\s*:\s*string\b/.test(responseItems)) throw unsupported();
    for (const field of ['responseId', 'usage', 'encrypted_content']) properties.add(field);
    for (const method of ['thread/start', 'thread/inject_items', 'turn/start', 'turn/interrupt', 'thread/unsubscribe', 'model/list', 'account/read', 'account/login/start', 'account/login/cancel', 'account/rateLimits/read', 'item/tool/call', 'account/chatgptAuthTokens/refresh', 'rawResponseItem/completed', 'rawResponse/completed']) {
      if (!strings.has(method)) throw unsupported();
    }
    for (const field of ['experimentalRawEvents', 'dynamicTools', 'responseId', 'usage', 'encrypted_content', 'chatgptAuthTokens', 'allowProviderModelFallback']) {
      if (!properties.has(field) && !strings.has(field)) throw unsupported();
    }
    const definitions = schema.definitions?.v2 ?? {};
    nativeControls.service_tier = Object.hasOwn(definitions.TurnStartParams?.properties ?? {}, 'serviceTier');
    protocolCapabilities.structured_output = Object.hasOwn(definitions.TurnStartParams?.properties ?? {}, 'outputSchema');
    protocolCapabilities.tools = Object.hasOwn(definitions.ThreadStartParams?.properties ?? {}, 'dynamicTools');
  } finally { await rm(probeDirectory, { recursive: true, force: true }); }

  const openClient = async (projected, onMessage, signal) => {
    live(); checkSignal(signal);
    const nativeHome = allowRefresh ? managedHome : externalHome;
    await mkdir(nativeHome, { recursive: true, mode: 0o700 }); await chmod(nativeHome, 0o700);
    // External auth never has a managed refresh token in the client's profile,
    // even during startup before account/login/start installs the auth bridge.
    if (!allowRefresh) await rm(path.join(nativeHome, 'auth.json'), { force: true });
    const config = nativeConfig(projected ? projectionFile : undefined);
    const args = ['app-server', '--listen', 'stdio://'];
    for (const [key, value] of Object.entries(config)) args.push('-c', `${key}=${toml(value)}`);
    live(); checkSignal(signal);
    let client;
    client = connection(executable, args, cwd, nativeEnv(nativeHome), async message => {
      if (message.method === 'account/chatgptAuthTokens/refresh') {
        await client.send({ id: message.id, error: { code: -32000, message: 'Refresh lease required.' } });
        const e = error('refresh_required', 'The mesh refresh owner must renew this Codex account.', 'auth');
        await onMessage({ method: '$failure', params: e, definiteRejection: message.params?.reason === 'unauthorized' });
        client.abort(e);
        return;
      }
      await onMessage(message);
    });
    owned.add(client);
    const cancel = () => { void release(client); };
    signal?.addEventListener('abort', cancel, { once: true });
    try {
      await client.rpc('initialize', { clientInfo: { name: 'noli_gateway', title: 'Noli Gateway', version: '1' }, capabilities: { experimentalApi: true } }, signal);
      await client.send({ method: 'initialized', params: {} });
      if (!allowRefresh) await client.rpc('account/login/start', await externalTokens(), signal);
      const resolved = await client.rpc('config/read', { includeLayers: false }, signal);
      const c = resolved?.config;
      if (c?.model_provider !== PROVIDER || c?.include_permissions_instructions !== false || c?.features?.async_compaction !== false || c?.model_post_turn_compact_threshold_percent !== 0
        || c?.features?.image_generation !== false || c?.project_doc_max_bytes !== 0
        || c?.model_providers?.[PROVIDER]?.request_max_retries !== 0 || c?.model_providers?.[PROVIDER]?.stream_max_retries !== 0) throw unsupported();
      return client;
    } catch (e) { await release(client); throw signal?.aborted ? aborted() : e; }
    finally { signal?.removeEventListener('abort', cancel); }
  };

  const discoverNative = async (signal, includeQuota = true) => {
    live(); checkSignal(signal);
    const nativeHome = allowRefresh ? managedHome : externalHome;
    await mkdir(nativeHome, { recursive: true, mode: 0o700 });
    // model/list is OnlineIfUncached. Removing this disposable account-scoped
    // cache forces real non-inference discovery; a bundled fallback is NOT data.
    await rm(path.join(nativeHome, 'models_cache.json'), { force: true });
    const started = Date.now();
    let client, failure;
    try {
      client = await openClient(false, async message => { if (message.method === '$failure') failure = message.params; }, signal);
      const account = safeAccount((await client.rpc('account/read', { refreshToken: false }, signal))?.account);
      if (!account) throw error('auth_required', 'Sign in to the selected Codex subscription account.', 'auth');
      const models = [], cursors = new Set();
      let cursor;
      do {
        const page = await client.rpc('model/list', { includeHidden: true, limit: 100, ...(cursor ? { cursor } : {}) }, signal);
        if (!Array.isArray(page.data) || models.length + page.data.length > 4096) throw unsupported();
        models.push(...page.data); cursor = page.nextCursor;
        if (cursor && cursors.has(cursor)) throw unsupported();
        cursors.add(cursor);
      } while (cursor);
      if (failure) throw failure;
      let fresh;
      try { fresh = await readJson(path.join(nativeHome, 'models_cache.json'), MAX_HISTORY); } catch (e) { if (e.code === 'ENOENT') throw error('discovery_unavailable', 'Codex did not return a fresh account model catalog.', 'transient'); throw e; }
      const fetchedAt = Date.parse(fresh.fetched_at);
      if (!Array.isArray(fresh.models) || !fresh.identity || !Number.isFinite(fetchedAt) || fetchedAt < started - 1000) throw error('discovery_unavailable', 'Codex did not return a fresh account model catalog.', 'transient');
      const metadata = new Map(fresh.models.map(m => [m.slug, m]));
      // model/list can merge bundled fallback models. Expose only fresh facts
      // returned for this account and preserve real provider limits for OMP.
      const result = models.filter(m => metadata.has(m.model)).map(m => {
        const raw = metadata.get(m.model);
        return { id: m.model, name: m.displayName, ...(raw.context_window != null ? { contextWindow: raw.context_window } : {}),
          ...(raw.max_output_tokens != null ? { maxOutputTokens: raw.max_output_tokens } : {}),
          ...(m.supportedReasoningEfforts ? { efforts: m.supportedReasoningEfforts.map(e => e.reasoningEffort) } : {}),
          ...(m.supportedReasoningEfforts ? { reasoning: m.supportedReasoningEfforts.some(e => e.reasoningEffort !== 'none') } : {}),
          ...(m.inputModalities ? { imageInput: m.inputModalities.includes('image') } : {}),
          metadata: { ...m, native: raw, nativeControls, nativeCapabilities: { ...protocolCapabilities,
            ...(typeof raw.use_responses_lite === 'boolean' ? { parallel_tools: !raw.use_responses_lite } : {}) },
          unsupportedRequestOptions: ['max_output_tokens', 'temperature', 'top_p', 'stop', 'strict_tools', 'deferred_tools', 'tool_choice',
            `parallel_tool_calls=${raw.use_responses_lite === true}`] } };
      });
      const projection = { models: fresh.models.map(raw => ({ ...raw, tool_mode: 'direct', apply_patch_tool_type: null,
        experimental_supported_tools: [], context_window: null, max_context_window: null, auto_compact_token_limit: null })) };
      await writeJson(projectionFile, projection);
      catalog = result; catalogAt = Date.now();
      // Inference needs fresh account/model facts and the native projection,
      // not an independent usage RPC. Explicit discovery still reports quota
      // and surfaces its failures to the quota/control-plane caller.
      const quota = includeQuota ? await client.rpc('account/rateLimits/read', {}, signal) : undefined;
      if (failure) throw failure;
      return { models: result, account, quota };
    } finally { await release(client); }
  };

  // Stream only native notifications. Provisional presentation is separate from
  // the raw response items, which alone become authoritative retained history.
  const streamItem = async (state, item) => {
    let entry = item.id == null ? undefined : state.streamById.get(item.id);
    if (entry) {
      if (entry.type !== item.type || entry.done) throw unsupported();
      return entry;
    }
    if (state.streamItems.length >= 4096) throw error('native_data_limit', 'Codex response exceeded its size limit.', 'invalid');
    entry = { type: item.type, id: item.id, index: state.streamItems.length, parts: new Map(), summaryParts: new Set(), done: false };
    state.streamItems.push(entry);
    if (item.id != null) state.streamById.set(item.id, entry);
    const added = item.type === 'message' ? { ...item, content: [] }
      : item.type === 'reasoning' ? { type: 'reasoning', ...(item.id != null ? { id: item.id } : {}), summary: [] }
        : { ...item, arguments: '' };
    await state.sse({ type: 'response.output_item.added', output_index: entry.index, item: added });
    return entry;
  };
  const streamDelta = async (state, entry, type, index, delta) => {
    if (typeof delta !== 'string' || !Number.isSafeInteger(index) || index < 0 || index >= 4096) throw unsupported();
    // Account for retained chunks as well as UTF-8 bytes. No growing-history
    // serialization or concatenation occurs on the per-delta path.
    state.streamBytes += Buffer.byteLength(delta) + 32;
    if (state.streamBytes > MAX_OUTPUT) throw error('native_data_limit', 'Codex response exceeded its size limit.', 'invalid');
    const key = `${type}:${index}`;
    let part = entry.parts.get(key);
    if (!part) {
      part = { chunks: [] }; entry.parts.set(key, part);
      if (type === 'response.reasoning_summary_text.delta' && !entry.summaryParts.has(index)) {
        entry.summaryParts.add(index);
        await state.sse({ type: 'response.reasoning_summary_part.added', output_index: entry.index, item_id: entry.id,
          summary_index: index, part: { type: 'summary_text', text: '' } });
      }
    }
    part.chunks.push(delta);
    await state.sse({ type, output_index: entry.index, item_id: entry.id,
      ...(type === 'response.reasoning_summary_text.delta' ? { summary_index: index } : { content_index: index }), delta });
  };
  const reconcileText = async (state, entry, type, index, text) => {
    const prior = entry.parts.get(`${type}:${index}`)?.chunks.join('') ?? '';
    if (typeof text !== 'string') throw unsupported();
    // Only a missing suffix is a new delta. If the native final text corrects
    // its streamed presentation, exact output_item.done reconciles it instead
    // of replaying an entire answer as additional generated text.
    if (text.startsWith(prior) && text.length > prior.length) await streamDelta(state, entry, type, index, text.slice(prior.length));
  };
  const liveItem = (state, p) => {
    if (state.importing || state.importTurnIds.has(p.turnId)) return false;
    // This bit is irrevocable for this dispatch, including malformed deltas:
    // generation evidence must never turn into safe account-pool replay.
    state.generated = true;
    if (!state.response || state.boundaryComplete || !state.turnId || p.turnId !== state.turnId) throw unsupported();
    return true;
  };

  const handleSession = async (state, message) => {
    if (message.method === '$failure') {
      if (message.definiteRejection && state.requestId != null && state.dispatched && !state.generated && !state.boundaryComplete) {
        await publish({ type: 'input_status', id: state.requestId, status: 'rejected' });
        state.dispatched = false;
      }
      state.failed = message.params; state.response?.reject(message.params); state.idle.reject(message.params); return;
    }
    const p = message.params ?? {};
    if (p.threadId && state.threadId && p.threadId !== state.threadId) return;
    if (message.id != null) {
      if (message.method !== 'item/tool/call') {
        await state.client.send({ id: message.id, error: { code: -32601, message: 'OMP owns host interactions.' } });
        throw unsupported();
      }
      const expected = state.calls.get(p.callId);
      if (!expected || expected.rpcId != null || expected.name !== p.tool || (expected.namespace ?? 'functions') !== (p.namespace ?? 'functions')
        || !isDeepStrictEqual(JSON.parse(expected.arguments), p.arguments)) throw unsupported();
      expected.rpcId = message.id;
      if (expected.result) { await state.client.send({ id: message.id, result: expected.result }); expected.supplied = true; }
      return;
    }
    switch (message.method) {
      case 'turn/started':
        if (state.importTurnIds.has(p.turn.id)) throw unsupported();
        state.importing = false; state.turnId = p.turn.id; break;
      case 'item/reasoning/summaryPartAdded': {
        if (!liveItem(state, p)) break;
        if (typeof p.itemId !== 'string' || !Number.isSafeInteger(p.summaryIndex) || p.summaryIndex < 0 || p.summaryIndex >= 4096) throw unsupported();
        const entry = await streamItem(state, { type: 'reasoning', id: p.itemId, summary: [] });
        if (!entry.summaryParts.has(p.summaryIndex)) {
          entry.summaryParts.add(p.summaryIndex);
          await state.sse({ type: 'response.reasoning_summary_part.added', output_index: entry.index, item_id: entry.id,
            summary_index: p.summaryIndex, part: { type: 'summary_text', text: '' } });
        }
        break;
      }
      case 'item/agentMessage/delta':
      case 'item/reasoning/summaryTextDelta':
      case 'item/reasoning/textDelta': {
        if (!liveItem(state, p)) break;
        if (typeof p.itemId !== 'string') throw unsupported();
        const text = message.method === 'item/agentMessage/delta';
        const summary = message.method === 'item/reasoning/summaryTextDelta';
        const entry = await streamItem(state, text ? { type: 'message', id: p.itemId, role: 'assistant', content: [] }
          : { type: 'reasoning', id: p.itemId, summary: [] });
        await streamDelta(state, entry, text ? 'response.output_text.delta'
          : summary ? 'response.reasoning_summary_text.delta' : 'response.reasoning_text.delta',
        text ? 0 : summary ? p.summaryIndex : p.contentIndex, p.delta);
        break;
      }
      case 'rawResponseItem/completed': {
        // inject_items records history through this same native notification.
        // Its history-only turn is not an upstream response or tool callback.
        // Keep its identity for echoes delivered after actual turn/started.
        if (state.importing || state.importTurnIds.has(p.turnId)) {
          if (typeof p.turnId !== 'string' || (state.importTurnIds.size >= 32 && !state.importTurnIds.has(p.turnId))) throw unsupported();
          state.importTurnIds.add(p.turnId); return;
        }
        if (!state.response || state.boundaryComplete || !state.turnId || p.turnId !== state.turnId) throw unsupported();
        // Codex records its selected reasoning override before inference using
        // this raw control item. It is not model output; accept only the exact
        // OMP-selected (or account-advertised default) setting for this turn.
        if (p.item.type === 'configuration_update') {
          const selected = JSON.parse(state.controls).effort ?? state.defaultEffort;
          const effort = selected === 'persistent' ? 'disabled' : selected;
          if (typeof effort !== 'string' || !isDeepStrictEqual(p.item, { type: 'configuration_update', reasoning: { effort } })) throw unsupported();
          return;
        }
        if (p.item.type === 'function_call_output') {
          const call = state.calls.get(p.item.call_id);
          if (!state.dispatched || !call?.result || call.rpcId == null || call.echoed
            || Object.keys(p.item).some(key => !['type', 'id', 'call_id', 'output', 'internal_chat_message_metadata_passthrough'].includes(key))) throw unsupported();
          const parts = call.result.contentItems.map(part => part.type === 'inputText' ? { type: 'input_text', text: part.text }
            : part.type === 'inputImage' ? { type: 'input_image', image_url: part.imageUrl }
              : { type: 'input_audio', audio_url: part.audioUrl });
          // Official FunctionToolOutput serializes a single text part as a
          // string; all other content is retained as a native content array.
          const expected = parts.length === 1 && parts[0].type === 'input_text' ? parts[0].text : parts;
          if (!isDeepStrictEqual(p.item.output, expected)) throw unsupported();
          call.echoed = true; return;
        }
        state.generated = true;
        state.bytes += Buffer.byteLength(json(p.item));
        if (state.bytes > MAX_OUTPUT || state.items.length >= 4096) throw error('native_data_limit', 'Codex response exceeded its size limit.', 'invalid');
        if (p.item.type === 'function_call') {
          if (state.calls.has(p.item.call_id) || !state.allowedTools.has(json([p.item.namespace ?? 'functions', p.item.name]))) throw unsupported();
          state.calls.set(p.item.call_id, { name: p.item.name, namespace: p.item.namespace, arguments: p.item.arguments });
        } else if (!['message', 'reasoning'].includes(p.item.type)) throw unsupported();
        const item = p.item;
        // Native display ids are normally the raw response item id. When a raw
        // item has no id, only the already-open positional item can identify it.
        const positional = state.streamItems[state.items.length];
        const entry = item.id == null && positional ? positional : await streamItem(state, item);
        if (entry.index !== state.items.length || entry.type !== item.type || entry.done) throw unsupported();
        if (item.type === 'function_call') {
          await state.sse({ type: 'response.function_call_arguments.delta', output_index: entry.index, item_id: item.id, delta: item.arguments });
        } else if (item.type === 'message') {
          // AgentMessageDelta has no content index. Its native projection is the
          // concatenation of the message's text parts; raw .done retains every
          // original content boundary, annotation, phase and opaque field.
          const text = item.content.filter(part => part.type === 'output_text').map(part => part.text).join('');
          await reconcileText(state, entry, 'response.output_text.delta', 0, text);
        } else {
          for (let index = 0; index < item.summary.length; index++) {
            await reconcileText(state, entry, 'response.reasoning_summary_text.delta', index, item.summary[index].text);
          }
          for (let index = 0; index < (item.content?.length ?? 0); index++) {
            await reconcileText(state, entry, 'response.reasoning_text.delta', index, item.content[index].text);
          }
        }
        entry.done = true; entry.parts.clear();
        state.items.push(item);
        await state.sse({ type: 'response.output_item.done', output_index: entry.index, item });
        break;
      }
      case 'rawResponse/completed': {
        if (!state.response || state.importing || state.boundaryComplete || !state.turnId || p.turnId !== state.turnId || !p.responseId || !p.usage) throw unsupported();
        state.generated = true;
        if (state.streamItems.length !== state.items.length || state.streamItems.some(item => !item.done)) throw unsupported();
        state.boundaryComplete = true;
        const u = p.usage;
        const response = { id: p.responseId, object: 'response', status: 'completed', model: state.model, output: state.items,
          usage: { input_tokens: u.inputTokens, output_tokens: u.outputTokens, total_tokens: u.totalTokens,
            input_tokens_details: { cached_tokens: u.cachedInputTokens, cache_write_tokens: u.cacheWriteInputTokens },
            output_tokens_details: { reasoning_tokens: u.reasoningOutputTokens } },
          ...(p.usageMetadata ? { usage_metadata: p.usageMetadata } : {}) };
        await state.sse({ type: 'response.completed', response });
        state.retained.push(...state.items);
        state.response.resolve();
        break;
      }
      case 'turn/completed':
        state.turnId = null;
        if (p.turn.error || p.turn.status !== 'completed') {
          const e = nativeError(p.turn.error); state.failed = e; state.response?.reject(e); state.idle.reject(e);
        } else if (!state.boundaryComplete) {
          state.failed = unsupported(); state.response?.reject(state.failed); state.idle.reject(state.failed);
        } else state.idle.resolve();
        break;
      case 'account/rateLimits/updated':
        if (state.requestId != null) await publish({ type: 'quota', id: state.requestId, data: p });
        break;
      case 'error':
        state.failed = nativeError(p.error ?? p);
        if (p.willRetry === false && ['auth', 'quota'].includes(state.failed.class) && state.requestId != null && state.dispatched && !state.generated && !state.boundaryComplete) {
          await publish({ type: 'input_status', id: state.requestId, status: 'rejected' });
          state.dispatched = false;
        }
        throw state.failed;
      case 'thread/compacted': case 'model/rerouted': throw unsupported();
      case 'item/started': case 'item/completed':
        if (['contextCompaction', 'commandExecution', 'fileChange', 'mcpToolCall', 'collabAgentToolCall'].includes(p.item?.type)) throw unsupported();
        if (['agentMessage', 'reasoning', 'dynamicToolCall'].includes(p.item?.type)) {
          // Lifecycle completions can follow authoritative raw completion. They
          // are not a second response item and must never replay its deltas.
          if (state.boundaryComplete) break;
          if (!liveItem(state, p)) break;
          if (typeof p.item.id !== 'string') throw unsupported();
          if (message.method === 'item/completed') break;
          if (p.item.type === 'agentMessage') await streamItem(state, { type: 'message', id: p.item.id, role: 'assistant',
            content: [], ...(p.item.phase != null ? { phase: p.item.phase } : {}) });
          else if (p.item.type === 'reasoning') await streamItem(state, { type: 'reasoning', id: p.item.id, summary: [] });
        }
        break;
    }
  };

  const newSession = async (key, shape, signal) => {
    if (sessions.size >= MAX_SESSIONS) {
      const idle = [...sessions].find(([, s]) => !s.busy && !s.turnId);
      if (!idle) throw error('native_busy', 'Codex has reached its active session limit.', 'transient');
      sessions.delete(idle[0]); await release(idle[1].client);
    }
    const state = { model: shape.model, signature: json({ ...shape, input: undefined, effort: undefined, summary: undefined, serviceTier: undefined, outputSchema: undefined }),
      retained: [], calls: new Map(), items: [], idle: deferred(), bytes: 0, busy: true, threadId: null, client: null,
      importing: false, importTurnIds: new Set() };
    state.defaultEffort = catalog.find(model => model.id === shape.model)?.metadata.defaultReasoningEffort;
    state.allowedTools = new Set(shape.tools.flatMap(tool => tool.type === 'namespace'
      ? tool.tools.map(fn => json([tool.name, fn.name])) : [json(['functions', tool.name])]));
    state.idle.resolve();
    sessions.set(key, state);
    try {
      state.client = await openClient(true, message => handleSession(state, message), signal);
      const result = await state.client.rpc('thread/start', { model: shape.model, modelProvider: PROVIDER, allowProviderModelFallback: false,
        cwd, runtimeWorkspaceRoots: [], approvalPolicy: 'never', sandbox: 'read-only', baseInstructions: shape.instructions,
        developerInstructions: '', config: { ...shape.config, 'features.code_mode': { enabled: false,
          direct_only_tool_namespaces: ['functions', ...shape.tools.filter(t => t.type === 'namespace').map(t => t.name)] } },
        ephemeral: true, environments: [], dynamicTools: shape.tools, experimentalRawEvents: true }, signal);
      state.threadId = result?.thread?.id;
      if (!state.threadId || (result.model && result.model !== shape.model)) throw unsupported();
      state.importing = true;
      await state.client.rpc('thread/inject_items', { threadId: state.threadId, items: shape.input }, signal);
      state.retained = shape.input.slice();
      state.controls = json({ effort: shape.effort, summary: shape.summary, outputSchema: shape.outputSchema, serviceTier: shape.serviceTier });
      return state;
    } catch (e) { sessions.delete(key); await release(state.client); throw e; }
  };

  return {
    async discover({ signal } = {}) {
      live();
      if (administrative) throw error('native_busy', 'Codex account operation is already active.', 'transient');
      administrative = true;
      try { return await discoverNative(signal); } finally { administrative = false; }
    },
    async login({ signal } = {}) {
      live(); checkSignal(signal);
      if (administrative || [...sessions.values()].some(s => s.busy)) throw error('native_busy', 'Codex account operation is already active.', 'transient');
      administrative = true;
      await dropSessions();
      allowRefresh = true; imported = undefined; catalog = undefined;
      let client, loginId, waiter = deferred();
      const cancel = () => { waiter.reject(aborted()); if (client) void release(client); };
      signal?.addEventListener('abort', cancel, { once: true });
      try {
        client = await openClient(false, async message => {
          if (message.method === '$failure') waiter.reject(message.params);
          if (message.method === 'account/login/completed') {
            if (message.params.success) waiter.resolve(message.params); else waiter.reject(error('login_failed', 'Codex sign-in did not complete.', 'auth'));
          }
        }, signal);
        const result = await client.rpc('account/login/start', { type: 'chatgptDeviceCode' }, signal);
        loginId = result.loginId;
        if (result.type !== 'chatgptDeviceCode' || typeof result.verificationUrl !== 'string' || typeof result.userCode !== 'string'
          || result.verificationUrl.length > 4096 || result.userCode.length > 128) throw unsupported();
        const url = new URL(result.verificationUrl);
        if (url.protocol !== 'https:' || url.username || url.password) throw unsupported();
        await Promise.race([publish({ type: 'login', url: url.href, code: result.userCode }), waiter.promise]);
        const timer = setTimeout(() => waiter.reject(error('login_timeout', 'Codex sign-in expired.', 'auth')), 10 * 60 * 1000);
        try { await Promise.race([waiter.promise, shutdown.promise]); } finally { clearTimeout(timer); }
        const account = safeAccount((await client.rpc('account/read', { refreshToken: false }, signal))?.account);
        if (!account) throw error('login_failed', 'Codex did not report an authenticated account.', 'auth');
        return { account };
      } finally {
        signal?.removeEventListener('abort', cancel);
        if (client && loginId && !closed && !client.failure && !signal?.aborted) await client.rpc('account/login/cancel', { loginId }).catch(() => {});
        await release(client); administrative = false;
      }
    },
    async refresh({ force = true, signal } = {}) {
      live(); checkSignal(signal);
      if (!allowRefresh) throw error('refresh_required', 'The mesh refresh owner must renew this Codex account.', 'auth');
      if (administrative || [...sessions.values()].some(s => s.busy)) throw error('native_busy', 'Codex account operation is already active.', 'transient');
      administrative = true;
      let client;
      try {
        await dropSessions();
        client = await openClient(false, async () => {}, signal);
        const before = (await credentialData())?.tokens;
        // account/read(false) merely reads cached auth. Both due and forced
        // renewal must ask the native refresh owner to perform actual renewal.
        const account = safeAccount((await client.rpc('account/read', { refreshToken: true }, signal))?.account);
        if (!account) throw error('auth_required', 'Sign in to the selected Codex account.', 'auth');
        const after = (await credentialData())?.tokens;
        // Native account/read intentionally discards refresh failures before
        // account discovery, so an account-shaped reply is not rotation proof.
        if (!after?.access_token || (after.access_token === before?.access_token && after.refresh_token === before?.refresh_token)) {
          throw error('native_refresh_unavailable', force
            ? 'The selected Codex client did not perform the required native credential rotation.'
            : 'The selected Codex client did not renew the due native credentials.', 'transient');
        }
        return { account };
      } finally { await release(client); administrative = false; }
    },
    async credentials({ signal } = {}) {
      live(); checkSignal(signal);
      const data = await credentialData(); checkSignal(signal);
      return data ? { format: 'codex', data } : null;
    },
    async importCredentials({ format, data, allowRefresh: owner, signal } = {}) {
      live(); checkSignal(signal);
      if (administrative || [...sessions.values()].some(s => s.busy)) throw error('native_busy', 'Codex account operation is already active.', 'transient');
      if (format !== 'codex' || !data?.tokens?.access_token || !data.tokens.account_id || data.OPENAI_API_KEY
        || Buffer.byteLength(json(data)) > MAX_CREDENTIALS) throw error('invalid_credentials', 'Expected bounded native Codex subscription credentials.', 'auth');
      administrative = true;
      try {
        await dropSessions(); checkSignal(signal);
        await mkdir(managedHome, { recursive: true, mode: 0o700 });
        // No native process is running while refresh ownership changes.
        await rm(path.join(managedHome, 'auth.json'), { force: true });
        await rm(path.join(externalHome, 'auth.json'), { force: true });
        allowRefresh = owner === true; imported = JSON.parse(json(data)); catalog = undefined;
        await writeJson(exportFile, imported);
        if (allowRefresh) await writeJson(path.join(managedHome, 'auth.json'), imported);
        checkSignal(signal);
      } finally { administrative = false; }
    },
    async infer({ id, session, purpose, body, model, signal, omitOmpCacheKey = false }) {
      live(); checkSignal(signal);
      if (administrative) throw error('native_busy', 'Codex account operation is already active.', 'transient');
      if (typeof session !== 'string' || !session || !['main', 'subagent', 'compaction', 'auxiliary'].includes(purpose)) throw error('invalid_request', 'Codex requires an authenticated session and purpose.', 'invalid');
      const shape = request(body, model, omitOmpCacheKey);
      if ((shape.serviceTier != null && !nativeControls.service_tier) || (shape.outputSchema != null && !protocolCapabilities.structured_output)) throw error('unsupported_request_option', 'The selected Codex protocol cannot represent this generation control.');
      if (!catalog || Date.now() - catalogAt > 5 * 60 * 1000) {
        administrative = true;
        try { await discoverNative(signal, false); } finally { administrative = false; }
      }
      const selected = catalog.find(m => m.id === model);
      if (!selected) throw error('model_unavailable', 'The model is not advertised by this Codex account.', 'invalid');
      if (body.parallel_tool_calls != null && body.parallel_tool_calls !== selected.metadata.nativeCapabilities.parallel_tools) throw error('unsupported_request_option', 'The selected Codex model cannot honor this parallel-tool preference.');
      const persistent = purpose === 'main' || purpose === 'subagent';
      const key = json([purpose, session, persistent ? null : id]);
      let state = sessions.get(key), successful = false;
      if (state?.busy) throw error('native_busy', 'Codex session already has an active OMP request.', 'transient');
      const signature = json({ ...shape, input: undefined, effort: undefined, summary: undefined, serviceTier: undefined, outputSchema: undefined });
      // OMP can append steering/asides (including images) alongside a complete
      // tool batch. Import the authoritative history into a fresh native thread
      // rather than release callbacks and race native continuation ahead of it.
      if (state && !state.failed && state.signature === signature && same(shape.input.slice(0, state.retained.length), state.retained)) {
        const outstanding = [...state.calls].filter(([, call]) => !call.supplied);
        if (outstanding.length) {
          const pendingIds = new Set(outstanding.map(([callId]) => callId));
          const suppliedIds = new Set();
          const delta = shape.input.slice(state.retained.length);
          let replace = state.controls !== json({ effort: shape.effort, summary: shape.summary, outputSchema: shape.outputSchema, serviceTier: shape.serviceTier });
          for (const item of delta) {
            if (item.type === 'function_call_output') {
              if (!pendingIds.has(item.call_id) || suppliedIds.has(item.call_id)) throw error('invalid_tool_continuation', 'OMP must supply each pending Codex tool result exactly once.', 'invalid');
              toolResult(item); suppliedIds.add(item.call_id);
            } else if (item.type === 'message' && ['user', 'system', 'developer'].includes(item.role)) replace = true;
            else throw error('invalid_tool_continuation', 'OMP tool continuation contains an unsupported history addition.', 'invalid');
          }
          if (suppliedIds.size !== pendingIds.size) throw error('invalid_tool_continuation', 'OMP must supply all parallel Codex tool results before continuing.', 'invalid');
          if (replace) {
            state.busy = true;
            await release(state.client); sessions.delete(key); state = null;
          }
        }
      }
      // Turn/start cannot unset a sticky reasoning preference. Re-import the
      // authoritative OMP history into a fresh native thread instead of failing
      // a valid request or inheriting the previous turn's explicit choice.
      const previous = state && JSON.parse(state.controls);
      const clearingReasoning = previous && ((previous.effort != null && shape.effort == null) || (previous.summary != null && shape.summary == null));
      if (state && (state.failed || state.signature !== signature || clearingReasoning || !same(shape.input.slice(0, state.retained.length), state.retained))) {
        await release(state.client); sessions.delete(key); state = null;
      }
      if (!state) state = await newSession(key, shape, signal);
      state.busy = true; state.requestId = id; state.dispatched = false; state.generated = false;
      state.streamItems = []; state.streamById = new Map(); state.streamBytes = 0;
      const cancel = () => { const e = aborted(); state.failed = e; state.response?.reject(e); state.idle.reject(e); void release(state.client); };
      signal?.addEventListener('abort', cancel, { once: true });
      try {
        checkSignal(signal);
        const delta = shape.input.slice(state.retained.length);
        const outstanding = [...state.calls].filter(([, call]) => !call.supplied);
        if (outstanding.length) {
          if (state.controls !== json({ effort: shape.effort, summary: shape.summary, outputSchema: shape.outputSchema, serviceTier: shape.serviceTier })) {
            throw error('unsupported_request_option', 'Codex cannot change generation controls while OMP tool callbacks are paused.');
          }
          const results = new Map();
          for (const item of delta) {
            if (item.type !== 'function_call_output' || results.has(item.call_id) || !state.calls.has(item.call_id)) throw error('invalid_tool_continuation', 'OMP must supply each pending Codex tool result exactly once.', 'invalid');
            results.set(item.call_id, toolResult(item));
          }
          if (results.size !== outstanding.length || outstanding.some(([callId]) => !results.has(callId))) throw error('invalid_tool_continuation', 'OMP must supply all parallel Codex tool results before continuing.', 'invalid');
          state.retained = shape.input.slice();
          state.items = []; state.bytes = 0; state.boundaryComplete = false; state.response = deferred();
          // Validate every result BEFORE releasing any callback: the final result
          // resumes native generation immediately, even when callbacks arrive late.
          state.sse = data => publish({ type: 'sse', id, data: `event: ${data.type}\ndata: ${json(data)}\n\n` });
          await publish({ type: 'input_status', id, status: 'dispatched' });
          state.dispatched = true; checkSignal(signal);
          for (const [callId, result] of results) {
            const call = state.calls.get(callId); call.result = result;
            if (call.rpcId != null) { await state.client.send({ id: call.rpcId, result }); call.supplied = true; }
          }
        } else {
          await state.idle.promise;
          if (delta.length) {
            state.importing = true; state.importTurnIds.clear();
            await state.client.rpc('thread/inject_items', { threadId: state.threadId, items: delta }, signal);
            state.retained = shape.input.slice();
          }
          state.calls.clear(); state.items = []; state.bytes = 0; state.boundaryComplete = false;
          state.response = deferred(); state.idle = deferred();
          state.sse = data => publish({ type: 'sse', id, data: `event: ${data.type}\ndata: ${json(data)}\n\n` });
          state.controls = json({ effort: shape.effort, summary: shape.summary, outputSchema: shape.outputSchema, serviceTier: shape.serviceTier });
          await publish({ type: 'input_status', id, status: 'dispatched' });
          state.dispatched = true; checkSignal(signal);
          await state.client.rpc('turn/start', { threadId: state.threadId, input: [], model, environments: [],
            ...(shape.effort != null ? { effort: shape.effort } : {}), ...(shape.summary != null ? { summary: shape.summary } : {}),
            ...(shape.outputSchema != null ? { outputSchema: shape.outputSchema } : {}), serviceTier: shape.serviceTier ?? null }, signal);
        }
        await state.response.promise;
        if (!state.items.some(item => item.type === 'function_call')) await state.idle.promise;
        checkSignal(signal);
        await publish({ type: 'complete', id }); successful = true;
      } finally {
        signal?.removeEventListener('abort', cancel); state.busy = false; state.requestId = null;
        if (!successful || !persistent) { sessions.delete(key); await release(state.client); }
      }
    },
    close() {
      return closePromise ??= (async () => {
        closed = true;
        shutdown.reject(aborted());
        for (const state of sessions.values()) {
          const e = aborted(); state.failed = e; state.response?.reject(e); state.idle.reject(e);
        }
        await Promise.all([...owned].map(client => release(client)));
        sessions.clear(); catalog = undefined; imported = undefined;
      })();
    },
  };
}

export async function createProvider(options) {
  try {
    const provider = await codexProvider(options);
    for (const method of Object.keys(provider)) {
      const run = provider[method].bind(provider);
      provider[method] = async (...args) => {
        try { return await run(...args); } catch (e) { throw safeError(e); }
      };
    }
    return provider;
  } catch (e) { throw safeError(e); }
}
