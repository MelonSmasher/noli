import type { ProviderMarkName } from "./provider-marks";

/** A model name split into the vendor's mark and the words that remain beside it. */
export interface ModelMarkLabel {
  /** The vendor mark, or null when no vendor matches confidently. */
  mark: ProviderMarkName | null;
  /** The short label to show beside the mark; the full name when `mark` is null. */
  label: string;
}

/**
 * Model makers with a mark. `word` is the maker's word a model name starts with;
 * `provider` matches only the maker's own first-party provider (or the first segment
 * of a `provider/model` id). Multi-vendor channels (google-antigravity, google-vertex,
 * github-copilot, openrouter, amazon-bedrock, cursor) carry other makers' models, so
 * they never decide alone. Antigravity and opencode are clients, not makers.
 */
const VENDORS: readonly { mark: ProviderMarkName; word: string; provider?: RegExp }[] = [
  { mark: "anthropic", word: "claude", provider: /^anthropic$/i },
  { mark: "openai", word: "gpt", provider: /^openai(?:-codex)?$/i },
  { mark: "gemini", word: "gemini", provider: /^(?:google|gemini|gemini-cli)$/i },
  { mark: "grok", word: "grok", provider: /^xai$/i },
  { mark: "kimi", word: "kimi", provider: /^(?:moonshot|kimi)$/i },
  { mark: "meta", word: "llama", provider: /^meta$/i },
];

/** Channels whose own models are identified by both the provider and the name's start. */
const HOUSE_MODELS: readonly { mark: ProviderMarkName; provider: RegExp; name: RegExp }[] = [
  { mark: "cursor", provider: /^cursor$/i, name: /^composer\b/i },
  { mark: "devin", provider: /^(?:devin|cognition|windsurf)$/i, name: /^(?:devin\b|swe-)/i },
];

/** Parameter counts (`70B`, `8x7B`, `A3B`, `1.5T`) qualify the version; they are not named words. */
const SIZE = /^(?:\d+x)?a?\d+(?:\.\d+)?[kmbt]$/i;

/** The text after a leading vendor word, which must end at a separator or a version digit. */
function afterWord(name: string, word: string): string | null {
  const match = new RegExp(`^${word}(?:[\\s-]+|(?=\\d))(.+)$`, "i").exec(name);
  return match?.[1]?.trim() || null;
}

/**
 * Replace a model's vendor word with its mark, named words before the version:
 * `Claude Opus 4.7` → anthropic + `Opus 4.7`, `GPT-6.1-Sol` → openai + `Sol 6.1`,
 * `Llama 4 Maverick 17B` → meta + `Maverick 4 17B`. The name's leading maker word
 * wins, because it names the maker. Otherwise only a first-party provider decides
 * (`o3` from openai), or a channel's own model (`Composer` from cursor). Anything
 * else, including other models on multi-vendor channels, shows the full name unmarked.
 */
export function modelMarkLabel(name: string, provider?: string | null): ModelMarkLabel {
  const trimmed = name.trim();
  const reported = provider?.trim() ?? "";
  for (const vendor of VENDORS) {
    const rest = afterWord(trimmed, vendor.word);
    if (!rest) continue;
    const [first, ...others] = rest.split(/[\s-]+/);
    const named = others.filter(word => !SIZE.test(word));
    // Only a leading version moves behind named words: `3 Pro` → `Pro 3`; `Code Fast 1` and `3.3 70B` stay.
    // Any other token (a date `0309`, a second number `4`) means the order is the id's own, so it stays.
    const reorder = /^\d/.test(first!) && named.length > 0 && named.every(word => /^[a-z]+$/i.test(word));
    const label = reorder ? [...named, first, ...others.filter(word => SIZE.test(word))].join(" ") : rest;
    return { mark: vendor.mark, label };
  }
  // Without the maker's word, the name (`o3`, `Gemma 3`, `Composer 1`) keeps all its words.
  const mark = trimmed && reported
    ? VENDORS.find(vendor => vendor.provider?.test(reported))?.mark ?? HOUSE_MODELS.find(house => house.provider.test(reported) && house.name.test(trimmed))?.mark
    : undefined;
  return mark ? { mark, label: trimmed } : { mark: null, label: name };
}

/**
 * A raw `provider/model` id, as a child agent reports it: the `provider/` part is the
 * channel, so it decides only when the name's maker word does not. Unmarked ids keep
 * their full text, so a channel is never dropped without a mark to stand for it.
 */
export function modelIdMarkLabel(id: string): ModelMarkLabel {
  const slash = id.indexOf("/");
  const short = slash > 0 ? modelMarkLabel(id.slice(slash + 1), id.slice(0, slash)) : modelMarkLabel(id);
  return short.mark ? short : { mark: null, label: id };
}
