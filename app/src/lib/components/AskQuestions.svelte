<script lang="ts">
  import { untrack } from "svelte";
  import type { AskAnswer, AskQuestion, InputAnswer } from "@melonsmasher/noli-contracts";
  import { askActivityAnswers, askAnswers, askDraft, chooseAskOption, firstMissingAskQuestion, rememberAskDraft, writeAskCustom } from "@melonsmasher/noli-presentation/timeline";
  import { splitRecommended } from "./InputDock.svelte";

  let { requestId, questions, disabled = false, onanswer, onactivity }: {
    requestId: string;
    questions: AskQuestion[];
    disabled?: boolean;
    onanswer: (answer: InputAnswer) => Promise<boolean>;
    onactivity?: (answers: AskAnswer[]) => void;
  } = $props();
  const componentId = $props.id();
  let draft = $state(untrack(() => askDraft(requestId, questions)));
  // Only request changes rehydrate; keystrokes never revisit history or defaults.
  $effect.pre(() => {
    const id = requestId;
    const fields = questions;
    draft = untrack(() => askDraft(id, fields));
  });
  const answers = $derived(askAnswers(questions, draft));
  const missingQuestion = $derived(firstMissingAskQuestion(questions, draft));
  let form: HTMLFormElement | undefined;

  function changed() {
    rememberAskDraft(requestId, draft);
    if ((questions[0]?.form?.inactivity_timeout_ms ?? 0) > 0) onactivity?.(askActivityAnswers(questions, draft));
  }

  function focusMissing() {
    if (disabled || missingQuestion < 0) return;
    form?.querySelectorAll("fieldset")[missingQuestion]?.querySelector<HTMLInputElement | HTMLTextAreaElement>("input, textarea")?.focus();
  }

  function choose(question: AskQuestion, label: string) {
    if (disabled) return;
    const next = chooseAskOption(draft, question, label);
    const previous = draft[question.id];
    const value = next[question.id];
    if (!value || previous && previous.custom === value.custom && previous.selected.length === value.selected.length && previous.selected.every((option, index) => option === value.selected[index])) return;
    draft = next;
    changed();
  }
  function custom(question: AskQuestion, value: string) {
    if (disabled || draft[question.id]?.custom === value) return;
    const next = writeAskCustom(draft, question, value);
    if (next === draft) return;
    draft = next;
    changed();
  }
  function submit(event: SubmitEvent) {
    event.preventDefault();
    if (!disabled && answers) void onanswer({ kind: "ask", answers });
  }
</script>

<form bind:this={form} class="ask" onsubmit={submit}>
  {#each questions as question, index (question.id)}
    {@const field = question.form}
    {@const descriptionId = `${componentId}-${index}-description`}
    <fieldset {disabled} aria-describedby={field?.context || field?.error ? descriptionId : undefined}>
      <legend>
        <span class="question-number">{index + 1} / {questions.length}</span>
        {#if question.header}<span class="question-header">{question.header}</span>{/if}
        <span class="question-text">{question.question}</span>
      </legend>
      {#if field?.context || field?.error}
        <div id={descriptionId} class="field-description">
          {#if field.context}<p class="hint context">{field.context}</p>{/if}
          {#if field.error}<p class="field-error" role="alert">{field.error}</p>{/if}
        </div>
      {/if}
      {#if field?.text}
        <label class="custom">
          <span>Your answer <span class="hint">({field.required ? "required" : "optional"})</span></span>
          {#if field.text.multiline}
            <textarea rows="3" value={draft[question.id]!.custom} {disabled} required={field.required} placeholder={field.text.placeholder} aria-invalid={field.error ? true : undefined} aria-describedby={field.context || field.error ? descriptionId : undefined} oninput={event => custom(question, event.currentTarget.value)}></textarea>
          {:else}
            <input type="text" value={draft[question.id]!.custom} {disabled} required={field.required} placeholder={field.text.placeholder} aria-invalid={field.error ? true : undefined} aria-describedby={field.context || field.error ? descriptionId : undefined} oninput={event => custom(question, event.currentTarget.value)} />
          {/if}
        </label>
      {:else}
        {#if question.multi}
          <p class="hint">{field?.required ? "Pick at least one." : "Pick any."}{#if draft[question.id]!.selected.length === 0} <span>None selected.</span>{/if}</p>
        {:else if field}
          <p class="hint">{field.required ? "One answer required." : "Optional."}</p>
        {/if}
        <div class="options">
          {#each question.options as option, optionIndex (optionIndex)}
            {@const label = splitRecommended(option.label)}
            <label class="option" class:chosen={draft[question.id]!.selected.includes(option.label)}>
              <input
                type={question.multi ? "checkbox" : "radio"}
                name={`ask-${requestId}-${question.id}`}
                checked={draft[question.id]!.selected.includes(option.label)}
                {disabled}
                onchange={() => choose(question, option.label)}
              />
              <span class="option-text">
                <span class="option-label">{label.text}{#if question.recommended === optionIndex || label.recommended}<span class="badge">Recommended</span>{/if}</span>
                {#if option.description}<span class="description">{option.description}</span>{/if}
                {#if option.preview}<pre class="preview">{option.preview}</pre>{/if}
              </span>
            </label>
          {/each}
        </div>
        {#if field && !field.required && !question.multi && draft[question.id]!.selected.length > 0}
          <button class="btn sm" type="button" {disabled} onclick={() => choose(question, draft[question.id]!.selected[0]!)}>Clear selection</button>
        {/if}
        {#if !field || field.custom}
          <label class="custom">
            <span>Your own answer</span>
            <textarea rows="2" value={draft[question.id]!.custom} {disabled} oninput={event => custom(question, event.currentTarget.value)} placeholder={question.multi ? "Add details or another choice…" : "Enter a different answer…"}></textarea>
          </label>
        {/if}
      {/if}
    </fieldset>
  {/each}
  <div class="submit-row">
    {#if missingQuestion >= 0}
      <button class="btn sm" type="button" {disabled} onclick={focusMissing}>Answer question {missingQuestion + 1}</button>
    {:else if !answers}
      <span class="hint">No questions to answer.</span>
    {/if}
    <button class="btn primary sm" type="submit" disabled={disabled || !answers}>Submit answers</button>
  </div>
</form>

<style>
  .ask { display: flex; flex-direction: column; gap: 14px; padding: 0 4px; }
  .hint { margin: 0; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  fieldset { min-width: 0; margin: 0; padding: 12px; border: 1px solid var(--border); border-radius: var(--radius); }
  legend { max-width: 100%; padding: 0 4px; line-height: 1.5; overflow-wrap: anywhere; }
  .question-number { color: var(--faint); font-size: var(--fs-xs); margin-right: 8px; }
  .question-header { color: var(--accent-strong); font-size: var(--fs-sm); font-weight: 600; margin-right: 8px; }
  .question-text { color: var(--text); font-size: var(--fs-md); font-weight: 500; }
  .options { display: flex; flex-direction: column; gap: 4px; margin: 8px 0; }
  .option { display: flex; align-items: flex-start; gap: 10px; padding: 8px; border: 1px solid transparent; border-radius: var(--radius); cursor: pointer; }
  .option:hover { background: var(--panel-hover); }
  .option.chosen { border-color: var(--composer-border); background: var(--accent-soft); }
  .option input { margin: 3px 0 0; flex-shrink: 0; accent-color: var(--accent); }
  .option:has(input:focus-visible) { outline: 2px solid var(--accent); outline-offset: 2px; }
  fieldset:disabled .option { cursor: default; opacity: 0.6; }
  .option-text { display: flex; flex-direction: column; gap: 3px; min-width: 0; flex: 1; }
  .option-label { display: flex; flex-wrap: wrap; gap: 6px; align-items: center; color: var(--text); font-size: var(--fs-sm); font-weight: 500; overflow-wrap: anywhere; }
  .badge { padding: 0 6px; border-radius: 999px; background: var(--accent-soft); color: var(--accent); font-size: 10px; font-weight: 500; line-height: 16px; }
  .description { color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; white-space: pre-wrap; overflow-wrap: anywhere; }
  .preview { margin: 3px 0 0; padding: 8px; background: var(--panel); border-radius: 6px; color: var(--text-2); font: var(--fs-xs)/1.5 var(--mono); white-space: pre-wrap; overflow-wrap: anywhere; max-height: 180px; overflow-y: auto; }
  .custom { display: flex; flex-direction: column; gap: 5px; color: var(--text-2); font-size: var(--fs-xs); }
  .field-description { margin: 0 0 8px; }
  .context { white-space: pre-wrap; overflow-wrap: anywhere; }
  .field-error { margin: 4px 0 0; color: var(--bad); font-size: var(--fs-xs); line-height: 1.5; white-space: pre-wrap; overflow-wrap: anywhere; }
  .custom textarea, .custom input { box-sizing: border-box; width: 100%; min-height: 36px; resize: vertical; border: 1px solid var(--border); border-radius: 8px; padding: 8px 10px; background: var(--composer-bg); color: var(--text); font: inherit; line-height: 1.5; }
  .custom textarea { min-height: 54px; }
  .custom textarea:focus-visible, .custom input:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .custom textarea:disabled, .custom input:disabled { opacity: 0.6; }
  .submit-row { position: sticky; bottom: -22px; z-index: 1; display: flex; align-items: center; justify-content: space-between; gap: 10px; flex-wrap: wrap; padding: 10px 0; background: var(--composer-bg); border-top: 1px solid var(--border); }
  .submit-row button[type=submit] { flex-shrink: 0; margin-left: auto; }
  .submit-row button:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
</style>
