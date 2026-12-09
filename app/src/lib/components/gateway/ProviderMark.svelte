<script module lang="ts">
  import { CLAUDE_STAR_PATH, CLAUDE_STAR_VIEWBOX, PROVIDER_MARKS, svgMarkup, type ProviderMarkName } from "@melonsmasher/noli-presentation/brand";

  /** Each mark as a data: URL for the CSS mask, built once per page. */
  const MARK_URL = Object.fromEntries(
    Object.entries(PROVIDER_MARKS).map(([name, mark]) => [name, `data:image/svg+xml,${encodeURIComponent(svgMarkup(mark))}`]),
  ) as Record<ProviderMarkName, string>;

  /**
   * How each mark draws. Models and products get Claude or Codex, vendors Anthropic or OpenAI;
   * callers choose with `markFor`. `exact` keeps the colour the brand's terms require (OpenAI and
   * Mistral allow only plain black or white, the theme's text colour) on a neutral tile.
   */
  const BRAND: Record<ProviderMarkName, { logo?: string; vector?: string; tint: string; exact?: boolean }> = {
    anthropic: { logo: MARK_URL.anthropic, tint: "#d97757" },
    antigravity: { logo: MARK_URL.antigravity, tint: "#a0c4ff" },
    claude: { vector: CLAUDE_STAR_PATH, tint: "#d97757" },
    codex: { logo: MARK_URL.codex, tint: "var(--text)", exact: true },
    cursor: { logo: MARK_URL.cursor, tint: "#c9c9c9" },
    deepseek: { logo: MARK_URL.deepseek, tint: "#4d6bfe", exact: true },
    devin: { logo: MARK_URL.devin, tint: "#7dcfff" },
    endpoint: { logo: MARK_URL.endpoint, tint: "#9aa3a0" },
    gemini: { logo: MARK_URL.gemini, tint: "#7aa2f7" },
    grok: { logo: MARK_URL.grok, tint: "#c9c9c9" },
    kimi: { logo: MARK_URL.kimi, tint: "#007cff", exact: true },
    meta: { logo: MARK_URL.meta, tint: "#5b8def" },
    mistral: { logo: MARK_URL.mistral, tint: "var(--text)", exact: true },
    openai: { logo: MARK_URL.openai, tint: "#9aa3a0" },
    opencode: { logo: MARK_URL.opencode, tint: "#c9c9c9" },
    qwen: { logo: MARK_URL.qwen, tint: "#6f69f7", exact: true },
  };

  /** Raw channel and family keys (normalised to `snake_case`) that name a mark directly. */
  const MARK_ALIAS = new Map<string, ProviderMarkName>([
    ["open_ai", "openai"],
    ["codex_device", "codex"], ["noli_codex", "codex"], ["openai_codex", "codex"],
    ["google_gemini", "gemini"], ["gemini_cli", "gemini"],
    ["xai", "grok"], ["kimi_ai", "kimi"],
    ["opencode_go", "opencode"], ["opencode_zen_·_pay_as_you_go", "opencode"], ["opencode_go_·_subscription", "opencode"],
    ["open_ai_compatible", "endpoint"], ["openai_compatible", "endpoint"], ["custom", "endpoint"],
    ["mistral_ai", "mistral"], ["mistralai", "mistral"], ["alibaba", "qwen"],
  ]);

  /**
   * Anthropic's current consumer names (Oct 30 2026: Free, Pro, Max, Ultra) for a
   * reported tier: Max 5x is Max and Max 20x is Ultra. Display only; the reported
   * string is kept, and the name never implies which usage windows apply.
   */
  function claudePlanName(tier: string): string | null {
    if (/ultra/i.test(tier) || /(?:^|_)max_20x$/i.test(tier)) return "Ultra";
    if (/^(?:(?:default_)?claude_)?max(?:_5x)?$/i.test(tier)) return "Max";
    return null;
  }

  /** Presentation only: preserve the reported tier, never infer one from the account. */
  export function accountPlanLabel(plan: string | null | undefined, kind?: string): string {
    const reported = plan?.trim();
    if (!reported || reported === "default_claude_ai") return kind === "subscription" ? "Subscription · tier not reported" : "Tier not reported";
    const organization = /^(Team|Enterprise) · /.test(reported);
    return reported.split(" · ").map(part => {
      const claudeTier = /^default_claude_(free|pro|team|enterprise|max(?:_\d+x)?)$/i.exec(part)?.[1];
      const renamed = claudePlanName(part);
      // Inside a Team/Enterprise label the rate-limit tier is a usage tier, not a consumer plan.
      if (organization && /^default_claude_/i.test(part) && (renamed || /^max_\d+x$/i.test(claudeTier ?? ""))) {
        return `${renamed ?? claudeTier!.slice("max_".length)} usage tier`;
      }
      if (renamed) return renamed;
      const seat = /^team_tier_(\d+)$/i.exec(part);
      if (seat) return `Seat tier ${seat[1]}`;
      const tier = claudeTier ?? part;
      return tier.replace(/[_-]+/g, " ").replace(/\s+/g, " ").split(" ").map(word => {
        if (word.toLowerCase() === "api") return "API";
        if (/^\d+x$/i.test(word)) return word.toLowerCase();
        const normalized = word === word.toUpperCase() ? word.toLowerCase() : word;
        return normalized.charAt(0).toUpperCase() + normalized.slice(1);
      }).join(" ");
    }).join(" · ");
  }
</script>

<script lang="ts">
  // Callers pass a resolved mark name (`markFor`, `modelIdentity`); raw channel and family keys still resolve through MARK_ALIAS.
  // `bare` draws only the glyph in the surrounding text colour, for inline use such as the bottom bar.
  let { provider, label, size = 28, bare = false }: { provider?: string; label?: string; size?: number; bare?: boolean } = $props();
  const brand = $derived.by(() => {
    const key = provider?.toLowerCase().replace(/[-\s]+/g, "_") ?? "";
    const name = Object.hasOwn(BRAND, key) ? key as ProviderMarkName : MARK_ALIAS.get(key);
    return name ? BRAND[name] : { tint: "var(--muted)" };
  });
</script>

<span class="mark" class:exact={brand.exact} class:bare style:--tint={brand.tint} style:--size="{size}px" role={label ? "img" : undefined} aria-label={label} aria-hidden={label ? undefined : true} data-tooltip={label}>
  {#if brand.vector}<svg class="vector" viewBox={CLAUDE_STAR_VIEWBOX} aria-hidden="true"><path d={brand.vector} fill="currentColor" /></svg>{:else if brand.logo}<i class="logo" style:--logo={`url("${brand.logo}")`}></i>{:else}·{/if}
</span>

<style>
  /* The tint is mixed toward the theme's text color so light marks stay legible on light themes. */
  .mark { --ink: color-mix(in srgb, var(--tint) 70%, var(--text)); display: inline-grid; place-items: center; flex-shrink: 0; width: var(--size); height: var(--size); border-radius: calc(var(--size) * .28); background: color-mix(in srgb, var(--tint) 16%, var(--bg)); color: var(--ink); font-size: calc(var(--size) * .5); font-weight: 600; line-height: 1; }
  /* Logos are masks filled with the ink, never their own fixed fill. */
  .logo { width: 62%; height: 62%; background: var(--ink); mask: var(--logo) center / contain no-repeat; }
  .vector { display: block; width: 72%; height: 72%; }
  /* Brands whose terms forbid recoloring keep their exact color on a neutral tile. */
  .mark.exact { --ink: var(--tint); background: var(--panel-hover); }
  /* Bare marks fill the box in the text colour; exact-colour brands keep their colour, without the tile. */
  .mark.bare { --ink: currentColor; background: none; border-radius: 0; }
  .mark.bare.exact { --ink: var(--tint); }
  .mark.bare .logo, .mark.bare .vector { width: 100%; height: 100%; }
</style>
