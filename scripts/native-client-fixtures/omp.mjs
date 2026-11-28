import assert from 'node:assert/strict';
import http from 'node:http';
import { connect as connectTcp } from 'node:net';
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { eventsFor, opaque, outputItems, responseFor, sse, toolsFrom, usage } from './wire.mjs';
import { bindManagedBridge, startProductionGateway } from './bridge.mjs';
import { run } from './sandbox.mjs';

// Packaged OMP and its actual companion use the real Rust listener/registry,
// executor, NativeAdapter and private worker. The Node proxy observes and forwards
// unchanged HTTP bytes with streaming, backpressure and downstream cancellation.
export async function qualifyOmp({ kind, mode, backend }) {
  const root = `/work/omp-${kind}-${mode}`, home = `${root}/home`, cwd = `${root}/workspace`;
  const helpers = mode === 'manual', completedHelpers = new Set(), helperWaiters = new Map();
  const workflowMode = ['manual', 'automatic'].includes(mode);
  const agentDir = `${home}/.omp/agent`;
  await Promise.all([`${agentDir}/skills/native-qualification`, `${agentDir}/agents`, cwd].map(dir => mkdir(dir, { recursive: true })));
  await writeFile(`${cwd}/alpha.txt`, 'alpha original\n');
  await writeFile(`${cwd}/beta.txt`, 'beta untouched\n');
  await writeFile(`${cwd}/AGENTS.md`, 'OMP_PROJECT_INSTRUCTIONS_SENTINEL\n');
  await writeFile(`${agentDir}/skills/native-qualification/SKILL.md`, '---\nname: native-qualification\ndescription: Native qualification fixture skill\n---\nOMP_SKILL_LOADED_SENTINEL\n');
  const sdk = '/bridge/node_modules/@oh-my-pi/pi-coding-agent';
  const seeded = await run('/runtime/bun', ['/checkout/scripts/native-client-fixtures/seed-skills.mjs', agentDir, sdk,
    JSON.stringify([{ name: 'native-qualification', description: 'Native qualification fixture skill', hint: 'Use for the native qualification fixture.' }])]);
  assert.equal(seeded.code, 0, 'Production-equivalent skill routing cache preparation succeeds');
  const seededSkillHints = JSON.parse(seeded.stdout).seededSkillHints;
  assert.equal(seededSkillHints, 1);
  await writeFile(`${agentDir}/agents/native-fixture.md`, '---\nname: native-fixture\ndescription: Isolated native qualification child\nmodel: noli-child/' + (kind === 'codex' ? 'gpt-6.1-sol' : 'sonnet') + '\ntools: [read]\nblocking: true\nprewalk: false\n---\nRead beta.txt exactly once. Report the observed content.\n');
  const longToolNames = [54, 55, 64].map(length => 't'.repeat(length));
  const canonicalizedBuiltinSelections = ['Bash', 'Read', 'READ'];
  const syntheticToolNames = [...longToolNames, 'bash', 'mcp__omp__read'];
  const cacheWireMode = ['wire-cache', 'wire-short-cache', 'wire-no-cache'].includes(mode);
  const longToolExtension = `${root}/long-tools.mjs`, longToolLog = `${root}/long-tool-executions.jsonl`;
  if (mode === 'wire-tools') await writeFile(longToolExtension, `import {appendFile} from 'node:fs/promises';
export default function(pi) {
  for (const name of ${JSON.stringify(syntheticToolNames)}) pi.registerTool({name, label:name, description:'Synthetic OMP-owned tool identity qualification', approval:'read',
    parameters:pi.zod.object({value:pi.zod.number()}).strict(),
    async execute(_id, params) { await appendFile(${JSON.stringify(longToolLog)}, JSON.stringify({name,value:params.value})+'\\n');
      return {content:[{type:'text',text:'OMP_OWNED_TOOL_EXECUTED_'+name}],details:{}}; }
  });
}
`, { mode: 0o600 });
  let child, bridge, binding, gateway, failure, workflow = 0, childStage = 0, summaryCalls = 0;
  const bindingCancel = new AbortController();
  const servers = [];
  let rpcSerial = 0, upstreamCount = 0, taskLabels = 0, prewalkObserved = false, summaryObserved = false, opaqueReplayObserved = false;
  const wireRequests = [];
  let websocketUpgrades = 0;
  let heldStream, releaseStream, upstreamClosed;
  const streamClosed = new Promise(resolve => { upstreamClosed = resolve; });
  const frames = [], ingress = [], pending = new Map(), waiters = [];
  let closing = false, stderrCarry = '';
  const runtime = { ready: false, exitCode: null, exitSignal: null, stderrBytes: 0, stdoutLines: 0, rpcResponses: 0, operation: 'startup', startupStage: 'not_observed', httpFailures: [], recoveryEvents: [] };
  const stderrClasses = new Set();
  const classify = value => {
    const text = String(value);
    for (const match of text.matchAll(/\[startup\] ([^\r\n]{1,120})/g)) {
      const stage = match[1];
      if (/^(?:native:loadNative|native:extractEmbeddedAddon|initTheme:initial|initTheme:final|applyStartupCwd|preloadPluginRoots|settings:init|discoverAuthStorage|modelRegistry:init|hydrateCredentialScopedModelCaches|initializeWithSettings|resolveModelScope|createSessionManager):(?:start|done|fail)$/.test(stage)) runtime.startupStage = stage;
      else if (stage.startsWith('native:require:')) runtime.startupStage = 'native:require';
      else if (/^cli:load:[a-z-]+:(?:start|done)$/.test(stage)) runtime.startupStage = stage.endsWith(':done') ? 'cli:load:done' : 'cli:load:start';
    }
    for (const [name, pattern] of [
      ['module_not_found', /Cannot find (?:module|package)|Could not resolve|ModuleNotFound|ERR_MODULE_NOT_FOUND/i],
      ['native_loader', /cannot open shared object file|GLIBC_[^\s]*.*not found|undefined symbol|Exec format error|invalid ELF header|wrong ELF class|No native build was found|Could not load native/i],
      ['runtime_version', /Bun runtime must be|Unsupported Bun version/i],
      ['cli_usage', /Unknown (?:argument|option)|unrecognized option|CliUsageError/i],
      ['cli_unknown_flag', /unknown flags?:/i], ['cli_invalid_flag_value', /Invalid --(?:mode|thinking|approval-mode|max-time) value:/],
      ['cli_tool_selection', /Unknown tools? in --tools:|Unavailable built-in tools?:/i],
      ['cli_terminal_required', /interactive mode requires a terminal/i], ['model_unavailable', /No models available|Could not restore model/],
      ['extension_load', /Trusted extension failed to load|Error loading extension|Failed to load extension/i],
      ['syntax_error', /SyntaxError/], ['reference_error', /ReferenceError/], ['type_error', /TypeError/],
      ['missing_path', /\bENOENT\b|No such file or directory/], ['permission', /\b(?:EACCES|EPERM)\b/],
      ['unsupported_syscall', /\bENOSYS\b/], ['connection_refused', /\bECONNREFUSED\b/],
      ['compaction_cancelled', /Compaction cancelled/i], ['compaction_empty', /Nothing to compact|Already compacted/i],
      ['compaction_budget', /Gateway compaction unavailable: live OMP handler budget cannot be lifted/],
    ]) if (pattern.test(text)) stderrClasses.add(name);
  };
  const diagnostic = (boundary, operation = runtime.operation) => Object.assign(new Error('Actual OMP qualification failed'), {
    qualificationDetail: `Actual OMP boundary ${JSON.stringify({ ...runtime, boundary, operation, stderrClasses: [...stderrClasses],
      bridge: bridge?.observed ?? null })}`,
  });
  const failRuntime = error => {
    failure ??= error;
    for (const item of pending.values()) { clearTimeout(item.timer); item.reject(error); }
    pending.clear();
    for (const waiter of waiters.splice(0)) { clearTimeout(waiter.timer); waiter.reject(error); }
    for (const waiting of helperWaiters.values()) { clearTimeout(waiting.timer); waiting.reject(error); }
    helperWaiters.clear();
  };
  const model = kind === 'codex' ? 'gpt-6.1-sol' : 'sonnet';
  const previous = 'OLD_HISTORY_MUST_DISAPPEAR', summary = 'OMP_COMPACTED_SUMMARY_ORCHID';
  // The production transient cooldown is 60 seconds; retry proof must outlive it.
  const timeout = (reject, description) => setTimeout(() => {
    const error = diagnostic('event_deadline'); error.qualificationDetail = `${description}; ${error.qualificationDetail}`; reject(error);
  }, mode === 'retry' ? 120000 : 60000);
  const until = (predicate, after) => {
    const existing = frames.slice(after).find(predicate);
    if (existing) return Promise.resolve(existing);
    return new Promise((resolve, reject) => { const item = { predicate, after, resolve, reject, timer: timeout(reject, 'Installed OMP did not produce the required runtime event') }; waiters.push(item); });
  };
  const onFrame = frame => {
    if (!frame || typeof frame !== 'object' || typeof frame.type !== 'string') throw diagnostic('invalid_rpc_frame');
    if (frame.type === 'ready') runtime.ready = true;
    if (/retry|error/.test(frame.type) && runtime.recoveryEvents.length < 12) runtime.recoveryEvents.push({ type: frame.type, attempt: frame.attempt, delayMs: frame.delayMs, success: frame.success });
    assert.ok(frames.length < 12000, 'OMP output bound'); frames.push(frame);
    if (frame.type === 'auto_compaction_end' || frame.type === 'manual_compaction_end') summaryObserved = true;
    if (frame.type === 'response' && pending.has(frame.id)) {
      const item = pending.get(frame.id); pending.delete(frame.id); clearTimeout(item.timer);
      runtime.rpcResponses++;
      if (frame.success) item.resolve(frame);
      else { classify(frame.error); item.reject(diagnostic('rpc_rejected', item.operation)); }
    }
    for (let index = waiters.length - 1; index >= 0; index--) {
      const waiter = waiters[index];
      if (frames.length - 1 >= waiter.after && waiter.predicate(frame)) { clearTimeout(waiter.timer); waiters.splice(index, 1); waiter.resolve(frame); }
    }
  };
  const rpc = (type, params = {}) => new Promise((resolve, reject) => {
    if (failure) { reject(failure); return; }
    const id = `qualification_${++rpcSerial}`;
    runtime.operation = type;
    const timer = setTimeout(() => { pending.delete(id); reject(diagnostic('rpc_deadline', type)); }, 60000);
    pending.set(id, { operation: type, resolve, reject, timer });
    child.stdin.write(JSON.stringify({ id, type, ...params }) + '\n');
  });
  const prompt = async message => { const after = frames.length; await rpc('prompt', { message }); await until(f => f.type === 'agent_end', after); if (failure) throw failure; };
  const waitHelper = route => completedHelpers.has(route) ? Promise.resolve() : new Promise((resolve, reject) => {
    const timer = timeout(reject, `Actual OMP ${route} helper did not complete`);
    helperWaiters.set(route, { resolve, timer });
  });
  const calls = (body, name, specs) => {
    // OMP's real post-compaction presentation may declare an underscore alias.
    // Select that exact declared name; do not rewrite the native response name.
    const candidates = toolsFrom(body).filter(tool => [name, `_${name}`].includes(tool.name));
    assert.equal(candidates.length, 1, 'The actual OMP declaration must identify exactly one requested tool');
    const native = candidates[0];
    return outputItems(kind, specs.map(({ id, arguments: args }) => ({ ...native, id, arguments: args })), undefined, kind === 'codex');
  };
  backend.setMode(async (actualKind, body, number, record, req, res) => {
    assert.equal(actualKind, kind);
    upstreamCount++;
    const input = JSON.stringify(kind === 'codex' ? body.input : body.messages);
    const instructions = JSON.stringify((kind === 'codex' ? body.instructions : body.system) ?? null);
    const lastInput = source => {
      const last = (kind === 'codex' ? source.input : source.messages)?.at(-1), texts = [];
      const visit = value => {
        if (typeof value === 'string') texts.push(value);
        else if (Array.isArray(value)) value.forEach(visit);
        else if (value && typeof value === 'object') for (const [key, item] of Object.entries(value)) if (['text', 'content', 'output'].includes(key)) visit(item);
      };
      visit(last);
      return texts.sort((a, b) => b.length - a.length)[0];
    };
    const active = ingress.findLast(request => {
      const needle = lastInput(request.body);
      const sameModel = kind === 'claude'
        ? gateway.models.some(model => model.id === request.body.model) && /^claude-/.test(body.model)
        : request.body.model === body.model;
      return !request.upstreamObserved && sameModel && typeof needle === 'string' && input.includes(JSON.stringify(needle).slice(1, -1));
    });
    assert.ok(active, 'Every official inference matches an unchanged OMP ingress boundary');
    active.upstreamObserved = true;
    assert.ok(!JSON.stringify(active.body).includes('NATIVE_MUST_NOT_DISCOVER'), 'The actual OMP source request must exclude the deliberately hidden native project instructions');
    assert.ok(!input.includes('NATIVE_MUST_NOT_DISCOVER') && !instructions.includes('NATIVE_MUST_NOT_DISCOVER'), 'Native clients must not read competing project instructions');
    const names = toolsFrom(body).map(tool => tool.name);
    const ompNames = toolsFrom(active.body).map(tool => tool.name);
    if (mode === 'wire-tools') {
      // Bounded synthetic tool names only; no schemas, arguments, prompts,
      // credentials or native stderr enter the retained failure diagnostic.
      const safeNames = values => values.slice(0, 24).map(name => typeof name === 'string' && /^[A-Za-z0-9_-]{1,80}$/.test(name) ? name : '<invalid-tool-name>');
      runtime.wireToolIdentity = { stage: 'native_vs_omp_set', upstreamRequest: upstreamCount,
        ompToolCount: ompNames.length, nativeToolCount: toolsFrom(body).length,
        ompNames: safeNames(ompNames), nativeNames: safeNames(toolsFrom(body).map(tool => tool.name)),
        missingRegisteredNames: [...syntheticToolNames, 'read'].filter(name => !ompNames.includes(name)) };
    }
    assert.deepEqual([...names].sort(), [...ompNames].sort(), 'Native wire tools must be exactly the actual OMP-requested capabilities, with no additions');
    if (mode === 'wire-tools') {
      assert.equal(kind, 'claude');
      runtime.wireToolIdentity.stage = 'native_vs_omp_exact_order';
      assert.deepEqual(toolsFrom(body).map(tool => tool.name), ompNames, 'Actual official Claude must retain every original long tool name without a namespace budget loss');
      runtime.wireToolIdentity.stage = 'omp_registration_or_stock_escaping';
      for (const name of [...syntheticToolNames, 'read']) assert.ok(ompNames.includes(name), 'Real OMP registered and serialized each exact supported boundary tool');
      assert.ok(canonicalizedBuiltinSelections.every(name => !ompNames.includes(name)), 'Stock OMP canonicalizes builtin selector spelling rather than advertising case-distinct tools');
      runtime.wireToolIdentity.stockBuiltinSelection = { requested: canonicalizedBuiltinSelections,
        observed: ['bash', 'read'].filter(name => ompNames.includes(name)), caseDistinctDeclarationsAdvertised: false };
      runtime.wireToolIdentity.stage = 'returning_exact_omp_tool_calls';
      wireRequests.push({ nativeBetas: record.nativeHeaders['anthropic-beta'] });
      if (wireRequests.length === 1) return responseFor(kind, body, outputItems(kind, [
        ...syntheticToolNames.map((name, index) => ({ ...toolsFrom(body).find(tool => tool.name === name), id: `identity_tool_${index}`, arguments: { value: index } })),
        { ...toolsFrom(body).find(tool => tool.name === 'read'), id: 'identity_stock_read', arguments: { i: 'Reading exact lowercase OMP tool', path: 'alpha.txt' } },
      ]), number);
      runtime.wireToolIdentity.stage = 'observing_actual_omp_tool_results';
      assert.equal(wireRequests.length, 2);
      for (const name of syntheticToolNames) assert.ok(input.includes(`OMP_OWNED_TOOL_EXECUTED_${name}`), 'Native continuation receives actual OMP results with exact case-sensitive tool identity');
      assert.ok(input.includes('alpha original'), 'Lowercase read still executes the actual OMP file reader, not a native builtin');
      runtime.wireToolIdentity.stage = 'exact_omp_tool_results_observed';
      return responseFor(kind, body, outputItems(kind, [], 'ACTUAL_OMP_LONG_TOOLS_VALIDATED'), number);
    }
    if (mode === 'wire-betas' || cacheWireMode) {
      assert.equal(kind, 'claude');
      const inboundBetas = String(active.headers['anthropic-beta'] ?? '').split(',').map(value => value.trim()).filter(Boolean);
      wireRequests.push({ inboundBetas, nativeBetas: record.nativeHeaders['anthropic-beta'] });
      if (mode === 'wire-betas') {
        assert.ok(inboundBetas.includes('effort-2025-11-24'), 'Actual OMP explicit High must exercise its stock effort beta');
        assert.equal(active.body.output_config?.effort, 'high', 'The real SDK must serialize explicit High, not a fixture-written beta');
        const nativeBetas = String(record.nativeHeaders['anthropic-beta'] ?? '').split(',').map(value => value.trim());
        for (const beta of inboundBetas) assert.ok(nativeBetas.includes(beta), 'Official native auth betas and actual OMP effort betas must coexist upstream');
        return responseFor(kind, body, outputItems(kind, [], 'ACTUAL_OMP_HIGH_WIRE_VALIDATED'), number);
      }
      if (wireRequests.length === 1) return responseFor(kind, body, calls(body, 'read', [{ id: 'wire_read_alpha', arguments: { i: 'Reading cache fixture', path: 'alpha.txt' } }]), number);
      assert.equal(wireRequests.length, 2, 'One ordinary tool round trip requires exactly two official requests');
      assert.ok(input.includes('alpha original'), 'The second native request includes the actual OMP read result');
      const cacheControls = source => [
        ...(source.tools ?? []), ...(Array.isArray(source.system) ? source.system : []),
        ...(source.messages ?? []).flatMap(message => Array.isArray(message.content) ? message.content : []),
      ].filter(block => block.cache_control).map(block => block.cache_control);
      const controls = cacheControls(active.body);
      assert.equal(controls.length, mode === 'wire-no-cache' ? 0 : 4, 'Stock OMP second tool turn respects default and explicit cache retention');
      if (mode === 'wire-cache') {
        assert.ok(controls.every(control => control.ttl === '1h'), 'Default managed OMP must retain its previous one-hour cache lifetime');
        assert.ok(inboundBetas.includes('extended-cache-ttl-2025-04-11'), 'The stock managed serializer supplies its one-hour cache beta');
        assert.ok(String(record.nativeHeaders['anthropic-beta']).split(',').map(value => value.trim()).includes('extended-cache-ttl-2025-04-11'),
          'The actual official request must retain the caller one-hour cache beta alongside native authentication betas');
      } else if (mode === 'wire-short-cache') assert.ok(controls.every(control => control.ttl === undefined || control.ttl === '5m'),
        'Explicit short retention remains five minutes rather than being upgraded by the scoped adapter');
      // Native system composition may differ, but OMP tools/messages must not.
      assert.deepEqual(body.messages, active.body.messages, 'Native cache composition preserves complete OMP tool-result history');
      assert.deepEqual(toolsFrom(body), active.body.tools,
        'Native cache composition preserves OMP tool definitions and cache controls');
      return responseFor(kind, body, outputItems(kind, [], 'ACTUAL_OMP_CACHE_WIRE_VALIDATED'), number);
    }
    if (mode === 'retry') return responseFor(kind, body, outputItems(kind, [], 'ACTUAL_OMP_RETRY_RECOVERED'), number);
    if (['streaming', 'cancel'].includes(mode)) {
      const frames = eventsFor(kind, body.model, outputItems(kind, [], 'ACTUAL_OMP_DELTA_BEFORE_NATIVE_COMPLETION'), `omp_held_${number}`);
      const index = frames.findIndex(frame => ['response.output_text.delta', 'content_block_delta'].includes(frame.type));
      heldStream = { record, response: res };
      releaseStream = () => { if (!res.destroyed) { res.end(sse(frames.slice(index + 1))); record.completed = true; } };
      res.once('close', () => upstreamClosed());
      res.writeHead(200, { 'content-type': 'text/event-stream' }); res.write(sse(frames.slice(0, index + 1)));
      return null;
    }
    if (active.route === 'advisor') {
      assert.equal(active.purpose, 'auxiliary', 'Real stock advisor retains auxiliary context');
      return responseFor(kind, body, outputItems(kind, [], 'No review findings.'), number);
    }
    if (active.purpose === 'compaction') {
      assert.ok(input.includes(summaryCalls === 0 ? previous : summary), 'Each OMP compaction summarizes the actual current authoritative history');
      if (summaryCalls > 0) assert.ok(!input.includes(previous), 'Later OMP compaction cannot resurrect replaced history');
      summaryCalls++;
      const retainedFacts = ['RUN_OMP_WORKFLOW', 'OMP_CHILD_READ_VERIFIED'].filter(fact => input.includes(fact));
      return responseFor(kind, body, outputItems(kind, [], `${summary}\n${retainedFacts.join('\n')}\nPreserve orchid. Edit alpha.txt with a current hashline snapshot. Keep beta.txt untouched.`), number);
    }
    if (active.purpose === 'auxiliary') {
      if ((instructions + input).includes('Label the delegated work in the next user message')) {
        assert.ok(input.includes('Read beta.txt once'), 'Actual task label summarizes the real delegated child assignment');
        taskLabels++;
        return responseFor(kind, body, outputItems(kind, [], '<title>Read synthetic child fixture</title>'), number);
      }
      assert.ok(input.includes('ACTUAL_OMP_SIDE_QUESTION'), 'A real OMP auxiliary request reached the official native client');
      return responseFor(kind, body, outputItems(kind, [], 'OMP_AUXILIARY_VERIFIED'), number);
    }
    if (active.route === 'child') {
      if (childStage++ === 0) return responseFor(kind, body, calls(body, 'read', [{ id: 'child_read_beta', arguments: { i: 'Reading child fixture', path: 'beta.txt' } }]), number);
      assert.ok(input.includes('beta untouched'), 'OMP child executed its actual read tool');
      return responseFor(kind, body, outputItems(kind, [], 'OMP_CHILD_READ_VERIFIED'), number);
    }
    if (!input.includes('RUN_OMP_WORKFLOW')) return responseFor(kind, body, outputItems(kind, [], 'Retained fixture fact orchid.', kind === 'codex'), number,
      { ...usage[kind], input_tokens: mode === 'automatic' ? 24000 : 10000, ...(kind === 'codex' ? { total_tokens: mode === 'automatic' ? 24017 : 10017 } : {}) });
    assert.ok(input.includes(summary), 'Main OMP request contains the retained compaction summary');
    assert.ok(!input.includes(previous), 'OMP compacted history replaces old native context');
    if (workflow++ === 0) return responseFor(kind, body, calls(body, 'read', [
      { id: 'read_skill', arguments: { i: 'Reading OMP fixture skill', path: 'skill://native-qualification' } },
      { id: 'read_alpha', arguments: { i: 'Reading editable fixture', path: 'alpha.txt' } },
    ]), number);
    if (workflow === 2) {
      assert.ok(input.includes('OMP_SKILL_LOADED_SENTINEL'), 'OMP loaded and executed its own skill through read');
      return responseFor(kind, body, calls(body, 'task', [{ id: 'omp_child', arguments: { i: 'Delegating actual OMP read', context: 'Use the synthetic workspace and report the actual file bytes without mutations.', tasks: [{ agent: 'native-fixture', name: 'NativeChild', task: 'Read beta.txt once and report its actual bytes.', solutionSpace: 'One read of the named file' }] } }]), number);
    }
    if (workflow === 3) return responseFor(kind, body, calls(body, 'wait', [{ id: 'omp_wait_child', arguments: { i: 'Waiting for actual OMP child' } }]), number);
    if (workflow === 4) {
      assert.ok(input.includes('OMP_CHILD_READ_VERIFIED'), 'The actual OMP child read result must arrive before planning and handoff compaction');
      return responseFor(kind, body, calls(body, 'todo', [{ id: 'omp_plan', arguments: { op: 'init', items: ['Edit alpha.txt with its read hash'] } }]), number);
    }
    if (workflow === 5) {
      const match = input.match(/\[([^\[\]\\]*alpha\.txt)#([0-9A-Fa-f]{4})\]/);
      assert.ok(match, 'Only real OMP read output supplies edit snapshot hash');
      return responseFor(kind, body, calls(body, 'edit', [{ id: 'omp_edit', arguments: { i: 'Editing through OMP', input: `[${match[1]}#${match[2]}]\nPUT 1.=1:\n+alpha edited by OMP\n` } }]), number);
    }
    if (workflow === 6) return responseFor(kind, body, calls(body, 'todo', [{ id: 'omp_plan_done', arguments: { op: 'done', task: 'Edit alpha.txt with its read hash' } }]), number);
    assert.ok(input.includes('OMP_CHILD_READ_VERIFIED'), 'Actual OMP subagent completed before main answer');
    return responseFor(kind, body, outputItems(kind, [], 'OMP_NATIVE_WORKFLOW_COMPLETE'), number);
  });
  try {
    gateway = await startProductionGateway(kind, `omp-${mode}`);
    const projected = Object.values(gateway.projection.providers).find(provider => provider.models.some(item => item.id === model));
    if (!projected) throw Object.assign(new Error('Selected OMP model was not projected'), {
      qualificationDetail: `Actual Rust discovery returned ${gateway.models.map(item => item.id).join(', ')}; OMP projection returned ${Object.values(gateway.projection.providers).flatMap(provider => provider.models.map(item => item.id)).join(', ')}; requested ${model}.`,
    });
    const nativeMetadata = projected.native_metadata;
    const handler = route => async (req, res) => {
      let upstream;
      try {
        let bytes = 0; const chunks = [];
        for await (const chunk of req) { bytes += chunk.length; assert.ok(bytes < 40 * 1024 * 1024); chunks.push(chunk); }
        const raw = Buffer.concat(chunks), textBody = JSON.parse(raw.toString('utf8'));
        const controller = await binding;
        const observation = controller.observe(textBody, req.headers);
        const item = { route, ...observation, headers: req.headers, upstreamObserved: false }; ingress.push(item);
        assert.ok(!JSON.stringify(item.body).includes('NATIVE_MUST_NOT_DISCOVER'), 'The actual OMP request excludes deliberately hidden native instructions');
        if (route === 'handoff') prewalkObserved = true;
        if (kind === 'codex' && route === 'main' && item.purpose === 'main' && item.body.input?.some(part => part.type === 'function_call_output')) {
          assert.ok(item.body.input.some(part => part.type === 'reasoning' && part.encrypted_content === opaque), 'Actual OMP parser replays opaque reasoning on same-model tool continuation');
          opaqueReplayObserved = true;
        }
        await new Promise((resolve, reject) => {
          upstream = http.request(new URL(req.url, gateway.url), { method: req.method, headers: req.headers }, response => {
            const repairing = mode === 'retry' && ingress.length === 1;
            res.writeHead(response.statusCode, response.headers);
            if (response.statusCode !== 200) {
              let errorBody = '';
              response.on('data', chunk => { if (errorBody.length < 16384) errorBody += chunk.toString().slice(0, 16384 - errorBody.length); });
              response.once('end', () => {
                const controls = ['max_output_tokens', 'prompt_cache_key', 'reasoning', 'max_tokens', 'thinking', 'store', 'noli_request', 'provenance', 'metadata', 'service_tier', 'tool_choice', 'code_mode', 'tools', 'session'];
                let gatewayError;
                try { gatewayError = JSON.parse(errorBody).error; } catch {}
                const observation = { status: response.statusCode, route, forwarded: res.writableFinished,
                  retryAfterMs: Number(response.headers['retry-after']) * 1000,
                  responseHeaders: Object.fromEntries(['content-length', 'transfer-encoding', 'content-encoding', 'connection', 'retry-after', 'retry-after-ms'].filter(key => response.headers[key] !== undefined).map(key => [key, response.headers[key]])),
                  controls: controls.filter(control => errorBody.includes(control)), provenance: item.provenance,
                  // This is the Gateway's normalized error, never native stderr.
                  gatewayError: { type: gatewayError?.type, code: gatewayError?.code, message: gatewayError?.message?.slice(0, 256) } };
                if (runtime.httpFailures.length < 8) runtime.httpFailures.push(observation);
                res.once('finish', () => { observation.forwarded = true; });
                const waitingForCooldown = mode === 'retry' && response.statusCode === 429 && Number(response.headers['retry-after']) > 0;
                if (!repairing && !waitingForCooldown) failRuntime(diagnostic('production_http_rejected'));
              });
            }
            response.on('error', reject);
            if (repairing) {
              // Retain only this bounded failure until local readiness is restored.
              // Forward the actual Rust status/body unchanged; never synthesize a retry.
              const chunks = []; let bytes = 0;
              response.on('data', chunk => {
                bytes += chunk.length;
                if (bytes > 16384) { response.destroy(new Error('Local preflight error exceeds fixture bound')); return; }
                chunks.push(chunk);
              });
              response.once('end', () => {
                try {
                  const body = Buffer.concat(chunks);
                  assert.equal(upstreamCount, 0, 'Local readiness failure precedes all official inference');
                  assert.ok(response.statusCode >= 500 || body.toString('utf8').split('\n')
                    .filter(line => line.startsWith('data: ') && line !== 'data: [DONE]')
                    .map(line => JSON.parse(line.slice(6))).some(frame => ['error', 'response.failed'].includes(frame.type)),
                  'The actual Gateway must report a failed local attempt');
                  gateway.call('fixture.native_availability', { available: true })
                    .then(() => { res.end(body); resolve(); }, reject);
                } catch (error) { reject(error); }
              });
            } else { response.pipe(res); response.once('end', resolve); }
          });
          upstream.on('error', reject);
          req.once('aborted', () => upstream.destroy());
          res.once('close', () => { if (!res.writableFinished) upstream.destroy(); });
          upstream.end(raw);
        });
        if (route === 'advisor') {
          completedHelpers.add(route);
          const waiting = helperWaiters.get(route);
          if (waiting) { clearTimeout(waiting.timer); waiting.resolve(); helperWaiters.delete(route); }
        }
      } catch (error) {
        upstream?.destroy();
        if (closing || mode === 'cancel') { res.destroy(); return; }
        failure ??= error?.qualificationDetail ? error : diagnostic('production_rust_ingress');
        if (!res.headersSent) res.writeHead(400, { 'content-type': 'application/json' });
        res.end('{"error":{"type":"invalid_request_error","message":"Actual Rust qualification request failed"}}');
      }
    };
    for (const route of ['main', 'child', 'handoff', 'advisor']) {
      const server = http.createServer(handler(route));
      server.on('upgrade', (req, socket, head) => {
        websocketUpgrades++;
        const target = new URL(gateway.url), upstream = connectTcp(Number(target.port), target.hostname);
        upstream.once('connect', () => {
          const headers = [];
          for (let index = 0; index < req.rawHeaders.length; index += 2) headers.push(`${req.rawHeaders[index]}: ${req.rawHeaders[index + 1]}`);
          upstream.write(`${req.method} ${req.url} HTTP/${req.httpVersion}\r\n${headers.join('\r\n')}\r\n\r\n`);
          if (head.length) upstream.write(head);
          socket.pipe(upstream).pipe(socket);
        });
        upstream.on('error', () => socket.destroy()); socket.on('error', () => upstream.destroy());
        socket.once('close', () => upstream.destroy()); upstream.once('close', () => socket.destroy());
      });
      await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
      servers.push(server);
    }
    const nativeModel = projected.models.find(item => item.id === model);
    const bridgeDir = `${root}/bridge`, bootstrap = 'synthetic-private-bootstrap';
    await mkdir(bridgeDir, { recursive: true, mode: 0o700 });
    const providers = Object.fromEntries(['main', 'child', 'handoff', 'advisor'].map((route, index) => [`noli-${route}`, { api: projected.api,
      baseUrl: `http://127.0.0.1:${servers[index].address().port}`, models: [nativeModel], native_metadata: nativeMetadata }]));
    await writeFile(`${bridgeDir}/gateway-providers.json`, JSON.stringify({ providers }));
    await writeFile(`${bridgeDir}/bootstrap`, bootstrap, { mode: 0o600 });
    await writeFile(`${agentDir}/config.yml`, JSON.stringify({ modelRoles: { default: `noli-main/${model}`, smol: `noli-handoff/${model}`, slow: `noli-main/${model}`, task: `noli-child/${model}`, advisor: `noli-advisor/${model}` },
      memory: { backend: 'off' }, advisor: { enabled: helpers, reviewMode: 'agent-end', syncBacklog: 'strict' }, autolearn: { enabled: false },
      prewalk: { enabled: workflowMode, from: '@default', into: '@smol', auto: 'off' },
      compaction: { enabled: mode === 'automatic', methodOrder: ['soft'], thresholdTokens: 18000, keepRecentTokens: 512, reserveTokens: 8192, asyncEnabled: false, autoContinue: true },
      contextPromotion: { enabled: false }, retry: { enabled: mode === 'retry', modelFallback: false }, todo: { reminders: false },
      ...(mode === 'wire-short-cache' ? { providers: { cacheRetention: 'short' } } : mode === 'wire-no-cache' ? { providers: { cacheRetention: 'none' } } : {}) }));
    // Use the same embedded Bun/source entry boundary as ManagedProfile, not
    // the standalone bundled CLI whose runner is a different module instance.
    child = spawn('/runtime/omp', ['/checkout/crates/noli-adapter-omp/src/managed-cli.mjs', '--mode', 'rpc', '--no-ui', '--no-session', '--no-lsp', '--no-extensions', '--trusted-extension', '/bridge/src/index.ts',
      '--trusted-extension', '/checkout/crates/noli-adapter-omp/src/model-metadata.ts', ...(workflowMode ? ['--prewalk'] : []),
      ...(mode === 'wire-tools' ? ['--trusted-extension', longToolExtension] : []),
      '--tools', ['read', 'edit', 'task', 'wait', 'todo', ...(mode === 'wire-tools' ? [...syntheticToolNames, ...canonicalizedBuiltinSelections] : [])].join(','),
      '--thinking', mode === 'wire-betas' ? 'high' : 'off', '--auto-approve', '--max-time', '150', '--model', `noli-main/${model}`],
    { cwd, env: { HOME: home, PATH: '/runtime:/usr/bin:/bin', PI_CODING_AGENT_DIR: agentDir, PI_CONFIG_DIR: '.omp', NOLI_OMP_SDK_ROOT: sdk, PI_DEBUG_STARTUP: '1',
      BUN_BE_BUN: '1', NOLI_OMP_STRIPPED_ENV: '[]',
      NOLI_BRIDGE_DIR: bridgeDir, NOLI_BRIDGE_TOKEN_FILE: `${bridgeDir}/bootstrap` }, stdio: ['pipe', 'pipe', 'pipe'], detached: true });
    child.on('error', error => { classify(error.code); if (!closing) failRuntime(diagnostic('spawn_error')); });
    child.stdin.on('error', error => { classify(error.code); if (!closing) failRuntime(diagnostic('stdin_error')); });
    child.once('exit', (code, signal) => { runtime.exitCode = code; runtime.exitSignal = signal; });
    child.once('close', () => { if (!closing) failRuntime(diagnostic('process_exit')); });
    // Only bounded error categories and byte counts survive; native stderr is never printed.
    child.stderr.on('data', chunk => {
      runtime.stderrBytes += chunk.length;
      const text = stderrCarry + chunk.toString(); classify(text); stderrCarry = text.slice(-256);
    });
    const lines = createInterface({ input: child.stdout });
    lines.on('line', line => {
      runtime.stdoutLines++;
      try { onFrame(JSON.parse(line)); }
      catch { failRuntime(diagnostic('invalid_rpc_stdout')); }
    });
    // The real launcher binds while session startup is still running. Startup
    // helpers can already send HTTP; admission awaits this same genuine binding
    // without rewriting the request's credential, producer tag or body.
    binding = bindManagedBridge({ socketPath: `${bridgeDir}/omp-${child.pid}.sock`, bootstrap, signal: bindingCancel.signal, gateway })
      .then(controller => { bridge = controller; return controller; });
    await Promise.all([binding, until(frame => frame.type === 'ready', 0)]);
    if (failure) throw failure;
    await rpc('get_state');
    if (['wire-betas', 'wire-tools'].includes(mode) || cacheWireMode) {
      const after = frames.length;
      await prompt('ACTUAL_OMP_WIRE_RULES Read alpha.txt once if a tool is requested, then finish.');
      assert.equal(upstreamCount, mode === 'wire-betas' ? 1 : 2);
      assert.equal(ingress.length, upstreamCount, 'No fixture bypass, native retry, or cache-warming request');
      assert.ok(wireRequests.length === upstreamCount);
      if (cacheWireMode) assert.equal(frames.slice(after).filter(frame => frame.type === 'tool_execution_start' && frame.toolName === 'read').length, 1,
        'OMP, not the official client, executes the read exactly once');
      if (mode === 'wire-tools') {
        assert.deepEqual((await readFile(longToolLog, 'utf8')).trim().split('\n').map(line => JSON.parse(line)).sort((a, b) => a.value - b.value),
          syntheticToolNames.map((name, value) => ({ name, value })), 'Only actual OMP tool execution writes each case-sensitive identity observation exactly once');
        assert.equal(frames.slice(after).filter(frame => frame.type === 'tool_execution_start' && [...syntheticToolNames, 'read'].includes(frame.toolName)).length, syntheticToolNames.length + 1);
      }
      backend.assertHealthy(); bridge.assertHealthy();
      return { explicitHigh: mode === 'wire-betas', normalSecondToolTurn: cacheWireMode, officialRequests: upstreamCount,
        ...(cacheWireMode ? { cacheRetention: mode === 'wire-cache' ? 'default_1h' : mode === 'wire-short-cache' ? 'explicit_5m' : 'explicit_none' } : {}),
        ...(mode === 'wire-tools' ? { originalToolNameLengths: longToolNames.map(name => name.length),
          actualOmpToolsExercised: [...syntheticToolNames, 'read'], stockBuiltinSelection: runtime.wireToolIdentity.stockBuiltinSelection,
          caseDistinctBuiltinNativeCoverage: 'not exercised by this stock OMP scenario; builtin selectors are canonicalized',
          ompToolExecutions: syntheticToolNames.length + 1 } : {}),
        inboundBetas: wireRequests.map(request => request.inboundBetas ?? []), nativeBetas: wireRequests.map(request => request.nativeBetas),
        upstreamRulesEnforced: ['native_betas', 'max_four_breakpoints', 'tools_system_messages_ttl_order', 'tool_name_length'],
        stockCacheWarming: true, productionTransport: gateway.transport, physicalHosts: 1, liveProviderRequests: 0 };
    }
    if (mode === 'retry') {
      await gateway.call('fixture.native_availability', { available: false });
      const after = frames.length;
      await rpc('prompt', { message: 'ADVERSARIAL_ACTUAL_OMP_RETRY_REQUEST' });
      const recovered = await until(frame => frame.type === 'message_update' && frame.assistantMessageEvent?.type === 'text_delta'
        && frame.assistantMessageEvent.delta?.includes('ACTUAL_OMP_RETRY_RECOVERED'), after);
      await until(frame => frame.type === 'agent_end', frames.indexOf(recovered));
      assert.equal(runtime.httpFailures[0]?.status, 502, 'Actual local runtime unavailability reaches OMP before repair');
      assert.ok(runtime.httpFailures.slice(1).every(failure => failure.status === 429 && failure.retryAfterMs > 0), 'Only actual bounded Gateway cooldowns may delay the repaired retry');
      assert.equal(ingress.length, runtime.httpFailures.length + 1, 'Every failed OMP attempt precedes exactly one successful retry');
      const callerBody = ({ noli_request, ...body }) => body;
      for (const attempt of ingress.slice(1)) assert.deepEqual(callerBody(attempt.body), callerBody(ingress[0].body), 'Every retry preserves the original caller request');
      assert.ok(ingress.slice(0, -1).every(attempt => !attempt.upstreamObserved), 'Local readiness and cooldown cannot dispatch native inference');
      assert.equal(ingress.at(-1).upstreamObserved, true);
      assert.equal(upstreamCount, 1, 'Local repair must neither poison retry admission nor duplicate native inference');
      backend.assertHealthy(); bridge.assertHealthy();
      return { actualOmpRetryEnabled: true, actualHttpRequests: ingress.length, officialRequests: upstreamCount,
        productionTransport: gateway.transport, ompExecutable: '/runtime/omp', physicalHosts: 1, liveProviderRequests: 0 };
    }
    if (['streaming', 'cancel'].includes(mode)) {
      const after = frames.length;
      await rpc('prompt', { message: 'ADVERSARIAL_ACTUAL_OMP_STREAM_REQUEST' });
      await until(frame => frame.type === 'message_update' && frame.assistantMessageEvent?.type === 'text_delta'
        && typeof frame.assistantMessageEvent.delta === 'string' && frame.assistantMessageEvent.delta.includes('ACTUAL_OMP_DELTA_BEFORE_NATIVE_COMPLETION'), after);
      assert.ok(heldStream && !heldStream.record.completed, 'Actual OMP downstream text must precede native upstream completion');
      if (mode === 'cancel') {
        await rpc('abort');
        let timer;
        try { await Promise.race([streamClosed, new Promise((_, reject) => { timer = setTimeout(() => reject(diagnostic('downstream_cancel_not_observed_upstream')), 5000); })]); }
        finally { clearTimeout(timer); }
        assert.equal(heldStream.record.completed, false);
      } else releaseStream();
      await until(frame => frame.type === 'agent_end', after);
      assert.equal(upstreamCount, 1, 'Actual OMP streaming/cancel cannot replay native inference');
      backend.assertHealthy(); bridge.assertHealthy();
      return { actualOmpDownstreamTextBeforeUpstreamCompletion: true, actualOmpCancel: mode === 'cancel', officialRequests: upstreamCount,
        productionTransport: gateway.transport, ompExecutable: '/runtime/omp', physicalHosts: 1, liveProviderRequests: 0 };
    }
    const initialStart = frames.length;
    await prompt(`${previous} ${'Retained fixture detail. '.repeat(2500)} Remember orchid.`);
    if (mode === 'transport') {
      assert.equal(websocketUpgrades, 0, 'Provider preference cannot invent WebSocket support for the projected Responses transport');
      assert.ok(ingress.length > 0 && upstreamCount === ingress.length, 'Actual packaged OMP must complete HTTP inference through official Codex');
      backend.assertHealthy(); bridge.assertHealthy();
      return { ompExecutable: '/runtime/omp', projectedApi: projected.api, projectedPreferWebsockets: nativeMetadata[model]?.preferWebsockets,
        websocketUpgrades, actualHttpRequests: ingress.length, officialRequests: upstreamCount, productionTransport: gateway.transport, physicalHosts: 1, liveProviderRequests: 0 };
    }
    if (helpers) await Promise.all([waitHelper('advisor'), until(frame => frame.type === 'advisor_yielded', initialStart)]);
    if (mode === 'manual') await rpc('compact', { customInstructions: 'Preserve orchid and the pending alpha edit.' });
    if (mode === 'automatic') await until(frame => frame.type === 'auto_compaction_end', initialStart);
    const workflowStart = frames.length;
    await prompt('RUN_OMP_WORKFLOW Read the native-qualification skill, read alpha.txt, ask the native-fixture child to read beta.txt, write a plan and edit alpha.txt.');
    if (helpers) await until(frame => frame.type === 'advisor_yielded', workflowStart);
    const beforeSide = frames.length;
    const priorAuxiliary = ingress.filter(request => request.purpose === 'auxiliary').length;
    await rpc('btw', { question: 'ACTUAL_OMP_SIDE_QUESTION Report orchid without tools.' });
    const side = await until(f => f.type === 'btw_record' && ['complete', 'error', 'cancelled'].includes(f.record?.status), beforeSide);
    if (failure) throw failure;
    assert.equal(side.record.status, 'complete', 'The real OMP auxiliary turn completed');
    assert.ok(side.record.answer.includes('OMP_AUXILIARY_VERIFIED'));
    assert.equal(ingress.filter(request => request.purpose === 'auxiliary').length, priorAuxiliary + 1, 'Actual side lineage was not mislabeled main or compaction');
    const messages = await rpc('get_messages');
    const state = await rpc('get_state');
    assert.ok(state.data.todoPhases.some(phase => phase.tasks.some(task => task.content === 'Edit alpha.txt with its read hash' && task.status === 'completed')), 'OMP committed and completed its real native plan');
    if (helpers) {
      assert.ok(ingress.some(request => request.route === 'advisor' && request.purpose === 'auxiliary'), 'Actual OMP advisor completed on its isolated provider session');
    }
    assert.ok(JSON.stringify(messages).includes(summary), 'OMP retained its actual summary');
    assert.equal(await readFile(`${cwd}/alpha.txt`, 'utf8'), 'alpha edited by OMP\n');
    assert.equal(await readFile(`${cwd}/beta.txt`, 'utf8'), 'beta untouched\n');
    assert.ok(summaryObserved && summaryCalls > 0, 'Actual OMP compaction lifecycle observed');
    assert.ok(prewalkObserved, 'Actual OMP prewalk changed to its configured implementation provider');
    assert.ok(childStage >= 2, 'Actual OMP child made a tool round trip');
    const executions = frames.filter(f => f.type === 'tool_execution_start');
    const editExecutions = executions.filter(f => f.toolName === 'edit');
    assert.equal(editExecutions.length, 1, 'Fallback/compaction cannot duplicate executed edits');
    assert.equal(executions.filter(f => f.toolName === 'todo').length, 2, 'OMP executed its actual plan initialization and completion exactly once');
    assert.equal(upstreamCount, ingress.length, 'No native independent inference, retry or compaction');
    assert.ok(!backend.records.some(r => r.path.endsWith('/compact')), 'Native clients cannot compact independently');
    assert.equal(taskLabels, 1, 'OMP generated exactly one real child task label through its stock helper');
    if (kind === 'codex') assert.ok(opaqueReplayObserved, 'Real stock OMP parser must replay actual opaque reasoning before prewalk replaces the source model history');
    backend.assertHealthy();
    bridge.assertHealthy();
    return { productionTransport: gateway.transport, ompExecutable: '/runtime/omp', ompRequests: ingress.length, officialRequests: upstreamCount, ompTools: executions.map(f => f.toolName),
      ompSubagents: 1, ompSkillRead: true, seededSkillHints, ompPlanOperations: 2, ompPrewalkHandoff: true, ompAuxiliaryTurns: 1, ompCompactions: summaryCalls, nativeIndependentRequests: 0, opaqueParserReplay: opaqueReplayObserved,
      ompAdvisorReviews: ingress.filter(request => request.route === 'advisor').length, ompAutoTitle: 'disabled_by_production_rpc',
      ompTaskLabels: taskLabels,
      managedExtension: '/bridge/src/index.ts', authenticatedProducerEvents: bridge.observed };
  } finally {
    closing = true;
    bindingCancel.abort();
    bridge?.close();
    if (child?.pid) { try { process.kill(-child.pid, 'SIGTERM'); } catch (e) { if (e.code !== 'ESRCH') throw e; } child.stdin.destroy(); }
    for (const item of pending.values()) clearTimeout(item.timer);
    for (const waiter of waiters) clearTimeout(waiter.timer);
    for (const waiting of helperWaiters.values()) clearTimeout(waiting.timer);
    if (heldStream && !heldStream.response.destroyed) heldStream.response.destroy();
    await gateway?.close();
    await Promise.all(servers.map(server => { server.closeAllConnections(); return new Promise(resolve => server.close(resolve)); }));
  }
}
