import { spawn } from 'node:child_process';
import { constants } from 'node:fs';
import { mkdir, open, realpath, rename, rm, writeFile } from 'node:fs/promises';
import { createHash, randomUUID } from 'node:crypto';
import { createRequire } from 'node:module';
import { userInfo } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const LIMIT = 1024 * 1024;
const HISTORY_LIMIT = 32 * LIMIT;
const safe = (code, message, kind = 'unsupported', status) => Object.assign(new Error(message), {
  code, class: kind, ...(status && { status }),
});
const cancelled = () => safe('cancelled', 'Claude request cancelled.', 'transient');
// The official client emitted a frame outside Noli's stream contract. That is
// a client or transport anomaly, never a property of the model or request, so
// the caller may retry the turn.
const broken = (code, message) => safe(code, message, 'transient');
const deferred = () => {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  // A callback can be admitted before the SDK invokes it.
  promise.catch(() => {});
  return { promise, resolve, reject };
};
// Anthropic's refusal stop details: an open category string and display-only
// prose. Only bounded strings are carried to OMP; nothing else is copied.
const refusalDetails = (category, explanation) => ({ type: 'refusal',
  ...(typeof category === 'string' && category.length <= 64 && { category }),
  ...(typeof explanation === 'string' && explanation.length <= 4096 && { explanation }) });
const equal = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const blocks = content => typeof content === 'string' ? [{ type: 'text', text: content }] : content;

const quickPick = value => /^(?:default|fable|opus|sonnet|haiku|opusplan)(?:\[1m\])?$/.test(value);
function modelName(id, fallback) {
  // Formatting only: IDs and eligibility always come from the native client.
  const match = /^claude-([a-z]+)-([0-9]+(?:-[0-9]{1,3})*)(?:-([0-9]{8}))?(\[1m\])?$/.exec(id);
  return match ? `Claude ${match[1][0].toUpperCase()}${match[1].slice(1)} ${match[2].replaceAll('-', '.')}${match[3] ? ` (${match[3]})` : ''}${match[4] ? ' (1M context)' : ''}` : fallback;
}

function discoveredModels(rows) {
  const explicit = new Set(rows.map(row => row.value));
  const versions = new Map();
  for (const row of rows) {
    const id = row.resolvedModel;
    if (typeof id !== 'string' || !id || quickPick(id) || explicit.has(id)) continue;
    const previous = versions.get(id);
    // A family row describes the model more directly than the account default.
    if (!previous || previous.value === 'default') versions.set(id, row);
  }
  // A shortcut's resolution is listed as a model (explicitly or from `versions`).
  const target = row => typeof row.resolvedModel === 'string' && !!row.resolvedModel && !quickPick(row.resolvedModel) && row.resolvedModel !== row.value;
  const project = (row, id, shortcut) => ({ id,
    name: modelName(shortcut && typeof row.resolvedModel === 'string' ? row.resolvedModel : id, row.value === id ? row.displayName : id),
    ...(row.supportedEffortLevels && { efforts: row.supportedEffortLevels }),
    ...((row.supportsAdaptiveThinking === true || row.supportsEffort === true || row.supportedEffortLevels?.length > 0) && { reasoning: true }),
    metadata: { ...row, ...(shortcut && { visibility: 'shortcut', ...(target(row) && { variant_of: row.resolvedModel }) }), nativeCapabilities: { tools: true, parallel_tools: true } },
  });
  // Shortcuts stay routable for saved roles/conversations as aliases of the
  // model they resolve to (`variant_of`), served by every account listing that
  // model; picker lists contain only the explicitly reported version targets.
  return [
    ...rows.map(row => project(row, row.value, quickPick(row.value) || (typeof row.resolvedModel === 'string' && !!row.resolvedModel && row.resolvedModel !== row.value))),
    ...Array.from(versions, ([id, row]) => project(row, id, false)),
  ];
}

function historyEntries(messages, state, cwd, model) {
  let parentUuid = null;
  const owners = new Map();
  return messages.map((message, index) => {
    const uuid = state.entries[index]?.uuid ?? randomUUID();
    let sourceToolAssistantUUID;
    for (const block of blocks(message.content)) {
      if (block.type === 'tool_result') {
        const owner = owners.get(block.tool_use_id);
        if (!owner) throw safe('invalid_history', 'Claude tool result has no retained assistant call.', 'invalid');
        sourceToolAssistantUUID = owner;
      }
      if (block.type === 'tool_use') owners.set(block.id, uuid);
    }
    const entry = { parentUuid, isSidechain: false, type: message.role, uuid,
      timestamp: new Date(0).toISOString(), cwd, sessionId: state.nativeId,
      userType: 'external', entrypoint: 'sdk-ts',
      ...(sourceToolAssistantUUID && { sourceToolAssistantUUID }),
      message: message.role === 'assistant' ? {
        id: `msg_omp_${uuid}`, type: 'message', model, stop_reason: blocks(message.content).some(b => b.type === 'tool_use') ? 'tool_use' : 'end_turn',
        stop_sequence: null, usage: { input_tokens: 0, output_tokens: 0 }, ...message,
      } : message };
    parentUuid = uuid;
    return entry;
  });
}

function isOmpSessionMetadata(metadata) {
  if (!metadata || typeof metadata !== 'object' || Array.isArray(metadata) ||
      Object.keys(metadata).length !== 1 || !Object.hasOwn(metadata, 'user_id') || typeof metadata.user_id !== 'string') return false;
  try {
    const hint = JSON.parse(metadata.user_id);
    return hint !== null && typeof hint === 'object' && !Array.isArray(hint) &&
      Object.keys(hint).length === 1 && Object.hasOwn(hint, 'session_id') &&
      typeof hint.session_id === 'string' && hint.session_id.length > 0;
  } catch { return false; }
}

function nativeSystemPrompt(body, omitOmpSessionMetadata) {
  // Only authenticated ingress may attest this incidental OMP hint. The native
  // client still owns metadata; caller-body flags never authorize its omission.
  if (Object.hasOwn(body, 'metadata') && !(omitOmpSessionMetadata === true && isOmpSessionMetadata(body.metadata))) {
    throw safe('unsupported_metadata', 'Claude native composition does not support caller request metadata.');
  }
  const text = value => {
    if (typeof value !== 'string' || value.split('\n').some(line => line.trim() === '__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__')) {
      throw safe('unsupported_system_prompt', 'Claude native composition requires literal system text without reserved cache-boundary markers.');
    }
    return value;
  };
  if (body.system === undefined) return '';
  if (typeof body.system === 'string') return text(body.system);
  if (!Array.isArray(body.system)) throw safe('unsupported_system_prompt', 'Claude native composition supports only system text blocks.');
  const prompt = body.system.map(block => {
    if (!block || typeof block !== 'object' || Array.isArray(block) || block.type !== 'text' ||
        Object.keys(block).some(key => !['type', 'text', 'cache_control'].includes(key))) {
      throw safe('unsupported_system_prompt', 'Claude native composition cannot preserve these system-block fields.');
    }
    // Caller-approved boundary: instruction text/order remain OMP-owned;
    // the official client owns system block layout and cache controls.
    return text(block.text);
  });
  return prompt.length ? prompt : '';
}

function nativeBetas(body) {
  const selected = [];
  for (const value of [body.betas, body.anthropic_beta]) {
    if (value === undefined) continue;
    const values = typeof value === 'string' ? value.split(',').map(beta => beta.trim()) : value;
    if (!Array.isArray(values) || values.some(beta => typeof beta !== 'string' || !/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(beta))) {
      throw safe('unsupported_beta', 'Claude native composition requires literal beta header names.');
    }
    for (const beta of values) {
      if (beta.toLowerCase().includes('afk-mode')) {
        throw safe('unsupported_beta', 'Claude native auto-mode beta controls cannot be honored by the OMP-owned runtime.');
      }
      if (!selected.includes(beta)) selected.push(beta);
    }
  }
  return selected;
}

const toolChange = block => block?.type === 'tool_addition' || block?.type === 'tool_removal';
/** OMP announces mid-conversation tool changes as `system` envelopes of
 * `tool_addition`/`tool_removal` blocks, which the official client's
 * subscription route rejects (HTTP 400), leaving the session unrecoverable.
 * The native client already receives the full tool list on every request, so
 * apply the changes to that list and drop the envelopes. Bodies without
 * envelopes are returned unchanged. */
function foldToolChanges(body) {
  const envelope = message => message?.role === 'system' && Array.isArray(message.content) && message.content.length > 0 && message.content.every(toolChange);
  if (!body.messages.some(envelope)) return body;
  const declared = body.tools ?? [];
  const active = new Set(declared.filter(tool => tool.defer_loading !== true).map(tool => tool.name));
  for (const message of body.messages) {
    if (!envelope(message)) continue;
    for (const block of message.content) {
      const name = block.tool?.name;
      if (typeof name !== 'string' || !declared.some(tool => tool.name === name)) {
        throw safe('invalid_tool_change', 'Claude tool change references an undeclared OMP tool.', 'invalid');
      }
      if (block.type === 'tool_addition') active.add(name); else active.delete(name);
    }
  }
  const tools = declared.filter(tool => active.has(tool.name)).map(({ defer_loading, ...tool }) => tool);
  return { ...body, messages: body.messages.filter(message => !envelope(message)), tools };
}

/** OMP delivers background notices (job completions, reminders) as a trailing `system` text
 * message with no user turn after it. The native client only accepts a user message as the
 * new input, so the request was rejected (HTTP 400) and the agent stopped. Deliver that
 * trailing run as the user turn; history and every other request are unchanged.
 * A `system` message with no content carries nothing. Drop it wherever it is: trailing, it
 * ended the request and failed the turn (the first request after a compaction, 2026-11-24);
 * kept in later history, it would no longer match the native session's. */
function foldTrailingNotices(body) {
  const empty = message => message?.role === 'system' && (message.content === ''
    || (Array.isArray(message.content) && message.content.length === 0));
  const messages = body.messages.some(empty) ? body.messages.filter(message => !empty(message)) : body.messages;
  const text = message => message?.role === 'system' && (typeof message.content === 'string'
    || (Array.isArray(message.content) && message.content.length > 0 && message.content.every(block => block?.type === 'text')));
  let start = messages.length;
  while (start > 0 && text(messages[start - 1])) start--;
  if (start === messages.length) return messages === body.messages ? body : { ...body, messages };
  const content = messages.slice(start).flatMap(message => typeof message.content === 'string'
    ? [{ type: 'text', text: message.content }] : message.content.map(({ type, text }) => ({ type, text })));
  return { ...body, messages: [...messages.slice(0, start), { role: 'user', content }] };
}

export async function createProvider({ executable, sdkModule, home, cwd, keychainHome, env = {}, emit }) {
  if (![executable, home, cwd, ...(keychainHome == null ? [] : [keychainHome])].every(value => typeof value === 'string' && path.isAbsolute(value)) || !sdkModule || typeof emit !== 'function') {
    throw safe('invalid_configuration', 'Claude requires private absolute runtime paths and an event sink.', 'invalid');
  }
  const sdkURL = sdkModule.startsWith('file:') ? sdkModule : pathToFileURL(sdkModule).href;
  let sdk, McpServer, ListToolsRequestSchema, CallToolRequestSchema;
  try {
    const packageDir = path.dirname(fileURLToPath(sdkURL));
    const modules = path.resolve(packageDir, '../..');
    if (path.basename(packageDir) !== 'claude-agent-sdk' || path.basename(path.dirname(packageDir)) !== '@anthropic-ai'
      || path.basename(modules) !== 'node_modules') throw new Error('Invalid SDK layout');
    const selectedRoot = await realpath(modules);
    const require = createRequire(sdkURL);
    const confined = async file => {
      const resolved = await realpath(file);
      const relative = path.relative(selectedRoot, resolved);
      if (!relative || relative === '..' || relative.startsWith(`..${path.sep}`) || path.isAbsolute(relative)) throw new Error('Dependency outside selected SDK');
      return pathToFileURL(resolved).href;
    };
    const [entry, mcp, types] = await Promise.all([
      confined(fileURLToPath(sdkURL)), confined(require.resolve('@modelcontextprotocol/sdk/server/mcp.js')),
      confined(require.resolve('@modelcontextprotocol/sdk/types.js')),
    ]);
    sdk = await import(entry);
    ({ McpServer } = await import(mcp));
    ({ ListToolsRequestSchema, CallToolRequestSchema } = await import(types));
  } catch { throw safe('native_capability_unavailable', 'Selected Claude SDK requires its official MCP dependency.'); }
  if (typeof sdk.query !== 'function' || typeof sdk.InMemorySessionStore !== 'function') {
    throw safe('native_capability_unavailable', 'Selected Claude SDK requires query and native SessionStore import.');
  }
  const configDir = path.join(home, '.claude');
  const tmpDir = path.join(home, 'tmp');
  const storageRoot = path.join(home, 'native-credentials');
  const manifestPath = path.join(home, 'native-keychain-cleanup.json');
  await Promise.all([home, cwd, configDir, tmpDir, storageRoot].map(dir => mkdir(dir, { recursive: true, mode: 0o700 })));
  let storageDir = await newStorageDirectory();
  let imported;
  let allowRefresh = false;
  let closed = false;
  let closing;
  let active = 0;
  let authMutation = false;
  let loginProcess;
  const busySessions = new Set();
  const states = new Map();
  const children = new Set();
  const childExits = new Map();
  const ownedItems = new Map();
  const readyItems = new Set();
  const ownershipChecks = new Map();
  const queries = new Set();
  const candidateUsername = env.USER || userInfo().username;
  const username = /^[A-Za-z0-9._-]{1,256}$/.test(candidateUsername) ? candidateUsername : 'claude-code-user';
  const accountKeys = ['email', 'organization', 'subscriptionType', 'tokenSource', 'apiKeySource', 'apiProvider'];
  const accountMetadata = value => Object.fromEntries(accountKeys.filter(key => typeof value?.[key] === 'string').map(key => [key, value[key]]));
  const check = signal => { if (closed) throw safe('closed', 'Claude provider is closed.', 'invalid'); if (signal?.aborted) throw cancelled(); };

  async function newStorageDirectory() {
    const directory = path.join(storageRoot, randomUUID());
    await mkdir(directory, { mode: 0o700 });
    return directory;
  }

  async function durableJson(file, value) {
    const temporary = `${file}.${randomUUID()}.tmp`;
    let handle, directory;
    try {
      const text = JSON.stringify(value);
      if (Buffer.byteLength(text) > 64 * 1024) throw new Error('Manifest bound');
      handle = await open(temporary, 'wx', 0o600);
      await handle.writeFile(text);
      await handle.sync();
      await handle.close(); handle = undefined;
      await rename(temporary, file);
      directory = await open(path.dirname(file), constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW);
      try { await directory.sync(); }
      catch (error) { if (!['EINVAL', 'ENOTSUP', 'EOPNOTSUPP'].includes(error.code)) throw error; }
    } finally {
      await handle?.close(); await directory?.close();
      await rm(temporary, { force: true });
    }
  }

  async function publishOwnership(items = [...ownedItems.values()]) {
    if (items.length > 64) throw safe('native_credential_cleanup_failed', 'Claude owned credential cleanup exceeds its bound.', 'transient');
    await durableJson(manifestPath, { version: 1, items });
  }

  async function configureKeychain() {
    if (process.platform !== 'darwin' || keychainHome == null || keychainHome === home) return;
    const unavailable = () => safe('credential_store_unavailable', 'Claude native keychain selection is unavailable.', 'transient');
    // Read only the host's selection, never credentials or other host settings.
    // The native client keeps its private HOME and account-scoped service name.
    const selected = await run('/usr/bin/security', ['default-keychain', '-d', 'user'], {
      timeout: 5000, environment: { PATH: '/usr/bin:/bin', HOME: keychainHome, USER: username },
    });
    let keychain;
    try { keychain = JSON.parse(selected.output.trim()); } catch { throw unavailable(); }
    if (selected.code !== 0 || typeof keychain !== 'string' || !path.isAbsolute(keychain)) throw unavailable();
    // Security.framework silently fails to persist private selections without
    // Library/Preferences. Nothing changes the host's defaults or search list.
    await mkdir(path.join(home, 'Library', 'Preferences'), { recursive: true, mode: 0o700 });
    for (const operation of ['default-keychain', 'list-keychains']) {
      const result = await run('/usr/bin/security', [operation, '-d', 'user', '-s', keychain], { timeout: 5000 });
      if (result.code !== 0) throw unavailable();
    }
  }

  async function ensureOwnedStorage(signal) {
    if (process.platform !== 'darwin' || readyItems.has(storageDir)) return;
    if (ownershipChecks.has(storageDir)) return await ownershipChecks.get(storageDir);
    const directory = storageDir;
    const pending = (async () => {
      const suffix = createHash('sha256').update(directory.normalize('NFC')).digest('hex').slice(0, 8);
      const item = ownedItems.get(directory) ?? { directory: path.relative(home, directory).split(path.sep).join('/'),
        service: `Claude Code-credentials-${suffix}`, account: username, nonce: randomUUID() };
      if (!ownedItems.has(directory)) {
        // The official service name has only a 32-bit path hash. A fresh
        // directory is not proof: never read or delete an existing collision.
        const result = await run('/usr/bin/security', ['find-generic-password', '-a', username, '-s', item.service], { signal, timeout: 5000 });
        if (result.code !== 44) throw safe('credential_store_unavailable', 'Claude private credential namespace could not be claimed safely.', 'transient');
        check(signal);
        try {
          await durableJson(path.join(directory, '.noli-keychain-owner.json'),
            { version: 1, service: item.service, account: item.account, nonce: item.nonce });
          ownedItems.set(directory, item);
        } catch {
          throw safe('native_credential_cleanup_failed', 'Claude private credential ownership could not be recorded durably.', 'transient');
        }
      }
      try { await publishOwnership(); readyItems.add(directory); }
      catch { throw safe('native_credential_cleanup_failed', 'Claude private credential ownership could not be recorded durably.', 'transient'); }
    })();
    ownershipChecks.set(directory, pending);
    try { await pending; } finally { ownershipChecks.delete(directory); }
  }

  function trackChild(child) {
    children.add(child);
    childExits.set(child, new Promise(resolve => child.once('close', () => {
      children.delete(child); childExits.delete(child); resolve();
    })));
    return child;
  }

  function spawnNative({ command, args, cwd: nativeCwd, env: nativeEnv, signal }) {
    check();
    const child = trackChild(spawn(command, args, { cwd: nativeCwd, env: nativeEnv, signal,
      stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true }));
    // Custom spawners own stderr; never retain native diagnostics or let an
    // unread pipe stall shutdown and race the credential-store cleanup.
    child.stderr.on('error', () => {});
    child.stderr.resume();
    return child;
  }

  async function awaitNativeChildren() {
    let timer;
    try {
      await Promise.race([Promise.all([...childExits.values()]), new Promise((_, reject) => {
        timer = setTimeout(() => reject(safe('native_credential_cleanup_failed', 'Claude native process shutdown did not complete before credential cleanup.', 'transient')), 5000);
      })]);
    } finally { clearTimeout(timer); }
  }

  async function cleanupStorage(directory) {
    const item = ownedItems.get(directory);
    try {
      if (item) {
        const result = await run('/usr/bin/security', ['delete-generic-password', '-a', item.account, '-s', item.service], { timeout: 5000, cleanup: true });
        if (![0, 44].includes(result.code)) throw new Error('Owned cleanup failed');
        // Keep marker and directory until the durable manifest no longer
        // references them. Missing-item deletion is safe crash recovery.
        await publishOwnership([...ownedItems.values()].filter(value => value !== item));
        ownedItems.delete(directory); readyItems.delete(directory);
      }
      await rm(directory, { recursive: true, force: true });
    } catch {
      throw safe('native_credential_cleanup_failed', 'Claude owned credential cleanup did not complete.', 'transient');
    }
  }

  async function readOperation(operation) {
    if (authMutation) throw safe('busy', 'Claude account credentials are changing.', 'invalid');
    active++;
    try { return await operation(); }
    catch (error) { throw error?.code && error?.class ? error : safe('native_account_operation_failed', 'Claude native account operation failed.', 'transient'); }
    finally { active--; }
  }

  async function mutate(operation) {
    if (authMutation || active) throw safe('busy', 'Claude account replacement requires a safe request boundary.', 'invalid');
    authMutation = true;
    try { return await operation(); }
    catch (error) { throw error?.code && error?.class ? error : safe('native_account_operation_failed', 'Claude native account operation failed.', 'transient'); }
    finally { authMutation = false; }
  }

  async function readNativeFile(dir) {
    let file;
    try {
      file = await open(path.join(dir, '.credentials.json'), constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
      const stat = await file.stat();
      if (!stat.isFile() || stat.size > LIMIT) throw safe('credential_store_unavailable', 'Claude credential store is not a bounded regular file.', 'transient');
      const buffer = Buffer.alloc(stat.size + 1);
      let offset = 0;
      while (offset < buffer.length) {
        const { bytesRead } = await file.read(buffer, offset, buffer.length - offset, null);
        if (!bytesRead) break;
        offset += bytesRead;
      }
      if (offset > stat.size) throw safe('credential_store_unavailable', 'Claude credential store changed during bounded export.', 'transient');
      return JSON.parse(buffer.subarray(0, offset).toString('utf8'));
    } catch (error) {
      if (error.code === 'ENOENT') return null;
      // Local I/O, unsafe file shape and corrupt JSON do not establish that
      // the official provider rejected this account or its refresh credential.
      throw safe('credential_store_unavailable', 'Claude credential store could not be read safely.', 'transient');
    } finally { await file?.close(); }
  }

  function run(command, args, { signal, timeout = 30000, onChunk, acceptsInput = false, cleanup = false, environment } = {}) {
    if (!cleanup) check(signal);
    else if (signal?.aborted) throw cancelled();
    return new Promise((resolve, reject) => {
      const child = trackChild(spawn(command, args, { cwd, env: environment ?? baseEnv(), stdio: [acceptsInput ? 'pipe' : 'ignore', 'pipe', 'pipe'] }));
      if (acceptsInput) {
        loginProcess = { child, signal, acceptsInput: false, pending: false };
        // Writes report safe failures through their own callback; an exited
        // login must never raise an unhandled raw stdin error.
        child.stdin.on('error', () => {});
      }
      let output = '', size = 0, failure;
      const stop = error => { failure ??= error; child.kill('SIGTERM'); killTimer ??= setTimeout(() => child.kill('SIGKILL'), 1000); };
      let killTimer;
      const progress = new Set();
      const abort = () => stop(cancelled());
      const timer = setTimeout(() => stop(safe('native_timeout', 'Claude native command timed out.', 'transient')), timeout);
      signal?.addEventListener('abort', abort, { once: true });
      const consume = (chunk, stdout, stream) => {
        size += chunk.length;
        if (size > LIMIT) return stop(safe('native_output_limit', 'Claude native command exceeded its output limit.', 'transient'));
        if (stdout) output += chunk.toString('utf8');
        if (onChunk) {
          stream.pause();
          const pending = Promise.resolve().then(() => onChunk(chunk.toString('utf8'), stdout))
            .catch(() => stop(safe('native_progress_failed', 'Claude sign-in progress could not be delivered.', 'transient')))
            .finally(() => { progress.delete(pending); stream.resume(); });
          progress.add(pending);
        }
      };
      child.stdout.on('data', chunk => consume(chunk, true, child.stdout));
      child.stderr.on('data', chunk => consume(chunk, false, child.stderr));
      child.on('error', () => { failure = safe('native_spawn_failed', 'Selected Claude executable could not start.', 'transient'); });
      child.on('close', async code => {
        if (loginProcess?.child === child) loginProcess = undefined;
        await Promise.all(progress);
        clearTimeout(timer); clearTimeout(killTimer); signal?.removeEventListener('abort', abort); children.delete(child);
        if (failure) reject(failure); else resolve({ code, output });
      });
      if (signal?.aborted) abort();
    });
  }

  async function credentials({ signal } = {}) {
    check(signal);
    if (imported && !allowRefresh) return { format: 'claude-code', data: { claudeAiOauth: structuredClone(imported.claudeAiOauth) } };
    let data;
    if (process.platform === 'darwin') {
      await ensureOwnedStorage(signal);
      const suffix = createHash('sha256').update(storageDir.normalize('NFC')).digest('hex').slice(0, 8);
      const result = await run('/usr/bin/security', ['find-generic-password', '-a', username, '-w', '-s', `Claude Code-credentials-${suffix}`], { signal });
      if (result.code === 0) {
        try { data = JSON.parse(result.output); } catch { throw safe('credential_store_unavailable', 'Account-scoped Claude keychain item is invalid.', 'transient'); }
      } else if (result.code !== 44) throw safe('credential_store_unavailable', 'Account-scoped Claude keychain is unavailable.', 'transient');
    }
    data ??= await readNativeFile(storageDir);
    return data?.claudeAiOauth ? { format: 'claude-code', data: { claudeAiOauth: data.claudeAiOauth } } : null;
  }

  async function authEnv(signal) {
    const data = (await credentials({ signal }))?.data;
    if (allowRefresh) return {};
    const oauth = data?.claudeAiOauth;
    if (!oauth?.accessToken || !Number.isFinite(oauth.expiresAt) || oauth.expiresAt <= Date.now() + 30000) {
      throw safe('native_credentials_expired', 'Claude access credentials require the mesh refresh owner.', 'auth', 401);
    }
    // Official access-token mode never reads/rotates the stored refresh token.
    // Native token mode otherwise defaults to inference-only grants, hiding
    // quota discovery even when the exported login actually has profile access.
    // Do not split malformed entries into grants the native export never gave.
    const scopes = Array.isArray(oauth.scopes) && oauth.scopes.length > 0 &&
      oauth.scopes.every(scope => typeof scope === 'string' && scope.length > 0 && !/\s/.test(scope))
      ? oauth.scopes.join(' ') : undefined;
    return { CLAUDE_CODE_OAUTH_TOKEN: oauth.accessToken,
      ...(scopes && { CLAUDE_CODE_OAUTH_SCOPES: scopes }),
      ...(oauth.subscriptionType && { CLAUDE_CODE_SUBSCRIPTION_TYPE: oauth.subscriptionType }),
      ...(oauth.rateLimitTier && { CLAUDE_CODE_RATE_LIMIT_TIER: oauth.rateLimitTier }) };
  }

  function baseEnv() {
    // The SDK replaces, rather than merges, its subprocess environment.
    const result = { ...env };
    for (const key of Object.keys(result)) {
      if (/^(ANTHROPIC_|CLAUDE_|AWS_|GOOGLE_|GCLOUD_)/i.test(key)) delete result[key];
    }
    return { ...result, HOME: home, USER: username, CLAUDE_CONFIG_DIR: configDir,
      CLAUDE_SECURESTORAGE_CONFIG_DIR: storageDir, TMPDIR: tmpDir,
      // Disable only native-generated cache markers: exact OMP tool/message
      // markers in EXTRA_BODY retain their own four-breakpoint/TTL budget.
      DISABLE_PROMPT_CACHING: '1', CLAUDE_AGENT_SDK_MCP_NO_PREFIX: '1',
      CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: '1', DISABLE_TELEMETRY: '1', DISABLE_ERROR_REPORTING: '1',
      DISABLE_AUTOUPDATER: '1', DISABLE_AUTO_COMPACT: '1', DISABLE_COMPACT: '1',
      CLAUDE_CODE_MAX_RETRIES: '0', CLAUDE_CODE_NONSTREAMING_TIMEOUT_RETRIES: '0',
      CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK: '1', CLAUDE_CODE_DISABLE_REFUSAL_RETRY: '1',
      CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK: '1', CLAUDE_CODE_DISABLE_BACKGROUND_TASKS: '1',
      CLAUDE_CODE_DISABLE_WORKFLOWS: '1', CLAUDE_CODE_DISABLE_ORG_MEMORY: '1',
      CLAUDE_CODE_DISABLE_ATTACHMENTS: '1', CLAUDE_CODE_DISABLE_AUTO_MEMORY: '1',
      CLAUDE_CODE_DISABLE_CLAUDE_MDS: '1', CLAUDE_CODE_DISABLE_BUNDLED_SKILLS: '1',
      CLAUDE_CODE_DISABLE_POLICY_SKILLS: '1', CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL: '1',
      CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION: 'false', CLAUDE_CODE_STARTUP_FAILURE_RESULTS: '1' };
  }

  function options(auth, extra = {}) {
    return { pathToClaudeCodeExecutable: executable, cwd, tools: [], agents: {}, plugins: [],
      spawnClaudeCodeProcess: spawnNative,
      settingSources: [], strictMcpConfig: true, permissionMode: 'default',
      systemPrompt: '', verbatimPrompts: true, includePartialMessages: true, persistSession: true,
      promptSuggestions: false, mcpServersDelivery: 'initialize', settingsDelivery: 'initialize',
      extraArgs: { 'disable-slash-commands': null, 'no-chrome': null },
      settings: { autoCompactEnabled: false, idleCompaction: false, precomputeCompactionEnabled: false,
        syncClaudeAiSkills: false, syncClaudeAiPlugins: false, disableWorkflows: true, includeGitInstructions: false,
        disableAllHooks: true, disableReplyCheck: true, autoMemoryEnabled: false, fallbackModel: [] },
      env: { ...baseEnv(), ...auth }, stderr: () => {}, ...extra };
  }


  function closeState(state, error = cancelled()) {
    state.dead = true;
    state.failure = error;
    for (const slot of state.calls.values()) slot.reject(error);
    state.calls.clear();
    state.wake?.();
    state.query?.close();
    queries.delete(state.query);
    state.boundary?.reject(error);
  }

  async function discover({ signal } = {}) {
    check(signal);
    const auth = await authEnv(signal);
    const wait = deferred();
    let done = false;
    async function* idle() { await wait.promise; if (!done) throw cancelled(); }
    const discoveryOptions = options(auth, { persistSession: false });
    // The official client classifies its usage endpoint as nonessential.
    // Explicit discovery needs it; telemetry, updates and compaction stay off.
    delete discoveryOptions.env.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC;
    const query = sdk.query({ prompt: idle(), options: discoveryOptions });
    queries.add(query);
    const abort = () => { done = true; wait.resolve(); query.close(); };
    signal?.addEventListener('abort', abort, { once: true });
    try {
      const usage = query.getUsage?.bind(query) ?? query.usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET?.bind(query);
      if (!query.supportedModels || !query.accountInfo || !usage) throw safe('native_capability_unavailable', 'Selected Claude client requires native model, account and usage discovery.');
      const [models, account, quota] = await Promise.all([query.supportedModels(), query.accountInfo(),
        query.getUsage ? usage({ skip_behaviors: true }) : usage({ skipBehaviors: true })]);
      check(signal);
      return { models: discoveredModels(models), account: accountMetadata(account), quota };
    } catch (error) {
      if (signal?.aborted) throw cancelled();
      if (error.code && error.class) throw error;
      throw safe('native_discovery_failed', 'Claude native discovery failed.', 'transient');
    } finally { abort(); queries.delete(query); signal?.removeEventListener('abort', abort); }
  }

  async function loginInput({ code } = {}) {
    check();
    if (typeof code !== 'string' || !code.length || Buffer.byteLength(code) > 8192 || /[\r\n\0]/.test(code)) {
      throw safe('invalid_login_input', 'Claude sign-in input must be one bounded line.', 'invalid');
    }
    const current = loginProcess;
    if (!current?.acceptsInput || current.signal?.aborted || current.child.killed || current.child.stdin.destroyed || current.child.stdin.writableEnded) {
      throw safe('login_input_unavailable', 'Claude sign-in is not accepting input.', 'invalid');
    }
    if (current.pending) throw safe('busy', 'Claude sign-in input is already pending.', 'invalid');
    current.pending = true;
    try {
      // The official client owns code parsing, state, PKCE and token exchange.
      // Never echo, retain or interpret the opaque code#state line here.
      await new Promise((resolve, reject) => current.child.stdin.write(`${code}\n`, error => error
        ? reject(safe('login_input_failed', 'Claude sign-in input could not be delivered.', 'transient')) : resolve()));
      return {};
    } finally { current.pending = false; }
  }

  async function login({ signal } = {}) {
    check(signal);
    if (active) throw safe('busy', 'Claude account has an active inference.', 'invalid');
    for (const state of states.values()) { closeState(state); await state.mcp?.close(); }
    states.clear();
    await ensureOwnedStorage(signal);
    // Never use setup-token: only actual native sign-in with renewable credentials.
    const seen = new Set();
    const pending = new Map();
    let manualAnnounced = false;
    const result = await run(executable, ['auth', 'login'], { signal, acceptsInput: true, timeout: 10 * 60 * 1000, async onChunk(chunk, stream) {
      const text = ((pending.get(stream) ?? '') + chunk).slice(-8192);
      const lines = text.split(/[\r\n]/);
      pending.set(stream, lines.pop());
      for (const line of lines) for (const match of line.matchAll(/https:\/\/[^\s<>"']+/g)) {
        let url;
        try { url = new URL(match[0]); } catch { continue; }
        // Only the native authorization URL is user-facing. Never echo
        // arbitrary stderr, token-bearing redirects or raw diagnostic lines.
        const authorization = (['claude.ai', 'console.anthropic.com', 'platform.claude.com'].includes(url.hostname) && /^\/oauth\/authorize\/?$/.test(url.pathname)) ||
          (url.hostname === 'claude.com' && /^\/cai\/oauth\/authorize\/?$/.test(url.pathname));
        if (!authorization || url.username || url.password ||
            [...url.searchParams].some(([key, value]) => /token|secret/i.test(key) || (key === 'code' && value !== 'true'))) continue;
        const value = url.href;
        if (!seen.has(value)) {
          seen.add(value);
          await emit({ type: 'login', url: value, message: 'Complete Claude Code sign-in in your browser.' });
        }
      }
      // The native prompt has no trailing newline and can cross pipe chunks.
      // Advertise input only after this exact native flow is actually waiting.
      if (!manualAnnounced && /(?:^|[\r\n])Paste code here(?: if prompted)? > ?/.test(text) && loginProcess && !signal?.aborted) {
        manualAnnounced = true;
        loginProcess.acceptsInput = true;
        await emit({ type: 'login', acceptsInput: true, message: 'Paste the full code shown after Claude Code browser sign-in.' });
      }
    } });
    if (result.code !== 0) throw safe('login_failed', 'Claude Code sign-in did not complete.', 'auth');
    const status = await run(executable, ['auth', 'status', '--json'], { signal });
    let account;
    try { account = JSON.parse(status.output); } catch { throw safe('login_failed', 'Claude Code did not confirm authenticated status.', 'auth'); }
    if (status.code !== 0 || account.loggedIn !== true) throw safe('login_failed', 'Claude Code did not confirm authenticated status.', 'auth');
    imported = undefined;
    allowRefresh = true;
    return { account: accountMetadata(account) };
  }

  async function refresh({ force = false, signal } = {}) {
    check(signal);
    if (typeof force !== 'boolean') throw safe('invalid_request', 'Claude refresh force must be boolean.', 'invalid');
    if (!allowRefresh) throw safe('refresh_required', 'Only the authenticated mesh refresh owner may renew Claude credentials.', 'auth', 401);
    const before = (await credentials({ signal }))?.data.claudeAiOauth;
    if (!before?.refreshToken) throw safe('credential_replacement_required', 'Claude native sign-in must be replaced.', 'auth', 401);
    // The official client owns renewal during its promptless lifecycle. There is
    // no advertised force-refresh command in the current SDK/CLI. In particular,
    // do not rewrite expiry, send inference or claim discovery proves renewal.
    let result, failure;
    try { result = await discover({ signal }); }
    catch (error) { failure = error?.code && error?.class ? error : safe('native_discovery_failed', 'Claude native discovery failed.', 'transient'); }
    // The native client can commit a single-use refresh-token rotation before
    // unrelated model/account/usage discovery fails. Export that material even
    // on cancellation; the host owns its fenced durable publication.
    const after = (await credentials())?.data.claudeAiOauth;
    if (failure && failure.class !== 'transient') throw failure;
    if (signal?.aborted || failure?.code === 'cancelled') throw cancelled();
    const renewed = after && (after.accessToken !== before.accessToken || after.refreshToken !== before.refreshToken || after.expiresAt > before.expiresAt);
    if (!renewed || !Number.isFinite(after.expiresAt) || after.expiresAt <= Date.now() + 30000) {
      if (failure) throw failure;
      throw safe('native_refresh_unavailable', force
        ? 'Selected Claude client did not perform the required native credential rotation.'
        : 'Selected Claude client did not renew the native credentials.', 'auth', 401);
    }
    return result?.account ? { account: result.account } : {};
  }

  async function importCredentials({ format, data, allowRefresh: refresh, signal } = {}) {
    check(signal);
    if (active) throw safe('busy', 'Claude credential replacement requires an inference boundary.', 'invalid');
    if (format !== 'claude-code' || !data || typeof data !== 'object' || Array.isArray(data) ||
        typeof data.claudeAiOauth?.accessToken !== 'string' || typeof refresh !== 'boolean') {
      throw safe('invalid_credentials', 'Invalid native Claude credential envelope.', 'auth');
    }
    const nativeData = { claudeAiOauth: structuredClone(data.claudeAiOauth) };
    const text = JSON.stringify(nativeData);
    if (Buffer.byteLength(text) > LIMIT) throw safe('invalid_credentials', 'Claude credential envelope exceeds its size limit.', 'auth');
    // Owner operations claim the exact native keychain namespace before use.
    const nextDir = await newStorageDirectory();
    const target = path.join(nextDir, '.credentials.json');
    try {
      await writeFile(target + '.tmp', text, { mode: 0o600, flag: 'wx' });
      await rename(target + '.tmp', target);
      check(signal);
    } catch (error) {
      await rm(nextDir, { recursive: true, force: true });
      throw error;
    }
    for (const state of states.values()) { closeState(state); await state.mcp?.close(); }
    states.clear();
    const previous = storageDir;
    try {
      await awaitNativeChildren();
      check(signal);
      await cleanupStorage(previous);
    } catch (error) {
      await rm(nextDir, { recursive: true, force: true });
      throw error;
    }
    storageDir = nextDir;
    imported = nativeData;
    allowRefresh = refresh;
  }

  async function makeState(key, body, model, auth, purpose, dispatch, systemPrompt) {
    const state = { nativeId: randomUUID(), history: body.messages.slice(0, -1), entries: [], calls: new Map(), dead: false, key, purpose };
    state.body = { system: systemPrompt, tools: body.tools };
    state.model = model;
    states.set(key, state);
    await launch(state, body, auth, dispatch, systemPrompt);
    return state;
  }

  async function launch(state, body, auth, dispatch, systemPrompt) {
    const tools = body.tools ?? [];
    const byName = new Map(tools.map(tool => [tool.name, tool]));
    const mcp = new McpServer({ name: 'omp', version: '1' }, { capabilities: { tools: {} } });
    state.mcp = mcp;
    mcp.server.setRequestHandler(ListToolsRequestSchema, async () => ({ tools: tools.map(tool => ({
      name: tool.name, description: tool.description, inputSchema: tool.input_schema, _meta: { 'anthropic/alwaysLoad': true },
    })) }));
    mcp.server.setRequestHandler(CallToolRequestSchema, async request => {
      if (state.dead) throw safe('native_session_closed', 'Claude tool callback belongs to a closed native session.', 'invalid');
      const id = request.params._meta?.['claudecode/toolUseId'];
      if (state.importedToolIds?.has(id)) {
        // Resuming this transcript replays the imported call again: permanent.
        const error = safe('native_historical_tool_replay', 'Claude attempted to replay an imported OMP tool.');
        closeState(state, error); throw error;
      }
      if (typeof id !== 'string' || !id || !byName.has(request.params.name)) {
        const error = broken('native_tool_identity_missing', 'Claude omitted an OMP tool identity.');
        closeState(state, error); throw error;
      }
      const slot = state.calls.get(id) ?? deferred();
      if (slot.claimed) throw safe('duplicate_tool_call', 'Claude repeated an OMP tool callback.', 'invalid');
      slot.claimed = true;
      state.calls.set(id, slot);
      // Native callbacks hold generation until the next OMP boundary. That
      // boundary supplies caller results in a fresh native process; never
      // execute a tool or manufacture an MCP result. Native policy may normalize
      // the model-facing representation of the retained OMP body.
      return slot.promise;
    });
    state.store = new sdk.InMemorySessionStore();
    const retained = body.messages.slice(0, -1);
    state.history = retained.slice();
    state.importedToolIds = new Set(retained.flatMap(message => blocks(message.content)).filter(block => block.type === 'tool_use').map(block => block.id));
    // Resume repairs dangling calls before reading streamed input. Import only
    // their results; accompanying caller text/images belong to the input below
    // and would otherwise be repeated when native policy composes the history.
    const latest = body.messages.at(-1);
    const toolResults = blocks(latest.content).filter(block => block.type === 'tool_result');
    if (toolResults.length) retained.push({ ...latest, content: toolResults });
    state.entries = historyEntries(retained, state, cwd, state.model);
    state.promptUuid = toolResults.length ? state.entries.at(-1).uuid : randomUUID();
    const storeKey = { projectKey: cwd.replace(/[^A-Za-z0-9]/g, '-'), sessionId: state.nativeId };
    if (state.entries.length) await state.store.append(storeKey, state.entries);
    state.queue = [];
    async function* input() {
      while (!state.dead) {
        if (state.queue.length) yield state.queue.shift();
        else await new Promise(resolve => { state.wake = resolve; });
      }
    }
    // Supply exact OMP history/tools, including signed and opaque blocks.
    // Official policy may normalize or suppress this projection; the approved
    // contract does not promise all-policy wire fidelity. Custom system prompts
    // and no-prefix MCP mode keep composition native and execution OMP-owned.
    const extraBody = { ...body };
    // The official client resolves its advertised aliases through options.model.
    // An EXTRA_BODY model override would send the alias itself to the provider.
    delete extraBody.model;
    delete extraBody.system;
    delete extraBody.metadata;
    delete extraBody.betas;
    delete extraBody.anthropic_beta;
    extraBody.tools = body.tools ?? [];
    extraBody.stream = true;
    // The official SDK delivers object settings in its initialize request.
    // Settings files have a native 2 MiB cap; argv and initial environment
    // delivery also cannot preserve the supported 32 MiB retained body.
    // Keep native billing/identity composition and reject its reserved field.
    if (Object.hasOwn(extraBody, 'program_use_case_id')) throw safe('unsupported_request_identity', 'Claude request contains a reserved native host identity.', 'invalid');
    await dispatch();
    const betas = nativeBetas(body);
    state.query = sdk.query({ prompt: input(), options: options({ ...auth,
      // ANTHROPIC_BETAS composes with client-required betas for subscription
      // auth; the SDK --betas option is restricted to API-key authentication.
      ...(betas.length && { ANTHROPIC_BETAS: betas.join(',') }) }, {
      model: state.model,
      systemPrompt,
      maxTurns: 1,
      ...(state.entries.length ? { resume: state.nativeId } : { sessionId: state.nativeId }),
      sessionStore: state.store, sessionStoreFlush: 'eager', loadTimeoutMs: 10000,
      mcpServers: tools.length ? { omp: { type: 'sdk', name: 'omp', instance: mcp, timeout: 3600000, disableAutoBackground: true } } : {},
      canUseTool: async (name, args) => byName.has(name)
        ? { behavior: 'allow', updatedInput: args } : { behavior: 'deny', message: 'Only OMP tools are permitted.' },
      settings: { ...options(auth).settings, env: { CLAUDE_CODE_EXTRA_BODY: JSON.stringify(extraBody) } },
    }) });
    queries.add(state.query);
    state.consumer = consume(state);
  }

  async function consume(state) {
    let response, invalidFailure, refusal, refusalUsage, refusalSent = false;
    // Ends the response as the refusal Claude reported, in OMP's wire order.
    // Blocks the refusal cut off stay open: it retracts them, and a partial
    // tool input cannot be closed validly.
    const refuse = async (stop = { type: 'message_stop' }) => {
      if (!response) throw safe('native_refusal_without_response', 'Claude refused before starting a native response.', 'invalid', 400);
      const current = state.boundary;
      const requestId = state.requestId;
      // OMP drops a refused turn from its history and never answers its tool
      // calls: retain neither, so the next request appends cleanly.
      for (const slot of state.calls.values()) slot.reject(cancelled());
      state.calls.clear();
      state.dead = true; state.wake?.(); state.query.close(); queries.delete(state.query);
      state.outputStarted = true;
      // Claude Code can report the refusal without forwarding its delta; the
      // stop details and usage it reported become that delta. Nothing is invented.
      const events = refusalSent ? [stop] : [{ type: 'message_delta', delta: { stop_reason: 'refusal', stop_sequence: null, stop_details: refusal },
        ...(refusalUsage && { usage: refusalUsage }) }, stop];
      for (const event of events) await emit({ type: 'sse', id: requestId, data: `event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n` });
      await emit({ type: 'complete', id: requestId });
      state.boundary = undefined;
      current.resolve();
      response = undefined;
    };
    try {
      for await (const frame of state.query) {
        if (state.dead) break;
        if (frame.parent_tool_use_id != null) throw broken('native_subagent_forbidden', 'Claude started a competing native subagent.');
        if (frame.type === 'rate_limit_event') {
          if (state.boundary) await emit({ type: 'quota', data: frame.rate_limit_info });
          continue;
        }
        if (frame.type === 'system' && ['api_retry', 'compact_boundary', 'model_refusal_fallback'].includes(frame.subtype)) {
          throw broken('native_generation_boundary_violation', 'Claude attempted an unaccounted retry or compaction.');
        }
        // With refusal retry and fallback disabled, Claude Code reports a
        // safeguard refusal as this frame, an assistant API error whose message
        // stopped with "refusal" (error enum "invalid_request") and the raw
        // refusal delta, in no fixed order. Each ends the response as a
        // refusal, never as a rejected request.
        if (frame.type === 'system' && frame.subtype === 'model_refusal_no_fallback') {
          refusal ??= refusalDetails(frame.api_refusal_category, frame.api_refusal_explanation);
          continue;
        }
        if (frame.type === 'assistant' && frame.error) {
          if (frame.message?.stop_reason === 'refusal') {
            refusal ??= refusalDetails(frame.message.stop_details?.category, frame.message.stop_details?.explanation);
            continue;
          }
          if (['invalid_request', 'model_not_found'].includes(frame.error)) {
            // Context exhaustion has no assistant-error enum member. Its
            // authoritative classification arrives on the following result.
            invalidFailure = Object.assign(safe('native_invalid_request', 'Claude rejected the native request.', 'invalid', 400), { nativeError: frame.error });
            continue;
          }
          const auth = ['authentication_failed', 'oauth_org_not_allowed'].includes(frame.error);
          // The rejection's own record names the spent bucket. It only
          // classifies this failure; it is sparse, never a quota reading.
          const limit = frame.error === 'rate_limit' ? frame.api_error_params?.rate_limit_info : undefined;
          if (state.boundary && !state.outputStarted && (auth || frame.error === 'rate_limit')) {
            await emit({ type: 'input_status', id: state.requestId, status: 'rejected' });
          }
          throw Object.assign(safe(auth && !allowRefresh ? 'refresh_required' : `native_${frame.error === 'rate_limit' ? 'quota' : 'inference_failed'}`,
            auth ? 'Claude authentication requires renewal.' : 'Claude native inference failed.', auth ? 'auth' : frame.error === 'rate_limit' ? 'quota' : 'transient', auth ? 401 : frame.error === 'rate_limit' ? 429 : undefined),
            { nativeError: frame.error, ...(limit?.status === 'rejected' && { rateLimit: limit }) });
        }
        if (frame.type === 'result') {
          if (state.boundary && ['prompt_too_long', 'blocking_limit'].includes(frame.terminal_reason)) {
            throw safe('context_length_exceeded', 'OMP history exceeds the model context window.', 'invalid', 400);
          }
          if (refusal && state.boundary) { await refuse(); continue; }
          if (invalidFailure) throw invalidFailure;
          // These usage/modelUsage fields are session aggregates, never request counters.
          if (state.boundary) throw safe('native_incomplete_response', 'Claude ended before a complete native wire response.', 'transient');
          continue;
        }
        if (frame.type === 'assistant' && frame.message?.stop_reason != null &&
            frame.message.id !== response?.message.id && frame.message.id !== state.lastResponseId) {
          throw broken('native_nonstreaming_fallback', 'Claude attempted an unaccounted non-streaming response.');
        }
        if (frame.type !== 'stream_event') continue;
        // Claude already rejected this request: report that cause, not the late frame.
        if (invalidFailure) throw invalidFailure;
        if (!state.boundary) throw broken('native_unrequested_generation', 'Claude generated outside an OMP request boundary.');
        const event = frame.event;
        if (refusal) {
          // Only the refused response's own terminal may follow the refusal.
          // Claude Code's turn-end closer also stops the blocks it cut off and
          // sends a stop-less delta; the refusal already retracted those, but
          // the delta's usage is the response's own and is kept.
          if (event.type === 'message_stop') { await refuse(event); continue; }
          if (event.type === 'message_delta' && event.delta?.stop_reason !== 'refusal') {
            if (event.usage && typeof event.usage === 'object') refusalUsage = event.usage;
            continue;
          }
          if (['content_block_stop', 'ping'].includes(event.type)) continue;
          if (event.type !== 'message_delta') throw broken('native_generation_boundary_violation', 'Claude generated after refusing the OMP request.');
        }
        if (event.type === 'message_start') {
          if (response) throw broken('native_duplicate_response', 'Claude started an additional native response.');
          response = { message: { ...event.message, content: [] }, blocks: new Map(), chars: 0, stopped: new Set() };
        } else if (event.type === 'content_block_start') {
          if (!response) throw broken('native_invalid_stream', 'Claude emitted an invalid stream.');
          response.blocks.set(event.index, { value: structuredClone(event.content_block), json: '' });
        } else if (event.type === 'content_block_delta') {
          const block = response?.blocks.get(event.index);
          if (!block) throw broken('native_invalid_stream', 'Claude emitted an invalid content delta.');
          const delta = event.delta;
          if (delta.type === 'text_delta') block.value.text = (block.value.text ?? '') + delta.text;
          else if (delta.type === 'input_json_delta') block.json += delta.partial_json;
          else if (delta.type === 'thinking_delta') block.value.thinking = (block.value.thinking ?? '') + delta.thinking;
          else if (delta.type === 'signature_delta') block.value.signature = (block.value.signature ?? '') + delta.signature;
          else if (delta.type === 'citations_delta') (block.value.citations ??= []).push(delta.citation);
        } else if (event.type === 'content_block_stop') response?.stopped.add(event.index);
        else if (event.type === 'message_delta') {
          Object.assign(response?.message ?? {}, event.delta);
          if (event.delta?.stop_reason === 'refusal') {
            refusal ??= refusalDetails(event.delta.stop_details?.category, event.delta.stop_details?.explanation);
            refusalSent = true;
          }
        }
        if (response) {
          response.chars += JSON.stringify(event).length;
          if (response.chars > HISTORY_LIMIT) throw safe('native_output_limit', 'Claude response exceeded its retained output limit.', 'transient');
        }
        if (event.type === 'message_stop') {
          if (!response || response.message.stop_reason == null || frame.abandoned_blocks != null) throw safe('native_incomplete_response', 'Claude abandoned its native stream.', 'transient');
          state.lastResponseId = response.message.id;
          const content = [...response.blocks.entries()].sort(([a], [b]) => a - b).map(([index, block]) => {
            if (!response.stopped.has(index)) throw safe('native_incomplete_response', 'Claude ended with incomplete content.', 'transient');
            if (block.value.type === 'tool_use') {
              if (block.json) block.value.input = JSON.parse(block.json);
              if (typeof block.value.id !== 'string' || !block.value.id || typeof block.value.name !== 'string' ||
                  !(state.body.tools ?? []).some(tool => tool.name === block.value.name)) {
                throw broken('native_tool_forbidden', 'Claude advertised a non-OMP tool.');
              }
              const slot = state.calls.get(block.value.id) ?? deferred();
              if (slot.admitted) throw safe('duplicate_tool_call', 'Claude repeated an OMP model tool ID.', 'invalid');
              slot.admitted = true;
              slot.input = block.value.input;
              state.calls.set(block.value.id, slot);
              return block.value;
            }
            return block.value;
          });
          state.history.push({ role: 'assistant', content });
          // All parallel IDs are admitted before OMP can receive this boundary.
          const current = state.boundary;
          const requestId = state.requestId;
          // Every process owns one OMP inference. Fence generation before
          // publishing its terminal SSE; even a rejected native tool must not
          // recover with another model request while OMP supplies real results.
          state.dead = true; state.wake?.(); state.query.close(); queries.delete(state.query);
          state.outputStarted = true;
          await emit({ type: 'sse', id: requestId, data: `event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n` });
          await emit({ type: 'complete', id: requestId });
          state.boundary = undefined;
          current.resolve();
          response = undefined;
          continue;
        }
        // Forward real native SSE exactly once; never manufacture a non-streaming
        // fallback or append SDK result usage as another terminal counter.
        state.outputStarted = true;
        await emit({ type: 'sse', id: state.requestId, data: `event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n` });
      }
      if (refusal && state.boundary && !state.dead) await refuse();
      if (invalidFailure) throw invalidFailure;
      if (state.boundary && !state.dead) throw safe('native_incomplete_response', 'Claude native stream ended early.', 'transient');
    } catch (error) {
      const known = error?.code && error?.class ? error : undefined;
      // Claude already rejected this request: a later client anomaly must not
      // turn that permanent 400 into a retryable failure. Cancellation and
      // the authoritative context-overflow result still win.
      const superseded = !known || (known.class === 'transient' && known.code !== 'cancelled');
      closeState(state, invalidFailure && superseded ? invalidFailure
        : known ?? safe('native_inference_failed', 'Claude native inference failed.', 'transient'));
    }
  }

  async function infer({ id, session, purpose, body, model, signal, omitOmpSessionMetadata = false } = {}) {
    check(signal);
    if (authMutation) throw safe('busy', 'Claude account credentials are changing.', 'invalid');
    if (body && Array.isArray(body.messages)) body = foldToolChanges(foldTrailingNotices(body));
    if (!['main', 'subagent', 'compaction', 'auxiliary'].includes(purpose) || typeof session !== 'string' || !session ||
        !body || !Array.isArray(body.messages) || body.messages.length === 0 || body.messages.at(-1).role !== 'user') {
      throw safe('invalid_request', 'Claude requires retained Messages history and an authenticated purpose/session.', 'invalid');
    }
    const systemPrompt = nativeSystemPrompt(body, omitOmpSessionMetadata);
    nativeBetas(body);
    model ??= body.model;
    if (typeof model !== 'string' || !model) throw safe('invalid_request', 'Claude requires an explicitly routed model.', 'invalid');
    const toolNames = new Set();
    if (Buffer.byteLength(JSON.stringify(body)) > HISTORY_LIMIT) throw safe('invalid_request', 'Claude retained request exceeds its size limit.', 'invalid');
    for (const tool of body.tools ?? []) {
      if (!tool || !/^[A-Za-z0-9_-]+$/.test(tool.name) || toolNames.has(tool.name) || !tool.input_schema || tool.input_schema.type !== 'object') {
        throw safe('unsupported_tool_schema', 'Claude native MCP requires named object-root OMP tool schemas.', 'invalid');
      }
      if (tool.name.length > 64) throw safe('unsupported_tool_name', 'Claude native tools require original names of at most 64 characters.');
      toolNames.add(tool.name);
    }
    for (const message of body.messages) for (const block of blocks(message.content)) {
      if (block.type === 'tool_use' && (typeof block.name !== 'string' || !/^[A-Za-z0-9_-]{1,64}$/.test(block.name))) {
        throw safe('unsupported_tool_name', 'Claude native history requires original tool names of at most 64 characters.');
      }
    }
    const key = JSON.stringify([session, purpose]);
    let state = states.get(key);
    if (busySessions.has(key)) throw safe('busy', 'Claude session already has an active request.', 'invalid');
    busySessions.add(key);
    active++;
    let abort;
    let dispatched = false;
    const dispatch = async () => {
      if (dispatched) return;
      check(signal);
      await emit({ type: 'input_status', id, status: 'dispatched' });
      check(signal);
      dispatched = true;
    };
    try {
      const auth = await authEnv(signal);
      check(signal);
      const append = state && equal(state.history, body.messages.slice(0, state.history.length));
      if (append && state.calls.size) {
        const continuation = body.messages.slice(state.history.length);
        const results = continuation.flatMap(message => blocks(message.content)).filter(block => block.type === 'tool_result');
        if (results.length !== state.calls.size || new Set(results.map(result => result.tool_use_id)).size !== results.length ||
            results.some(result => !state.calls.get(result.tool_use_id)?.admitted)) {
          throw safe('invalid_tool_results', 'Claude continuation requires exactly the admitted OMP tool results.', 'invalid');
        }
      }
      if (state) {
        const oldId = state.nativeId;
        const oldEntries = state.entries;
        const oldHistory = state.history;
        closeState(state);
        await state.mcp?.close();
        states.delete(key);
        // EXTRA_BODY is process-scoped; the official live settings API cannot
        // update it. Resume the same session on each changed OMP input so the
        // client cannot send stale history or execute an autonomous next turn.
        // Replaced history/instructions/tools still get a fresh session UUID.
        if (append && equal(state.body?.system, systemPrompt) && equal(state.body?.tools, body.tools)) {
          state = { nativeId: oldId, entries: oldEntries, history: oldHistory, calls: new Map(), dead: false, key, purpose, model,
            body: { system: systemPrompt, tools: body.tools } };
          states.set(key, state);
          await launch(state, body, auth, dispatch, systemPrompt);
        } else state = undefined;
      }
      if (!state) {
        if (states.size >= 16) {
          const oldest = [...states.values()].find(value => !value.boundary);
          if (!oldest) throw safe('busy', 'Claude account reached its native session admission limit.', 'transient');
          closeState(oldest); await oldest.mcp?.close(); states.delete(oldest.key);
        }
        state = await makeState(key, body, model, auth, purpose, dispatch, systemPrompt);
      }
      check(signal);
      if (state.dead) throw state.failure ?? safe('native_startup_failed', 'Claude native startup failed.', 'transient');
      const boundary = deferred();
      state.boundary = boundary;
      state.requestId = id;
      state.outputStarted = false;
      abort = () => closeState(state, cancelled());
      signal?.addEventListener('abort', abort, { once: true });
      if (signal?.aborted) abort();
      const added = body.messages.slice(state.history.length);
      state.history = body.messages.slice();
      // SessionStore supplies native identity and retained ownership. EXTRA_BODY
      // requests exact projection where official policy permits it.
      if (added.length !== 1 || added[0].role !== 'user') throw safe('invalid_history', 'Claude append requires one complete OMP user message.', 'invalid');
      await dispatch();
      state.queue.push({ type: 'user', uuid: state.promptUuid, session_id: state.nativeId, parent_tool_use_id: null,
        client_composed: true, message: added[0] });
      state.wake?.(); state.wake = undefined;
      await boundary.promise;
    } catch (error) {
      state ??= states.get(key);
      if (state) closeState(state, error?.code && error?.class ? error : safe('native_inference_failed', 'Claude native inference failed.', 'transient'));
      if (error?.code && error?.class) throw error;
      throw safe('native_inference_failed', 'Claude native inference failed.', 'transient');
    } finally {
      active--;
      busySessions.delete(key);
      if (abort) signal?.removeEventListener('abort', abort);
      if (['compaction', 'auxiliary'].includes(purpose) && state) { closeState(state); await state.mcp?.close(); states.delete(key); }
    }
  }

  async function close() {
    if (closing) return await closing;
    closed = true;
    closing = (async () => {
      for (const state of states.values()) closeState(state);
      for (const query of queries) query.close();
      for (const child of children) { child.kill('SIGTERM'); const timer = setTimeout(() => child.kill('SIGKILL'), 1000); timer.unref(); }
      await Promise.all([...states.values()].map(state => state.mcp?.close()));
      await Promise.allSettled(ownershipChecks.values());
      await awaitNativeChildren();
      for (const directory of new Set([...ownedItems.keys(), storageDir])) await cleanupStorage(directory);
      states.clear(); queries.clear();
    })();
    try { await closing; } catch (error) { closing = undefined; throw error; }
  }

  await configureKeychain();
  return { discover: params => readOperation(() => discover(params)),
    login: params => mutate(() => login(params)),
    loginInput,
    credentials: params => readOperation(() => credentials(params)),
    importCredentials: params => mutate(() => importCredentials(params)),
    refresh: params => mutate(() => refresh(params)), infer, close };
}
