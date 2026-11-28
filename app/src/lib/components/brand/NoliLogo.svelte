<script lang="ts">
  import { LOGO_BODY_PATH, LOGO_OLI_PATH, LOGO_TITTLE, LOGO_TRAIL_DOTS, LOGO_VIEWBOX, type LogoVariant } from "@melonsmasher/noli-presentation/brand";
  import "./noli-logo.css";

  let { variant = "mark", working = false, size = 24, title = "Noli", themeKey, minAccentContrast = 2, class: className = "", style = "" }: {
    variant?: LogoVariant;
    working?: boolean;
    size?: number | string;
    title?: string | null;
    themeKey?: unknown;
    minAccentContrast?: number;
    class?: string;
    style?: string;
  } = $props();
  let svg = $state<SVGSVGElement>();
  let lowContrast = $state(false);
  const vb = $derived(LOGO_VIEWBOX[variant]);
  const height = $derived(typeof size === "number" ? `${size}px` : size);

  $effect(() => {
    // Read both dependencies even when the logo has not mounted yet.
    void themeKey;
    const min = minAccentContrast;
    const element = svg;
    if (!element) return;
    const check = () => {
      const probe = element.querySelector<SVGGElement>(".noli-logo__probe");
      if (!probe) return;
      const accent = parseColor(getComputedStyle(probe).color);
      const bg = backgroundBehind(element);
      if (!accent || !bg) return;
      lowContrast = contrast(blend(accent, bg), bg) < min;
    };
    check();
    const frames = new Set<number>();
    const mo = new MutationObserver(() => {
      const frame = requestAnimationFrame(() => { frames.delete(frame); check(); });
      frames.add(frame);
    });
    for (const el of [document.documentElement, document.body]) {
      mo.observe(el, { attributes: true, attributeFilter: ["style", "class", "data-theme"] });
    }
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    mq.addEventListener("change", check);
    return () => {
      mo.disconnect();
      for (const frame of frames) cancelAnimationFrame(frame);
      mq.removeEventListener("change", check);
    };
  });

type RGBA = [number, number, number, number];

/** Parses computed colors: rgb()/rgba(), and color(srgb …) for wide-gamut theme tokens. */
function parseColor(value: string): RGBA | null {
  const rgb = value.match(/rgba?\(([^)]+)\)/);
  const srgb = value.match(/color\(srgb\s+([^)]+)\)/);
  const body = rgb?.[1] ?? srgb?.[1];
  if (!body) return null;
  const parts = body.split(/[\s,/]+/).filter(Boolean).map(Number);
  if (parts.length < 3 || parts.some(Number.isNaN)) return null;
  const k = srgb ? 255 : 1;
  return [parts[0]! * k, parts[1]! * k, parts[2]! * k, parts[3] ?? 1];
}

function backgroundBehind(el: Element): RGBA | null {
  for (let node: Element | null = el; node; node = node.parentElement) {
    const c = parseColor(getComputedStyle(node).backgroundColor);
    if (c && c[3] > 0.05) return c[3] < 1 ? blend(c, [255, 255, 255, 1]) : c;
  }
  return [255, 255, 255, 1];
}

function blend(top: RGBA, bottom: RGBA): RGBA {
  const a = top[3];
  return [0, 1, 2].map((i) => top[i]! * a + bottom[i]! * (1 - a)).concat(1) as RGBA;
}

function luminance([r, g, b]: RGBA) {
  const lin = (v: number) => {
    const s = v / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
}

function contrast(a: RGBA, b: RGBA) {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi! + 0.05) / (lo! + 0.05);
}

</script>

<svg
  bind:this={svg}
  xmlns="http://www.w3.org/2000/svg"
  viewBox={`${vb.x} ${vb.y} ${vb.w} ${vb.h}`}
  class={className ? `noli-logo ${className}` : "noli-logo"}
  style={`height: ${height}; width: auto; aspect-ratio: ${vb.w} / ${vb.h}; ${style}`}
  data-working={working ? "" : undefined}
  data-low-contrast={lowContrast ? "" : undefined}
  role={title ? "img" : undefined}
  aria-label={title ?? undefined}
  aria-hidden={title ? undefined : true}
  aria-busy={working || undefined}
  focusable="false"
>
  <path class="noli-logo__body" fill-rule="evenodd" d={variant === "wordmark" ? LOGO_BODY_PATH + LOGO_OLI_PATH : LOGO_BODY_PATH} />
  <circle class="noli-logo__accent noli-logo__dot noli-logo__dot--near" cx={LOGO_TRAIL_DOTS.near.cx} cy={LOGO_TRAIL_DOTS.near.cy} r={LOGO_TRAIL_DOTS.near.r} />
  <circle class="noli-logo__accent noli-logo__dot noli-logo__dot--far" cx={LOGO_TRAIL_DOTS.far.cx} cy={LOGO_TRAIL_DOTS.far.cy} r={LOGO_TRAIL_DOTS.far.r} />
  {#if variant === "wordmark"}<circle class="noli-logo__accent noli-logo__tittle" cx={LOGO_TITTLE.cx} cy={LOGO_TITTLE.cy} r={LOGO_TITTLE.r} />{/if}
  <!-- Resolves the declared accent color for the contrast check; paints nothing. -->
  <g class="noli-logo__probe" />
</svg>
