// Private official-client bridge. Credentials travel only over this private pipe.
import { pathToFileURL } from 'node:url';

process.umask(0o077);

const LIMIT = 64 * 1024 * 1024; // Full JSONL frame, including its newline.
const output = process.stdout;
// Upstream SDK diagnostics must never become protocol output or secret logs.
console.log = console.info = console.warn = console.error = console.debug = () => {};
let provider;
let active;
let closing = false;
let chunks = [];
let bufferedBytes = 0;

// The official SDK's closed assistant-error enum; any other value is dropped.
const NATIVE_ERRORS = new Set(['authentication_failed', 'oauth_org_not_allowed', 'account_on_hold', 'verification_required', 'billing_error', 'rate_limit', 'overloaded', 'invalid_request', 'model_not_found', 'server_error', 'unknown', 'max_output_tokens', 'cloud_credential_error']);
// The official SDK's closed rateLimitType enum.
const RATE_LIMIT_TYPES = new Set(['five_hour', 'seven_day', 'seven_day_opus', 'seven_day_sonnet', 'seven_day_overage_included', 'overage']);

// Fixed provider identifiers: they name a refusal or a broken stream contract
// and carry no provider text, so Rust can classify, word and log the cause.
const CODES = new Set(['refresh_required', 'native_refresh_unavailable', 'native_capability_unavailable', 'unsupported', 'cancelled', 'auth_required', 'quota_exhausted', 'quota_exceeded', 'native_quota', 'context_length_exceeded',
  'unsupported_metadata', 'unsupported_system_prompt', 'unsupported_beta', 'unsupported_tool_name',
  'unsupported_request_option', 'unsupported_tool', 'unsupported_tool_result',
  'native_subagent_forbidden', 'native_generation_boundary_violation', 'native_nonstreaming_fallback', 'native_unrequested_generation',
  'native_duplicate_response', 'native_invalid_stream', 'native_tool_forbidden', 'native_historical_tool_replay', 'native_tool_identity_missing']);

function failure(error) {
  const code = CODES.has(error?.code) ? error.code : 'native_client_failed';
  const classes = new Set(['auth', 'quota', 'transient', 'invalid', 'unsupported']);
  return { code, message: 'The official client could not complete this operation.',
    ...(classes.has(error?.class) ? { class: error.class } : {}),
    ...(Number.isInteger(error?.status) && error.status >= 400 && error.status <= 599 ? { status: error.status } : {}),
    ...(NATIVE_ERRORS.has(error?.nativeError) ? { nativeError: error.nativeError } : {}),
    ...(Number.isFinite(error?.retryAfterMs) && error.retryAfterMs >= 0 ? { retryAfterMs: Math.min(error.retryAfterMs, 86400000) } : {}),
    ...(RATE_LIMIT_TYPES.has(error?.rateLimit?.rateLimitType) ? { rateLimit: { type: error.rateLimit.rateLimitType,
      ...(Number.isFinite(error.rateLimit.resetsAt) && error.rateLimit.resetsAt >= 0 ? { resetsAt: error.rateLimit.resetsAt } : {}),
      ...(error.rateLimit.dailyCapPaused === true ? { paused: true } : {}) } } : {}) };
}

async function send(value) {
  const line = JSON.stringify(value) + '\n';
  const bytes = Buffer.byteLength(line);
  if (bytes > LIMIT || output.writableLength + bytes > LIMIT * 2) throw Object.assign(new Error(), { code: 'unsupported' });
  if (!output.write(line)) await new Promise((resolve, reject) => {
    const cleanup = () => { output.off('drain', drained); output.off('error', failed); };
    const drained = () => { cleanup(); resolve(); };
    const failed = error => { cleanup(); reject(error); };
    output.once('drain', drained);
    output.once('error', failed);
  });
}

async function refreshCredentials() {
  const signal = AbortSignal.timeout(3000);
  try {
    return await Promise.race([
      provider?.credentials?.({ signal }),
      new Promise(resolve => signal.addEventListener('abort', () => resolve(undefined), { once: true })),
    ]);
  } catch { return undefined; }
}

async function dispatch(request) {
  if (request?.method === 'abort') {
    if (!active || request.id !== active.id || active.method !== 'refresh') return void shutdown();
    active.controller.abort();
    return;
  }
  if (request?.method === 'loginInput') {
    const scope = active;
    const code = request.params?.code;
    if (!scope || request.id !== scope.id || scope.method !== 'login' || !scope.acceptsInput
      || scope.controller.signal.aborted || typeof provider?.loginInput !== 'function'
      || typeof code !== 'string' || !code.length || Buffer.byteLength(code) > 4096 || /[\r\n\0]/.test(code)) return void shutdown();
    scope.acceptsInput = false;
    await provider.loginInput({ code });
    return;
  }
  if (request?.method === 'ackDispatch') {
    if (!active || request.id !== active.id || !active.pendingDispatch) return void shutdown();
    const resolve = active.pendingDispatch;
    active.pendingDispatch = undefined;
    resolve();
    return;
  }
  if (!request || typeof request.id !== 'string' || request.id.length > 128 || active || closing) {
    await send({ id: request?.id ?? '', error: failure({ code: 'unsupported' }) });
    return;
  }
  const controller = new AbortController();
  active = { id: request.id, nativeId: request.params?.id, method: request.method, controller, dispatched: false };
  try {
    let result;
    if (request.method === 'initialize') {
      if (provider) throw { code: 'unsupported' };
      const options = request.params;
      if (!options || !['claude', 'codex'].includes(options.family)) throw { code: 'unsupported' };
      const module = await import(pathToFileURL(options.module).href);
      provider = await module.createProvider({ ...options,
        emit: async event => {
          const scope = active;
          if (!scope || scope.controller.signal.aborted) throw { code: 'cancelled' };
          if (!event || !['sse', 'quota', 'complete', 'login', 'input_status'].includes(event.type)) throw { code: 'unsupported' };
          if (['sse', 'complete', 'input_status'].includes(event.type) && event.id !== scope.nativeId) throw { code: 'unsupported' };
          if (event.type === 'login') {
            if (scope.method !== 'login') throw { code: 'unsupported' };
            if (event.acceptsInput === true) scope.acceptsInput = true;
          }
          if (event.type === 'input_status') {
            if (scope.method !== 'infer') throw { code: 'unsupported' };
            if (event.status === 'dispatched' && !scope.dispatched) {
              scope.dispatched = true;
              const acknowledged = new Promise(resolve => { scope.pendingDispatch = resolve; });
              await send({ id: scope.id, event });
              await acknowledged;
              if (scope.controller.signal.aborted) throw { code: 'cancelled' };
              return;
            }
            if (event.status !== 'rejected' || !scope.dispatched) throw { code: 'unsupported' };
          }
          await send({ id: scope.id, event });
        },
      });
      result = null;
    } else {
      const allowed = new Set(['discover', 'login', 'credentials', 'importCredentials', 'refresh', 'infer']);
      if (!provider || !allowed.has(request.method) || typeof provider[request.method] !== 'function') throw { code: 'unsupported' };
      result = await provider[request.method]({ ...request.params, signal: controller.signal });
    }
    // Bundle the export with success too: a late abort can close this scope
    // before the host could make a separate credentials request.
    const credentials = request.method === 'refresh' ? await refreshCredentials() : undefined;
    await send({ id: request.id, result: result ?? null, ...(credentials ? { credentials } : {}) });
  } catch (error) {
    // Renewal may have committed before cancellation or a metadata read failed.
    // Export only through the official provider, under a fresh bounded cleanup
    // signal. Rust validates actual rotation and fences durable publication.
    const credentials = request.method === 'refresh' ? await refreshCredentials() : undefined;
    await send({ id: request.id, error: failure(error), ...(credentials ? { credentials } : {}) });
  } finally {
    active = undefined;
  }
}

async function shutdown() {
  if (closing) return;
  closing = true;
  active?.controller.abort();
  const timer = setTimeout(() => process.exit(0), 1000);
  timer.unref();
  try { await provider?.close?.(); } catch {}
  process.exit(0);
}

process.stdin.on('data', chunk => {
  for (let start = 0; start < chunk.length;) {
    const newline = chunk.indexOf(10, start);
    const end = newline < 0 ? chunk.length : newline + 1;
    bufferedBytes += end - start;
    if (bufferedBytes > LIMIT) return void shutdown();
    chunks.push(chunk.subarray(start, end));
    if (newline < 0) break;
    let request;
    try { request = JSON.parse(Buffer.concat(chunks, bufferedBytes).toString('utf8')); } catch { return void shutdown(); }
    chunks = [];
    bufferedBytes = 0;
    start = end;
    // The Rust owner admits one call at a time. No hidden queue in this process.
    void dispatch(request).catch(() => shutdown());
  }
});
process.stdin.on('end', shutdown);
process.on('SIGTERM', shutdown);
process.on('SIGINT', shutdown);
process.on('uncaughtException', shutdown);
process.on('unhandledRejection', shutdown);
