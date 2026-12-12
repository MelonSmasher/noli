# Noli's system prompt for Antigravity models

Models served by the official Antigravity client do not get OMP's bundled
system prompt. OMP renders a template that Noli owns instead:
`crates/noli-server/src/gateway/antigravity-system-prompt.md`. This page says
why, what exactly Noli changes, and what to do when OMP or Google changes.

Getting around a provider's block is the owner's decision for their own
accounts. The terms and the risk are recorded under
[Official Antigravity client](inventory.md#official-antigravity-client).

## Why

Google answers `RESOURCE_EXHAUSTED (code 429)` to a request whose system
prompt contains certain exact passages of OMP's text. Seen on 2026-12-11 with
client 1.5.29 on a Google AI Pro account whose quota was almost unused, on
Gemini and resold models alike.

- Five passages were found in the prompt of one main turn: OMP's opening
  sentence, one line of the `edit` tool's description, two lines of the
  tool-devices section and one line of the commit note. Each is refused on its
  own.
- Only the system prompt is checked. The same passages in a tool definition, a
  user message or a tool result were served.
- Text of the same size without those passages is served, so size is not the
  cause.
- OMP's other prompts were served when sent as the system prompt: the project
  block, the browser, computer-use and binary-analysis notes, and the advisor,
  title, commit-message, compaction and memory prompts.

The failure reads as a spent quota ("reached its usage limit") although none
is spent.

## What Noli does

Three things, all limited to a profile that has an Antigravity account.

1. **Own template.** For each model the Antigravity client serves, the gateway
   overlay sets OMP's `systemPromptTemplates` to Noli's template
   (`omp_projection::antigravity_prompt`). The pattern is `/<model id>`, which
   also covers the role providers that carry the same model. OMP renders the
   template with the same data as its own: skills, rules, tools, settings. Main
   agents and subagents both use it. Other models keep OMP's prompt.
2. **Tool descriptions stay in the tool definitions.** The overlay sets
   `inlineToolDescriptors` to `off`. Under OMP's default it writes every
   tool's description into the system prompt for Gemini models. This also
   applies to Gemini models served by an API key in the same profile, and it
   overrides the user's own choice for that setting.
3. **The worker moves OMP's appended notes.** After any template OMP appends
   notes for its `eval` namespaces (browser, computer use, commit, binary
   analysis) and then its project block. Noli's template ends with the line
   `<!-- noli:own-instructions-end -->`. The Antigravity worker (`ownPrompt` in
   `antigravity.mjs`) takes the text between that line and `<project-context>`
   out of the system prompt and appends it to the description of the `eval`
   tool. Nothing is reworded.

What still reaches the system prompt in OMP's words:

- Values the template prints from OMP's data: the personality text, the
  internal address list, tool-device summaries, result shaping and intent
  guidance.
- OMP's project block (workstation, context files, its closing rules) and
  whatever is appended after it, which includes Noli's own blocks.

All of that was served on 2026-12-11.

Not covered:

- A user's own `SYSTEM.md` or `SYSTEM_TEMPLATE.md` takes precedence over
  Noli's template in OMP. Their text goes out unchanged.
- OMP falls back to its bundled prompt when a template does not render. Google
  then refuses the request. A test checks that Noli's template is well formed.
- The advisor, title, commit-message, compaction and memory prompts are OMP's
  own and do not use the template.
- A model whose id begins with a served model's id gets Noli's template too.
- With OMP's `tools.xdevDocs` set to inline documentation, the template lists
  the devices only; their documentation stays available on demand.

## When OMP changes

Noli installs the newest OMP release below `OMP_RELEASE_CEILING`
(`managed_omp.rs`), so a patch release can arrive without a change in this
repository. Two things point at this page:

- The server logs a warning, once per OMP build, when the installed OMP's
  bundled `src/prompts/system/system-prompt.md` is not the file Noli's
  template was written against (`REVIEWED_OMP_PROMPT` in `omp_projection.rs`).
- The test `nolis_prompt_was_reviewed_for_the_omp_releases_noli_installs`
  fails when the ceiling is raised.

Then:

1. Compare OMP's bundled template in the reviewed release with the new one.
   Both are in the npm package `@oh-my-pi/pi-coding-agent`; an installed copy
   is under the data directory at
   `managed-omp/releases/<release>/sdk/node_modules/@oh-my-pi/pi-coding-agent/src/prompts/system/system-prompt.md`.
2. Carry each change into Noli's template in Noli's own words. Keep every
   block and variable where OMP has it. Do not copy OMP's sentences.
3. If OMP added a block helper, add it to the list in
   `nolis_prompt_ends_where_the_worker_expects_and_is_a_well_formed_template`.
4. Check what OMP appends after the template (the end of `buildSystemPrompt`
   in `src/system-prompt.ts`): the `eval` notes must still come first and the
   project block must still begin with `<project-context>`.
5. Set `REVIEWED_OMP_PROMPT` to the new release and the SHA-256 of its bundled
   template, and `REVIEWED_BELOW` to the new ceiling.
6. Verify on a signed-in account: one main turn with a tool call on a Gemini
   model and on a resold model, and one turn that starts a subagent.

## When Google refuses again

The symptom is a 429 on every turn while the account's quota is not spent.

1. Capture the request OMP sends for a failing turn (the `infer` request the
   host writes to the native worker).
2. Replay it through the worker with short instructions of your own. If that
   is served, the system prompt is the cause. If it is not, look at the other
   parts of the request first: nothing outside the system prompt was checked
   on 2026-12-11.
3. Find the passage. Send prefixes of the system prompt and halve until you
   have the shortest prefix that is refused; then cut from the start until it
   is served again. The text in between is one passage. Remove it and repeat
   until the whole prompt is served.
4. Fix it where it comes from:
   - Noli's template: reword the sentence.
   - A value OMP's data provides: print it from the underlying data in Noli's
     own words where the template has that data, as it does for the tool
     devices.
   - Text OMP appends after the template: extend what the worker moves.
   - A tool description: it is already outside the system prompt, so Google
     has started checking tool definitions.

If Google checks tool definitions or messages, rewording OMP's text there is
not maintainable. Stop offering the provider.

Each probe is a real request on the account.
