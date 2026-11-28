// Wire shapes inspected in the retained 2026-11-18 official-client lab.
// These are synthetic provider responses, never recordings of user traffic.
export const usage = {
  claude: { input_tokens: 101, output_tokens: 17, cache_read_input_tokens: 41,
    cache_creation_input_tokens: 42, cache_creation: { ephemeral_5m_input_tokens: 19, ephemeral_1h_input_tokens: 23 } },
  codex: { input_tokens: 101, output_tokens: 17, total_tokens: 118,
    input_tokens_details: { cached_tokens: 41 }, output_tokens_details: { reasoning_tokens: 13 } },
};
// Deterministic valid PNG: 1x1 RGB8 pixel [0,128,255], CRC-correct chunks.
export const image = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgaPgPAAIDAYAkYfWXAAAAAElFTkSuQmCC';
export const opaque = 'SYNTHETIC_OPAQUE_REASONING_MUST_SURVIVE_UNCHANGED';
export const sse = events => events.map(event => `event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`).join('');
// A deliberately narrow upstream oracle, not a claim of live-provider parity.
// Apply to the actual HTTP request after the unmodified official client shapes it.
export const requiredClaudeBetas = ['oauth-2025-04-20', 'claude-code-20250219'];
export function claudeWireViolation(body, headers) {
  const betas = String(headers['anthropic-beta'] ?? '').split(',').map(value => value.trim());
  if (requiredClaudeBetas.some(beta => !betas.includes(beta))) return 'missing_native_beta';
  if ((body.tools ?? []).some(tool => typeof tool.name !== 'string' || !/^[a-zA-Z0-9_-]{1,64}$/.test(tool.name))) return 'invalid_tool_name';
  const controls = [];
  const visit = block => {
    if (!block || typeof block !== 'object') return;
    if (block.cache_control !== undefined) controls.push(block.cache_control);
    if (Array.isArray(block.content)) block.content.forEach(visit);
  };
  // Anthropic's cache prefix order is tools, then system, then messages,
  // independent of the top-level JSON object's insertion order.
  (body.tools ?? []).forEach(visit);
  if (Array.isArray(body.system)) body.system.forEach(visit);
  (body.messages ?? []).forEach(message => { if (Array.isArray(message.content)) message.content.forEach(visit); });
  if (controls.length > 4) return 'too_many_cache_breakpoints';
  let shortSeen = false;
  for (const control of controls) {
    if (!control || control.type !== 'ephemeral' || ![undefined, '5m', '1h'].includes(control.ttl)) return 'invalid_cache_control';
    if (control.ttl === '1h' && shortSeen) return 'cache_ttl_order';
    if (control.ttl !== '1h') shortSeen = true;
  }
  return null;
}

export function toolsFrom(body) {
  return [...(body.tools ?? []), ...(body.input ?? []).filter(i => i.type === 'additional_tools').flatMap(i => i.tools ?? [])]
    .flatMap(tool => tool.type === 'namespace' ? tool.tools.map(t => ({ ...t, namespace: tool.name })) : [tool]);
}
export function toolFrom(body, name) {
  const matches = toolsFrom(body).filter(t => t.name === name);
  if (matches.length !== 1) throw new Error(`Expected one host tool: ${name}`);
  return matches[0];
}
export function outputItems(kind, calls = [], text = 'NATIVE_BOUNDARY_COMPLETE', reasoning = false) {
  if (kind === 'claude') return calls.length
    ? calls.map(c => ({ type: 'tool_use', id: c.id, name: c.name, input: c.arguments }))
    : [{ type: 'text', text }];
  return [
    ...(reasoning ? [{ id: 'rs_synthetic', type: 'reasoning', summary: [], encrypted_content: opaque }] : []),
    ...(calls.length ? calls.map(c => ({ id: `fc_${c.id}`, type: 'function_call', call_id: c.id,
      name: c.name, ...(c.namespace ? { namespace: c.namespace } : {}), arguments: JSON.stringify(c.arguments), status: 'completed' }))
      : [{ id: 'msg_synthetic', type: 'message', role: 'assistant', status: 'completed', content: [{ type: 'output_text', text, annotations: [] }] }]),
  ];
}
export function eventsFor(kind, model, output, id, tokens = usage[kind]) {
  if (kind === 'claude') {
    const events = [{ type: 'message_start', message: { id, type: 'message', role: 'assistant', model,
      content: [], stop_reason: null, stop_sequence: null, usage: { ...tokens, output_tokens: 0 } } }];
    output.forEach((block, index) => {
      const start = block.type === 'tool_use' ? { ...block, input: {} } : block.type === 'thinking'
        ? { type: 'thinking', thinking: '', signature: '' } : block.type === 'text' ? { ...block, text: '' } : block;
      events.push({ type: 'content_block_start', index, content_block: start });
      if (block.type === 'tool_use') events.push({ type: 'content_block_delta', index, delta: { type: 'input_json_delta', partial_json: JSON.stringify(block.input) } });
      else if (block.type === 'thinking') {
        events.push({ type: 'content_block_delta', index, delta: { type: 'thinking_delta', thinking: block.thinking } });
        events.push({ type: 'content_block_delta', index, delta: { type: 'signature_delta', signature: block.signature } });
      } else if (block.type === 'text') events.push({ type: 'content_block_delta', index, delta: { type: 'text_delta', text: block.text } });
      events.push({ type: 'content_block_stop', index });
    });
    events.push({ type: 'message_delta', delta: { stop_reason: output.some(b => b.type === 'tool_use') ? 'tool_use' : 'end_turn', stop_sequence: null }, usage: { output_tokens: tokens.output_tokens } });
    events.push({ type: 'message_stop' });
    return events;
  }
  let sequence_number = 0;
  const events = [], send = (type, data) => events.push({ type, sequence_number: sequence_number++, ...data });
  const response = { id, object: 'response', created_at: 1, model, status: 'in_progress', output: [], usage: null };
  send('response.created', { response });
  send('response.in_progress', { response });
  output.forEach((item, output_index) => {
    const added = item.type === 'function_call' ? { ...item, arguments: '' } : item.type === 'message' ? { ...item, content: [] } : item;
    send('response.output_item.added', { output_index, item: added });
    if (item.type === 'function_call') {
      send('response.function_call_arguments.delta', { output_index, item_id: item.id, delta: item.arguments });
      send('response.function_call_arguments.done', { output_index, item_id: item.id, arguments: item.arguments });
    }
    if (item.type === 'message') item.content.forEach((part, content_index) => {
      send('response.content_part.added', { output_index, content_index, item_id: item.id, part: { ...part, text: '' } });
      send('response.output_text.delta', { output_index, content_index, item_id: item.id, delta: part.text });
      send('response.output_text.done', { output_index, content_index, item_id: item.id, text: part.text });
      send('response.content_part.done', { output_index, content_index, item_id: item.id, part });
    });
    send('response.output_item.done', { output_index, item });
  });
  send('response.completed', { response: { ...response, status: 'completed', output, usage: tokens } });
  return events;
}
export function responseFor(kind, body, output, number, tokens = usage[kind]) {
  return { status: 200, headers: { 'content-type': 'text/event-stream', 'x-request-id': `synthetic-${number}`,
    'anthropic-ratelimit-unified-status': 'allowed', 'anthropic-ratelimit-unified-5h-utilization': '0.25',
    'anthropic-ratelimit-unified-5h-reset': '2000000000' },
  body: sse(eventsFor(kind, body.model, output, `${kind}_${number}`, tokens)) };
}
export const codexModel = {
  slug: 'gpt-6.1-sol', display_name: 'Synthetic GPT-6.1-Sol', description: 'Isolated native-client qualification',
  default_reasoning_level: 'low', supported_reasoning_levels: [{ effort: 'low', description: 'Low' }, { effort: 'high', description: 'High' }],
  shell_type: 'shell_command', visibility: 'list', minimal_client_version: '0.153.0', supported_in_api: true,
  priority: 4, base_instructions: '', model_messages: null, prefer_websockets: false, support_verbosity: true,
  default_verbosity: 'low', input_modalities: ['text', 'image'], supports_parallel_tool_calls: true,
  tool_mode: 'direct', apply_patch_tool_type: null, experimental_supported_tools: [],
  include_skills_usage_instructions: false, include_apps_usage_instructions: false, include_plugin_usage_instructions: false,
  context_window: 200000, max_context_window: 200000, auto_compact_token_limit: 190000,
  truncation_policy: { mode: 'tokens', limit: 10000 }, supports_reasoning_summaries: true,
  supports_reasoning_summary_parameter: true, supports_reasoning_effort_updates: true,
};
export function syntheticCredentials(kind, slot, generation = 0) {
  const jwt = extra => `eyJhbGciOiJub25lIn0.${Buffer.from(JSON.stringify({ exp: 4102444800, sub: `synthetic-${slot}`, email: `${slot}@example.invalid`, ...extra })).toString('base64url')}.synthetic`;
  if (kind === 'claude') return { format: 'claude-code', data: { claudeAiOauth: {
    accessToken: `synthetic-claude-${slot}-${generation}`, refreshToken: `synthetic-refresh-${slot}-${generation}`,
    expiresAt: 4102444800000, scopes: ['user:inference', 'user:profile'], subscriptionType: 'pro', rateLimitTier: 'default_claude_pro',
  } } };
  return { format: 'codex', data: { auth_mode: 'chatgpt', OPENAI_API_KEY: null, tokens: {
    access_token: jwt({ generation, 'https://api.openai.com/auth': { chatgpt_account_id: `synthetic-${slot}`, chatgpt_plan_type: 'pro' } }),
    id_token: jwt({ 'https://api.openai.com/auth': { chatgpt_account_id: `synthetic-${slot}`, chatgpt_plan_type: 'pro', user_id: `synthetic-${slot}` } }),
    refresh_token: `synthetic-refresh-${slot}-${generation}`, account_id: `synthetic-${slot}`,
  }, last_refresh: new Date().toISOString() } };
}
