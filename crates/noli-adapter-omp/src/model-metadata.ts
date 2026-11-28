import { readFileSync } from "node:fs";
import { join } from "node:path";

type Metadata = {
  description?: string;
  maxContextWindow?: number;
  serviceTiers?: string[];
  preferWebsockets?: boolean;
  useResponsesLite?: boolean;
  toolMode?: "direct" | "code_mode_only";
  priority?: number;
  omitMaxOutputTokens?: boolean;
  contextWindowAuthoritative?: boolean;
  pricingStatus?: "free" | "included" | "variable" | "unknown";
};
type Model = Metadata & { provider: string; id: string; api: string; baseUrl: string };
type Provider = { api: string; baseUrl: string; native_metadata?: Record<string, Metadata> };
type Context = {
  model?: Model;
  modelRegistry: {
    getProviderModels(provider: string): Model[];
    resolver?: (...args: unknown[]) => unknown;
  };
};
type API = { on(event: string, handler: (event: unknown, ctx: Context) => void): void };

// Root and child factories can share a registry. Keep one adapter per instance,
// while allowing a later factory to supply its validated manifest projection.
type Projection = { generation: number; apply(model: Model | undefined): void };
const registryMetadata = new WeakMap<Context["modelRegistry"], Projection>();
let metadataGeneration = 0;

// The pinned registry accepts custom model limits/compatibility, but drops these
// discovered runtime Model fields. Apply only public metadata, never transport,
// credentials or upstream account identities. Lifecycle hooks cover the current
// selection; the instance-local resolver adapter covers retained helper models.
export default function modelMetadata(pi: API): void {
  const directory = process.env.NOLI_BRIDGE_DIR;
  if (!directory) return;
  let manifest: { providers: Record<string, Provider> };
  try { manifest = JSON.parse(readFileSync(join(directory, "gateway-providers.json"), "utf8")); }
  catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return;
    throw new Error("Cannot read Noli model metadata");
  }
  if (!manifest?.providers || typeof manifest.providers !== "object" || Array.isArray(manifest.providers)) {
    throw new Error("Invalid Noli model metadata");
  }
  const providers = new Map<string, Provider>();
  for (const [name, provider] of Object.entries(manifest.providers)) {
    if (!/^noli-[a-z0-9-]+$/.test(name) || !provider || typeof provider.api !== "string" ||
        !/^http:\/\/127\.0\.0\.1:[1-9][0-9]*$/.test(provider.baseUrl)) {
      throw new Error("Invalid Noli model metadata provider");
    }
    if (provider.native_metadata !== undefined) {
      if (!provider.native_metadata || typeof provider.native_metadata !== "object" || Array.isArray(provider.native_metadata)) {
        throw new Error("Invalid Noli model metadata entries");
      }
      for (const metadata of Object.values(provider.native_metadata)) {
        if (!metadata || typeof metadata !== "object" || Array.isArray(metadata) ||
            (metadata.description !== undefined && typeof metadata.description !== "string") ||
            (metadata.maxContextWindow !== undefined && (!Number.isSafeInteger(metadata.maxContextWindow) || metadata.maxContextWindow <= 0)) ||
            (metadata.serviceTiers !== undefined && (!Array.isArray(metadata.serviceTiers) || metadata.serviceTiers.some(tier => typeof tier !== "string" || !tier))) ||
            (metadata.toolMode !== undefined && metadata.toolMode !== "direct" && metadata.toolMode !== "code_mode_only") ||
            (metadata.priority !== undefined && !Number.isSafeInteger(metadata.priority)) ||
            (metadata.pricingStatus !== undefined && !["free", "included", "variable", "unknown"].includes(metadata.pricingStatus)) ||
            [metadata.preferWebsockets, metadata.useResponsesLite, metadata.omitMaxOutputTokens, metadata.contextWindowAuthoritative].some(value => value !== undefined && typeof value !== "boolean")) {
          throw new Error("Invalid Noli model metadata fields");
        }
      }
    }
    providers.set(name, provider);
  }
  const generation = ++metadataGeneration;
  function apply(model: Model | undefined): void {
    if (!model) return;
    const provider = providers.get(model.provider);
    // Scoped bridge adapters retain the manifest's real wire API.
    const wireApi = model.api === "noli-anthropic-messages" ? "anthropic-messages"
      : model.api === "noli-codex-responses" ? "openai-responses" : model.api;
    if (!provider || wireApi !== provider.api ||
        (model.baseUrl !== provider.baseUrl && !model.baseUrl.startsWith(provider.baseUrl + "/"))) return;
    const metadata = provider.native_metadata?.[model.id];
    if (!metadata) return;
    // Whitelist SDK Model fields. The published maximum does not promote the
    // active contextWindow; the registry owns that authoritative working cap.
    if (metadata.description !== undefined) model.description = metadata.description;
    if (metadata.maxContextWindow !== undefined) model.maxContextWindow = metadata.maxContextWindow;
    if (metadata.serviceTiers !== undefined) model.serviceTiers = metadata.serviceTiers;
    if (metadata.preferWebsockets !== undefined) model.preferWebsockets = metadata.preferWebsockets;
    if (metadata.useResponsesLite !== undefined) model.useResponsesLite = metadata.useResponsesLite;
    if (metadata.toolMode !== undefined) model.toolMode = metadata.toolMode;
    if (metadata.priority !== undefined) model.priority = metadata.priority;
    if (metadata.omitMaxOutputTokens !== undefined) model.omitMaxOutputTokens = metadata.omitMaxOutputTokens;
    if (metadata.contextWindowAuthoritative !== undefined) model.contextWindowAuthoritative = metadata.contextWindowAuthoritative;
    if (metadata.pricingStatus !== undefined) model.pricingStatus = metadata.pricingStatus;
  }
  function prepare(ctx: Context): Projection["apply"] {
    const registry = ctx.modelRegistry;
    if (!registryMetadata.has(registry) && typeof registry.resolver === "function") {
      const resolve = registry.resolver;
      registry.resolver = function (this: Context["modelRegistry"], ...args: unknown[]) {
        const target = args[0];
        if (target && typeof target === "object") registryMetadata.get(this)?.apply(target as Model);
        return Reflect.apply(resolve, this, args);
      };
    }
    let projection = registryMetadata.get(registry);
    if (!projection || projection.generation < generation) {
      projection = { generation, apply };
      if (typeof registry.resolver === "function") registryMetadata.set(registry, projection);
    }
    projection.apply(ctx.model);
    return projection.apply;
  }
  pi.on("session_start", (_, ctx) => {
    const applyCurrent = prepare(ctx);
    for (const name of providers.keys()) for (const model of ctx.modelRegistry.getProviderModels(name)) applyCurrent(model);
  });
  pi.on("model_select", (_, ctx) => prepare(ctx));
  pi.on("context", (_, ctx) => prepare(ctx));
}
