import {
  type CustomModelSetting,
  MODEL_SLUG_ALIASES_BY_PROVIDER,
  ModelCapabilities,
  type ModelSelection,
  ProviderDriverKind,
  ProviderInstanceId,
  type ProviderOptionDescriptor,
  type ProviderOptionSelection,
} from "@noli/contracts";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import { copySorted } from "./Array.ts";

const DEFAULT_PROVIDER_DRIVER_KIND = ProviderDriverKind.make("codex");

export function modelSelectionCommandType(
  currentInstanceId: ProviderInstanceId,
  selection: ModelSelection,
) {
  return currentInstanceId === selection.instanceId
    ? ("thread.model-selection.set" as const)
    : ("provider.switch" as const);
}

export interface SelectableModelOption {
  slug: string;
  name: string;
  aliases?: ReadonlyArray<string> | undefined;
}

export function createModelCapabilities(input: {
  optionDescriptors: ReadonlyArray<ProviderOptionDescriptor>;
}): ModelCapabilities {
  return {
    optionDescriptors: input.optionDescriptors.map(cloneDescriptor),
  };
}

function getRawSelectionValueById(
  selections: ReadonlyArray<ProviderOptionSelection> | null | undefined,
  id: string,
): string | boolean | undefined {
  const selection = selections?.find((candidate) => candidate.id === id);
  return selection?.value;
}

function getProviderOptionSelectionValue(
  selections: ReadonlyArray<ProviderOptionSelection> | null | undefined,
  id: string,
): string | boolean | undefined {
  return getRawSelectionValueById(selections, id);
}

function getProviderOptionStringSelectionValue(
  selections: ReadonlyArray<ProviderOptionSelection> | null | undefined,
  id: string,
): string | undefined {
  const value = getProviderOptionSelectionValue(selections, id);
  return typeof value === "string" ? value : undefined;
}

function getProviderOptionBooleanSelectionValue(
  selections: ReadonlyArray<ProviderOptionSelection> | null | undefined,
  id: string,
): boolean | undefined {
  const value = getProviderOptionSelectionValue(selections, id);
  return typeof value === "boolean" ? value : undefined;
}

export function getModelSelectionStringOptionValue(
  modelSelection: ModelSelection | null | undefined,
  id: string,
): string | undefined {
  return getProviderOptionStringSelectionValue(modelSelection?.options, id);
}

export function getModelSelectionBooleanOptionValue(
  modelSelection: ModelSelection | null | undefined,
  id: string,
): boolean | undefined {
  return getProviderOptionBooleanSelectionValue(modelSelection?.options, id);
}

function canonicalModelSelectionOptions(
  modelSelection: ModelSelection,
): ReadonlyArray<readonly [id: string, value: string | boolean]> {
  return copySorted(
    (modelSelection.options ?? []).map(
      (selection): readonly [id: string, value: string | boolean] => [
        selection.id,
        selection.value,
      ],
    ),
    // Stable sort: readers use the first entry for an id, so same-id order must survive.
    ([leftId], [rightId]) => (leftId < rightId ? -1 : leftId > rightId ? 1 : 0),
  );
}

export function modelSelectionsEqual(left: ModelSelection, right: ModelSelection): boolean {
  if (left.instanceId !== right.instanceId || left.model !== right.model) {
    return false;
  }
  const leftOptions = canonicalModelSelectionOptions(left);
  const rightOptions = canonicalModelSelectionOptions(right);
  return (
    leftOptions.length === rightOptions.length &&
    leftOptions.every(
      ([id, value], index) => id === rightOptions[index]?.[0] && value === rightOptions[index]?.[1],
    )
  );
}

/**
 * Whether a composer's draft model pick is what the thread already runs. Web sends
 * `fastMode: false` for models with a fast toggle while mobile omits it, so off counts as unset.
 */
export function draftModelPickMatchesThread(pick: ModelSelection, thread: ModelSelection): boolean {
  const withoutFastModeOff = (selection: ModelSelection) => {
    const fastMode = selection.options?.find((option) => option.id === "fastMode");
    return createModelSelection(selection.instanceId, selection.model, [
      ...(selection.options?.filter((option) => option.id !== "fastMode") ?? []),
      ...(fastMode !== undefined && fastMode.value !== false ? [fastMode] : []),
    ]);
  };
  return modelSelectionsEqual(withoutFastModeOff(pick), withoutFastModeOff(thread));
}

/** Cursor ACP can default Fast to true; Noli requires a user selection. */
export function withImplicitFastModeDefault(
  caps: ModelCapabilities,
  modelOptions: ReadonlyArray<ProviderOptionSelection> | null | undefined,
): ReadonlyArray<ProviderOptionSelection> | undefined {
  const hasExplicitFastMode = modelOptions?.some((selection) => selection.id === "fastMode");
  if (hasExplicitFastMode) {
    return modelOptions ?? undefined;
  }
  const hasFastModeDescriptor = caps.optionDescriptors?.some(
    (descriptor) => descriptor.type === "boolean" && descriptor.id === "fastMode",
  );
  if (!hasFastModeDescriptor) {
    return modelOptions ?? undefined;
  }
  return [...(modelOptions ?? []), { id: "fastMode", value: false }];
}

function resolveDescriptorChoiceValue(
  descriptor: Extract<ProviderOptionDescriptor, { type: "select" }>,
  raw: string | null | undefined,
): string | undefined {
  const trimmed = trimOrNull(raw);
  if (!trimmed) {
    return descriptor.currentValue ?? descriptor.options.find((option) => option.isDefault)?.id;
  }
  if (descriptor.options.length === 0) {
    return trimmed;
  }
  if (
    descriptor.promptInjectedValues?.includes(trimmed) &&
    descriptor.options.some((option) => option.id === trimmed)
  ) {
    return descriptor.options.find((option) => option.isDefault)?.id;
  }
  if (descriptor.options.some((option) => option.id === trimmed)) {
    return trimmed;
  }
  return descriptor.currentValue ?? descriptor.options.find((option) => option.isDefault)?.id;
}

function cloneDescriptor(descriptor: ProviderOptionDescriptor): ProviderOptionDescriptor {
  return descriptor.type === "select"
    ? {
        ...descriptor,
        options: [...descriptor.options],
        ...(descriptor.promptInjectedValues
          ? { promptInjectedValues: [...descriptor.promptInjectedValues] }
          : {}),
      }
    : { ...descriptor };
}

function cloneSelection(selection: ProviderOptionSelection): ProviderOptionSelection {
  return { ...selection };
}

function withDescriptorCurrentValue(
  descriptor: ProviderOptionDescriptor,
  rawCurrentValue: string | boolean | undefined,
): ProviderOptionDescriptor {
  if (descriptor.type === "boolean") {
    if (typeof rawCurrentValue === "boolean") {
      return {
        ...descriptor,
        currentValue: rawCurrentValue,
      };
    }
    return descriptor;
  }
  const currentValue =
    typeof rawCurrentValue === "string"
      ? resolveDescriptorChoiceValue(descriptor, rawCurrentValue)
      : resolveDescriptorChoiceValue(descriptor, descriptor.currentValue);
  if (!currentValue) {
    const { currentValue: _unusedCurrentValue, ...rest } = descriptor;
    return rest;
  }
  return {
    ...descriptor,
    currentValue,
  };
}

// Ultracode was a Claude effort level before it became its own toggle; that level ran at xhigh.
export function withLegacyUltracodeEffort<
  Selections extends ReadonlyArray<ProviderOptionSelection> | null | undefined,
>(
  descriptors: ReadonlyArray<ProviderOptionDescriptor> | null | undefined,
  selections: Selections,
): Selections | Array<ProviderOptionSelection> {
  if (
    getRawSelectionValueById(selections, "effort") !== "ultracode" ||
    !descriptors?.some(
      (descriptor) => descriptor.id === "ultracode" && descriptor.type === "boolean",
    )
  ) {
    return selections;
  }
  return [
    ...(selections ?? []).map((selection) =>
      selection.id === "effort" && selection.value === "ultracode"
        ? { id: "effort", value: "xhigh" }
        : selection,
    ),
    ...(getRawSelectionValueById(selections, "ultracode") === undefined
      ? [{ id: "ultracode", value: true }]
      : []),
  ];
}

export function getProviderOptionDescriptors(input: {
  caps: ModelCapabilities;
  selections?: ReadonlyArray<ProviderOptionSelection> | null | undefined;
}): ReadonlyArray<ProviderOptionDescriptor> {
  const { caps } = input;
  const baseDescriptors = (caps.optionDescriptors ?? []).map(cloneDescriptor);
  const selections = withLegacyUltracodeEffort(baseDescriptors, input.selections);

  return baseDescriptors.map((descriptor) =>
    withDescriptorCurrentValue(
      descriptor,
      getRawSelectionValueById(selections, descriptor.id) ?? descriptor.currentValue,
    ),
  );
}

function getReportedOptionValue(
  id: string,
  selection?: ModelSelection | null,
  reportedSelection?: ModelSelection | null,
) {
  if (
    !selection ||
    !reportedSelection ||
    selection.instanceId !== reportedSelection.instanceId ||
    selection.model !== reportedSelection.model ||
    selection.options?.some((option) => option.id === id)
  )
    return undefined;
  return getRawSelectionValueById(reportedSelection.options, id);
}

export function getProviderOptionStatedValue(
  id: string,
  selection?: ModelSelection | null,
  reportedSelection?: ModelSelection | null,
) {
  return (
    getRawSelectionValueById(selection?.options, id) ??
    getReportedOptionValue(id, selection, reportedSelection)
  );
}

/** The variant choice that sends no variant; distinct from any variant name a provider defines. */
export const DEFAULT_VARIANT_CHOICE_ID = "noli:default";

export function getProviderOptionCurrentValue(
  descriptor: ProviderOptionDescriptor | null | undefined,
  selection?: ModelSelection | null,
  reportedSelection?: ModelSelection | null,
): string | boolean | undefined {
  if (!descriptor) {
    return undefined;
  }
  const hasExplicitOption = selection?.options?.some((option) => option.id === descriptor.id);
  // Reported values are display-only; callers that build dispatch options omit this context.
  const reportedValue = getReportedOptionValue(descriptor.id, selection, reportedSelection);
  if (reportedValue !== undefined) return reportedValue;
  // Without an explicit variant none is sent, which is exactly the catalog's Default choice.
  if (
    descriptor.type === "select" &&
    descriptor.id === "variant" &&
    selection &&
    !hasExplicitOption &&
    descriptor.options.some((option) => option.id === DEFAULT_VARIANT_CHOICE_ID)
  ) {
    return DEFAULT_VARIANT_CHOICE_ID;
  }
  if (descriptor.id === "variant" && selection && !hasExplicitOption) return undefined;
  if (descriptor.type === "boolean") {
    return descriptor.currentValue;
  }
  if (descriptor.currentValue) {
    return descriptor.currentValue;
  }
  return descriptor.options.find((option) => option.isDefault)?.id;
}

export function getProviderOptionCurrentLabel(
  descriptor: ProviderOptionDescriptor | null | undefined,
  selection?: ModelSelection | null,
  reportedSelection?: ModelSelection | null,
): string | undefined {
  if (!descriptor) {
    return undefined;
  }
  if (descriptor.type === "boolean") {
    return typeof descriptor.currentValue === "boolean"
      ? descriptor.currentValue
        ? "On"
        : "Off"
      : undefined;
  }
  const currentValue = getProviderOptionCurrentValue(descriptor, selection, reportedSelection);
  return (
    descriptor.options.find((option) => option.id === currentValue)?.label ??
    (getReportedOptionValue(descriptor.id, selection, reportedSelection) === "default"
      ? "Default"
      : descriptor.id === "variant"
        ? "Unknown"
        : undefined)
  );
}

export function buildProviderOptionSelectionsFromDescriptors(
  descriptors: ReadonlyArray<ProviderOptionDescriptor> | null | undefined,
): Array<ProviderOptionSelection> | undefined {
  if (!descriptors || descriptors.length === 0) {
    return undefined;
  }

  const nextSelections: Array<ProviderOptionSelection> = [];

  for (const descriptor of descriptors) {
    const value = getProviderOptionCurrentValue(descriptor);
    if (typeof value === "string" || typeof value === "boolean") {
      nextSelections.push({ id: descriptor.id, value });
    }
  }

  return nextSelections.length > 0 ? nextSelections : undefined;
}

export function buildExplicitProviderOptionSelectionsFromDescriptors(
  descriptors: ReadonlyArray<ProviderOptionDescriptor> | null | undefined,
  selections: ReadonlyArray<ProviderOptionSelection> | null | undefined,
): Array<ProviderOptionSelection> | undefined {
  if (!selections || selections.length === 0) {
    return undefined;
  }
  const explicitIds = new Set(
    withLegacyUltracodeEffort(descriptors, selections).map(({ id }) => id),
  );
  const normalized = buildProviderOptionSelectionsFromDescriptors(descriptors)?.filter(
    (selection) => explicitIds.has(selection.id),
  );
  return normalized && normalized.length > 0 ? normalized : undefined;
}

export function isClaudeUltrathinkPrompt(text: string | null | undefined): boolean {
  return typeof text === "string" && /\bultrathink\b/i.test(text);
}

export function codexModelFamily(slug: string): string {
  return slug.startsWith("openai.gpt-") ? slug.slice("openai.".length) : slug;
}

const MODEL_BRANDS: Readonly<Record<string, string>> = {
  claude: "Claude",
  composer: "Composer",
  gemini: "Gemini",
  glm: "GLM",
  gpt: "GPT",
  grok: "Grok",
  kimi: "Kimi",
  muse: "Muse",
};
const MODEL_MAKER_PREFIX = /^(?:anthropic|openai|google|x-?ai|moonshotai|z-?ai)\/$/i;

export type ModelMaker = "mistral" | "qwen" | "deepseek";

/** Families of makers whose models run through other providers, so an id is all that names them. */
const MAKER_FAMILIES: Readonly<
  Record<string, { readonly maker: ModelMaker; readonly name: string }>
> = {
  mistral: { maker: "mistral", name: "Mistral" },
  ministral: { maker: "mistral", name: "Ministral" },
  magistral: { maker: "mistral", name: "Magistral" },
  devstral: { maker: "mistral", name: "Devstral" },
  codestral: { maker: "mistral", name: "Codestral" },
  mixtral: { maker: "mistral", name: "Mixtral" },
  pixtral: { maker: "mistral", name: "Pixtral" },
  voxtral: { maker: "mistral", name: "Voxtral" },
  qwen: { maker: "qwen", name: "Qwen" },
  codeqwen: { maker: "qwen", name: "CodeQwen" },
  qwq: { maker: "qwen", name: "QwQ" },
  qvq: { maker: "qwen", name: "QVQ" },
  deepseek: { maker: "deepseek", name: "DeepSeek" },
};
// A family ends at a digit or a separator, so `qwenish` and `mistralproxy` are nobody's.
const MAKER_MODEL = new RegExp(
  `^((?:open|labs)-)?(${Object.keys(MAKER_FAMILIES).join("|")})(?=[\\d.:-]|$)`,
  "i",
);
const MAKER_PREFIX = /(?:^|\/)(?:mistralai|mistral|qwen|alibaba|deepseek-ai|deepseek)\/$/i;
const MODEL_DATE = /\d{4}-\d{2}-\d{2}/;

function parseMakerModel(id: string) {
  const match = MAKER_MODEL.exec(id);
  const family = match && MAKER_FAMILIES[match[2]!.toLowerCase()];
  // `open-` and `labs-` are Mistral's own; elsewhere they are part of another model's name.
  if (!family || (match[1] && family.maker !== "mistral")) return null;
  return { ...family, lead: match[1] ?? "", rest: id.slice(match[0].length) };
}

/** The maker of the model an id names, however many provider names come before it. */
export function modelMaker(id: string | null | undefined): ModelMaker | null {
  // ACP agents write `["provider","model"]`, Bedrock `qwen.qwen3-...` or `us.deepseek.r1-...`.
  const last = id?.split(/[/",[\]\s]+/).findLast(Boolean);
  return last
    ? (parseMakerModel(last.replace(/^(?:us-gov|us|eu|apac|jp|au|ca|global)\./i, ""))?.maker ??
        null)
    : null;
}

function makerModelWord(word: string): string {
  if (/^(?:vl|ocr)$/i.test(word)) return word.toUpperCase();
  // Sizes: 480b, 0.5b, a35b, 8x22b, 1m.
  if (/^(?:a|\d+x)?\d+(?:\.\d+)?[bm]$/i.test(word)) return word.toUpperCase().replace("X", "x");
  return word.charAt(0).toUpperCase() + word.slice(1);
}

function formatMakerModel(prefix: string, model: string): string | null {
  const parsed = parseMakerModel(model);
  // Bedrock's `mistral.mistral-large-2402-v1:0` holds no readable name.
  if (!parsed || /^\.[a-z]/i.test(parsed.rest)) return null;
  // Qwen writes its version onto its name: Qwen3, Qwen2.5.
  const version = /^\d+(?:\.\d+)*/.exec(parsed.rest)?.[0] ?? "";
  const rest = parsed.rest.slice(version.length);
  // A date is one word: without it `qwen-plus-2025-07-28` would read like `qwen-plus`.
  const date = MODEL_DATE.exec(rest)?.[0];
  const words = (date ? rest.replace(date, "@") : rest).split(/[-:]+/).filter(Boolean);
  return [
    `${prefix.replace(MAKER_PREFIX, (match) => (match.startsWith("/") ? "/" : ""))}${parsed.lead ? makerModelWord(parsed.lead.slice(0, -1)) + " " : ""}${parsed.name}${version}`,
    ...words.map((word) => (date ? word.replace("@", date) : word)).map(makerModelWord),
  ].join(" ");
}

/**
 * Labels a model id by its family's naming, so a model released after this build reads like the
 * ones it lists: `claude-opus-5-6` is "Claude Opus 5.6". Other text, spaced names included, is kept.
 */
export function formatModelSlugName(slug: string): string {
  const separator = slug.lastIndexOf("/") + 1;
  const prefix = slug.slice(0, separator);
  const byMaker = /\s/.test(slug) ? null : formatMakerModel(prefix, slug.slice(separator));
  if (byMaker !== null) return byMaker;
  const [family = "", ...words] = slug
    .slice(separator)
    .replace(/[-@](?:\d{8}|\d{4}-\d{2}-\d{2})(?=\[|$)/, "")
    .replace(/^(claude-(?:[a-z]+-)?\d+)-(\d{1,2})(?=-|\[|$)/i, "$1.$2")
    .split("-");
  const brand = MODEL_BRANDS[family.toLowerCase()];
  const hasVersion = (family.toLowerCase() === "gpt" ? words.slice(0, 1) : words).some((word) =>
    /^[a-z]?\d/i.test(word),
  );
  if (!brand || !hasVersion || /\s/.test(slug)) return slug;
  const label = words.map((word) => word.charAt(0).toUpperCase() + word.slice(1)).join(" ");
  return `${MODEL_MAKER_PREFIX.test(prefix) ? "" : prefix}${brand}${brand === "GPT" ? "-" : " "}${label}`;
}

/** Labels a level or program a harness added after this build: `ultra-long` is "Ultra Long". */
export function formatOptionIdLabel(id: string): string {
  return id
    .replace(/([a-z])([A-Z])/g, "$1 $2")
    .split(/[\s_-]+/)
    .filter(Boolean)
    .map((word) => word.charAt(0).toUpperCase() + word.slice(1))
    .join(" ");
}

/**
 * Labels the raw ids harnesses report as names, except where two models would then read alike, or
 * like one the user named (`reserved`).
 */
export function withModelLabels<
  M extends {
    readonly name: string;
    readonly subProvider?: string | undefined;
    readonly isCustom: boolean;
  },
>(models: ReadonlyArray<M>, reserved: ReadonlyArray<string> = []): ReadonlyArray<M> {
  const taken = new Set(reserved.map((name) => name.trim().toLowerCase()));
  const labels = models.map((model) =>
    model.isCustom ? model.name : formatModelSlugName(model.name),
  );
  if (models.every((model, index) => model.name === labels[index])) return models;
  const keyOf = (model: M, label: string) => `${model.subProvider ?? ""}\n${label}`;
  const uses = new Map<string, number>();
  models.forEach((model, index) => {
    const key = keyOf(model, labels[index]!);
    uses.set(key, (uses.get(key) ?? 0) + 1);
  });
  return models.map((model, index) => {
    const name = labels[index]!;
    return name === model.name ||
      uses.get(keyOf(model, name)) !== 1 ||
      taken.has(name.toLowerCase())
      ? model
      : { ...model, name };
  });
}

export function normalizeModelSlug(
  model: string | null | undefined,
  provider: ProviderDriverKind = DEFAULT_PROVIDER_DRIVER_KIND,
): string | null {
  const trimmed = normalizeCustomModelSlug(model);
  if (!trimmed) {
    return null;
  }

  const aliases = MODEL_SLUG_ALIASES_BY_PROVIDER[provider] ?? {};
  const aliased = Object.prototype.hasOwnProperty.call(aliases, trimmed)
    ? aliases[trimmed]
    : undefined;
  return typeof aliased === "string" ? aliased : trimmed;
}

/** Custom model identifiers are provider-owned, so only trim them; never expand aliases. */
export function normalizeCustomModelSlug(model: string | null | undefined): string | null {
  if (typeof model !== "string") {
    return null;
  }

  return model.trim() || null;
}

export interface CustomModelDefinition {
  readonly slug: string;
  readonly name: string;
  readonly capabilities: ModelCapabilities | null;
}

const decodeCustomModelCapabilities = Schema.decodeUnknownOption(ModelCapabilities);

export function readCustomModelEntries(value: unknown): CustomModelDefinition[] {
  if (!Array.isArray(value)) return [];
  const entries: CustomModelDefinition[] = [];
  const seen = new Set<string>();
  for (const raw of value) {
    const record =
      typeof raw === "string"
        ? { slug: raw }
        : raw !== null && typeof raw === "object"
          ? (raw as { slug?: unknown; name?: unknown; capabilities?: unknown })
          : null;
    if (!record) continue;
    const slug = normalizeCustomModelSlug(typeof record.slug === "string" ? record.slug : null);
    if (!slug || seen.has(slug)) continue;
    seen.add(slug);
    const name =
      (typeof record.name === "string" ? normalizeCustomModelSlug(record.name) : null) ?? slug;
    const capabilities =
      record.capabilities === undefined || record.capabilities === null
        ? null
        : Option.getOrNull(decodeCustomModelCapabilities(record.capabilities));
    entries.push({
      slug,
      name,
      capabilities: capabilities
        ? createModelCapabilities({ optionDescriptors: capabilities.optionDescriptors ?? [] })
        : null,
    });
  }
  return entries;
}

export function toCustomModelSetting(entry: CustomModelDefinition): CustomModelSetting {
  const descriptors = entry.capabilities?.optionDescriptors ?? [];
  const name = entry.name !== entry.slug ? entry.name : undefined;
  if (!name && descriptors.length === 0) return entry.slug;
  return {
    slug: entry.slug,
    ...(name ? { name } : {}),
    ...(descriptors.length > 0
      ? { capabilities: createModelCapabilities({ optionDescriptors: descriptors }) }
      : {}),
  };
}

export function resolveSelectableModel(
  provider: ProviderDriverKind,
  value: string | null | undefined,
  options: ReadonlyArray<SelectableModelOption>,
): string | null {
  if (typeof value !== "string") {
    return null;
  }

  const trimmed = value.trim();
  if (!trimmed) {
    return null;
  }

  const direct = options.find((option) => option.slug === trimmed);
  if (direct) {
    return direct.slug;
  }

  // A label replaced the bare id some harnesses report as the name; links and threads still use it.
  // An id that names its provider never becomes another provider's model, and one that several
  // offer picks none: list order would choose the account and its bill.
  if (!trimmed.includes("/")) {
    const suffix = `/${trimmed.toLowerCase()}`;
    const byBareId = options.filter((option) => option.slug.toLowerCase().endsWith(suffix));
    if (byBareId.length > 0) return byBareId.length === 1 ? byBareId[0]!.slug : null;
  }

  const byName = options.find((option) => option.name.toLowerCase() === trimmed.toLowerCase());
  if (byName) {
    return byName.slug;
  }

  const byAlias = options.find((option) =>
    option.aliases?.some((alias) => alias.toLowerCase() === trimmed.toLowerCase()),
  );
  if (byAlias) {
    return byAlias.slug;
  }

  const normalized = normalizeModelSlug(trimmed, provider);
  if (!normalized) {
    return null;
  }

  const resolved = options.find((option) => option.slug === normalized);
  return resolved ? resolved.slug : null;
}

function trimOrNull<T extends string>(value: T | null | undefined): T | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim() as T;
  return trimmed || null;
}

function cloneSelections(
  selections: ReadonlyArray<ProviderOptionSelection>,
): Array<ProviderOptionSelection> {
  return selections.map(cloneSelection);
}

export function createModelSelection(
  instanceId: ProviderInstanceId,
  model: string,
  options?: ReadonlyArray<ProviderOptionSelection> | null,
): ModelSelection {
  const selections = options ? cloneSelections(options) : [];
  const base: ModelSelection = {
    instanceId,
    model,
  };
  return selections.length > 0 ? { ...base, options: selections } : base;
}

// A queued turn keeps its other explicit choices even if the catalog changed while offline.
export function normalizeQueuedCodexEffort(
  selection: ModelSelection,
  capabilities: ModelCapabilities | null | undefined,
): ModelSelection {
  const effort = getModelSelectionStringOptionValue(selection, "reasoningEffort");
  if (!capabilities || !effort || !selection.options) return selection;
  const descriptor = capabilities.optionDescriptors?.find(({ id }) => id === "reasoningEffort");
  const value =
    descriptor?.type === "select" ? resolveDescriptorChoiceValue(descriptor, effort) : undefined;
  if (value === effort) return selection;
  const options = selection.options.filter(({ id }) => id !== "reasoningEffort");
  if (value) options.push({ id: "reasoningEffort", value });
  return createModelSelection(selection.instanceId, selection.model, options);
}

export function normalizeSelectionOptions(
  selection: ModelSelection,
  driver: string | undefined,
  capabilities: ModelCapabilities | null | undefined,
): ModelSelection {
  if (!capabilities || !selection.options?.length || driver === "antigravity") return selection;
  let selections = selection.options;
  if (driver === "codex") {
    const saved = getModelSelectionStringOptionValue(selection, "serviceTier");
    const tier = capabilities.optionDescriptors?.find(({ id }) => id === "serviceTier");
    const wantsFast =
      saved === "fast" ||
      saved === "priority" ||
      (saved === undefined && getModelSelectionBooleanOptionValue(selection, "fastMode"));
    if (wantsFast && tier?.type === "select" && !tier.options.some(({ id }) => id === saved)) {
      const fast =
        tier.options.find(({ id }) => id === "fast" || id === "priority") ??
        tier.options.find(({ label }) => label === "Fast");
      if (fast) {
        selections = [
          ...selections.filter(({ id }) => id !== "serviceTier"),
          { id: "serviceTier", value: fast.id },
        ];
      }
    }
  }
  const options = buildExplicitProviderOptionSelectionsFromDescriptors(
    getProviderOptionDescriptors({ caps: capabilities, selections }),
    selections,
  );
  return options
    ? { ...selection, options }
    : { instanceId: selection.instanceId, model: selection.model };
}

/** A model picker's pick: re-picking the current model keeps its options, another model starts without any. */
export function pickModelSelection(
  current: ModelSelection | null | undefined,
  instanceId: ProviderInstanceId,
  model: string,
): ModelSelection {
  return current?.instanceId === instanceId && current.model === model
    ? current
    : createModelSelection(instanceId, model);
}

export function resolvePromptInjectedEffort(
  caps: ModelCapabilities,
  rawEffort: string | null | undefined,
): string | null {
  const trimmed = trimOrNull(rawEffort);
  if (!trimmed) return null;
  const descriptors = getProviderOptionDescriptors({ caps });
  for (const descriptor of descriptors) {
    if (descriptor.type === "select" && descriptor.promptInjectedValues?.includes(trimmed)) {
      return trimmed;
    }
  }
  return null;
}

// Command names allow any token without a second slash.
const SLASH_COMMAND_PATTERN = /^\/[^\s/]+(?:\s|$)/u;

/**
 * Before further lines, the first line's indentation belongs to the code or outline they form, so
 * only leading blank lines go. A slash command only runs at the very start, so it is never indented.
 */
export function trimMessageText(text: string): string {
  const trimmed = text.replace(/^\s*\n/u, "").trimEnd();
  const body = trimmed.trimStart();
  return trimmed.includes("\n") && !SLASH_COMMAND_PATTERN.test(body) ? trimmed : body;
}

export function applyClaudePromptEffortPrefix(
  text: string,
  effort: string | null | undefined,
): string {
  const trimmed = trimMessageText(text);
  // Prefixing slash commands prevents Claude invocation.
  if (!trimmed || effort !== "ultrathink" || SLASH_COMMAND_PATTERN.test(trimmed)) {
    return trimmed;
  }
  if (trimmed.trimStart().startsWith("Ultrathink:")) {
    return trimmed;
  }
  return `Ultrathink:\n${trimmed}`;
}
