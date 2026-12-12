### Official Antigravity client

The Antigravity row above describes the removed direct OAuth channel. Current
Antigravity access runs Google's official `antigravity` command-line client, as
Claude Code and Codex access runs theirs. The terms §6 restriction cited in
that row applies to this integration as well. The owner accepted it for their
own accounts; that is not provider authorization.

- **Boundary.** Only the official client talks to Google: sign-in
  (`antigravity login --no-browser`), token renewal, quota
  (`antigravity usage --json`) and inference (`antigravity acp`, its Agent
  Client Protocol server). The gateway has no Google endpoint, OAuth client,
  token exchange or client identity of its own.
- **OMP is the only agent.** The client runs a custom agent with no tools.
  OMP's system prompt is appended through the client's ACP system-prompt
  capability. OMP's tools are served from a loopback MCP server in the native
  worker, and each call is held until OMP returns its result. The client's
  `PreInvocation` hook asks the worker before every model call, so one OMP
  request is exactly one model call. Anything else (a native tool looping
  back, a second call, a call while OMP still owes a tool result) is refused
  at the gate and fails the request.
- **The gate is proven before it is trusted.** The client itself fails open:
  with 1.5.28, a hook that is absent, exits with an error or prints nothing
  lets the model call proceed. So before its first model call each worker
  runs the client once in a profile without an account, refuses the gate and
  watches its scripted model endpoint until the client has exited. The proof
  passes only if the gate was asked about that conversation, with the step
  count a grant is later bound to, and nothing arrived but the client's own
  title request (tool-less, and naming itself in its system instruction). A
  client that does not pass is not used (`native_capability_unavailable`).
- **One grant is one recorded response.** A grant is given only once the host
  has accepted the request. The gate question names the conversation and how
  many steps it holds, which cannot be fewer than when the request began, and
  the granted response is the one the client records after them. A response
  recorded before them, a second completed response, or a model call begun
  after it was never let through. The client's own retry of a blocked
  attempt, inside one invocation, is not one of these. A hook that stops
  working after the proof is caught only this way, afterwards: the response
  is discarded and the request fails (`native_gate_bypassed`), but that model
  call was made. A turn that fails for another reason is read for the same
  evidence and, when that shows none, again once the client has had the
  chance to shut down and write what it was doing. The host then stops
  inference through that client installation, on every account and for
  requests still waiting to dispatch, until the client is installed again (an
  update or a repair) or the server restarts.
  Discovery, quota and sign-in keep working. A request the caller cancels is
  not examined, nor is one whose record cannot be read: its worker and
  profile are discarded, so a bypassed call inside it is not seen. A hook
  that keeps failing is caught when the record of a later request shows it.
- **History.** A conversation continues natively while OMP's history only
  grows. Any other history is imported by the client itself: it replays the
  history in a second profile without an account against a scripted local
  model, and the resulting conversation is resumed in the signed-in profile.
  That profile holds no credential and its only model endpoint is the worker's
  loopback server. Imports happen for a new worker (a new session, and every
  credential renewal, which for Google's one-hour access tokens is hourly), a
  compaction, and turns another account served.
- **Account and protocol.** Provider family Gemini, channel Subscription;
  account views name it with `client: "antigravity"`. Managed OMP reaches it
  through the OpenAI Responses surface (`noli-openai-responses`).
- **Branding.** The provider is Google (label and mark). Antigravity names the
  client: its sign-in, its account row mark and its updates. Google's API-key
  and Vertex accounts stay Gemini. Models keep their makers' marks, so a Gemini
  model shows the Gemini mark whichever route serves it.
- **One model, several routes.** Antigravity and the Gemini API publish the
  same ids (`gemini-4-neon`), so a model both serve is one model in the picker,
  roles and usage. The subscription routes first and API keys follow. When the
  two protocol groups tie, OMP speaks the subscription's protocol. The Gemini
  API route declares the Gemini 4 thinking levels Google documents, so the
  shared model keeps them.
- **Resold models.** Other makers' models in the client's list (Claude) are
  offered as models of their own (`<id>-antigravity`, named "… (Antigravity)").
  Under their makers' ids they would join those makers' routes and narrow them
  to what this client supports.
- **Credentials.** The client's own token file, in a private profile per
  account. Inference workers hold the access token only. The refresh token
  exists only in the refresh-lease owner's profile, and renewal is the client's
  own exchange. Google does not rotate the refresh token, so a revoked peer
  leaves the account at `credential_replacement_required`.
- **Quota.** The client reports group buckets: `gemini-5h` and `gemini-weekly`
  gate Gemini models, `3p-5h` and `3p-weekly` gate every other model.
- **Install.** Selected from Google's release manifest by version and SHA-512,
  with the client's self-update disabled.

Known gaps against Claude Code and Codex:

- **Google refuses OMP's bundled system prompt, so these models get Noli's.**
  Seen on 2026-12-11 with client 1.5.29 and a Google AI Pro account whose
  quota was almost unused: a request is answered `RESOURCE_EXHAUSTED (code
  429)`, on Gemini and resold models alike, when its system prompt contains
  any one of several exact passages of OMP's own text. Only the system prompt
  is checked. For the models this client serves, OMP therefore renders a
  template Noli owns, tool descriptions stay in the tool definitions, and the
  worker moves the notes OMP appends for its `eval` tool into that tool's
  description. No text is reworded in transit. A user's own system prompt
  override, and OMP's bundled prompt when Noli's template fails to render,
  still go out unchanged and are refused as a spent quota, although none is
  spent. What is and is not covered, the upkeep when OMP changes and how to
  find a newly refused passage are in
  [antigravity-prompt.md](antigravity-prompt.md).
- **Imports are slow for long conversations.** The client re-reads the whole
  history on every replayed step. Measured with 1.5.28 against a local model:
  about 4 s for 20 tool cycles (86 KiB), 12 s for 100 (430 KiB) and 49 s for
  300 (1.3 MiB). A session pays this once per hour, after credential renewal.
  An import must finish within the gateway's first-event timeout (300 s; one
  replayed user turn is capped at 280 s). One that does not fails the request,
  and nothing of it is kept: every later request for that conversation repeats
  the import and fails the same way, until OMP compacts the history or another
  route takes the request. Claude Code and Codex restart without a replay.
  Keeping the native conversation across a renewal would remove this cost and
  is not implemented.
- The client composes its own prompt sections around OMP's system prompt.
- A system or developer message after the conversation has started cannot
  keep its role and returns a typed capability error; only leading ones join
  the appended system prompt.
- The model sees OMP's tools as `mcp_omp_<name>` with an added `toolSummary`
  argument; both are removed before OMP sees a call. Tool names are limited to
  56 characters. A tool whose schema declares a `toolSummary` argument, and a
  retained call that carries one, are refused.
- The client silently drops tool definitions beyond about 22k tokens from its
  prompt. The worker reads the client's own record of the model call behind
  each response and fails the request (`unsupported_tool`); it never
  continues with tools missing. A record it cannot read before the request,
  or cannot find for that call afterwards, fails the request too. The record
  exists only once the response has been generated, so that response is spent
  and no other route can take over mid-stream.
- The client's record of a response is authoritative for its text. Text the
  live stream did not carry is added from it, and streamed text it does not
  hold exactly fails the request. Blank lines the client puts before a reply
  are its own presentation and are dropped.
- Tool calls of one response run in order inside the client. OMP may return
  results in any order; each is released when the client asks for it.
- An import that ends in tool results continues on a synthetic `Continue.`
  user turn, because the client rejects an empty prompt. After a resume the
  client also adds its own note that subagents stopped.
- The client makes one title request of its own for each new conversation.
- Sampling controls, an output-token limit, structured output, strict tools, a
  forced tool choice, disabled parallel tool calls, a reasoning-summary style
  other than `auto`, an image detail level other than `auto` and any stream
  option but `include_obfuscation: false` cannot be expressed and return a
  typed capability error. Orchestrator entries in the client's model list are
  multi-model agent modes and are not offered.
- A rejection for a spent model group (HTTP 429) closes only the model that
  was asked for. Other models of that group on the same account are each
  tried once and rejected until the next usage read, about a minute later,
  closes the whole group.
- These client internals are relied on and are not documented interfaces: the
  token file path and format, the `AGY_CLI_*` environment switches, the
  `PreInvocation` hook's refusal and the conversation and step count in its
  question, the wording of the title request, and read-only reads of the
  client's SQLite conversation store. The ACP capabilities, the gate question
  and the title request are checked on every worker start; the others fail
  closed with a typed error when a release changes them.

