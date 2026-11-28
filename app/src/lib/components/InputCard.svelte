<script lang="ts">
  import type { InputState } from "@melonsmasher/noli-contracts";
  import type { IconName } from "@melonsmasher/noli-presentation/brand";
  import Icon from "./Icon.svelte";
  import { splitRecommended, type InputBody } from "./InputDock.svelte";
  import { timelineState } from "$lib/timeline-state";
  import ForgeApproval from "./ForgeApproval.svelte";
  import ForgeGrants from "./ForgeGrants.svelte";
  import StatusGlyph from "./StatusGlyph.svelte";
  import { approvalStateLabel, approvalText, forgeOutcome, type ApprovalContext } from "@melonsmasher/noli-presentation/forge";
  import { FORGE_STATUS, inputStatus } from "@melonsmasher/noli-presentation/timeline";

  let { body, context }: { body: InputBody; context?: ApprovalContext } = $props();

  // Kept by request id in the conversation, so windowed remounts keep it open.
  const timeline = timelineState();
  const open = $derived(timeline.open.has(`input:${body.request_id}`));
  function toggle() {
    if (open) timeline.open.delete(`input:${body.request_id}`);
    else timeline.open.add(`input:${body.request_id}`);
  }

  // The icon names the kind of request; its state is the trailing glyph's alone (#315).
  const STATE: Record<InputState, string> = { live: "Waiting for your answer", answered: "Answered", cancelled: "Dismissed without an answer", expired: "Expired without an answer" };
  const icon = $derived<IconName>(body.prompt.kind === "forge_approval" ? body.prompt.approval.operation.identity.target.repository.provider : body.prompt.kind === "approval" ? "shield" : "chat");
  const status = $derived(body.prompt.kind === "forge_approval"
    ? { kind: FORGE_STATUS[forgeOutcome(body, body.prompt.approval)], label: body.state === "expired" ? "Expired" : approvalStateLabel(body.prompt.approval) }
    : { kind: inputStatus(body.state), label: STATE[body.state] });
  const options = $derived(body.prompt.kind === "select" ? body.prompt.options : []);
  const answer = $derived(body.prompt.kind === "forge_approval" || body.answer == null ? null : body.answer === "" ? "(empty)" : body.prompt.kind === "ask" ? body.answer : splitRecommended(body.answer).text);
  const custom = $derived(body.prompt.kind === "select" && body.answer != null && !options.some((o) => o.label === body.answer));
  const expandable = $derived(body.prompt.kind === "forge_approval" || body.prompt.kind === "ask" || options.length > 0 || (body.prompt.kind === "approval" && !!body.prompt.detail) || (body.prompt.kind === "confirm" && !!body.prompt.message));
</script>

<div class="input-line state-{body.state}">
  <button class="summary activity-head" type="button" aria-expanded={expandable ? open : undefined} disabled={!expandable} onclick={toggle}>
    <span class="glyph activity-icon"><Icon name={icon} size={16} /></span>
    <span class="activity-label">
      {#if body.title}<span class="question">{body.title}</span>{/if}
      {#if answer != null}
        <span class="arrow" aria-hidden="true">→</span>
        <span class="answer" class:custom>{answer}</span>
      {/if}
    </span>
    <!-- Attention only (noli#338): an answered question shows no mark. -->
    {#if status.kind !== "done"}<StatusGlyph status={status.kind} label={status.label} />{/if}
    <span class="chev activity-caret" class:open aria-hidden="true">{#if expandable}<Icon name="chevron" size={12} />{/if}</span>
  </button>
  {#if body.prompt.kind === "forge_approval"}
    <p class="forge-actor"><bdi>{approvalText(body.prompt.approval.operation.identity.actor.login)}</bdi></p>
  {/if}

  {#if open}
    <div class="details">
      {#if body.prompt.kind === "ask"}
        <div class="ask-details">
          {#if body.answer != null}<p class="ask-answer">{body.answer === "" ? "(empty)" : body.answer}</p>{/if}
          {#each body.prompt.questions as question, index (question.id)}
            <section class="ask-question">
              <h4><span class="question-count">{index + 1} / {body.prompt.questions.length}</span>{#if question.header}<span class="question-header">{question.header}</span>{/if}{question.question}</h4>
              <p class="selection-mode">
                {#if question.form?.text}
                  {question.form.required ? "Answer required" : "Optional answer"}
                {:else if question.form?.required}
                  {question.multi ? "Pick at least one" : "One answer required"}
                {:else if question.form}
                  {question.multi ? "Any or none" : "Optional choice"}
                {:else}
                  {question.multi ? "Any or none" : "One answer required"}
                {/if}
              </p>
              {#if question.form?.context}<p class="form-context">{question.form.context}</p>{/if}
              {#if question.form?.error}<p class="form-error">{question.form.error}</p>{/if}
              {#if question.options.length > 0}<ul class="options">
                {#each question.options as option, optionIndex (optionIndex)}
                  {@const label = splitRecommended(option.label)}
                  <li>
                    <span class="o-text">
                      <span class="o-label">{label.text}{#if question.recommended === optionIndex || label.recommended}<span class="badge">Recommended</span>{/if}</span>
                      {#if option.description}<span class="o-desc">{option.description}</span>{/if}
                      {#if option.preview}<pre>{option.preview}</pre>{/if}
                    </span>
                  </li>
                {/each}
              </ul>{/if}
            </section>
          {/each}
        </div>
      {:else if body.prompt.kind === "select"}
        <ul class="options">
          {#each options as option, index (index)}
            {@const label = splitRecommended(option.label)}
            <li class:chosen={body.answer === option.label}>
              <span class="mark">{#if body.answer === option.label}<Icon name="check" size={12} />{/if}</span>
              <span class="o-text">
                <span class="o-label">{label.text}{#if label.recommended}<span class="badge">Recommended</span>{/if}</span>
                {#if option.description}<span class="o-desc">{option.description}</span>{/if}
              </span>
            </li>
          {/each}
          {#if custom}
            <li class="chosen"><span class="mark"><Icon name="check" size={12} /></span><span class="o-text"><span class="o-label">Your answer</span><span class="o-desc">{body.answer}</span></span></li>
          {/if}
        </ul>
      {:else if body.prompt.kind === "forge_approval"}
        <ForgeApproval view={body.prompt.approval} {context} />
        <ForgeGrants view={body.prompt.approval} {context} />
      {:else if body.prompt.kind === "approval"}
        <pre>{body.prompt.detail}</pre>
      {:else if body.prompt.kind === "confirm"}
        <p>{body.prompt.message}</p>
      {/if}
    </div>
  {/if}
</div>

<style>
  .input-line {
    width: 100%;
    font-size: 14px;
    line-height: 1.6;
  }
  .summary {
    border-radius: 6px;
    background: transparent;
    text-align: left;
    color: var(--muted);
  }
  .summary:disabled { cursor: default; }
  .summary:hover:not(:disabled) { color: var(--text-2); }
  .glyph { color: var(--muted); }
  .question {
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .arrow { flex-shrink: 0; color: var(--faint); }
  .answer {
    flex: 0 1 auto;
    min-width: 6em;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--text);
    font-weight: 500;
  }
  .answer.custom { font-style: italic; }
  .chev { color: var(--muted); opacity: .7; transition: transform 200ms ease; transform: rotate(-90deg); }
  .chev.open { transform: none; }
  .details { padding: 4px 0 6px 32px; font-size: var(--fs-sm); }
  .options { display: flex; flex-direction: column; gap: 6px; margin: 0; padding: 0; list-style: none; }
  .options li { display: flex; gap: 8px; color: var(--faint); }
  .options li.chosen { color: var(--text-2); }
  .mark { display: inline-flex; width: 12px; flex-shrink: 0; padding-top: 2px; color: var(--ok); }
  .o-text { display: flex; flex-direction: column; gap: 1px; min-width: 0; }
  .o-label { display: flex; align-items: center; gap: 6px; font-weight: 500; }
  .o-desc { font-size: var(--fs-xs); line-height: 1.45; white-space: pre-wrap; overflow-wrap: anywhere; }
  .badge { padding: 0 6px; border-radius: 999px; background: var(--accent-soft); color: var(--accent); font-size: 10px; font-weight: 500; line-height: 16px; }
  .ask-details { display: flex; flex-direction: column; gap: 12px; }
  .ask-answer { white-space: pre-wrap; overflow-wrap: anywhere; padding: 8px 10px; border-left: 2px solid var(--ok); background: var(--panel); border-radius: 0 6px 6px 0; line-height: 1.5; }
  .ask-question h4 { margin: 0 0 4px; color: var(--text-2); font-size: var(--fs-sm); font-weight: 500; overflow-wrap: anywhere; }
  .question-count { color: var(--faint); font-size: var(--fs-xs); margin-right: 8px; }
  .question-header { color: var(--accent-strong); margin-right: 8px; }
  .ask-question .selection-mode { color: var(--faint); font-size: var(--fs-xs); margin-bottom: 8px; }
  .ask-question .o-label { flex-wrap: wrap; overflow-wrap: anywhere; }
  .ask-question .options li { color: var(--text-2); padding-left: 8px; border-left: 1px solid var(--border); }
  .form-context, .form-error { font-size: var(--fs-xs); white-space: pre-wrap; overflow-wrap: anywhere; margin-bottom: 8px; }
  .form-context { color: var(--muted); }
  .form-error { color: var(--bad); }
  pre { margin: 0; padding: 8px 10px; border-radius: 8px; background: var(--panel); font: var(--fs-xs) / 1.5 var(--mono); white-space: pre-wrap; overflow-wrap: anywhere; color: var(--text-2); }
  p { margin: 0; color: var(--text-2); }
  .forge-actor { margin: 2px 0 4px 32px; font-size: var(--fs-xs); color: var(--muted); overflow-wrap: anywhere; }
  .summary:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  @media (prefers-reduced-motion: reduce) { .chev { transition: none; } }
</style>
