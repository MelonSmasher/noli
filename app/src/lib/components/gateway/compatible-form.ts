export const EFFORTS = ["none", "minimal", "low", "medium", "high", "xhigh", "max"] as const;
export type Effort = typeof EFFORTS[number];
export type EffortEncoding = { Level: Effort } | { Budget: number } | "Disabled";
export interface CompatibleModel {
  id: string;
  protocol: "open_ai_chat" | "open_ai_responses";
  capabilities: {
    context_window: number | null; max_output_tokens: number | null;
    tools: boolean; parallel_tools: boolean; reasoning: boolean; efforts: Effort[];
    effort_mapping: { levels: Partial<Record<Effort, EffortEncoding>>; budget_range: [number, number] | null } | null;
    controls: { max_tokens: boolean; temperature: boolean; top_p: boolean; stop: boolean; service_tier: boolean };
    image_in: boolean; file_in: boolean; audio_in: boolean; image_out: boolean;
    structured_output: boolean; prompt_cache: boolean;
  };
}
export interface CompatibleEndpoint { base_url: string; models: CompatibleModel[] }
export function newCompatibleModel(): CompatibleModel {
  return { id: "", protocol: "open_ai_chat", capabilities: {
    context_window: null, max_output_tokens: null, tools: true, parallel_tools: true,
    reasoning: false, efforts: [], effort_mapping: null,
    controls: { max_tokens: true, temperature: true, top_p: true, stop: true, service_tier: false },
    image_in: false, file_in: false, audio_in: false, image_out: false, structured_output: false, prompt_cache: false,
  } };
}
export function optionalLimit(value: string): number | null {
  if (!value.trim()) return null;
  const number = Number(value);
  if (!Number.isSafeInteger(number) || number <= 0) throw new Error("Enter a positive whole number, or leave the limit blank.");
  return number;
}
export function validateCompatible(endpoints: CompatibleEndpoint[]): void {
  const urls = new Set<string>();
  for (const endpoint of endpoints) {
    const url = new URL(endpoint.base_url);
    if (!["http:", "https:"].includes(url.protocol) || url.username || url.password || url.search || url.hash) throw new Error("Endpoint URLs must use HTTP or HTTPS, without credentials, query or fragment.");
    const normalized = url.href.replace(/\/$/, "");
    if (urls.has(normalized)) throw new Error("Each endpoint can have only one profile.");
    urls.add(normalized);
    const ids = new Set<string>();
    for (const model of endpoint.models) {
      if (!model.id.trim() || ids.has(model.id)) throw new Error("Enter a unique model ID for each endpoint.");
      ids.add(model.id);
      for (const limit of [model.capabilities.context_window, model.capabilities.max_output_tokens]) if (limit !== null) optionalLimit(String(limit));
      const caps = model.capabilities;
      if (caps.parallel_tools && !caps.tools) throw new Error(`${model.id}: parallel tools require tool support.`);
      if (caps.reasoning) {
        if (!caps.effort_mapping || !caps.efforts.length) throw new Error(`${model.id}: declare supported reasoning levels and their encodings.`);
        const range = caps.effort_mapping.budget_range;
        if (range && (!Number.isSafeInteger(range[0]) || range[0] <= 0 || !Number.isSafeInteger(range[1]) || range[1] < range[0])) throw new Error(`${model.id}: enter an ordered, positive reasoning budget range.`);
        const encodings = Object.values(caps.effort_mapping.levels);
        if (encodings.some(value => typeof value === "object" && "Budget" in value) && encodings.some(value => typeof value === "object" && "Level" in value && value.Level !== "none")) throw new Error(`${model.id}: use either upstream effort levels or token budgets, not both.`);
        for (const level of caps.efforts) {
          const encoding = caps.effort_mapping.levels[level];
          if (!encoding) throw new Error(`${model.id}: map ${level} to an upstream level, budget, or disabled reasoning.`);
          if (typeof encoding === "object" && "Budget" in encoding && (!Number.isSafeInteger(encoding.Budget) || !range || encoding.Budget < range[0] || encoding.Budget > range[1])) throw new Error(`${model.id}: reasoning budgets must be whole numbers within the declared range.`);
        }
      }
    }
  }
}
