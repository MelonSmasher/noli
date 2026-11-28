import type { PromptDelivery, PromptState, ToolResultInfo } from "@melonsmasher/noli-contracts";
import { isTaskWait } from "./task-waiting";
import type { StatusKind } from "./status";

// Plain English with tense for every timeline row (#313): present progressive
// while something happens, past tense once it has, and honest words when it
// failed, never happened or may not have happened.

/** How a sentence reports its operation. `request` is the imperative a decision asks about. */
export type Tense = "request" | "progressive" | "past" | "failed" | "stopped" | "unknown";

/** Irregular past and past participle forms, by base verb. Prefixed forms ("rebuild") come from PREFIXES. */
const IRREGULAR: Readonly<Record<string, readonly [past: string, participle: string]>> = {
  be: ["was", "been"], begin: ["began", "begun"], bind: ["bound", "bound"], break: ["broke", "broken"], bring: ["brought", "brought"],
  build: ["built", "built"], buy: ["bought", "bought"], catch: ["caught", "caught"], choose: ["chose", "chosen"], cut: ["cut", "cut"],
  deal: ["dealt", "dealt"], dig: ["dug", "dug"], do: ["did", "done"], draw: ["drew", "drawn"], drive: ["drove", "driven"], feed: ["fed", "fed"],
  feel: ["felt", "felt"], find: ["found", "found"], forget: ["forgot", "forgotten"], freeze: ["froze", "frozen"], get: ["got", "got"],
  give: ["gave", "given"], go: ["went", "gone"], grow: ["grew", "grown"], hang: ["hung", "hung"], have: ["had", "had"], hear: ["heard", "heard"],
  hide: ["hid", "hidden"], hold: ["held", "held"], keep: ["kept", "kept"], know: ["knew", "known"], lead: ["led", "led"], leave: ["left", "left"],
  lose: ["lost", "lost"], make: ["made", "made"], mean: ["meant", "meant"], meet: ["met", "met"], pay: ["paid", "paid"], put: ["put", "put"],
  read: ["read", "read"], ride: ["rode", "ridden"], rise: ["rose", "risen"], run: ["ran", "run"],
  say: ["said", "said"], see: ["saw", "seen"], seek: ["sought", "sought"], sell: ["sold", "sold"], send: ["sent", "sent"], set: ["set", "set"],
  show: ["showed", "shown"], shut: ["shut", "shut"], sleep: ["slept", "slept"], speak: ["spoke", "spoken"], spend: ["spent", "spent"],
  spin: ["spun", "spun"], split: ["split", "split"], stand: ["stood", "stood"], stick: ["stuck", "stuck"], take: ["took", "taken"],
  teach: ["taught", "taught"], tell: ["told", "told"], think: ["thought", "thought"], throw: ["threw", "thrown"],
  upset: ["upset", "upset"], wake: ["woke", "woken"], win: ["won", "won"], write: ["wrote", "written"],
};
/** Prefixes that keep a verb irregular: "overwrite" inflects like "write", "undo" like "do". Longest first. */
const PREFIXES = ["under", "over", "with", "out", "mis", "pre", "re", "un"] as const;
/** An irregular table's entry for a word, looked up as is and then with one known prefix removed. */
function irregular<T>(table: Readonly<Record<string, T>>, word: string): { prefix: string; value: T } | undefined {
  if (Object.hasOwn(table, word)) return { prefix: "", value: table[word]! };
  for (const prefix of PREFIXES) {
    const rest = word.slice(prefix.length);
    if (word.startsWith(prefix) && rest && Object.hasOwn(table, rest)) return { prefix, value: table[rest]! };
  }
  return undefined;
}
/** Verbs that double their final consonant before -ing and -ed (British spelling, as the app uses). */
const DOUBLED: Readonly<Record<string, true>> = Object.fromEntries(["begin", "cancel", "commit", "cut", "dig", "drop", "forget", "get", "label", "map", "model", "pin", "plan", "put", "rerun", "reset", "run", "set", "ship", "shut", "skip", "spin", "split", "stop", "submit", "swap", "tag", "transfer", "travel", "unpin", "upset", "win"].map(verb => [verb, true]));

function inflect(base: string, suffix: "ing" | "ed"): string {
  if (DOUBLED[base]) return `${base}${base.at(-1)}${suffix}`;
  if (suffix === "ing") {
    if (base.endsWith("ie")) return `${base.slice(0, -2)}ying`;
    return /[^eoy]e$/.test(base) && base !== "be" ? `${base.slice(0, -1)}ing` : `${base}ing`;
  }
  if (base.endsWith("e")) return `${base}d`;
  return /[^aeiou]y$/.test(base) ? `${base.slice(0, -1)}ied` : `${base}ed`;
}

/** The forms of one lowercase base verb; a hyphenated verb ("force-cancel") inflects its last part. */
export function verbForms(base: string): { progressive: string; past: string; participle: string } {
  const at = base.lastIndexOf("-") + 1;
  const prefix = base.slice(0, at), verb = base.slice(at);
  const forms = irregular(IRREGULAR, verb);
  return {
    progressive: prefix + inflect(verb, "ing"),
    past: prefix + (forms ? forms.prefix + forms.value[0] : inflect(verb, "ed")),
    participle: prefix + (forms ? forms.prefix + forms.value[1] : inflect(verb, "ed")),
  };
}

const capital = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);
/** Lowercases a sentence's first letter, unless it starts an acronym or name like "MR" or "CI". */
export function lowerFirst(text: string): string {
  return /^[A-Z][a-z]/.test(text) || /^[A-Z](?:\s|$)/.test(text) ? text.charAt(0).toLowerCase() + text.slice(1) : text;
}

/** One imperative phrase ("Merge", "Comment on") in the given tense; the rest of the sentence follows it. */
export function tensed(phrase: string, tense: Tense): string {
  if (tense === "request") return phrase;
  const space = phrase.indexOf(" ");
  const word = (space < 0 ? phrase : phrase.slice(0, space)).toLowerCase();
  const rest = space < 0 ? "" : phrase.slice(space);
  const forms = verbForms(word);
  switch (tense) {
    case "progressive": return capital(forms.progressive) + rest;
    case "past": return capital(forms.past) + rest;
    case "failed": return `Couldn't ${word}${rest}`;
    case "stopped": return `Didn't ${word}${rest}`;
    case "unknown": return `May not have ${forms.participle}${rest}`;
  }
}

/** Past forms of irregular -ing words, derived from the same table. */
const IRREGULAR_ING: Readonly<Record<string, string>> = Object.fromEntries(Object.entries(IRREGULAR).map(([base, [past]]) => [inflect(base, "ing"), past]));

/** "Running tests" becomes "Ran tests"; a phrase that does not start with an -ing verb is returned unchanged. */
export function pastOfProgressive(text: string): string {
  const match = /^([A-Za-z-]+ing)\b/.exec(text);
  if (!match) return text;
  const word = match[1]!.toLowerCase();
  const at = word.lastIndexOf("-") + 1;
  const prefix = word.slice(0, at), gerund = word.slice(at);
  const known = irregular(IRREGULAR_ING, gerund);
  let past = known && known.prefix + known.value;
  if (!past) {
    const stem = gerund.slice(0, -3);
    past = stem.endsWith("e") ? `${stem}d` : /[^aeiou]y$/.test(stem) ? `${stem.slice(0, -1)}ied` : `${stem}ed`;
  }
  const result = prefix + past;
  return (/^[A-Z]/.test(match[1]!) ? capital(result) : result) + text.slice(match[1]!.length);
}

const record = (value: unknown): Record<string, unknown> => value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {};

/** What a tool call is doing when the agent gave no intent, as an -ing phrase. */
export function toolActivity(name: string, args: unknown): string {
  const tool = name.split(/[.:/]/).at(-1) ?? name;
  const a = record(args);
  const path = typeof a.path === "string" ? a.path : typeof a.file_path === "string" ? a.file_path : "";
  if (isTaskWait(name, args)) {
    const command = typeof a.command === "string" ? a.command.trim().split(/\s+/) : [];
    if (command[0] === "gh") return "Watching the CI run";
    if (command[0] === "glab") return "Watching the pipeline";
    if (command[0] === "sleep") return `Waiting ${command[1]}${/\d$/.test(command[1] ?? "") ? "s" : ""}`;
    return "Waiting on a task";
  }
  if (/^xd:\/\/recall/.test(path)) return "Recalling memories";
  if (/^xd:\/\/retain/.test(path)) return "Saving to memory";
  if (/^xd:\/\/reflect/.test(path)) return "Reflecting on memories";
  if (tool === "read" && path.startsWith("skill://")) return `Reading the ${path.slice(8).split("/")[0]} skill`;
  switch (tool) {
    case "bash": case "shell": case "exec": return "Running a command";
    case "read": return "Reading a file";
    case "write": return "Writing a file";
    case "edit": case "apply_patch": return "Editing a file";
    case "grep": case "search": return "Searching files";
    case "glob": case "find": return "Finding files";
    case "web_search": return "Searching the web";
    case "fetch": return "Fetching a page";
    case "todo": return "Updating the to-do list";
    case "task": case "agent": return "Starting sub-agents";
    case "eval": return "Running code";
    default: return `Using ${name}`;
  }
}

/**
 * A tool row's sentence: its intent (or a plain description of the tool) in
 * the tense its status calls for. The glyph names the same sentence.
 */
export function toolSentence(activity: string, status: StatusKind, interruption?: ToolResultInfo["interruption"]): string {
  const verbal = /^[A-Za-z-]+ing\b/.test(activity);
  const lower = lowerFirst(activity);
  switch (status) {
    case "running": case "waiting": return activity;
    case "done": return verbal ? pastOfProgressive(activity) : activity;
    case "failed": return verbal ? `Couldn't finish ${lower}` : `${activity} failed`;
    case "stopped": return interruption === "not_started" ? (verbal ? `Didn't start ${lower}` : `${activity} didn't start`) : verbal ? `Stopped ${lower}` : `${activity} stopped`;
    case "unknown": return verbal ? `May not have finished ${lower}` : `${activity} may not have finished`;
  }
}

const DELIVERY: Readonly<Record<Exclude<PromptDelivery, "prompt">, Readonly<Record<"ongoing" | "sent" | "unsent", string>>>> = {
  steer: { ongoing: "Steering the agent while it works", sent: "Steered the agent while it worked", unsent: "A message to steer the agent" },
  follow_up: { ongoing: "Queuing as a follow-up", sent: "Queued as a follow-up", unsent: "A follow-up message" },
};
/**
 * How a steer or follow-up reached the agent, in the tense its delivery state
 * allows: past only once it was sent, and no claim of delivery when it failed,
 * was cancelled or may not have arrived. Ordinary prompts have none.
 */
export function deliveryLabel(delivery: PromptDelivery, state: PromptState): string | null {
  if (delivery === "prompt") return null;
  return DELIVERY[delivery][state === "sent" ? "sent" : state === "pending" || state === "delivering" ? "ongoing" : "unsent"];
}
