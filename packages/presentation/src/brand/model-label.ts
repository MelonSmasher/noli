import type { ProviderMarkName } from "./provider-marks";

/** A model name split into its mark and the words that remain beside it. */
export interface ModelMarkLabel {
  /** The model's mark, or null when no maker matches confidently. */
  mark: ProviderMarkName | null;
  /** The short label to show beside the mark; the full name when `mark` is null. */
  label: string;
}

/** How a model is shown: its mark, the words beside it, and the full name for tooltips, aria and search. */
export interface ModelIdentity {
  /** A mark name for `ProviderMark`, or null when no maker matches confidently. */
  mark: ProviderMarkName | null;
  /** The maker word removed, named words before the version (`Opus 5.5`); the full name when `mark` is null. */
  short: string;
  /** The catalog name, or the raw id when there is none. */
  full: string;
}

/**
 * What a mark identifies. Models and products (Claude Code, Codex sign-ins) get
 * the product mark, Claude or Codex; vendors (API-key accounts, provider
 * families, billing) get the company mark, Anthropic or OpenAI.
 */
export type MarkSubject =
  | { kind: "model"; id: string; name?: string | null; provider?: string | null }
  | { kind: "product"; provider: string }
  | { kind: "vendor"; provider: string };

/** A channel or provider as one key: lowercase, `noli-` dropped, spaces and underscores as hyphens. */
function channelKey(provider: string | null | undefined): string {
  return (provider ?? "").trim().toLowerCase().replace(/[\s_]+/g, "-").replace(/^noli-/, "");
}

/** OpenAI API keys serve GPT models under the OpenAI mark; everywhere else they are Codex models. The
 * `open_ai` family covers Codex subscriptions too, so it does not decide. */
const OPENAI_API = /^(?:openai|openai-responses)$/;

/**
 * Model makers with a mark. `word` is the maker's word a model name starts with;
 * `names` are the maker's other model names; `provider` matches only the maker's
 * own first-party channels. Multi-vendor channels (google-antigravity,
 * google-vertex, github-copilot, openrouter, amazon-bedrock, cursor, OpenAI-compatible
 * endpoints) carry other makers' models, so they never decide alone. Antigravity
 * and opencode are clients, not makers.
 */
const VENDORS: readonly { mark: ProviderMarkName; word: string; names?: RegExp; provider?: RegExp }[] = [
  { mark: "claude", word: "claude", provider: /^(?:anthropic|claude)$/ },
  { mark: "codex", word: "gpt", provider: /^(?:openai|open-ai|openai-responses|openai-codex|codex|codex-device)$/ },
  { mark: "gemini", word: "gemini", provider: /^(?:google|gemini|google-gemini|gemini-cli)$/ },
  { mark: "grok", word: "grok", provider: /^xai$/ },
  { mark: "kimi", word: "kimi", provider: /^(?:moonshot|kimi)$/ },
  { mark: "meta", word: "llama", provider: /^meta$/ },
  { mark: "qwen", word: "qwen", names: /^qwq\b/i, provider: /^(?:qwen|alibaba|dashscope)$/ },
  { mark: "deepseek", word: "deepseek", provider: /^deepseek$/ },
  { mark: "mistral", word: "mistral", names: /^(?:codestral|devstral|magistral|ministral|pixtral|voxtral)\b/i, provider: /^(?:mistral|mistral-ai|mistralai)$/ },
];

/** Channels whose own models are identified by both the provider and the name's start. */
const HOUSE_MODELS: readonly { mark: ProviderMarkName; provider: RegExp; name: RegExp }[] = [
  { mark: "cursor", provider: /^cursor$/, name: /^composer\b/i },
  { mark: "devin", provider: /^(?:devin|cognition|windsurf)$/, name: /^(?:devin\b|swe-)/i },
];

/**
 * Companies by account kind: `mark` for vendors (API keys, families, billing),
 * `product` for the subscription product signed in through its official client.
 */
const COMPANIES: readonly { mark: ProviderMarkName; product?: ProviderMarkName; provider: RegExp }[] = [
  { mark: "anthropic", product: "claude", provider: /^(?:anthropic|claude)$/ },
  { mark: "openai", product: "codex", provider: /^(?:openai|open-ai|openai-responses|openai-codex|codex|codex-device)$/ },
  { mark: "gemini", provider: /^(?:google|gemini|google-gemini|gemini-cli)$/ },
  { mark: "antigravity", provider: /^(?:google-)?antigravity$/ },
  { mark: "grok", provider: /^(?:xai|grok)$/ },
  { mark: "kimi", provider: /^(?:kimi|kimi-ai|moonshot)$/ },
  { mark: "meta", provider: /^meta$/ },
  { mark: "devin", provider: /^(?:devin|cognition|windsurf)$/ },
  { mark: "cursor", provider: /^cursor$/ },
  // OpenCode Zen and Go, including their `OpenCode Go · subscription` labels.
  { mark: "opencode", provider: /^opencode(?:-|$)/ },
  { mark: "qwen", provider: /^(?:qwen|alibaba|dashscope)$/ },
  { mark: "deepseek", provider: /^deepseek$/ },
  { mark: "mistral", provider: /^(?:mistral|mistral-ai|mistralai)$/ },
  { mark: "endpoint", provider: /^(?:open-?ai-compatible|compatible|custom)$/ },
];

/** Parameter counts (`70B`, `8x7B`, `A3B`, `1.5T`) qualify the version; they are not named words. */
const SIZE = /^(?:\d+x)?a?\d+(?:\.\d+)?[kmbt]$/i;

/** The text after a leading vendor word, which must end at a separator or a version digit. */
function afterWord(name: string, word: string): string | null {
  const match = new RegExp(`^${word}(?:[\\s-]+|(?=\\d))(.+)$`, "i").exec(name);
  return match?.[1]?.trim() || null;
}

/** GPT models are Codex models, except where an OpenAI API key serves them. */
function served(mark: ProviderMarkName, channel: string): ProviderMarkName {
  return mark === "codex" && OPENAI_API.test(channel) ? "openai" : mark;
}

/**
 * Replace a model's maker word with its mark, named words before the version:
 * `Claude Opus 4.7` → claude + `Opus 4.7`, `GPT-6.1-Sol` → codex + `Sol 6.1`
 * (openai when an OpenAI API key serves it), `Llama 4 Maverick 17B` → meta +
 * `Maverick 4 17B`. The name's leading maker word wins, because it names the
 * maker; then the maker's other model names (`Codestral`). Otherwise only a
 * first-party provider decides (`o3` from openai), or a channel's own model
 * (`Composer` from cursor). Anything else, including other models on
 * multi-vendor channels and compatible endpoints, shows the full name unmarked.
 */
export function modelMarkLabel(name: string, provider?: string | null): ModelMarkLabel {
  const trimmed = name.trim();
  const channel = channelKey(provider);
  for (const vendor of VENDORS) {
    const rest = afterWord(trimmed, vendor.word);
    if (!rest) continue;
    const [first, ...others] = rest.split(/[\s-]+/);
    const named = others.filter(word => !SIZE.test(word));
    // Only a leading version moves behind named words: `3 Pro` → `Pro 3`; `Code Fast 1` and `3.3 70B` stay.
    // Any other token (a date `0309`, a second number `4`) means the order is the id's own, so it stays.
    const reorder = /^\d/.test(first!) && named.length > 0 && named.every(word => /^[a-z]+$/i.test(word));
    const label = reorder ? [...named, first, ...others.filter(word => SIZE.test(word))].join(" ") : rest;
    return { mark: served(vendor.mark, channel), label };
  }
  // Without the maker's word, the name (`o3`, `Gemma 3`, `Composer 1`) keeps all its words.
  const byName = VENDORS.find(vendor => vendor.names?.test(trimmed))?.mark;
  const mark = byName ?? (trimmed && channel
    ? VENDORS.find(vendor => vendor.provider?.test(channel))?.mark ?? HOUSE_MODELS.find(house => house.provider.test(channel) && house.name.test(trimmed))?.mark
    : undefined);
  return mark ? { mark: served(mark, channel), label: trimmed } : { mark: null, label: name };
}

/**
 * A model's mark, short label and full name. The id's `provider/` part is the
 * serving channel, so it decides Codex against OpenAI API for GPT models and
 * stands in for the maker only when the name has no maker word; `provider`
 * (the catalog's family label, or a native provider) is the fallback channel.
 * Without a name the raw id is the identity: an unmarked id keeps its channel,
 * so a brand is never dropped without its mark standing for it.
 */
export function modelIdentity(model: { id: string; name?: string | null; provider?: string | null }): ModelIdentity {
  const slash = model.id.indexOf("/");
  const channel = slash > 0 ? model.id.slice(0, slash) : null;
  const name = model.name?.trim();
  const full = name || model.id;
  const parsed = name || (channel ? model.id.slice(slash + 1) : model.id);
  let label = modelMarkLabel(parsed, channel ?? model.provider);
  if (!label.mark && channel && model.provider) label = modelMarkLabel(parsed, model.provider);
  return label.mark ? { mark: label.mark, short: label.label, full } : { mark: null, short: full, full };
}

/** The mark for a model, a signed-in product or a vendor; null when none identifies it confidently. */
export function markFor(subject: MarkSubject): ProviderMarkName | null {
  if (subject.kind === "model") return modelIdentity(subject).mark;
  const key = channelKey(subject.provider);
  const company = COMPANIES.find(entry => entry.provider.test(key));
  if (!company) return null;
  return subject.kind === "product" ? company.product ?? company.mark : company.mark;
}
