# Gateway — GW-81 managed OMP 18.8.2 surface

The feature inventory below is source-derived; the [recorder](#recorder) adds actual loopback wire captures for the adopted client APIs. Neither is packaged runtime certification. Sources: `OMPSDK` = `@oh-my-pi/pi-coding-agent` 18.8.2 extracted at `/tmp/gw/ompsdk/package`; `PIAI` = `@oh-my-pi/pi-ai` 18.8.2 at `/tmp/gw/piai/package`. Both versions are declared at `package.json:2-3`. Bridge baseline is omp-noli `bc8ea4c131b746e7d1609159acab4582bb565acf`; this baseline predates gateway.bind and is not loaded by the recorder. CPA and pricing pins, adoption decisions and gate definitions are in [inventory.md](inventory.md).

This is the historical SDK surface inventory, not the current subscription
implementation contract. Subscription inference now runs only through the
installed official Claude Code and Codex clients, with no direct subscription
transports or Gateway-emulated provider identity. References below to removed
adapters, their tests and other subscription providers are historical
evidence, not supported routes.

“Emits” below means an implemented SDK serializer can emit the field for matching model capabilities/options. It does **not** mean every managed turn emits every option. Compatibility flags, provider name, endpoint, auth type, model and session state affect output. A loopback capture using the actual managed provider registration is required to establish the precise Noli projection. Do not infer host-root conventions from another SDK: PIAI Gemini explicitly expects the API-version segment in its custom base URL.

## API kinds and gateway disposition

`PIAI:src/types.ts:75-92` enumerates all sixteen API kinds below. The gateway must not silently allow an unbound native API as an escape hatch. A provider family can be supported upstream without preserving its proprietary OMP API kind downstream: #74a projects it through a supported client protocol with explicit capabilities.

| OMP API kind | Source wire behavior / intended managed binding | Inventory and gates |
|---|---|---|
| `anthropic-messages` | Messages streaming with tools, image input, thinking and cache. Set gateway base URL to listener **root**; PIAI appends `/v1/messages` (`providers/anthropic.ts:2293`). Caller token is a local API-key-shaped credential, not provider OAuth material. Gateway owns provider auth/identity upstream. | GW-INV-022,030–031,044–045,070; GW-83-SURFACES, GW-85-CLAUDE, GW-74-BIND |
| `openai-completions` | Despite its name this is **Chat Completions**, not legacy text `/v1/completions`. `providers/openai-completions.ts:1957-2158` creates `messages`, tool definitions/choice, streaming usage and compatibility-governed options. Bind `/v1` base. | GW-INV-019,032,043–045,089; GW-84-LOSSLESS, GW-86-OPENAI, GW-98-PROVIDERS |
| `openai-responses` | HTTP Responses with input items, instructions, reasoning, tool schemas, stateful optional chains and cache options (`providers/openai-responses.ts:1517-1670`). Bind `/v1` base; preserve explicit model capability flags rather than assume official-host behavior on loopback. Remote context maintenance also uses `POST /v1/responses/compact` (see compaction feature row). | GW-INV-021,044–045,088–089,117; GW-84-LOSSLESS, GW-86-OPENAI, GW-86-COMPACT |
| `openai-codex-responses` | Codex Responses SSE/WS, provider session state, optional steering and delta chaining (`providers/openai-codex-responses.ts:1530-1607,1870-1943,2041-2044,2106-2133`). #74a must record whether native registration can bind loopback without OAuth parsing; otherwise expose Codex models through `openai-responses` and explicitly preserve supported wire capabilities. Native transport is not permission for direct ChatGPT egress. | GW-INV-021,033,062–063,069,088; GW-86-OPENAI, GW-74-BIND |
| `openrouter` | SDK union of Responses/Chat options (`types.ts:80`); provider-specific sticky session/cache/routing fields. Project generic compatible upstream models through a concrete supported Chat/Responses API; upstream-provider attribution remains distinct from configured provider. | GW-INV-043,082,089; GW-98-PROVIDERS, GW-84-LOSSLESS |
| `azure-openai-responses` | Native Azure registration/auth/versioned deployment URLs are **excluded** from this milestone's managed binding. A user-configured compatible endpoint is supported only through GW-INV-043 with its explicit claims; do not promise the native Azure adapter. | GW-INV-043,113; GW-74-BIND negative coverage |
| `google-generative-ai` | `providers/google.ts:15-50` builds `${base}/models/${id}:streamGenerateContent?alt=sse` and `x-goog-api-key`. Project generic compatible upstreams through gateway `google-generative-ai` with custom base URL **`/v1beta`**, not root. PIAI Gemini explicitly expects the API-version segment in its custom base URL. | GW-INV-023,034,044–045; GW-88-GEMINI, GW-74-BIND |
| `google-gemini-cli` | Cloud Code Assist project/model/request envelope (`providers/google-gemini-cli.ts:419-435,1248-1335`); native SDK needs Google auth/project context. Project Gemini CLI/Antigravity upstream models through gateway `google-generative-ai` or another capability-compatible supported surface; provider envelope/token stays server-side. CPA's Gemini login is absent at the pin. | GW-INV-037–038,045; GW-88-GEMINI, GW-74-BIND |
| `google-vertex` | Shared Gemini body with Vertex project/location/auth and header-based tier (`providers/google-shared.ts:806-910`, particularly 827-839). Managed client uses the gateway Gemini surface; Vertex credentials/project selection live in #88, never OMP env/JSON files. | GW-INV-036,044–045; GW-88-VERTEX, GW-74-BIND |
| `devin-agent` | Proprietary native API kind (`types.ts:90`); gateway #98 adapts Devin upstream and projects a supported client protocol. Do not send arbitrary native Connect RPC to the gateway or leave native direct auth enabled. | GW-INV-042; GW-98-PROVIDERS, GW-74-BIND |
| `bedrock-converse-stream` | Native AWS EventStream/SigV4 not among gateway client surfaces or milestone provider families. **Excluded native binding**; explicit compatible upstreams are a different path, not a claim to implement Bedrock Converse. | GW-INV-001,043,113; GW-74-BIND negative coverage |
| `ollama-chat` | Native Ollama API **excluded**; an Ollama OpenAI-compatible endpoint can be configured explicitly via generic provider capability declarations. | GW-INV-043,113; GW-74-BIND negative coverage |
| `cursor-agent` | Proprietary native agent/auth **excluded**, no direct managed fallback. | GW-INV-113; GW-74-BIND negative coverage |
| `factory-droid-agent` | Proprietary native agent/auth **excluded**, no direct managed fallback. | GW-INV-113; GW-74-BIND negative coverage |
| `gitlab-duo-agent` | Proprietary native agent/auth **excluded**, no direct managed fallback; unrelated GitLab forge credentials remain intact. | GW-INV-113; GW-74-BIND/GW-74-CUTOVER negative coverage |
| `apple-foundation-models` | Native local Apple model API **excluded** from gateway certification; do not silently make it an unmanaged fallback. | GW-INV-113; GW-74-BIND negative coverage |

SDK speech/transcription/embedding/rerank/video/image server helpers are not additional managed conversational API kinds. Standalone audio/video/realtime endpoints are intentionally excluded (GW-INV-026/028/029). Image generation/edit and image tools are explicitly owned by #99 (GW-INV-027/086/093/094), separately from multimodal image **input** in conversations. Gemini Interactions is an upstream capability (#88), not an API kind emitted by this SDK's managed conversation interface.

## Emitted request/response feature map

Every feature below must either pass unchanged on its same-protocol route or fail explicitly before upstream dispatch if unsupported. Cross-protocol translation requires a capability proof; “the JSON parsed” is insufficient. Fields already omitted by the SDK cannot be attributed to gateway preservation.

| Feature | Source evidence and field behavior | Gateway ownership / acceptance |
|---|---|---|
| Common model and role selection | SDK model ID/provider/API, output/context ceilings, reasoning/tool/vision/compat claims select serializer behavior (`types.ts:75-103`; each builder below). Role/effort selection is OMP configuration, not a common wire `role` field. | #89/#90/#74a; GW-INV-081–089,110; GW-89-CATALOG/GW-74-FALLBACK. Resolve aliases without hiding actual serving model. |
| Anthropic message blocks and tool cycles | `anthropic.ts:1530-1545,4830-4915`: ordered system/messages, text/image, `tool_use`/`tool_result`, IDs, argument JSON, tool definitions, metadata, max_tokens and stream. Preserve server-tool content blocks and fallback blocks rather than treating every block as text. | #84/#85; GW-INV-022,044–045; GW-84-LOSSLESS/GW-85-CLAUDE. Multiple calls/results, errors and image-bearing results need separate fixtures. |
| Anthropic thinking identity | `anthropic.ts:1538-1542,2772-2795,2939-2941,4687-4761`: enabled budget/adaptive/between_tools/disabled are capability-dependent, display and `block_binding.prefix_mismatch_behavior`, thinking signature deltas, `redacted_thinking.data`. | #84/#85; GW-INV-045,087; GW-84-REJECT/GW-85-CLAUDE. Opaque signatures bound to account/model cannot be synthesized or carried to unrelated fallback model. |
| Anthropic context/compaction/effort | `anthropic.ts:4778-4915,5158-5162`: `context_management.edits` (keep thinking, legacy compaction), on-demand `compaction:{type:summarize,...}`, signed/encrypted compaction replay, `output_config.effort`, `task_budget`, per-message effort/tool-change control blocks; body `anthropic_beta` only on relevant Vertex paths. | #84/#85/#88; GW-INV-045,070,087; GW-84-LOSSLESS/GW-84-REJECT/GW-85-CLAUDE. Anthropic Messages compaction and OpenAI Responses compact are distinct adopted mechanisms. |
| OpenAI remote server compaction | `OMPSDK:src/session/compaction-methods.ts:13-16,43-49` puts remote server compaction first by default. `src/session/session-maintenance.ts:4857-4926` invokes provider-native `compact` with resolved credentials, session/cache IDs, provider state and cancellation. The reviewed pi-agent-core `src/compaction/openai.ts:342-373,806-914` implements `POST /responses/compact`; with gateway `/v1` base this is `/v1/responses/compact`. This is a real context-maintenance request, not merely replay of a compaction block. | #83 adds authenticated client route; #86 implements upstream compact execution and opaque output continuity. GW-INV-045,117; GW-83-SURFACES/GW-86-COMPACT. Preserve model/input/instructions and returned compacted items losslessly, attribute/account for the side request, propagate upstream errors/cancel, and replay encrypted output only with compatible credential/model continuity. No direct-provider bypass or disabling remote compaction to avoid the route. |
| Anthropic native server fallback | `anthropic.ts:4835,4912` can emit `fallbacks`. This is a **third model-switch mechanism**, distinct from OMP `retry.fallbackChains`. | #74a/#90 must disable/unadvertise independent native fallback for managed bindings, or constrain it to exactly the unified policy with observable serving model; the contract is OMP alone switches managed models, so default is disabled. GW-INV-110; GW-74-FALLBACK. Do not promise opaque field pass-through that violates policy. |
| Anthropic prompt cache | `anthropic.ts:443,3525-3526,3864-3893,4073-4114,4844-4846`: ephemeral cache controls, cloned TTL/scope fields, stable system/tool/message breakpoints. Cache writes/read usage is separate from normal input. | #84/#85/#92; GW-INV-044–045,095; GW-84-LOSSLESS/GW-92-USAGE. Preserve 5m/1h distinction and zero versus missing. |
| Chat message roles, tools and sampling | `openai-completions.ts:1957-2158`: system/developer role chosen by compatibility, `tools[].function` schemas, strict mode, tool_choice, messages with tool-call IDs, stream_options.include_usage, store, max_tokens versus max_completion_tokens; supported sampling/penalty/stop/service-tier fields only. Empty tools versus omitted tools have different history behavior. | #84/#86/#98; GW-INV-019,044,089; GW-84-LOSSLESS/GW-98-PROVIDERS. Preserve actual serialized payload, not hypothetical SDK options. |
| Chat reasoning/provider extensions | `openai-completions.ts:172-207,246-284,2147-2158`; `openai-shared.ts:1095-1099,1174-1182`: reasoning_content/reasoning/reasoning_text, signed thinking_blocks and Google/Vertex thought_signature metadata; provider dialect `thinking`, `enable_thinking`, reasoning_effort and extraBody. | #84/#98; GW-INV-043–045,064–065,087; GW-84-LOSSLESS/GW-84-REJECT. Do not confuse plaintext reasoning with signed opaque replay. |
| Responses request items and tools | `openai-responses.ts:1543-1670`; `openai-shared.ts:1504-1513,1811-1817,1862-1913`: `input`, `instructions` or developer items, function/custom/computer call and output IDs, strict schemas and named/auto/required/none choice; custom tool wire names such as apply_patch and grammar. | #84/#86; GW-INV-021,044,066; GW-84-LOSSLESS/GW-84-REJECT. No silent gateway repair of orphan outputs or flattening native tools to text. |
| Responses reasoning and encrypted replay | `openai-responses.ts:143-146,1548-1553`; `openai-shared.ts:1975-1979`; `openai-codex-responses.ts:2597-2598`: optional encrypted reasoning include, native history items and serialized thinking signature record. | #84/#86; GW-INV-045; GW-86-OPENAI. Replay same-model/account semantics; an alternate model must not consume an encrypted history blob. |
| Responses storage/stateful chaining | `openai-responses.ts:127-130,479-502,528-536,561-587,768-770`: store true/false, optional previous_response_id with delta input and account-bound state; custom endpoint compatibility may disable chaining. Codex stale-anchor errors trigger SDK full-history replay (`openai-codex-responses.ts:2106-2133`). | #86/#90/#91; GW-INV-021,050,061–063; GW-86-OPENAI/GW-91-STREAM. Pin stateful chain to origin account, reject stale/mismatched anchors explicitly; recording includes second turn and account change. |
| Responses/Codex transport and steering | `openai-codex-responses.ts:1556-1594,1870-1943,2041-2044`: stream, HTTP versus WebSocket, previous-response delta, steering inputs and authoritative post-hook wire state. Native WS is stateful and not a generic retriable HTTP POST. | #83/#86/#91; GW-INV-021,062–063; GW-91-STREAM. Commit boundary at client-visible/accepted input semantics, cancel propagation, no duplicate replay after acceptance. A submitted steer rejected with `unsupported_native_inflight_message` retains that allowlisted code at both top-level and nested error positions in a sanitized native WS terminal, so OMP settles the claim and disables unsupported live steering; private provider text is not forwarded, the ledger still records the 400 failure, and the gateway never retries the submitted input. |
| Configuration-update effort controls | `openai-responses.ts:399-404`; `openai-codex-responses.ts:1603-1607`: stable request effort baseline with later `configuration_update` items when model supports it. | #84/#86/#89; GW-INV-088; GW-86-OPENAI/GW-89-CATALOG. Test effort change on second turn; never strip control item as unknown content. |
| OpenAI cache and hosted-router options | `openai-responses.ts:1492-1514,1582-1605,645-659`; `openai-completions.ts:1930-1954`: prompt_cache_key, optional retention 24h, prompt_cache_options mode/TTL and explicit block breakpoints; OpenRouter session_id/cache_control/caching fields gated by host capabilities. | #84/#86/#98; GW-INV-050,064–065,089; GW-84-LOSSLESS/GW-98-PROVIDERS. Loopback provider rename must not accidentally remove required cache/session behavior. |
| OpenAI optional native output controls | `openai-responses.ts:1604-1626`: include, stream_options.include_obfuscation, output limit and text verbosity; stopSequences/frequencyPenalty are not emitted by that Responses builder. Codex service_tier follows final post-hook wire payload (`openai-codex-responses.ts:1937-1941`). | #84/#86/#92; GW-INV-021,044,064–065,095; GW-84-LOSSLESS/GW-92-PRICING. Do not call an SDK-omitted field gateway loss; preserve explicit extension/schema fields received from hooks or raw clients. |
| Gemini message/image/tool parts | `google-shared.ts:226-272,353-369,806-825`: contents with roles/parts, text, inline image data, functionCall/functionResponse and tools.functionDeclarations; schema spelling chosen by model compatibility. | #84/#88; GW-INV-023,044–045; GW-84-LOSSLESS/GW-88-GEMINI. Tool response pairing, multimodal results and unknown same-protocol fields remain intact. |
| Gemini reasoning/signatures | `google-shared.ts:111-124,226-270,864-877`: `thought:true` denotes reasoning, while `thoughtSignature` can occur on text or calls and does **not** itself mean thought content; thinkingConfig includeThoughts/thinkingLevel/thinkingBudget. Native CLI explicit-off suppression (`google-gemini-cli.ts:1274-1295`) differs from simply omitting thinkingConfig. | #84/#88; GW-INV-045,079,087; GW-84-REJECT/GW-88-GEMINI. Preserve signatures attached to their original parts; no universal placeholder-signature trick on Vertex. |
| Gemini generation/cache/service tier | `google-shared.ts:814-904`: maxOutputTokens/temperature/topP/topK/presencePenalty, systemInstruction, functionCallingConfig mode/allowedFunctionNames, cachedContent opaque resource (incompatible with request-level system/tools/toolConfig), direct Gemini body serviceTier versus Vertex header. | #84/#88/#92; GW-INV-023,036,045,095; GW-88-GEMINI/GW-88-VERTEX. A source builder has no general responseJsonSchema option here; raw payload rules still require preservation/validation when explicitly configured. |
| Provider response identity/usage/errors | `types.ts:1197-1264`: responseId, upstreamProvider/upstreamModel, serviceTier, usage, stopReason/details, errorStatus/errorId and input transformations. SDK-computed cost is not the new authoritative ledger cost. | #82/#92/#100; GW-INV-095,102,112,115; GW-92-USAGE/GW-100-USAGE-UI. Join per-message usage to attempts.upstream_response_id; do not synthesize a zero price for missing evidence. |
| Image output/tool generation | `openai-codex-responses.ts:1284-1296` retains image URLs/file IDs as input replay; SDK assistant content includes ImageContent (`types.ts:1205`). Hosted image-generation tool payload/result and standalone generation/edit are different surfaces. | #99/#84; GW-INV-027,044,086,093–094; GW-99-IMAGES. Bounded attachments; unsupported model rejected before billed dispatch. |

Managed `noli-codex` registration sets `compat.supportsSteering: false`, so OMP
queues user steering for the next native model-call boundary rather than
probing live steering with a failing frame. This follows the active planning
model during pre-walk, regardless of the selected implementation model.
Native OMP owns queue promotion, consumption, history and handoff; the gateway
does not cancel/restart generation or replay completed tools. Other native
protocol projections and raw WebSocket ingress retain their steering behavior.
The credential-free `managed_codex_boundary_steering_survives_native_prewalk`
scenario drives actual OMP RPC, a planning-time steer, and a promoted skill
after the first write. It checks instruction retention, no in-flight steering
frames and no repeated planning/write, while retaining native side requests and
the verification checklist. This is loopback qualification, not live-provider
or packaged-runtime certification.

Managed native Anthropic projections set `compat.injectClaudeCodeInstruction:
false`. OMP 18.10.4 defaults custom Anthropic registrations to OAuth request
shaping even when authenticated with a local Gateway token. Without this
override, OMP adds a billing/identity pair and the subscription adapter adds
another, leaving a changing client billing hash ahead of the caller's prompt.
The Gateway owns the single subscription identity and final body signature;
native API-key dispatch adds neither. Projections without a native Anthropic
candidate retain their SDK compatibility defaults.

Subscription and API-key accounts serving the same model id are one model with
several routes: the picker, roles, usage and model comparison key on the id,
never the channel. Claude Code quick picks (`default`, `opus`, `…[1m]`) are not
models: discovery records the model each resolves to (`variant_of`), and the
catalog registers the shortcut as an alias of that model on every account and
channel, so a role or saved conversation naming a shortcut also routes to API
keys and records usage under the model. Usage recorded under a shortcut before
this stays its own "Claude Code <shortcut> (alias)" row: the model it meant then
was not recorded. A shortcut retained from before targets were recorded keeps
its subscription-only route until that account is discovered again. A managed
model's OMP provider follows the accounts serving it (`noli-codex` for Codex
subscriptions, `noli-openai-responses` for OpenAI API keys); saved selectors,
picker preferences and saved Auto choices name the model by id, so they survive
that change. Signed thinking stays bound to its composition: blocks minted through a
subscription's official client carry that client's prefix and are dropped
before a direct API-key dispatch (and the reverse), because Claude's prefix
check rejects them with a 400 "bound to a different conversation". OpenAI
encrypted reasoning is already bound to its exact account.

The same check rejects every signed block after any rewrite of an earlier
message. Two rules keep that from stranding a conversation. Managed models
register OMP's own image budgets for a non-official base URL
(`imageCountBudget: 90` for Anthropic, 200 for Codex and OpenAI Responses),
because a provider OMP's rules do not name keeps only 5 images and replaces
older ones with a placeholder, which also drops the prompt cache. And when the
400 still happens, the Gateway passes it on in Anthropic's
grammar, path numbers only (``messages.N.content.M: Invalid `signature` in
`thinking` block. The block is bound to a different conversation``), so OMP's
prefix-binding recovery strips the bound thinking from that block on and
retries. Any other provider text stays sanitized.

`managed_identity_is_owned_by_gateway_across_resume` runs real SDK registration
and request generation, then the native adapter against loopback. It covers a
new chat and serialized history produced using the old projection, including
signed thinking and completed tools. Existing chats need no deletion or history
migration: restart the hosting Noli server/managed process to load the new
projection. The corrected prefix may require a fresh cache write; this scenario
proves request construction, not upstream cache hits or subscription savings.
Run with `NOLI_OMP_SDK_ROOT` selecting SDK 18.10.4 and Bun on `PATH`:
`cargo test -p noli-gateway --test anthropic managed_identity_is_owned_by_gateway_across_resume -- --ignored --exact --nocapture`.

Native-only Claude route pools also project long-cache support when prompt
caching is supported. Explicit OMP `providers.cacheRetention` choices (`long`,
`short`, `none`) are honored. With `auto`, OMP 18.10.4 treats the managed local
token as OAuth-shaped and selects one hour, including when the selected native
upstream account uses an API key. One-hour cache writes have a higher API price
than five-minute writes; use `short` for workloads that do not benefit from the
longer lifetime. The Gateway does not rewrite caller TTLs or enable keep-alive
requests. Existing cache-read and 5m/1h-write accounting remains unchanged.

Supported native model profiles additionally enable incremental tool changes
and per-message effort controls, with mid-conversation system-message support.
Tool additions and active-set removals/reactivation preserve the existing
non-deferred tool prefix; OMP retains inactive definitions during the process.
Changing a tool schema or losing an inactive definition across process restart
can still require a fresh cache write in SDK 18.10.4. Effort changes preserve the
top-level effort baseline. OMP owns the control messages and their persisted
replay. Projection and upstream beta selection share the same pinned model
profile, including dated/latest IDs. Aliases use the underlying
upstream model, not their display name. A pool containing any compatible-provider
or other-protocol candidate retains conservative SDK defaults for these cache
extensions; unknown model profiles do not gain incremental controls.

The Messages decoder retains mid-conversation `system` messages as opaque native
envelopes, including effort controls, tool changes and message metadata. Native
round trips preserve their position and fields; cross-protocol translation
rejects them rather than moving instructions to the top-level system prompt or
dropping controls. Tool/effort controls still participate in model capability
checks even when no top-level tools or thinking configuration is present.

`managed_cache_controls_preserve_prefixes_across_resume` exercises actual SDK
registration and generation for explicit retention choices, auto retention,
tool/effort changes, old saved history and subsequent serialized resume. It sends
the captured requests through catalog validation/translation and both native
account channels to a loopback upstream, preserving signed thinking and the
single-owner identity contract. Run with
the same SDK/Bun environment:
`cargo test -p noli-gateway --test anthropic managed_cache_controls_preserve_prefixes_across_resume -- --ignored --exact --nocapture`.


`PIAI:src/providers/inference-headers.ts:35-57` is precise:

- Anthropic protocol with a session ID sets `X-Claude-Code-Session-Id` regardless of provider label.
- OpenAI protocol sets `session_id` and `x-client-request-id` **only when `provider === "openai"`**. Renaming the provider to `noli-openai` does not automatically keep those headers. #74a must explicitly project a gateway session hint and prove it in a capture.
- `opencode-go`/`opencode-zen` set `x-opencode-session`; Vercel gateway adds referer/title. Neither is a universal OMP parent-session protocol.
- `prompt_cache_key` is emitted separately by OpenAI builders; it is a cache/affinity hint, not authenticated caller identity.
- `withInferenceUserAgent` (`inference-headers.ts:63-85`) adds the OMP default only when no explicit User-Agent exists. OAuth fingerprints can override it.

The common helper has **no parent/subagent header**. The SDK `before_provider_request` hook is a payload event (`OMPSDK:src/extensibility/extensions/types.ts:834-842`), not evidence of an already emitted authenticated parent ID. CPA recognizing pi/OpenCode/Codex headers does not prove OMP emits every one of them. #74a must observe the real task/subagent runtime and bind child/parent hints within the root caller capability. Hints may misattribute only within that caller's session; they never grant another caller's account/session access. #90 tests parent sharing both enabled and disabled. Gates: GW-74-BIND, GW-90-AFFINITY; rows GW-INV-050/051/113.

## Unified roles and fallback contract

Source anchors: `OMPSDK:src/session/settings.ts:680-842` declares retry options; `src/session/retry-fallback-chains.ts:19-22,155-173` resolves chains; `src/config/model-settings.ts:63-81` includes enabledModels/disabledProviders. The exact selector restrictions and deep-merge behavior must be verified against the pinned runtime, not guessed from YAML syntax.

1. One stored RoutingPolicy supplies roles (primary, effort, ordered fallbacks), triggers, switch-back, model rules and account scheduling. Nine account modes are Expiring soonest (default), Balanced, Take turns, One at a time, Subscriptions first, Save for later, Lowest cost, Fastest, Your order. Expiring soonest ranks eligible subscription allowances by earliest fresh future reset, unknown last, with Balanced ties; explicitly stored modes remain unchanged. Affinity and parent sharing are independent toggles.
2. #90 compiles account selection. #91 rotates credentials only before stream commitment. For `ManagedSession` it **never substitutes a different model**.
3. #74a projects the same role policy into OMP modelRoles and retry.fallbackChains/fallbackRevertPolicy. Managed OMP enables same-model native recovery with maxRetries 2; modelFallback, usageAwareFallback and waitForUsageReset remain off. Cross-model hard-error/refusal replay stays disabled. Native Anthropic server fallbacks must not become an independent routing layer.
4. Exhausted eligible accounts produce protocol-native 429 + Retry-After. Stream errors also carry the native retry-delay hint, since they cannot add HTTP headers. Overload produces 503 (OpenAI/Gemini) or 529 overloaded_error (Anthropic), invalid/capability errors 400. Post-first-byte errors terminate the gateway request without proxy replay. OMP 18.9.1 owns partial-text socket-close continuation, retaining completed tool results; diagnostic codes must not impersonate its native retry control markers.
5. Internal background calls select roles and fallbacks in the gateway, with no OMP model fallback layer. Thread titles use `title` / `Component::ThreadTitle`; staged-diff commit messages use `commit` / `Component::CommitMessage`, followed by Noli's existing Git execution path with the message on stdin. Shared policy resolution (#90) uses `title → smol → default`, `commit → smol → default`, and `review → slow → default`. Each of `council-1`, `council-2`, and `council-3` resolves only its own explicit route: unset or unready is unconfigured, never inherited from default or another council member. Other roles fall back to `default`; only the whole permitted chain having no ready model makes a role unavailable. Fleet and machine policy composition is unchanged, and managed OMP projects the same resolved routes and fallback order. #94a migrates explicit legacy selections only, never infers vendor defaults. Memory extraction remains OMP-native through the same managed binding.
6. Noli owns managed modelRoles/retry keys; native settings edits are rejected/read-only with an actionable explanation. User config and system-installed OMP are not rewritten. There are not two independent fallback settings pages.

Subscriptions come first under every account mode (#183). For each model the router splits candidates into the subscription tier (Claude and Codex subscriptions, Gemini CLI, Antigravity) and the metered tier (API keys and other paid channels). The chosen mode picks within the subscription tier; metered candidates follow only as failover, and lead only when no subscription can take the request because each is at its usage limit, cooling down, busy or already tried — the same signals Subscriptions first used. Within the metered tier the same mode applies, so Subscriptions first now behaves exactly like Balanced (it still decodes; the picker offers it only while selected). A conversation bound to an API key returns to a subscription once one is ready again. The policy toggle "Fallback to API keys on subscription exhaustion" (`api_key_fallback`, default on; a missing field means on) turns the metered tier off for any model that has at least one enabled subscription able to serve the request: the request then reports the subscriptions' limit or cooldown exactly as a subscription-only pool does. Models without subscription candidates keep using their API keys. The field is fleet policy with machine overrides; because older members reject an unknown policy key, a machine writes it only after every member receiving policy has answered the `gateway_policy_capabilities` probe, and members of this version keep (without applying) policy keys they do not know.

Trusted server-owned title, commit and Judge calls each receive a fresh auxiliary native conversation from their authenticated, runtime-local task capability. They work before an OMP session exists and do not reuse the main conversation, another helper's history, a repeated task ID or a capability from an exited runtime. Component/task attribution, accounting, expiry and cancellation still use the same admitted task capability; no request header or prompt text grants native authority.

Coverage: GW-INV-090/097/103–110/113/116; GW-74-FALLBACK, GW-90-MODES, GW-90-BOUNDARIES, GW-91-RETRY, GW-94-INTERNAL.

## Recorder

- `crates/noli-gateway/tests/omp_surface.rs` drives downloaded SDK **18.8.2** entry points through `tests/support/omp_surface.ts` against Rust `MockUpstream`. Actual captures are committed at `crates/noli-gateway/tests/fixtures/omp/<api>/tool-cycle.json`: ten groups, 21 HTTP requests. Recording and a separate byte-identical comparison passed without provider credentials.
- Native transports recorded: Anthropic Messages, OpenAI Chat, Responses, Codex Responses **HTTP**, and Gemini. OpenRouter/Devin directories explicitly project Chat; Gemini CLI/Vertex directories explicitly project Gemini. These four projections do not prove proprietary native auth, provider channels, or #74a registration. Native Codex HTTP accepted the dummy local caller marker without a provider JWT.
- Each tool cycle includes system text, image input, two SDK-parsed calls, image-bearing results, and a second completed turn. Captured features include Anthropic budget thinking/signature and 1h cache, Responses/Codex encrypted reasoning replay and effort change, and Gemini base64 signatures/thinking budget with the exact `/v1beta/models/...:streamGenerateContent?alt=sse` URL. Responses are scripted, not live-provider observations.
- `responses-compact` calls pi-agent-core's real `requestOpenAiRemoteCompaction`: authenticated `POST /v1/responses/compact`, model/input/instructions, and returned encrypted item replay in the next actual Responses request through `providerPayload`. It does not exercise the session-maintenance scheduler or gateway account attribution.
- Envelopes contain `requests` (method/path/query, redacted headers, `body`, `bodyRaw`), ordered `scriptedResponses`/SSE framing, and `provenance` (SDK results/events, package versions, package-tree/manifest/install-lock SHA-256). Generated identities and measured clocks are normalized; repeated-ID relationships, opaque signatures/ciphertext, item ordering and missing/null/empty values remain intact. `bodyRaw` differs from captured bytes only by documented identity substitutions.
- Each child receives an isolated temporary HOME/profile and cleared environment except explicit runtime PATH. No operator credentials or bridge are loaded. An exact-mock-origin fetch guard rejects redirects and passes an external-URL rejection control; unexpected WS is rejected. This guards SDK fetch, not arbitrary OS networking. Headers are redacted before writing; recorder/offline tests reject a leaked local caller marker.
- Install separately with `bun add --ignore-scripts --exact @oh-my-pi/pi-coding-agent@18.8.2 @oh-my-pi/pi-ai@18.8.2 @oh-my-pi/pi-agent-core@18.8.2 ajv@8.20.0`. Export `NOLI_OMP_SDK_ROOT` pointing to that directory (`node_modules` plus `bun.lock`). From the repository root, use `umask 077; NOLI_RECORD_OMP=1 cargo test -p noli-gateway --test omp_surface -- --ignored --nocapture`. Add `NOLI_OMP_CHECK=1` for comparison without accepting changes; distribution digest differences remain visible. Normal `cargo test -p noli-gateway --test omp_surface` checks the committed corpus offline. Gates: `GW81-RECORD`, `GW81-CORPUS`; fixtures name their inventory rows.
- Remaining integration belongs to #74a/#89 (registration, task/session identity, excluded-API filtering, fallback advancement), #86/#91 (WS/steering, stateful/stale-anchor behavior, errors/cancellation), and provider stories (auth/channel/capability variants, custom/computer tools, alternate cache/thinking modes). This two-turn corpus is not certification of every source-derived feature. Real-account and packaged performance/restart/sync gates remain #97.

`tests/translation.rs` consumes the recorded `bodyRaw` from the four native
client API groups directly; there is no second generated corpus. It checks exact
same-protocol bytes and explicit success-or-capability-error outcomes for all
targets. `tests/protocol_stream.rs` consumes both scripted turns, assembles tool
JSON split at every byte (including UTF-8), retains final usage and exercises SSE
and Responses WebSocket framing. Property tests cover arbitrary/partial streams
and same-protocol request byte fidelity.

`tests/translation_review.rs` compares both recorded Responses turns with their
terminal nonstream output and re-emits every authoritative item, including native
IDs, status and annotations. Its opt-in `responses_completion_replays_through_pinned_omp_consumer`
test feeds gateway-generated text/reasoning events into the actual 18.8.2
`processResponsesStream` consumer and asserts native history, end events and replay
signatures. `responses_recorded_tool_ids_survive_pinned_omp_next_turn` additionally
decodes and re-encodes the recorded tool turn, then invokes the pinned SDK's
next-turn conversion to verify original function item IDs survive without hashing.
Use the same `NOLI_OMP_SDK_ROOT` installation as the recorder and run
`cargo test -p noli-gateway --test translation_review -- --ignored`; these isolated
tests do not contact a provider or load operator credentials.

Provider-specific controls seen in this SDK—context management, cache-breakpoint
scope, previous_response_id, configuration_update, native/custom tools and signed
Gemini call parts—are not flattened to ordinary text. Native routes preserve them;
foreign routes reject when the canonical model cannot express their semantics.
`StreamEvent::ContentBlock` replaces accumulated content at its index and carries
opaque replay without duplicating deltas. Explicit request-model capabilities
gate tools, parallel tools, reasoning, images, files, audio and structured output.
Cross-family opaque replay is rejected even when client input lacks a Gateway
origin. Gates GW-84-LOSSLESS/GW-84-REJECT/GW-84-RULES cover these #84 rows; this is
codec/core evidence, not live-account or packaged-platform certification.
