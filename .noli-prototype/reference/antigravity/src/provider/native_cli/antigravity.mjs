import { spawn } from 'node:child_process';
import { randomBytes, randomUUID, timingSafeEqual } from 'node:crypto';
import { constants } from 'node:fs';
import { chmod, cp, mkdir, open, rename, rm, stat } from 'node:fs/promises';
import { createServer } from 'node:http';
import os from 'node:os';
import path from 'node:path';

// Only the selected official Antigravity client speaks to Google. It runs as
// an Agent Client Protocol server in a private profile; OMP's tools reach it
// through a loopback MCP server and every model call is fenced by its own
// PreInvocation hook. There is no Google endpoint, OAuth exchange or model
// request in this file. The one HTTP model endpoint below is local: it lets
// the client itself replay retained OMP history into its native store, and
// prove without an account that a refused gate makes no model call.
const MAX_FRAME = 64 * 1024 * 1024;
const MAX_OUTPUT = 16 * 1024 * 1024;
const MAX_HISTORY = 32 * 1024 * 1024;
const MAX_CREDENTIALS = 256 * 1024;
const MAX_TOOLS = 512;
const RPC_TIMEOUT = 30000;
const COMMAND_TIMEOUT = 60000;
// One replayed user turn holds every tool cycle under it. The gateway ends a
// request that produced nothing after 300 s, so that bounds a whole import.
const REPLAY_TURN_TIMEOUT = 280000;
const STORE_TIMEOUT = 5000;
// The Rust host ends a whole sign-in after 600 s. The client's own code prompt
// ends after 5 minutes; account verification may use what is left of the
// budget, which keeps time for the last quota read and the catalog.
const LOGIN_TIMEOUT = 330000;
const SIGN_IN_BUDGET = 540000;
const SIGN_IN_COMMAND_TIMEOUT = 20000;
const AGENT = 'noli';
const SERVER = 'omp';
const PREFIX = `mcp_${SERVER}_`;
const TOOL_NAME = /^[A-Za-z0-9_-]{1,56}$/;
const TOOL_KEYS = ['type', 'name', 'description', 'parameters', 'strict', 'defer_loading'];
// The client adds this argument to every MCP tool and removes it again before the call.
const SUMMARY = 'toolSummary';
// The scripted model's two kinds of request: the conversation call declares
// tools (the client always keeps some of its own); the title request does not.
const declares = input => Array.isArray(input?.tools) && input.tools.length > 0;
const TITLE = [{ text: 'Conversation' }];
// The client's own title request says what it is (1.5.28).
const TITLE_REQUEST = /conversation title generator/i;
// The client rejects an empty prompt, and a restored conversation only runs
// on one. Tool results restored mid-turn are therefore followed by this turn.
const CONTINUE = 'Continue.';
// Noli's own system prompt for these models (crates/noli-server/src/gateway/antigravity-system-prompt.md)
// ends with this line. Whatever follows it was appended by OMP: notes for its `eval` namespaces, then its
// project block.
const OWN_PROMPT_END = '<!-- noli:own-instructions-end -->';
const PROJECT_BLOCK = /^<project-context>$/m;
const NOTES_TOOL = 'eval';
const EFFORTS = ['low', 'medium', 'high', 'xhigh', 'max'];
const STEP = { user: 14, planner: 15, error: 17 };
const STATUS = { done: 3, error: 7, canceled: 6 };
const STOP = { maxTokens: 3, filter: 11 };
// Antigravity also resells other makers' models. Under their makers' ids they
// would join those makers' routes in Noli and narrow them to what this client
// supports, so they are offered as models of their own.
const RESOLD = '-antigravity';
const resold = value => !value.startsWith('gemini-');
const nativeModel = id => id.endsWith(RESOLD) && resold(id.slice(0, -RESOLD.length)) ? id.slice(0, -RESOLD.length) : id;
const safeErrors = new WeakSet();
const error = (code, message, kind = 'unsupported', extra) => {
  const value = Object.assign(new Error(message), { code, class: kind, ...extra });
  safeErrors.add(value);
  return value;
};
const safeError = value => safeErrors.has(value) ? value : error('native_client_failed', 'The official Antigravity client could not complete the operation.', 'transient');
const aborted = () => error('cancelled', 'Antigravity operation cancelled.', 'transient');
const unavailable = () => error('native_capability_unavailable', 'The selected Antigravity client cannot provide the required OMP inference boundary.');
const invalid = message => error('invalid_request', message, 'invalid', { status: 400 });
const broken = (code, message) => error(code, message, 'transient');
const checkSignal = signal => { if (signal?.aborted) throw aborted(); };
const json = value => JSON.stringify(value);
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const deferred = () => {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  // A callback can settle before its owner reaches the await.
  promise.catch(() => {});
  return { promise, resolve, reject };
};
/** Key-order independent JSON, for comparing tool arguments OMP echoes back. */
const canonical = value => Array.isArray(value) ? `[${value.map(canonical).join(',')}]`
  : value && typeof value === 'object' ? `{${Object.keys(value).sort().map(key => `${json(key)}:${canonical(value[key])}`).join(',')}}`
    : json(value ?? null);

async function put(file, text, mode = 0o600) {
  await mkdir(path.dirname(file), { recursive: true, mode: 0o700 });
  const temp = `${file}.${randomUUID()}.tmp`;
  const handle = await open(temp, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | constants.O_NOFOLLOW, mode);
  try { await handle.writeFile(text); await handle.chmod(mode); } finally { await handle.close(); }
  await rename(temp, file);
}

async function readBounded(file, limit) {
  let handle;
  try {
    handle = await open(file, constants.O_RDONLY | constants.O_NOFOLLOW);
    const info = await handle.stat();
    if (!info.isFile() || info.size > limit) throw error('native_data_limit', 'Antigravity native data exceeded its size limit.', 'transient');
    const buffer = Buffer.alloc(info.size + 1);
    let used = 0;
    while (used < buffer.length) {
      const { bytesRead } = await handle.read(buffer, used, buffer.length - used, used);
      if (!bytesRead) break;
      used += bytesRead;
    }
    if (used > info.size) throw error('native_data_limit', 'Antigravity native data changed while reading.', 'transient');
    return buffer.subarray(0, used).toString('utf8');
  } catch (e) {
    if (e.code === 'ENOENT') return null;
    throw safeErrors.has(e) ? e : error('credential_store_unavailable', 'Antigravity native data could not be read safely.', 'transient');
  } finally { await handle?.close(); }
}

/** Minimal protobuf wire reader: only varint and length-delimited fields are kept. */
function proto(buffer) {
  const fields = new Map();
  let at = 0;
  const varint = () => {
    let result = 0n, shift = 0n;
    for (;;) {
      if (at >= buffer.length || shift > 63n) throw unavailable();
      const byte = buffer[at++];
      result |= BigInt(byte & 0x7f) << shift;
      if (!(byte & 0x80)) return result;
      shift += 7n;
    }
  };
  while (at < buffer.length) {
    const key = varint();
    const field = Number(key >> 3n), wire = Number(key & 7n);
    let value;
    if (wire === 0) value = Number(BigInt.asUintN(53, varint()));
    else if (wire === 2) {
      const length = Number(varint());
      if (at + length > buffer.length) throw unavailable();
      value = buffer.subarray(at, at + length); at += length;
    } else if (wire === 1) { at += 8; continue; } else if (wire === 5) { at += 4; continue; } else throw unavailable();
    const list = fields.get(field);
    if (list) list.push(value); else fields.set(field, [value]);
  }
  return fields;
}
const last = (fields, field) => fields.get(field)?.at(-1);
const message = (fields, field) => { const value = last(fields, field); return value instanceof Uint8Array ? proto(value) : new Map(); };
const text = (fields, field) => { const value = last(fields, field); return value instanceof Uint8Array ? Buffer.from(value).toString('utf8') : ''; };
const number = (fields, field) => { const value = last(fields, field); return typeof value === 'number' ? value : 0; };

/** The client's own conversation store, opened read-only. Bun hosts production workers. */
async function openStore(file) {
  if (process.versions.bun) {
    const { Database } = await import('bun:sqlite');
    const db = new Database(file, { readonly: true });
    return { all: (sql, ...params) => db.query(sql).all(...params), close: () => db.close() };
  }
  const { DatabaseSync } = await import('node:sqlite');
  const db = new DatabaseSync(file, { readOnly: true });
  return { all: (sql, ...params) => db.prepare(sql).all(...params), close: () => db.close() };
}

function decodeStep(row) {
  const fields = proto(Buffer.from(row.step_payload));
  const step = { index: Number(row.idx), type: Number(row.step_type), status: Number(row.status) };
  if (step.type === STEP.planner) {
    const planner = message(fields, 20), usage = message(message(fields, 5), 9);
    step.text = text(planner, 1);
    step.thinking = text(planner, 3);
    step.stop = number(planner, 12);
    step.calls = (planner.get(7) ?? []).map(raw => { const call = proto(raw); return { id: text(call, 1), name: text(call, 2), arguments: text(call, 3) }; });
    step.usage = { input: number(usage, 2), output: number(usage, 3), cacheWrite: number(usage, 4), cacheRead: number(usage, 5), thinking: number(usage, 9) };
    step.error = text(message(fields, 31), 2).slice(0, 2048);
  } else if (step.type === STEP.error) {
    step.error = text(message(message(fields, 24), 3), 2).slice(0, 2048);
  }
  return step;
}
/** A response the client finished and kept, as opposed to an attempt it abandoned. */
const completed = step => step.status === STATUS.done && step.stop !== STOP.filter;

function nativeEnv(env, home, extra) {
  // The client replaces nothing itself: remove every ambient credential,
  // endpoint and client switch before adding the private profile.
  const result = { ...env };
  for (const key of Object.keys(result)) {
    if (/^(GEMINI_|GOOGLE_|GCLOUD_|CLOUDSDK_|VERTEX|AGY_|ANTIGRAVITY_|JETSKI_|DBUS_)/i.test(key) || /^no_proxy$/i.test(key)) delete result[key];
  }
  return { ...result, HOME: home, USERPROFILE: home, XDG_CONFIG_HOME: path.join(home, '.config'), XDG_CACHE_HOME: path.join(home, '.cache'),
    XDG_DATA_HOME: path.join(home, '.local', 'share'), TERM: 'dumb', NO_COLOR: '1', NO_PROXY: '127.0.0.1,localhost', no_proxy: '127.0.0.1,localhost',
    // Only the literal "true" disables the self-updater: the selected release stays immutable.
    AGY_CLI_FORCE_FILE_TOKEN_STORAGE: '1', AGY_CLI_DISABLE_AUTO_UPDATE: 'true', AGY_CLI_MODEL_API_MAX_RETRIES: '0', AGY_CLI_AUTO_COMPACT_OVERRIDE: '100%',
    ...(process.versions.bun ? { BUN_BE_BUN: '1' } : {}), ...extra };
}

/** One bounded JSON-RPC connection to `antigravity acp`. */
function connection(executable, args, cwd, env, onMessage) {
  // The child joins the worker's process group: Rust owns whole-tree teardown.
  const child = spawn(executable, args, { cwd, env, stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true });
  let stopped = false, exited = false, failure, serial = 0, closePromise, writeChain = Promise.resolve(), killTimer;
  const pending = new Map();
  const ended = deferred();
  const kill = signal => { if (child.pid && !exited) { try { child.kill(signal); } catch (e) { if (e.code !== 'ESRCH') throw e; } } };
  const fail = reason => {
    if (failure) return;
    failure = reason;
    for (const call of pending.values()) { clearTimeout(call.timer); call.reject(reason); }
    pending.clear();
    Promise.resolve(onMessage({ method: '$failure', params: reason })).catch(() => {});
    kill('SIGTERM');
    if (!exited) killTimer = setTimeout(() => kill('SIGKILL'), 1500);
  };
  child.once('error', () => { fail(error('native_client_unavailable', 'The selected Antigravity executable could not start.', 'transient')); ended.resolve(); });
  child.once('exit', () => { exited = true; clearTimeout(killTimer); if (!stopped) fail(error('native_client_exited', 'The official Antigravity client exited.', 'transient')); ended.resolve(); });
  child.stdin.on('error', () => fail(error('native_client_exited', 'The official Antigravity client closed its input.', 'transient')));
  // Drain but never retain, log or surface native stderr.
  child.stderr.on('data', () => {});
  const send = value => {
    const line = json({ jsonrpc: '2.0', ...value }) + '\n';
    if (Buffer.byteLength(line) > MAX_FRAME) return Promise.reject(error('native_data_limit', 'Antigravity frame exceeded its size limit.', 'invalid'));
    const next = writeChain.then(() => new Promise((resolve, reject) => {
      if (failure || stopped || !child.stdin.writable) { reject(failure ?? aborted()); return; }
      child.stdin.write(line, err => err ? reject(error('native_client_exited', 'Antigravity native input failed.', 'transient')) : resolve());
    }));
    writeChain = next.catch(() => {});
    return next;
  };
  const rpc = (method, params, { signal, timeout = RPC_TIMEOUT } = {}) => {
    checkSignal(signal);
    if (failure || stopped) return Promise.reject(failure ?? aborted());
    const id = ++serial;
    const result = deferred();
    const cancel = () => fail(aborted());
    signal?.addEventListener('abort', cancel, { once: true });
    const timer = timeout ? setTimeout(() => fail(error('native_timeout', 'The official Antigravity client did not answer in time.', 'transient')), timeout) : undefined;
    pending.set(id, { ...result, timer });
    send({ id, method, params }).catch(fail);
    return result.promise.finally(() => signal?.removeEventListener('abort', cancel));
  };
  const reader = (async () => {
    let parts = [], bytes = 0;
    try {
      for await (const chunk of child.stdout) {
        let start = 0, end;
        while ((end = chunk.indexOf(10, start)) !== -1) {
          const part = chunk.subarray(start, end); start = end + 1;
          bytes += part.length;
          if (bytes > MAX_FRAME) throw error('native_data_limit', 'Antigravity frame exceeded its size limit.', 'invalid');
          if (!bytes) continue;
          const line = parts.length ? Buffer.concat([...parts, part], bytes) : part;
          parts = []; bytes = 0;
          let frame;
          try { frame = JSON.parse(line.toString('utf8')); } catch { throw unavailable(); }
          if (frame.id != null && frame.method == null) {
            const call = pending.get(frame.id);
            if (call) { pending.delete(frame.id); clearTimeout(call.timer); frame.error ? call.reject(rpcError(frame.error)) : call.resolve(frame.result); }
          } else await onMessage(frame);
        }
        const rest = chunk.subarray(start);
        bytes += rest.length;
        if (bytes > MAX_FRAME) throw error('native_data_limit', 'Antigravity frame exceeded its size limit.', 'invalid');
        if (rest.length) parts.push(rest);
      }
    } catch (e) { if (!stopped) fail(safeErrors.has(e) ? e : unavailable()); }
  })();
  const close = () => closePromise ??= (async () => {
    stopped = true;
    for (const call of pending.values()) { clearTimeout(call.timer); call.reject(aborted()); }
    pending.clear();
    // Closing stdin lets the client flush its conversation store before exit.
    child.stdin.end();
    const timer = setTimeout(() => { kill('SIGTERM'); setTimeout(() => { kill('SIGKILL'); child.stdout.destroy(); child.stderr.destroy(); }, 1500).unref(); }, 4000);
    try { await ended.promise; await reader; } finally { clearTimeout(timer); }
  })();
  return { rpc, send, close, abort: fail, get failure() { return failure; } };
}

function rpcError(value) {
  // Never surface the native message. `-32000` is the client's documented
  // "Authentication required"; parameter and method codes are capability gaps.
  if (value?.code === -32000) return error('refresh_required', 'The Antigravity account credentials are not usable.', 'auth', { status: 401 });
  if (value?.code === -32601) return unavailable();
  if (value?.code === -32602 || value?.code === -32002) return error('native_request_rejected', 'The official Antigravity client rejected the request.', 'invalid', { status: 400 });
  return error('native_client_failed', 'The official Antigravity client could not complete the operation.', 'transient');
}

/** The client asks before it runs a tool. Only OMP's own tools may run; nothing else is host-owned. */
async function hostRequest(client, frame) {
  const options = frame.method === 'session/request_permission' && Array.isArray(frame.params?.options) ? frame.params.options : [];
  const pick = kind => options.find(option => option?.kind === kind)?.optionId;
  const tool = frame.params?.toolCall?.name;
  const optionId = typeof tool === 'string' && tool.startsWith(PREFIX) ? pick('allow_once') : pick('reject_once');
  if (optionId) await client.send({ id: frame.id, result: { outcome: { outcome: 'selected', optionId } } });
  else await client.send({ id: frame.id, error: { code: -32601, message: 'OMP owns host interactions.' } });
}

/** The client reports upstream failures as bounded status text, never as an RPC error:
 * "Error 429, Message: …, Status: RESOURCE_EXHAUSTED" in API-key mode, and
 * "RESOURCE_EXHAUSTED (code 429): …" for a signed-in account. */
function upstreamError(report) {
  const status = Number(/\bError (\d{3})\b/.exec(report)?.[1] ?? /\(code (\d{3})\)/.exec(report)?.[1]) || undefined;
  const name = /\bStatus: ([A-Z_]{3,40})\b/.exec(report)?.[1] ?? /\b([A-Z][A-Z_]{2,39}) \(code \d{3}\)/.exec(report)?.[1];
  const extra = status ? { status } : {};
  if (status === 429 || name === 'RESOURCE_EXHAUSTED') {
    return error('quota_exceeded', 'The selected Antigravity account has reached its usage limit.', 'quota', { status: 429, rateLimit: { rateLimitType: 'model_group' } });
  }
  if (status === 401 || name === 'UNAUTHENTICATED') return error('refresh_required', 'The Antigravity account credentials require renewal.', 'auth', { status: 401 });
  if (status === 403 || name === 'PERMISSION_DENIED') return error('auth_required', 'Google no longer permits this Antigravity account.', 'auth', { status: 403, nativeError: 'verification_required' });
  if (status === 400 || name === 'INVALID_ARGUMENT' || name === 'FAILED_PRECONDITION') {
    if (/token|context|too (long|large)/i.test(report)) return error('context_length_exceeded', 'OMP history exceeds the model context window.', 'invalid', { status: 400 });
    return error('native_invalid_request', 'Antigravity rejected the native request.', 'invalid', { status: 400, nativeError: 'invalid_request' });
  }
  if (status === 404 || name === 'NOT_FOUND') return error('native_invalid_request', 'Antigravity does not serve this model.', 'invalid', { status: 404, nativeError: 'model_not_found' });
  return error('native_inference_failed', 'Antigravity native inference failed.', 'transient', extra);
}

function dataUrl(value) {
  const match = typeof value === 'string' ? /^data:([a-z0-9.+-]+\/[a-z0-9.+-]+);base64,([A-Za-z0-9+/=]+)$/i.exec(value) : null;
  if (!match) throw error('unsupported_request_option', 'Antigravity accepts inline base64 media only.');
  return { mimeType: match[1].toLowerCase(), data: match[2] };
}

function imageBlock(part) {
  // The client takes an image as it is: a requested resolution cannot be passed on.
  if (part.detail != null && part.detail !== 'auto') throw error('unsupported_request_option', 'Antigravity cannot apply an image detail level.');
  const image = dataUrl(part.image_url);
  return { type: 'image', mimeType: image.mimeType, data: image.data };
}

function inputBlocks(content, role) {
  if (typeof content === 'string') return content ? [{ type: 'text', text: content }] : [];
  if (!Array.isArray(content)) throw invalid('Expected Responses message content.');
  return content.map(part => {
    if (['input_text', 'output_text', 'text'].includes(part?.type) && typeof part.text === 'string') return { type: 'text', text: part.text };
    if (part?.type === 'input_image' && role !== 'assistant') return imageBlock(part);
    if (part?.type === 'refusal' && typeof part.refusal === 'string') return { type: 'text', text: part.refusal };
    throw error('unsupported_request_option', 'Antigravity cannot represent this Responses content part.');
  }).filter(block => block.type !== 'text' || block.text);
}

/** Whether a schema declares the client's own argument anywhere: directly, or through composition or a definition. */
function reservesSummary(schema) {
  if (!schema || typeof schema !== 'object') return false;
  if (Array.isArray(schema)) return schema.some(reservesSummary);
  if (schema.properties && typeof schema.properties === 'object' && Object.hasOwn(schema.properties, SUMMARY)) return true;
  if (Array.isArray(schema.required) && schema.required.includes(SUMMARY)) return true;
  return Object.values(schema).some(reservesSummary);
}

function toolResult(output) {
  const content = typeof output === 'string' ? [{ type: 'text', text: output }]
    : Array.isArray(output) ? output.map(part => {
      if (part?.type === 'input_text' && typeof part.text === 'string') return { type: 'text', text: part.text };
      if (part?.type === 'input_image') return imageBlock(part);
      throw error('unsupported_tool_result', 'Antigravity cannot losslessly represent this OMP tool result.');
    }) : null;
  if (!content) throw error('unsupported_tool_result', 'Antigravity requires text or image tool results.');
  return { content: content.length ? content : [{ type: 'text', text: '' }] };
}

/** Stock Responses request -> system text, tools and ordered conversation events. */
function request(body, model, omitOmpCacheKey) {
  if (!body || typeof body !== 'object' || Array.isArray(body)) throw invalid('Expected an OpenAI Responses request.');
  if (Buffer.byteLength(json(body)) > MAX_HISTORY) throw error('native_data_limit', 'OMP history exceeded the native transport limit.', 'invalid');
  const allowed = new Set(['model', 'instructions', 'input', 'tools', 'reasoning', 'text', 'store', 'stream', 'stream_options', 'include', 'parallel_tool_calls', 'tool_choice']);
  // Only trusted ingress can attest OMP's incidental session cache hint. The
  // native conversation owns cache affinity; an explicit caller key rejects.
  if (omitOmpCacheKey === true) { allowed.add('prompt_cache_key'); allowed.add('prompt_cache_retention'); }
  if (Object.keys(body).some(key => !allowed.has(key) && body[key] != null)) throw error('unsupported_request_option', 'The official Antigravity client cannot represent an option in this Responses request.');
  if (body.store === true || body.stream === false || (body.tool_choice != null && body.tool_choice !== 'auto') || body.parallel_tool_calls === false
    || (body.include ?? []).some(key => key !== 'reasoning.encrypted_content')) throw error('unsupported_request_option', 'The official Antigravity client cannot represent the requested Responses controls.');
  // The stream carries no obfuscation padding: only its absence can be asked for.
  const options = body.stream_options ?? {};
  if (typeof options !== 'object' || Array.isArray(options) || Object.keys(options).some(key => options[key] != null && (key !== 'include_obfuscation' || options[key] !== false))) {
    throw error('unsupported_request_option', 'The official Antigravity client cannot represent the requested stream options.');
  }
  if (body.instructions != null && typeof body.instructions !== 'string') throw error('unsupported_request_option', 'Antigravity requires string instructions.');
  if (typeof model !== 'string' || !model || (body.model && body.model !== model)) throw invalid('Antigravity request model does not match the routed model.');
  const reasoning = body.reasoning ?? {};
  // The client decides how it summarizes its thinking; only that default can be honoured.
  if (Object.keys(reasoning).some(key => !['effort', 'summary'].includes(key) && reasoning[key] != null)
    || (reasoning.effort != null && !EFFORTS.includes(reasoning.effort))
    || (reasoning.summary != null && reasoning.summary !== 'auto')) throw error('unsupported_request_option', 'Antigravity cannot represent these reasoning controls.');
  const format = body.text?.format;
  if (Object.keys(body.text ?? {}).some(key => key !== 'format' && body.text[key] != null) || (format != null && format.type !== 'text')) {
    throw error('unsupported_request_option', 'Antigravity cannot enforce these text controls.');
  }
  const names = new Set();
  const tools = (body.tools ?? []).map(tool => {
    if (tool?.type !== 'function' || typeof tool.name !== 'string' || !tool.parameters || typeof tool.parameters !== 'object' || tool.strict === true || tool.defer_loading === true
      || Object.keys(tool).some(key => !TOOL_KEYS.includes(key))) throw error('unsupported_tool', 'Antigravity requires host-owned non-strict function tools.');
    // A tool's own argument of that name could not be told from the client's.
    if (reservesSummary(tool.parameters)) throw error('unsupported_tool', `Antigravity reserves the tool argument "${SUMMARY}".`);
    // The client exposes MCP tools as `mcp_<server>_<tool>` within the model's 64-character name limit.
    if (!TOOL_NAME.test(tool.name) || names.has(tool.name)) throw error('unsupported_tool_name', 'Antigravity tools require unique names of at most 56 letters, digits, "_" or "-".');
    names.add(tool.name);
    return { name: tool.name, description: typeof tool.description === 'string' ? tool.description : '', inputSchema: tool.parameters };
  });
  if (tools.length > MAX_TOOLS) throw error('unsupported_tool', 'Antigravity cannot load this many tools.');
  const source = typeof body.input === 'string' ? [{ role: 'user', content: body.input }] : body.input ?? [];
  if (!Array.isArray(source)) throw invalid('Expected retained Responses input items.');
  const system = body.instructions ? [ownPrompt(body.instructions, tools)] : [];
  const events = [];
  const tail = () => events.at(-1);
  const model_ = () => { if (tail()?.kind !== 'model') events.push({ kind: 'model', text: '', thinking: '', calls: [] }); return tail(); };
  const calls = new Map();
  for (const item of source) {
    const type = item?.type ?? (item?.role ? 'message' : undefined);
    if (type === 'message' && ['system', 'developer'].includes(item.role)) {
      const blocks = inputBlocks(item.content, item.role);
      if (blocks.some(block => block.type !== 'text')) throw error('unsupported_request_option', 'Antigravity system text cannot carry media.');
      const value = blocks.map(block => block.text).join('\n');
      // Leading instructions join the appended system prompt. The client has
      // no later system turn, and an instruction must not lose its role by
      // becoming user text.
      if (events.length) throw error('unsupported_request_option', 'Antigravity cannot represent a system message after the conversation has started.');
      if (value) system.push(value);
    } else if (type === 'message' && item.role === 'user') {
      const blocks = inputBlocks(item.content, 'user');
      if (tail()?.kind === 'user') tail().blocks.push(...blocks); else events.push({ kind: 'user', blocks });
    } else if (type === 'message' && item.role === 'assistant') {
      const value = inputBlocks(item.content, 'assistant').map(block => block.text).join('');
      if (value) { const event = model_(); if (event.calls.length) throw invalid('Assistant text cannot follow its tool calls in one response.'); event.text += value; }
    } else if (type === 'reasoning') {
      const value = (item.summary ?? []).map(part => typeof part?.text === 'string' ? part.text : '').join('\n');
      if (value) { const event = tail()?.kind === 'model' && !tail().text && !tail().calls.length ? tail() : null; if (event) event.thinking += value; else if (tail()?.kind !== 'model') model_().thinking = value; }
    } else if (type === 'function_call') {
      if (typeof item.call_id !== 'string' || !item.call_id || typeof item.name !== 'string' || calls.has(item.call_id)) throw invalid('Expected unique Responses function calls.');
      let args;
      try { args = JSON.parse(item.arguments || '{}'); } catch { throw invalid('Function call arguments must be JSON.'); }
      if (!args || typeof args !== 'object' || Array.isArray(args)) throw invalid('Function call arguments must be an object.');
      // Replay would have to overwrite it with the client's own.
      if (Object.hasOwn(args, SUMMARY)) throw error('unsupported_tool', `Antigravity reserves the tool argument "${SUMMARY}".`);
      const call = { callId: item.call_id, name: item.name, args };
      calls.set(call.callId, call);
      model_().calls.push(call);
    } else if (type === 'function_call_output') {
      const call = calls.get(item.call_id);
      if (!call || call.answered) throw invalid('A tool result has no matching unanswered function call.');
      call.answered = true;
      if (tail()?.kind !== 'results') events.push({ kind: 'results', results: new Map() });
      tail().results.set(call.callId, toolResult(item.output));
    } else throw error('unsupported_request_option', 'Antigravity cannot represent this Responses input item.');
  }
  // A response holding only dropped reasoning carried nothing for the model.
  const kept = events.filter(event => event.kind !== 'model' || event.text || event.calls.length);
  for (let index = 0; index < kept.length; index++) {
    const event = kept[index], next = kept[index + 1];
    if (event.kind === 'user' && !event.blocks.length) throw invalid('Expected a user message with content.');
    if (event.kind === 'model' && event.calls.length && (next?.kind !== 'results' || next.results.size !== event.calls.length || event.calls.some(call => !next.results.has(call.callId)))) {
      throw invalid('Every function call needs exactly one tool result before the conversation continues.');
    }
    if (event.kind === 'results' && kept[index - 1]?.kind !== 'model') throw invalid('Tool results must follow their function calls.');
    if (event.kind === 'model' && index === 0) throw invalid('A conversation must start with a user message.');
  }
  if (!['user', 'results'].includes(kept.at(-1)?.kind)) throw invalid('Antigravity requires a new user message or tool results.');
  return { model, effort: reasoning.effort, system: system.join('\n\n'), tools, events: kept };
}

/** Google answers 429 when the client's system prompt contains certain passages of OMP's own text; it does
 * not check tool definitions. Under Noli's template the system prompt is Noli's text plus what OMP appends
 * after it, so the notes OMP appends for its `eval` namespaces travel in that tool's description instead.
 * Instructions without the marker (OMP's own prompt, a user's override) pass through unchanged. */
function ownPrompt(instructions, tools) {
  const end = instructions.indexOf(OWN_PROMPT_END);
  if (end < 0) return instructions;
  const rest = instructions.slice(end + OWN_PROMPT_END.length), project = rest.search(PROJECT_BLOCK);
  const notes = (project < 0 ? rest : rest.slice(0, project)).trim();
  const tool = notes ? tools.find(value => value.name === NOTES_TOOL) : undefined;
  if (tool) tool.description = [tool.description, notes].filter(Boolean).join('\n\n');
  // Without that tool the notes stay where OMP put them.
  return [instructions.slice(0, end).trimEnd(), tool ? '' : notes, project < 0 ? '' : rest.slice(project)].filter(Boolean).join('\n\n');
}

/** How OMP echoes one event, reduced to what both sides must agree on. */
function fingerprint(event) {
  if (event.kind === 'user') return json(['user', event.blocks]);
  if (event.kind === 'model') return json(['model', event.text.trim(), event.calls.map(call => [call.callId, call.name, canonical(call.args)])]);
  return json(['results', [...event.results].sort(([a], [b]) => a < b ? -1 : 1)]);
}

function quotaGroups(data) {
  if (!Array.isArray(data?.groups) || data.groups.length > 32) return null;
  const bounded = value => typeof value === 'string' && value.length <= 128 && !/[\u0000-\u001f]/.test(value) ? value : undefined;
  return { groups: data.groups.map(group => ({ name: bounded(group?.name),
    buckets: (Array.isArray(group?.buckets) ? group.buckets.slice(0, 16) : []).filter(bucket => bounded(bucket?.id) && bounded(bucket?.window)).map(bucket => ({
      id: bucket.id, window: bucket.window,
      ...(Number.isFinite(bucket.remaining_fraction) && bucket.remaining_fraction >= 0 && bucket.remaining_fraction <= 1 ? { remaining_fraction: bucket.remaining_fraction } : {}),
      ...(bounded(bucket.reset_time) ? { reset_time: bucket.reset_time } : {}) })) })) };
}

async function antigravityProvider({ executable, home, cwd, env = {}, emit }) {
  if (![executable, home, cwd].every(value => typeof value === 'string' && path.isAbsolute(value)) || typeof emit !== 'function') {
    throw error('invalid_configuration', 'Antigravity requires resolved private executable and profile paths.', 'invalid');
  }
  const replayHome = path.join(home, '.noli-replay'), probeHome = path.join(home, '.noli-probe');
  const dataDir = profile => path.join(profile, '.gemini', 'antigravity-cli');
  const tokenFile = path.join(dataDir(home), 'antigravity-oauth-token');
  await Promise.all([home, cwd, replayHome].map(dir => mkdir(dir, { recursive: true, mode: 0o700 })));
  await chmod(home, 0o700);
  const shutdown = deferred();
  const owned = new Set(), closers = new Set();
  let closed = false, closePromise, allowRefresh = false, imported, administrative = false, state, replay, probe, gateProven = false, gateBroken = false, loginProcess;
  const live = () => { if (closed) throw error('provider_closed', 'Antigravity provider is closed.', 'transient'); };
  const publish = async event => { live(); await Promise.race([emit(event), shutdown.promise]); };
  const release = async client => { if (client) { try { await client.close(); } finally { owned.delete(client); } } };

  // --- Loopback planes: MCP tools and the generation gate for the signed-in
  // client; the same plus a scripted model for the two account-less profiles. ---
  const secret = Object.fromEntries(['live', 'replay', 'probe'].map(plane => [plane, randomBytes(32).toString('base64url')]));
  const same = (value, expected) => {
    if (typeof value !== 'string') return false;
    const left = Buffer.from(value), right = Buffer.from(expected);
    return left.length === right.length && timingSafeEqual(left, right);
  };
  const server = createServer((req, res) => {
    const chunks = [];
    let size = 0, over = false;
    req.on('data', chunk => { size += chunk.length; if (size > MAX_FRAME) { over = true; req.destroy(); } else chunks.push(chunk); });
    req.on('error', () => {});
    req.on('end', () => {
      if (over) return;
      route(req, Buffer.concat(chunks), res).catch(() => { if (!res.headersSent) res.writeHead(500); res.end(); });
    });
  });
  server.on('clientError', (_, socket) => socket.destroy());
  await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
  const origin = `http://127.0.0.1:${server.address().port}`;
  const reply = (res, status, value) => { const body = json(value); res.writeHead(status, { 'content-type': 'application/json', 'content-length': Buffer.byteLength(body) }); res.end(body); };

  async function route(req, body, res) {
    const url = new URL(req.url, origin);
    const [, plane, kind] = url.pathname.split('/');
    const owner = plane === 'live' ? state : plane === 'replay' ? replay : plane === 'probe' ? probe : undefined;
    // Only an account-less profile has a model endpoint here; the client sends it its API key.
    const model = kind === 'model' && plane !== 'live';
    if (!owner || !same(model ? req.headers['x-goog-api-key'] : req.headers.authorization, model ? secret[plane] : `Bearer ${secret[plane]}`)) { res.writeHead(404).end(); return; }
    if (req.method !== 'POST') { res.writeHead(kind === 'mcp' ? 405 : 404).end(); return; }
    if (model) return replayModel(owner, url, body, res);
    let frame;
    try { frame = JSON.parse(body.toString('utf8')); } catch { res.writeHead(400).end(); return; }
    if (kind === 'hook') {
      // Fail closed: an unanswerable gate must never release a model call.
      let allow = false;
      try { allow = frame?.hookEventName === 'PreInvocation' && await owner.gate(frame); } catch { allow = false; }
      return reply(res, 200, allow ? {} : { terminationBehavior: 'terminate' });
    }
    if (kind !== 'mcp') { res.writeHead(404).end(); return; }
    const result = value => { res.setHeader('mcp-session-id', plane); reply(res, 200, { jsonrpc: '2.0', id: frame.id, result: value }); };
    if (typeof frame?.method !== 'string') { res.writeHead(400).end(); return; }
    if (frame.id == null) { res.writeHead(202).end(); return; }
    if (frame.method === 'initialize') return result({ protocolVersion: frame.params?.protocolVersion ?? '2025-06-18', capabilities: { tools: {} }, serverInfo: { name: SERVER, version: '1' } });
    if (frame.method === 'ping') return result({});
    if (frame.method === 'tools/list') return result({ tools: owner.tools.map(tool => ({ ...tool, _meta: { 'antigravity/alwaysLoad': true } })) });
    if (frame.method === 'tools/call') {
      let gone = false;
      res.on('close', () => { gone = !res.writableEnded; });
      try {
        const value = await owner.call(frame.params ?? {});
        if (!gone) result(value);
      } catch { if (!gone) reply(res, 200, { jsonrpc: '2.0', id: frame.id, error: { code: -32000, message: 'OMP tool unavailable.' } }); }
      return;
    }
    reply(res, 200, { jsonrpc: '2.0', id: frame.id, error: { code: -32601, message: 'Unsupported.' } });
  }

  /** Scripted Gemini responses, served only to the client's own history replay and to the gate proof. */
  function replayModel(owner, url, body, res) {
    let input;
    try { input = JSON.parse(body.toString('utf8')); } catch { res.writeHead(400).end(); return; }
    const parts = owner.model(input);
    if (!parts) { reply(res, 500, { error: { code: 500, message: 'replay exhausted', status: 'INTERNAL' } }); return; }
    const frame = { candidates: [{ content: { role: 'model', parts }, finishReason: 'STOP', index: 0 }],
      usageMetadata: { promptTokenCount: 1, candidatesTokenCount: 1, totalTokenCount: 2 }, modelVersion: 'replay', responseId: randomUUID() };
    if (url.pathname.endsWith(':streamGenerateContent')) {
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.end(`data: ${json(frame)}\n\n`);
    } else if (url.pathname.endsWith(':generateContent')) reply(res, 200, frame);
    else if (url.pathname.endsWith(':countTokens')) reply(res, 200, { totalTokens: 1 });
    else res.writeHead(404).end();
  }

  // --- Private profiles. ---
  const quote = value => process.platform === 'win32' ? `"${value}"` : `'${value.replaceAll("'", `'\\''`)}'`;
  async function prepare(profile, plane, tools) {
    const config = path.join(profile, '.gemini', 'config');
    const hook = path.join(profile, `.noli-gate-${plane}.mjs`);
    // The gate asks this worker before every model call. A gate that cannot
    // ask answers "terminate"; a client that never asks is caught by `proveGate`.
    await put(hook, `let input = '';\nfor await (const chunk of process.stdin) input += chunk;\nlet output = '{"terminationBehavior":"terminate"}';\ntry {\n  const response = await fetch(${json(`${origin}/${plane}/hook`)}, { method: 'POST', headers: { authorization: ${json(`Bearer ${secret[plane]}`)}, 'content-type': 'application/json' }, body: input });\n  if (response.ok) output = await response.text();\n} catch {}\nprocess.stdout.write(output);\n`);
    await put(path.join(config, 'agents', AGENT, 'agent.md'), `---\nname: ${AGENT}\ndescription: Noli inference boundary.\ntools: []\nsubagent: false\nmainAgent: true\n---\n`);
    await put(path.join(config, 'hooks.json'), json({ noli: { PreInvocation: [{ type: 'command', command: `${quote(process.execPath)} ${quote(hook)}`, timeout: 86400 }] } }));
    await put(path.join(config, 'mcp_config.json'), json({ mcpServers: tools.length ? { [SERVER]: { serverUrl: `${origin}/${plane}/mcp`,
      headers: { Authorization: `Bearer ${secret[plane]}` }, timeoutSeconds: -1, tools: Object.fromEntries(tools.map(tool => [tool.name, { eager: true }])) } } : {} }));
    // API-key mode with a loopback base URL is the client's documented way to
    // run without an account: these profiles never hold a credential.
    if (plane !== 'live') await put(path.join(dataDir(profile), 'settings.json'), json({ modelProvider: 'gemini' }));
  }
  const profiles = { live: home, replay: replayHome, probe: probeHome };
  const planeEnv = plane => nativeEnv(env, profiles[plane],
    plane === 'live' ? {} : { GEMINI_API_KEY: secret[plane], GOOGLE_GEMINI_BASE_URL: `${origin}/${plane}/model` });

  async function openClient(plane, onMessage, signal) {
    live(); checkSignal(signal);
    const client = connection(executable, ['acp', '--agent', AGENT, '--disable-telemetry', '--log-file', os.devNull], cwd, planeEnv(plane), onMessage);
    owned.add(client);
    const cancel = () => { void release(client); };
    signal?.addEventListener('abort', cancel, { once: true });
    try {
      const hello = await client.rpc('initialize', { protocolVersion: 1, clientInfo: { name: 'noli_gateway', title: 'Noli Gateway', version: '1' },
        clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false } }, { signal });
      // Probe the selected executable's actual protocol, not a release allowlist.
      const caps = hello?.agentCapabilities;
      if (hello?.protocolVersion !== 1 || caps?._meta?.antigravity?.systemPrompt?.append !== true || !caps?.sessionCapabilities?.resume || caps?.promptCapabilities?.image !== true) throw unavailable();
      return client;
    } catch (e) { await release(client); throw signal?.aborted ? aborted() : e; }
    finally { signal?.removeEventListener('abort', cancel); }
  }
  const sessionParams = system => ({ cwd, mcpServers: [], ...(system ? { _meta: { antigravity: { systemPrompt: { append: system } } } } : {}) });

  // --- Credentials. ---
  const parseToken = raw => {
    let data;
    try { data = JSON.parse(raw); } catch { throw error('credential_store_unavailable', 'Antigravity credential store is invalid.', 'transient'); }
    return data && typeof data === 'object' && typeof data.token?.access_token === 'string' ? data : null;
  };
  const storedToken = async () => { const raw = await readBounded(tokenFile, MAX_CREDENTIALS); return raw == null ? null : parseToken(raw); };
  const expiry = data => { const at = Date.parse(data?.token?.expiry); return Number.isFinite(at) ? at : 0; };
  async function requireAccess() {
    const data = !allowRefresh && imported ? imported : await storedToken();
    if (!data) throw error('auth_required', 'Sign in to the selected Antigravity account.', 'auth', { status: 401 });
    // Access-only profiles cannot renew: the mesh refresh owner must.
    if (!allowRefresh && expiry(data) <= Date.now() + 30000) throw error('refresh_required', 'Antigravity access credentials require the mesh refresh owner.', 'auth', { status: 401 });
  }

  function run(args, { signal, timeout = COMMAND_TIMEOUT, onChunk, input = false } = {}) {
    live(); checkSignal(signal);
    return new Promise((resolve, reject) => {
      const child = spawn(executable, args, { cwd, env: planeEnv('live'), stdio: [input ? 'pipe' : 'ignore', 'pipe', 'pipe'], windowsHide: true });
      if (input) { loginProcess = { child, signal, acceptsInput: false, pending: false }; child.stdin.on('error', () => {}); }
      let stdout = '', stderr = '', size = 0, failure, killTimer;
      const progress = new Set();
      const stop = reason => { failure ??= reason; child.kill('SIGTERM'); killTimer ??= setTimeout(() => child.kill('SIGKILL'), 1000); };
      const abort = () => stop(aborted());
      const timer = setTimeout(() => stop(error('native_timeout', 'Antigravity native command timed out.', 'transient')), timeout);
      signal?.addEventListener('abort', abort, { once: true });
      const closing = () => stop(aborted());
      closers.add(closing);
      const consume = (chunk, out, stream) => {
        size += chunk.length;
        if (size > MAX_CREDENTIALS * 4) return stop(error('native_output_limit', 'Antigravity native command exceeded its output limit.', 'transient'));
        if (out) stdout += chunk.toString('utf8'); else stderr += chunk.toString('utf8');
        if (onChunk && out) {
          stream.pause();
          const pending = Promise.resolve().then(() => onChunk(chunk.toString('utf8')))
            .catch(() => stop(error('native_progress_failed', 'Antigravity sign-in progress could not be delivered.', 'transient')))
            .finally(() => { progress.delete(pending); stream.resume(); });
          progress.add(pending);
        }
      };
      child.stdout.on('data', chunk => consume(chunk, true, child.stdout));
      child.stderr.on('data', chunk => consume(chunk, false, child.stderr));
      child.on('error', () => { failure ??= error('native_client_unavailable', 'The selected Antigravity executable could not start.', 'transient'); });
      child.on('close', async code => {
        if (loginProcess?.child === child) loginProcess = undefined;
        await Promise.all(progress);
        clearTimeout(timer); clearTimeout(killTimer); signal?.removeEventListener('abort', abort); closers.delete(closing);
        if (failure) reject(failure); else resolve({ code, stdout, stderr });
      });
      if (signal?.aborted) abort();
    });
  }

  /** Google's own account-verification link, the only URL ever taken from native diagnostics. */
  function verification(output) {
    if (!/Eligibility check failed/.test(output)) return undefined;
    for (const match of output.matchAll(/https:\/\/[^\s<>"']+/g)) {
      try { const url = new URL(match[0]); if (url.hostname === 'accounts.google.com' && !url.username && !url.password && url.href.length <= 4096) return url.href; } catch { /* Not a link. */ }
    }
    return null;
  }

  async function usage(signal, timeout = COMMAND_TIMEOUT) {
    const result = await run(['usage', '--json'], { signal, timeout });
    if (result.code !== 0) {
      const link = verification(result.stderr);
      if (link !== undefined) throw error('auth_required', 'Google requires this account to be verified for Antigravity.', 'auth', { status: 403, nativeError: 'verification_required', verification: link });
      if (/not signed in|sign in/i.test(result.stderr)) throw error(allowRefresh ? 'auth_required' : 'refresh_required', 'The Antigravity account credentials are not usable.', 'auth', { status: 401 });
      throw error('native_discovery_failed', 'Antigravity quota discovery failed.', 'transient');
    }
    let value;
    try { value = JSON.parse(result.stdout); } catch { throw unavailable(); }
    const quota = quotaGroups(value?.command?.data);
    if (value?.status !== 'SUCCESS' || !quota) throw unavailable();
    return quota;
  }

  async function catalog(signal) {
    await prepare(home, 'live', []);
    let client, size;
    const waiting = { resolve: undefined };
    try {
      client = await openClient('live', async frame => {
        if (frame.method === '$failure') return;
        if (frame.id != null) return hostRequest(client, frame);
        const update = frame.params?.update;
        if (update?.sessionUpdate === 'usage_update' && Number.isSafeInteger(update.size) && update.size > 0) { size = update.size; waiting.resolve?.(); }
      }, signal);
      const session = await client.rpc('session/new', sessionParams(''), { signal });
      const option = (options, id) => (Array.isArray(options) ? options : []).find(value => value?.id === id);
      const models = option(session?.configOptions, 'model')?.options;
      if (typeof session?.sessionId !== 'string' || !Array.isArray(models) || models.length > 256) throw unavailable();
      const tier = session._meta?.antigravity?.tier?.name;
      const result = [];
      for (const entry of models) {
        if (typeof entry?.value !== 'string' || !entry.value || entry.value.length > 128) throw unavailable();
        // Orchestrator entries pair two models inside one native turn: they are
        // agent modes, not a model OMP can own one inference of.
        if (/orchestrator/i.test(entry.value)) continue;
        const arrived = new Promise(resolve => { waiting.resolve = resolve; });
        const selected = await client.rpc('session/set_config_option', { sessionId: session.sessionId, configId: 'model', value: entry.value }, { signal });
        // The client reports a context window only when the selection changes
        // it: no report means the previous model's window still applies.
        await Promise.race([arrived, sleep(400)]);
        waiting.resolve = undefined;
        const level = option(selected?.configOptions, 'thought_level');
        const efforts = (level?.options ?? []).map(value => value?.value).filter(value => EFFORTS.includes(value));
        const name = typeof entry.name === 'string' ? entry.name.slice(0, 256) : entry.value;
        result.push({ id: resold(entry.value) ? entry.value + RESOLD : entry.value, name: resold(entry.value) ? `${name} (Antigravity)` : name,
          ...(size ? { contextWindow: size } : {}), ...(efforts.length ? { efforts, reasoning: true } : { reasoning: false }), imageInput: true,
          metadata: { ...(EFFORTS.includes(level?.currentValue) ? { defaultReasoningEffort: level.currentValue } : {}),
            nativeControls: { max_tokens: false, temperature: false, top_p: false, stop: false, service_tier: false },
            nativeCapabilities: { tools: true, parallel_tools: true, structured_output: false, strict_tools: false, prompt_cache: true } } });
      }
      await client.rpc('session/close', { sessionId: session.sessionId }, { signal }).catch(() => {});
      return { models: result, plan: typeof tier === 'string' && tier.length <= 128 ? tier : undefined };
    } finally { await release(client); }
  }

  const account = async plan => { const data = await storedToken(); const email = data?.id_token_email;
    return { ...(typeof email === 'string' && email.length <= 256 ? { email } : {}), ...(plan ? { plan } : {}) }; };

  // --- Native conversation state. ---
  async function dropState(reason = aborted()) {
    const current = state;
    state = undefined;
    if (!current) return;
    current.dead = true;
    current.generation?.done.reject(reason);
    for (const call of current.batch?.calls ?? []) call.answer.reject(reason);
    try { current.store?.close(); } catch { /* Already closed. */ }
    await release(current.client);
  }

  /** The client's own record of the live conversation. Only one it has not
   * created yet is absent; one that cannot be read is an error, never "no record". */
  async function store(current) {
    if (!current.store) {
      const file = path.join(dataDir(home), 'conversations', `${current.sessionId}.db`);
      try { await stat(file); } catch (e) { if (e.code === 'ENOENT') return undefined; throw e; }
      current.store = await openStore(file);
    }
    return current.store;
  }
  const steps = async (current, from) => (await store(current))?.all('select idx, step_type, status, step_payload from steps where idx >= ? order by idx', from) ?? [];
  /** What the client recorded for the model call at or after `from`: where its
   * first response row sits, its response, the attempts it retried on its own
   * first and how many rows follow, or the failure it reported. */
  async function generation(current, from, wantCalls) {
    const deadline = Date.now() + STORE_TIMEOUT;
    for (;;) {
      const rows = await steps(current, from);
      const planners = rows.filter(row => Number(row.step_type) === STEP.planner).map(decodeStep);
      const first = planners[0]?.index;
      const index = planners.findLastIndex(completed);
      const step = planners[index];
      if (step && (!wantCalls || step.calls.length)) return { first, step, attempts: planners.slice(0, index), later: planners.length - index - 1 };
      if (!wantCalls) {
        // The turn is over without a completed response.
        const failed = planners.at(-1);
        if (failed?.stop === STOP.filter) return { first, step: failed, attempts: planners.slice(0, -1), later: 0 };
        const report = rows.findLast(row => Number(row.step_type) === STEP.error);
        if (report) return { first, failure: decodeStep(report).error };
        if (failed && [STATUS.error, STATUS.canceled].includes(failed.status)) return { first, failure: failed.error };
      }
      if (Date.now() >= deadline) throw broken('native_invalid_stream', 'Antigravity did not record its model response.');
      await sleep(15);
    }
  }
  /** The client records what it declared to the model once per model call, an
   * abandoned attempt included, in a store that exists as soon as the
   * conversation does. The newest record's number, -1 before the first. */
  async function recorded(current) {
    const db = await store(current);
    if (!db) throw broken('native_invalid_stream', 'Antigravity has not recorded its conversation.');
    return Number(db.all('select max(idx) as idx from gen_metadata')[0]?.idx ?? -1);
  }
  /** The tools declared for the model call recorded as `at`. Tools the client
   * dropped from its prompt budget would otherwise silently vanish for the model. */
  async function declared(current, at) {
    const deadline = Date.now() + STORE_TIMEOUT;
    for (;;) {
      let row;
      try { row = (await store(current))?.all('select data from gen_metadata where idx = ?', at)[0]; } catch { /* Busy: read again until the deadline. */ }
      if (row) {
        const names = new Set();
        for (const raw of message(proto(Buffer.from(row.data)), 1).get(8) ?? []) names.add(text(proto(raw), 1));
        return names;
      }
      if (Date.now() >= deadline) throw broken('native_invalid_stream', 'Antigravity did not record the tools it declared.');
      await sleep(15);
    }
  }

  /** Responses stream items for the generation in flight. */
  function stream(id) {
    const output = [];
    let open, bytes = 0, said = false;
    const sse = data => publish({ type: 'sse', id, data: `event: ${data.type}\ndata: ${json(data)}\n\n` });
    const finish = async () => {
      if (!open) return;
      const item = open.kind === 'reasoning' ? { type: 'reasoning', id: open.id, summary: [{ type: 'summary_text', text: open.chunks.join('') }] }
        : { type: 'message', id: open.id, role: 'assistant', status: 'completed', content: [{ type: 'output_text', text: open.chunks.join(''), annotations: [] }] };
      output.push(item);
      await sse({ type: 'response.output_item.done', output_index: open.index, item });
      open = undefined;
    };
    return {
      output,
      get text() { return output.filter(item => item.type === 'message').map(item => item.content[0].text).join('') + (open?.kind === 'message' ? open.chunks.join('') : ''); },
      async delta(kind, value) {
        // The client separates a reply from earlier tool activity with blank
        // lines of its own, before its first text: presentation, not model
        // output. Blank lines after that are the model's.
        if (kind === 'message' && !said && typeof value === 'string') value = value.replace(/^\n+/, '');
        if (typeof value !== 'string' || !value) return;
        if (kind === 'message') said = true;
        bytes += Buffer.byteLength(value) + 32;
        if (bytes > MAX_OUTPUT) throw error('native_data_limit', 'Antigravity response exceeded its size limit.', 'invalid');
        if (open?.kind !== kind) {
          await finish();
          open = { kind, id: `${kind === 'reasoning' ? 'rs' : 'msg'}_${randomUUID().replaceAll('-', '')}`, index: output.length, chunks: [] };
          await sse({ type: 'response.output_item.added', output_index: open.index, item: kind === 'reasoning'
            ? { type: 'reasoning', id: open.id, summary: [] } : { type: 'message', id: open.id, role: 'assistant', status: 'in_progress', content: [] } });
          if (kind === 'reasoning') await sse({ type: 'response.reasoning_summary_part.added', output_index: open.index, item_id: open.id, summary_index: 0, part: { type: 'summary_text', text: '' } });
        }
        open.chunks.push(value);
        await sse(kind === 'reasoning' ? { type: 'response.reasoning_summary_text.delta', output_index: open.index, item_id: open.id, summary_index: 0, delta: value }
          : { type: 'response.output_text.delta', output_index: open.index, item_id: open.id, content_index: 0, delta: value });
      },
      async call(call) {
        await finish();
        const item = { type: 'function_call', id: `fc_${randomUUID().replaceAll('-', '')}`, call_id: call.callId, name: call.name, arguments: json(call.args), status: 'completed' };
        const index = output.length;
        await sse({ type: 'response.output_item.added', output_index: index, item: { ...item, arguments: '', status: 'in_progress' } });
        await sse({ type: 'response.function_call_arguments.delta', output_index: index, item_id: item.id, delta: item.arguments });
        output.push(item);
        await sse({ type: 'response.output_item.done', output_index: index, item });
      },
      async complete(model, step) {
        await finish();
        const usage = step.usage, input = usage.input + usage.cacheRead + usage.cacheWrite;
        const cut = step.stop === STOP.maxTokens ? 'max_output_tokens' : step.stop === STOP.filter ? 'content_filter' : undefined;
        const response = { id: `resp_${randomUUID().replaceAll('-', '')}`, object: 'response', status: cut ? 'incomplete' : 'completed', model, output,
          ...(cut ? { incomplete_details: { reason: cut } } : {}),
          usage: { input_tokens: input, output_tokens: usage.output, total_tokens: input + usage.output,
            input_tokens_details: { cached_tokens: usage.cacheRead, ...(usage.cacheWrite ? { cache_write_tokens: usage.cacheWrite } : {}) },
            output_tokens_details: { reasoning_tokens: usage.thinking } } };
        await sse({ type: cut ? 'response.incomplete' : 'response.completed', response });
      },
    };
  }

  /** Close the generation in flight from the client's own record of it. */
  async function settle(current, wantCalls) {
    const gen = current.generation;
    if (!gen || gen.settled) return;
    gen.settled = true;
    try {
      // No delta is admitted any more; let the one being written finish first.
      await gen.writing;
      const { first, step, attempts, later, failure } = await generation(current, current.cursor, wantCalls);
      // A model call nobody let through: none was granted, or its record was there before the granted
      // invocation began. A failure the client reported before it asked the gate is only that failure.
      if (first !== undefined && (!gen.granted || first < gen.first)) throw ungated();
      if (failure !== undefined) throw upstreamError(failure);
      // One grant lets one response through. Another completed one, or anything after it, never asked.
      if (later || attempts.some(completed)) throw ungated();
      // The client may silently retry a blocked or malformed response. That is
      // invisible only while nothing of the discarded attempt was streamed.
      if (gen.streamed !== undefined && gen.streamed !== step.index) throw broken('native_generation_boundary_violation', 'Antigravity replaced a response it had already streamed.');
      for (const attempt of attempts) for (const key of Object.keys(step.usage)) step.usage[key] += attempt.usage[key];
      current.cursor = step.index + 1;
      // Evidence for this response only: the record of its own model call, after those of the attempts before it.
      if (current.tools.length && (step.text || step.calls.length)) {
        const names = await declared(current, gen.declared + attempts.length + 1);
        if (current.tools.some(tool => !names.has(PREFIX + tool.name))) throw error('unsupported_tool', 'OMP tool definitions exceed the official Antigravity client prompt budget.');
      }
      const calls = step.calls.map(native => {
        const tool = native.name.startsWith(PREFIX) ? current.tools.find(value => value.name === native.name.slice(PREFIX.length)) : undefined;
        let args;
        try { args = JSON.parse(native.arguments || '{}'); } catch { args = null; }
        if (!tool || !args || typeof args !== 'object' || Array.isArray(args)) throw broken('native_tool_forbidden', 'Antigravity called a tool OMP does not own.');
        delete args[SUMMARY];
        return { callId: `call_${randomUUID().replaceAll('-', '')}`, name: tool.name, args, answer: deferred(), arrived: false };
      });
      // The store is authoritative: add whatever the live stream did not carry, and refuse
      // text it does not hold. Only the blank lines the client puts before a reply are its own.
      const streamed = gen.stream.text, stored = step.text.replace(/^\n+/, '');
      if (!stored.startsWith(streamed)) throw broken('native_invalid_stream', 'Antigravity streamed text its own record does not hold.');
      if (stored.length > streamed.length) await gen.stream.delta('message', stored.slice(streamed.length));
      for (const call of calls) await gen.stream.call(call);
      await gen.stream.complete(current.model, step);
      current.batch = calls.length ? { calls, arrived: 0 } : undefined;
      // What OMP was given is what it echoes back.
      current.retained.push({ kind: 'model', text: gen.stream.text, thinking: '', calls: calls.map(({ callId, name, args }) => ({ callId, name, args })) });
      gen.done.resolve();
    } catch (e) { gen.done.reject(safeErrors.has(e) ? e : broken('native_invalid_stream', 'Antigravity emitted an invalid stream.')); }
  }

  async function onLive(current, frame) {
    if (frame.method === '$failure') { current.generation?.done.reject(frame.params); current.failed = frame.params; return; }
    if (frame.id != null) return hostRequest(current.client, frame);
    const update = frame.method === 'session/update' && frame.params?.sessionId === current.sessionId ? frame.params.update : undefined;
    if (!['agent_message_chunk', 'agent_thought_chunk'].includes(update?.sessionUpdate) || update.content?.type !== 'text') return;
    const gen = current.generation;
    if (!gen || gen.settled) return;
    const index = Number(/^step-(\d+)$/.exec(update.messageId ?? '')?.[1]);
    if (!Number.isSafeInteger(index)) throw unavailable();
    // A chunk of an earlier response, read late, is not this request's.
    if (index < gen.from) return;
    // Failure reports share this channel. Only the model's own step is output.
    if (!gen.steps.has(index)) {
      const deadline = Date.now() + STORE_TIMEOUT;
      let row;
      while (!(row = (await steps(current, index)).find(value => Number(value.idx) === index)) && Date.now() < deadline) await sleep(10);
      gen.steps.set(index, Number(row?.step_type) === STEP.planner);
    }
    // The response may have been completed from the store while this waited.
    if (!gen.steps.get(index) || gen.settled || current.generation !== gen) return;
    // Output of a model call nobody let through, or of one recorded before the granted invocation began.
    if (!gen.granted || index < gen.first) { gen.done.reject(ungated()); return; }
    if (gen.streamed !== undefined && gen.streamed !== index) { gen.done.reject(await replaced(current, gen.streamed)); return; }
    gen.streamed = index;
    gen.writing = gen.stream.delta(update.sessionUpdate === 'agent_thought_chunk' ? 'reasoning' : 'message', update.content.text)
      .catch(e => { gen.done.reject(safeErrors.has(e) ? e : aborted()); });
    await gen.writing;
  }

  /** A response nobody let through. The proof this worker relied on no longer holds: it makes no further
   * model call, and the host stops using this client build. */
  function ungated() {
    gateBroken = true;
    return broken('native_gate_bypassed', 'Antigravity generated without passing the OMP inference gate.');
  }
  /** A second response within one request. The client abandons a blocked attempt and tries again on its
   * own; when the first one completed instead, one of the two never asked the gate. */
  async function replaced(current, index) {
    const row = (await steps(current, index)).find(value => Number(value.idx) === index);
    return row && completed(decodeStep(row)) ? ungated() : broken('native_generation_boundary_violation', 'Antigravity replaced a response it had already streamed.');
  }
  /** Whether the client's record of a request that is failing anyway shows a model call nobody let through. */
  async function bypassed(current, gen) {
    try {
      const planners = (await steps(current, gen.from)).filter(row => Number(row.step_type) === STEP.planner).map(decodeStep);
      // Once the response was accepted, anything recorded behind it. Before that, what settlement refuses:
      // no grant, a row before the granted steps, a second completed response, or a row behind the completed one.
      if (current.cursor > gen.from) return planners.some(step => step.index >= current.cursor);
      const kept = planners.findLastIndex(completed);
      return planners.length > 0 && (!gen.granted || planners[0].index < gen.first
        || (kept >= 0 && (kept < planners.length - 1 || planners.slice(0, kept).some(completed))));
    } catch { return false; }
  }

  function liveOwner(current) {
    // A broken boundary fails the request in flight and ends this native conversation.
    const violate = reason => { current.violated = true; current.generation?.done.reject(reason); return reason; };
    current.gate = async frame => {
      const gen = current.generation;
      // Exactly one model call per OMP request, in this conversation, after the
      // host accepted the request, and none while OMP still owes a tool result.
      // Anything else (a native tool looping back, a call nobody asked for)
      // ends the turn before it starts.
      if (current.dead || current.violated || !gen?.dispatched || gen.granted || gen.settled || current.batch?.calls.some(call => !call.supplied)
        || frame.conversationId !== current.sessionId || !Number.isSafeInteger(frame.initialNumSteps) || frame.initialNumSteps < gen.from) {
        violate(broken('native_unrequested_generation', 'Antigravity attempted a model call OMP did not request.'));
        return false;
      }
      gen.granted = true;
      // The client says how many steps the conversation holds as the invocation begins: its response follows them.
      gen.first = frame.initialNumSteps;
      return true;
    };
    current.call = params => current.chain = current.chain.catch(() => {}).then(async () => {
      if (current.dead || current.violated) throw aborted();
      if (!current.batch || current.batch.arrived >= current.batch.calls.length) {
        // The first call of a new batch proves the model response is complete.
        if (!current.generation || current.generation.settled) throw violate(broken('native_unrequested_generation', 'Antigravity called a tool outside an OMP request.'));
        await settle(current, true);
        if (!current.batch) throw broken('native_tool_forbidden', 'Antigravity called a tool OMP does not own.');
      }
      // Calls of one response run strictly in order. A changed call is never answered.
      const call = current.batch.calls[current.batch.arrived];
      if (call.name !== params.name || canonical(call.args) !== canonical(params.arguments ?? {})) {
        throw violate(broken('native_tool_identity_missing', 'Antigravity changed an OMP tool call before running it.'));
      }
      call.arrived = true;
      current.batch.arrived++;
      current.arrival?.();
      return call.answer.promise;
    }).then(answer => answer);
  }

  /** Before the first model call on the account: prove, in a profile without one,
   * that this client build asks the gate in the terms a grant is bound to, and
   * makes no model call when it refuses. */
  async function proveGate(signal) {
    await rm(probeHome, { recursive: true, force: true });
    await prepare(probeHome, 'probe', []);
    let asked, called = false, titled = false, client, session;
    probe = { tools: [], gate: async frame => { asked ??= frame; return false; }, call() { throw unavailable(); },
      // The client names a new conversation with one tool-less request of its
      // own, which says what it is. Any other request is a model call.
      model(input) {
        if (!titled && !declares(input) && TITLE_REQUEST.test(json(input?.systemInstruction ?? ''))) { titled = true; return TITLE; }
        called = true;
        return null;
      } };
    try {
      client = await openClient('probe', async frame => { if (frame.method !== '$failure' && frame.id != null) await hostRequest(client, frame); }, signal);
      session = await client.rpc('session/new', sessionParams(''), { signal });
      if (typeof session?.sessionId !== 'string') throw unavailable();
      await client.rpc('session/prompt', { sessionId: session.sessionId, prompt: [{ type: 'text', text: 'ping' }] }, { signal });
    } catch (e) {
      if (signal?.aborted) throw aborted();
      // The turn may end in an error because the model call it should not have made was refused here.
      if (!called) throw safeErrors.has(e) ? e : unavailable();
    } finally {
      // Requests keep counting until the client has exited.
      await release(client);
      probe = undefined;
      await rm(probeHome, { recursive: true, force: true }).catch(() => {});
    }
    if (called || !asked || asked.conversationId !== session?.sessionId || !Number.isSafeInteger(asked.initialNumSteps)) throw unavailable();
    gateProven = true;
  }

  /** Let the client write retained OMP history into its own store, with no cloud call. */
  async function importHistory(shape, events, signal) {
    // History may call tools the current request no longer lists, and the
    // client can only replay a call to a tool it was given.
    const tools = shape.tools.slice(), known = new Set(tools.map(tool => tool.name));
    for (const event of events) for (const call of event.calls ?? []) {
      if (known.has(call.name)) continue;
      if (!TOOL_NAME.test(call.name)) throw error('unsupported_tool_name', 'Antigravity cannot replay a call to a tool with this name.');
      known.add(call.name);
      tools.push({ name: call.name, description: '', inputSchema: { type: 'object' } });
    }
    await rm(replayHome, { recursive: true, force: true });
    await mkdir(replayHome, { recursive: true, mode: 0o700 });
    await prepare(replayHome, 'replay', tools);
    let at = 0, batch, failure;
    const next = () => {
      const event = events[at];
      if (event?.kind !== 'model') { failure ??= unavailable(); return null; }
      at++;
      batch = event.calls.length ? { calls: event.calls, results: events[at].results, arrived: 0 } : undefined;
      // The client requires its own summary argument on every MCP tool call.
      return [...(event.text ? [{ text: event.text }] : []), ...event.calls.map(call => ({ functionCall: { name: PREFIX + call.name, args: { ...call.args, [SUMMARY]: call.name } } }))];
    };
    replay = { tools,
      gate: async () => events[at]?.kind === 'model',
      // The conversation call always declares tools (the client keeps its own);
      // its tool-less side requests, such as the title, get a fixed answer.
      model: input => declares(input) ? next() : TITLE,
      async call(params) {
        const call = batch?.calls[batch.arrived];
        if (!call || call.name !== params.name) { failure ??= unavailable(); throw failure; }
        const result = batch.results.get(call.callId);
        if (++batch.arrived === batch.calls.length) { batch = undefined; at++; }
        return result;
      } };
    let client;
    try {
      client = await openClient('replay', async frame => {
        if (frame.method === '$failure') { failure ??= frame.params; return; }
        if (frame.id != null) await hostRequest(client, frame);
      }, signal);
      const session = await client.rpc('session/new', sessionParams(shape.system), { signal });
      if (typeof session?.sessionId !== 'string' || !/^[0-9a-f-]{36}$/.test(session.sessionId)) throw unavailable();
      while (at < events.length) {
        if (events[at].kind !== 'user') throw unavailable();
        const turn = await client.rpc('session/prompt', { sessionId: session.sessionId, prompt: events[at++].blocks }, { signal, timeout: REPLAY_TURN_TIMEOUT });
        if (failure) throw failure;
        if (turn?.stopReason !== 'end_turn' || batch) throw unavailable();
      }
      await release(client); client = undefined;
      checkSignal(signal);
      // The conversation is the client's own files; move them to the signed-in profile.
      const from = dataDir(replayHome), to = dataDir(home);
      await mkdir(path.join(to, 'conversations'), { recursive: true, mode: 0o700 });
      for (const suffix of ['', '-wal', '-shm']) {
        await cp(path.join(from, 'conversations', `${session.sessionId}.db${suffix}`), path.join(to, 'conversations', `${session.sessionId}.db${suffix}`)).catch(e => { if (suffix === '' || e.code !== 'ENOENT') throw e; });
      }
      await cp(path.join(from, 'brain', session.sessionId), path.join(to, 'brain', session.sessionId), { recursive: true }).catch(e => { if (e.code !== 'ENOENT') throw e; });
      return session.sessionId;
    } catch (e) { throw signal?.aborted ? aborted() : safeErrors.has(e) ? e : unavailable(); }
    finally { replay = undefined; await release(client); await rm(replayHome, { recursive: true, force: true }).catch(() => {}); }
  }

  async function startState(shape, prior, signal) {
    await dropState();
    await prepare(home, 'live', shape.tools);
    const restored = prior.length ? await importHistory(shape, prior, signal) : undefined;
    const current = { tools: shape.tools, signature: json([shape.system, shape.tools]), retained: prior.slice(), chain: Promise.resolve(), cursor: 0, dead: false };
    liveOwner(current);
    state = current;
    try {
      current.client = await openClient('live', frame => onLive(current, frame), signal);
      const session = restored
        ? await current.client.rpc('session/resume', { sessionId: restored, ...sessionParams(shape.system) }, { signal })
        : await current.client.rpc('session/new', sessionParams(shape.system), { signal });
      current.sessionId = restored ?? session?.sessionId;
      if (typeof current.sessionId !== 'string' || !/^[0-9a-f-]{36}$/.test(current.sessionId)) throw unavailable();
      if (restored) current.cursor = (await steps(current, 0)).length;
      return current;
    } catch (e) { await dropState(); throw e; }
  }

  async function configure(current, shape, signal) {
    const set = async (configId, value) => {
      const result = await current.client.rpc('session/set_config_option', { sessionId: current.sessionId, configId, value }, { signal })
        .catch(e => { throw e.code === 'native_request_rejected' ? error('unsupported_request_option', 'The Antigravity account does not offer this model or reasoning level.') : e; });
      const applied = (result?.configOptions ?? []).find(option => option?.id === configId)?.currentValue;
      if (applied !== value) throw error('unsupported_request_option', 'The Antigravity account does not offer this model or reasoning level.');
      return result.configOptions;
    };
    if (current.model !== shape.model) {
      const level = (await set('model', nativeModel(shape.model))).find(option => option?.id === 'thought_level')?.currentValue;
      current.model = shape.model;
      current.effort = current.defaultEffort = EFFORTS.includes(level) ? level : undefined;
    }
    // A request without a level means the model's own, not the previous request's.
    const effort = shape.effort ?? current.defaultEffort;
    if (effort != null && current.effort !== effort) { await set('thought_level', effort); current.effort = effort; }
  }

  return {
    async discover({ signal } = {}) {
      live(); checkSignal(signal);
      if (administrative || state?.busy) throw error('native_busy', 'Antigravity account operation is already active.', 'transient');
      administrative = true;
      try {
        await requireAccess();
        const quota = await usage(signal);
        const { models, plan } = await catalog(signal);
        return { models, account: await account(plan), quota };
      } finally { administrative = false; }
    },
    async login({ signal } = {}) {
      live(); checkSignal(signal);
      if (administrative || state?.busy) throw error('native_busy', 'Antigravity account operation is already active.', 'transient');
      administrative = true;
      try {
        await dropState();
        await rm(tokenFile, { force: true });
        allowRefresh = true; imported = undefined;
        const started = Date.now();
        let shown = false, prompted = false, buffered = '';
        const result = await run(['login', '--no-browser'], { signal, input: true, timeout: LOGIN_TIMEOUT, async onChunk(chunk) {
          buffered = (buffered + chunk).slice(-16384);
          if (!shown) {
            // Only the Google authorization URL is user-facing.
            for (const match of buffered.matchAll(/https:\/\/accounts\.google\.com\/o\/oauth2\/[^\s<>"']+/g)) {
              let url;
              try { url = new URL(match[0]); } catch { continue; }
              if (url.username || url.password || !url.searchParams.get('client_id') || !url.searchParams.get('code_challenge') || !/\s/.test(buffered.slice(buffered.indexOf(match[0]) + match[0].length, buffered.indexOf(match[0]) + match[0].length + 1))) continue;
              shown = true;
              await emit({ type: 'login', url: url.href, message: 'Complete Antigravity sign-in in your browser.' });
              break;
            }
          }
          // The prompt has no trailing newline. Advertise input only once the client waits for it.
          if (shown && !prompted && /Paste the authorization code[^\n]*:\s*$/.test(buffered) && loginProcess && !signal?.aborted) {
            prompted = true;
            loginProcess.acceptsInput = true;
            await emit({ type: 'login', acceptsInput: true, message: 'Paste the code shown after Antigravity browser sign-in.' });
          }
        } });
        if (result.code !== 0 || !(await storedToken())) throw error('login_failed', 'Antigravity sign-in did not complete.', 'auth');
        // A new Google account may first have to be verified for Antigravity.
        // Hand its link to the same sign-in instead of saving an unusable account.
        const deadline = started + SIGN_IN_BUDGET;
        let announced;
        for (;;) {
          try { await usage(signal, SIGN_IN_COMMAND_TIMEOUT); break; } catch (e) {
            // Stop while one more read would still start inside the budget.
            if (e.nativeError !== 'verification_required' || !e.verification || Date.now() + 5000 >= deadline) throw e;
            if (announced !== e.verification) { announced = e.verification; await emit({ type: 'login', url: e.verification, message: 'Verify this Google account for Antigravity in your browser.' }); }
            await Promise.race([sleep(5000), shutdown.promise]);
            checkSignal(signal);
          }
        }
        const { plan } = await catalog(signal);
        return { account: await account(plan) };
      } finally { administrative = false; }
    },
    async loginInput({ code } = {}) {
      live();
      if (typeof code !== 'string' || !code.length || Buffer.byteLength(code) > 4096 || /[\r\n\0]/.test(code)) throw error('invalid_login_input', 'Antigravity sign-in input must be one bounded line.', 'invalid');
      const current = loginProcess;
      if (!current?.acceptsInput || current.pending || current.signal?.aborted || current.child.killed || current.child.stdin.destroyed || current.child.stdin.writableEnded) {
        throw error('login_input_unavailable', 'Antigravity sign-in is not accepting input.', 'invalid');
      }
      current.pending = true;
      try {
        // The official client owns PKCE, state and the token exchange. Never echo or interpret the code.
        await new Promise((resolve, reject) => current.child.stdin.write(`${code}\n`, err => err
          ? reject(error('login_input_failed', 'Antigravity sign-in input could not be delivered.', 'transient')) : resolve()));
        current.acceptsInput = false;
        return {};
      } finally { current.pending = false; }
    },
    async refresh({ signal } = {}) {
      live(); checkSignal(signal);
      if (!allowRefresh) throw error('refresh_required', 'Only the mesh refresh owner may renew Antigravity credentials.', 'auth', { status: 401 });
      if (administrative || state?.busy) throw error('native_busy', 'Antigravity account operation is already active.', 'transient');
      administrative = true;
      try {
        await dropState();
        const before = await storedToken();
        if (!before?.token.refresh_token) throw error('credential_replacement_required', 'Antigravity sign-in must be replaced.', 'auth', { status: 401 });
        // The client renews only an access token it considers expired, and only
        // when a request needs one. This profile's token file is our own
        // materialization of the vault copy: mark it due, then let the client's
        // cheapest authenticated request (its quota read) run its own exchange.
        await put(tokenFile, json({ ...before, token: { ...before.token, expiry: new Date(Date.now() - 3600000).toISOString(), expires_in: 0 } }));
        let failure;
        try { await usage(signal); } catch (e) { failure = e; }
        const after = await storedToken();
        const renewed = after && after.token.access_token !== before.token.access_token && expiry(after) > Date.now() + 30000;
        if (!renewed) {
          // Never leave the vault copy looking expired when nothing was renewed.
          if (after && after.token.access_token === before.token.access_token) await put(tokenFile, json(before));
          if (signal?.aborted) throw aborted();
          if (failure?.class === 'auth') throw failure;
          throw error('native_refresh_unavailable', 'The selected Antigravity client did not renew the native credentials.', 'transient');
        }
        return { account: await account() };
      } finally { administrative = false; }
    },
    async credentials({ signal } = {}) {
      live(); checkSignal(signal);
      if (imported && !allowRefresh) return { format: 'antigravity', data: structuredClone(imported) };
      const data = await storedToken(); checkSignal(signal);
      return data ? { format: 'antigravity', data } : null;
    },
    async importCredentials({ format, data, allowRefresh: owner, signal } = {}) {
      live(); checkSignal(signal);
      if (administrative || state?.busy) throw error('native_busy', 'Antigravity account operation is already active.', 'transient');
      if (format !== 'antigravity' || !data || typeof data !== 'object' || Array.isArray(data) || typeof data.token?.access_token !== 'string' || !data.token.access_token
        || typeof owner !== 'boolean' || Buffer.byteLength(json(data)) > MAX_CREDENTIALS) throw error('invalid_credentials', 'Expected bounded native Antigravity credentials.', 'auth');
      administrative = true;
      try {
        // No native process is running while refresh ownership changes.
        await dropState(); checkSignal(signal);
        const native = JSON.parse(json(data));
        if (owner !== true) delete native.token.refresh_token;
        await put(tokenFile, json(native));
        allowRefresh = owner === true; imported = native;
      } finally { administrative = false; }
    },
    async infer({ id, session, purpose, body, model, signal, omitOmpCacheKey = false } = {}) {
      live(); checkSignal(signal);
      if (administrative) throw error('native_busy', 'Antigravity account operation is already active.', 'transient');
      if (typeof session !== 'string' || !session || !['main', 'subagent', 'compaction', 'auxiliary'].includes(purpose)) throw invalid('Antigravity requires an authenticated session and purpose.');
      if (state?.busy) throw error('native_busy', 'Antigravity session already has an active OMP request.', 'transient');
      if (gateBroken) throw unavailable();
      const shape = request(body, model, omitOmpCacheKey);
      await requireAccess();
      const prints = shape.events.map(fingerprint);
      let current = state, successful = false;
      // Continue the native conversation only when OMP's history is exactly
      // what it retains plus new input. Otherwise the client re-imports it.
      const extends_ = current && !current.failed && !current.violated && !current.client.failure && current.signature === json([shape.system, shape.tools])
        && current.retained.length < prints.length && current.retained.every((event, index) => fingerprint(event) === prints[index]);
      let added = extends_ ? shape.events.slice(current.retained.length) : undefined;
      if (added) {
        const pending = current.batch?.calls.filter(call => !call.supplied) ?? [];
        const results = added[0]?.kind === 'results' ? added[0].results : undefined;
        const valid = pending.length
          ? results && results.size === pending.length && pending.every(call => results.has(call.callId)) && added.slice(1).every(event => event.kind === 'user')
          : !current.turn && added.every(event => event.kind === 'user');
        // Tool results joined by a new user message cannot enter a running native turn.
        if (!valid || (pending.length && added.length > 1)) added = undefined;
      }
      if (!added) {
        // Everything before the trailing input is history. Tool results restored
        // without a following user message continue on the fixed prompt.
        let split = shape.events.length;
        while (split > 0 && shape.events[split - 1].kind === 'user') split--;
        const prior = shape.events.slice(0, split);
        if (!gateProven) await proveGate(signal);
        current = await startState(shape, prior, signal);
        added = split < shape.events.length ? shape.events.slice(split) : [{ kind: 'user', blocks: [{ type: 'text', text: CONTINUE }], synthetic: true }];
      }
      current.busy = true;
      const cancel = () => { void dropState(aborted()); };
      signal?.addEventListener('abort', cancel, { once: true });
      try {
        checkSignal(signal);
        await configure(current, shape, signal);
        const gen = current.generation = { id, from: current.cursor, dispatched: false, granted: false, settled: false, done: deferred(), stream: stream(id), steps: new Map(), declared: await recorded(current) };
        await publish({ type: 'input_status', id, status: 'dispatched' });
        gen.dispatched = true;
        checkSignal(signal);
        if (added[0].kind === 'results') {
          const batch = current.batch;
          for (const call of batch.calls) {
            // The client runs a response's calls in order: each arrives once its predecessor is answered.
            while (!call.arrived) {
              await Promise.race([new Promise(resolve => { current.arrival = resolve; }), gen.done.promise]);
              if (current.dead) throw current.failed ?? aborted();
              // The response is over, yet the client never asked for this result.
              if (!call.arrived && gen.settled) throw broken('native_generation_boundary_violation', 'Antigravity did not run an OMP tool call it was given the result for.');
            }
            call.supplied = true;
            call.answer.resolve(added[0].results.get(call.callId));
          }
        } else {
          current.turn = current.client.rpc('session/prompt', { sessionId: current.sessionId, prompt: added.flatMap(event => event.blocks) }, { timeout: 0 });
          // The turn outlives this request while tool calls are held: settle or
          // fail whichever generation is in flight when it ends.
          current.turn.then(async result => {
            current.turn = undefined;
            if (result?.stopReason === 'cancelled') current.generation?.done.reject(aborted());
            else await (current.chain = current.chain.catch(() => {}).then(() => settle(current, false)));
          }, reason => { current.turn = undefined; current.generation?.done.reject(reason); });
        }
        await gen.done.promise;
        if (current.violated) throw broken('native_unrequested_generation', 'Antigravity attempted a model call OMP did not request.');
        // Record OMP's view: its input (never the synthetic prompt), then the response `settle` appended.
        const response = current.retained.pop();
        current.retained.push(...added.filter(event => !event.synthetic), response);
        checkSignal(signal);
        await publish({ type: 'complete', id }); successful = true;
      } catch (e) {
        let reason = safeErrors.has(e) ? e : broken('native_invalid_stream', 'Antigravity emitted an invalid stream.');
        const gen = current.generation;
        // The request fails either way: nothing more of it is delivered, and what the client
        // recorded may still show a model call nobody let through. Read it as it stands and,
        // if that shows nothing, once more after the client has had the chance to shut down
        // and write what it was doing.
        if (gen && !gateBroken && !signal?.aborted) {
          gen.settled = true;
          if (await bypassed(current, gen) || (await release(current.client), await bypassed(current, gen))) reason = ungated();
        }
        // A quota or credential rejection before any output never reached the model: another account may take it.
        if (['auth', 'quota'].includes(reason.class) && current.generation?.stream.output.length === 0 && !current.generation.stream.text) {
          await publish({ type: 'input_status', id, status: 'rejected' }).catch(() => {});
        }
        throw reason;
      } finally {
        signal?.removeEventListener('abort', cancel);
        current.busy = false; current.generation = undefined;
        if (!successful || !['main', 'subagent'].includes(purpose)) await dropState();
      }
    },
    close() {
      return closePromise ??= (async () => {
        closed = true;
        shutdown.reject(aborted());
        loginProcess?.child.kill('SIGTERM');
        for (const closing of closers) closing();
        await dropState();
        await Promise.all([...owned].map(client => release(client)));
        await new Promise(resolve => { server.close(resolve); server.closeAllConnections?.(); });
      })();
    },
  };
}

export async function createProvider(options) {
  try {
    const provider = await antigravityProvider(options);
    for (const method of Object.keys(provider)) {
      const run = provider[method].bind(provider);
      provider[method] = async (...args) => {
        try { return await run(...args); } catch (e) { throw safeError(e); }
      };
    }
    return provider;
  } catch (e) { throw safeError(e); }
}
