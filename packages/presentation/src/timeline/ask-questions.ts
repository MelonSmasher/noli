import type { AskAnswer, AskQuestion } from "@melonsmasher/noli-contracts";

export type AskDraft = Record<string, { selected: string[]; custom: string }>;

// Dock collapse, navigation and failed sends must not discard an unfinished answer.
const drafts = new Map<string, AskDraft>();

// Connection generations may change on reconnect; the actual server and request owner may not.
export function askDraftKey(serverId: string | undefined, ownerRequestKey: string): string {
  return JSON.stringify([serverId ?? null, ownerRequestKey]);
}

export function askDraft(requestId: string, questions: AskQuestion[]): AskDraft {
  const previous = drafts.get(requestId);
  const draft = Object.fromEntries(questions.map(question => {
    const answer = previous?.[question.id];
    const selected = (answer?.selected ?? question.form?.initial ?? []).filter(label => question.options.some(option => option.label === label));
    return [question.id, {
      selected: question.multi ? selected : selected.slice(0, 1),
      custom: answer?.custom ?? question.form?.text?.value ?? question.form?.custom_value ?? "",
    }];
  }));
  // Defaults belong to the first mount, not to each subsequent server projection.
  drafts.set(requestId, draft);
  return draft;
}

export function rememberAskDraft(requestId: string, draft: AskDraft): void {
  drafts.set(requestId, draft);
}

export function forgetAskDraft(requestId: string): void {
  drafts.delete(requestId);
}

export function hasAskDraftInput(draft: AskDraft): boolean {
  return Object.values(draft).some(answer => answer.selected.length > 0 || answer.custom.length > 0);
}

function missingAskAnswer(question: AskQuestion, answer: AskDraft[string] | undefined): boolean {
  const required = question.form?.required ?? !question.multi;
  if (!required) return false;
  if (!answer) return true;
  if (question.form?.text) return !answer.custom.trim();
  return answer.selected.length === 0 && (!(question.form?.custom ?? true) || !answer.custom.trim());
}

export function firstMissingAskQuestion(questions: AskQuestion[], draft: AskDraft): number {
  return questions.findIndex(question => missingAskAnswer(question, draft[question.id]));
}

export function chooseAskOption(draft: AskDraft, question: AskQuestion, label: string): AskDraft {
  if (question.form?.text || !question.options.some(option => option.label === label)) return draft;
  const current = draft[question.id] ?? { selected: [], custom: "" };
  const toggle = question.multi || (question.form != null && !question.form.required);
  const selected = toggle && current.selected.includes(label)
    ? current.selected.filter(value => value !== label)
    : question.multi ? [...current.selected, label] : [label];
  return { ...draft, [question.id]: { selected, custom: question.multi ? current.custom : "" } };
}

export function writeAskCustom(draft: AskDraft, question: AskQuestion, custom: string): AskDraft {
  if (question.form && !question.form.text && !question.form.custom) return draft;
  const current = draft[question.id] ?? { selected: [], custom: "" };
  return { ...draft, [question.id]: { selected: !question.multi && custom.trim() ? [] : current.selected, custom } };
}

export function askAnswers(questions: AskQuestion[], draft: AskDraft): AskAnswer[] | null {
  if (questions.length === 0 || questions.some(question => !draft[question.id] || missingAskAnswer(question, draft[question.id]))) return null;
  return questions.map(question => {
    const answer = draft[question.id]!;
    const custom = question.form?.text ? answer.custom
      : question.form && !question.form.custom ? null
      : answer.custom.trim() ? question.form ? answer.custom : answer.custom.trim() : null;
    return {
      id: question.id,
      // Return choices in question order, not click order; labels may contain commas.
      selected_options: question.form?.text ? [] : question.options.filter(option => answer.selected.includes(option.label)).map(option => option.label),
      custom_input: custom,
    };
  });
}

/** Activity keeps incomplete native form values literal; it is never a submission. */
export function askActivityAnswers(questions: AskQuestion[], draft: AskDraft): AskAnswer[] {
  return questions.map(question => {
    const answer = draft[question.id];
    return {
      id: question.id,
      selected_options: question.form?.text ? [] : question.options.filter(option => answer?.selected.includes(option.label)).map(option => option.label),
      custom_input: question.form?.text || question.form?.custom ? answer?.custom ?? "" : null,
    };
  });
}
