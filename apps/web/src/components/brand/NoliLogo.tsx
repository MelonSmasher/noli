import { subscribeRenderedAppearance } from "~/hooks/useTheme";
import { cn } from "~/lib/utils";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";

import { flattenBackground, isAccentTooFaint, type Rgba } from "./logoContrast";
import {
  LOGO_BODY_PATH,
  LOGO_OLI_PATH,
  LOGO_TITTLE,
  LOGO_TRAIL_DOTS,
  LOGO_VIEWBOX,
  type NoliLogoVariant,
} from "./noliLogoGeometry";

let colorContext: CanvasRenderingContext2D | null | undefined;

// Computed colors arrive as oklch, color() or rgb(); the canvas converts any of them to sRGB.
function readColor(value: string): Rgba | null {
  if (colorContext === undefined) {
    const canvas = document.createElement("canvas");
    canvas.width = 1;
    canvas.height = 1;
    colorContext = canvas.getContext("2d", { willReadFrequently: true });
  }
  if (!colorContext) return null;
  colorContext.clearRect(0, 0, 1, 1);
  colorContext.fillStyle = "#0000";
  colorContext.fillStyle = value;
  colorContext.fillRect(0, 0, 1, 1);
  const [red = 0, green = 0, blue = 0, alpha = 0] = colorContext.getImageData(0, 0, 1, 1).data;
  return [red, green, blue, alpha / 255];
}

function* backgroundLayers(element: Element) {
  for (let node: Element | null = element; node; node = node.parentElement) {
    const layer = readColor(getComputedStyle(node).backgroundColor);
    if (layer) yield layer;
  }
}

function markAccentContrast(svg: SVGSVGElement) {
  const accent = readColor(getComputedStyle(svg).color);
  svg.toggleAttribute(
    "data-low-contrast",
    accent !== null && isAccentTooFaint(accent, flattenBackground(backgroundLayers(svg))),
  );
}

export function NoliLogo({
  variant = "mark",
  working = false,
  size = 24,
  title,
  tone = "theme",
  className,
}: {
  variant?: NoliLogoVariant;
  working?: boolean;
  /** Height in pixels; the width follows the variant's aspect ratio. */
  size?: number;
  /** Accessible name; without one the logo is decorative. */
  title?: string;
  /** `white` keeps the logo legible over stage artwork, where no theme color is known to contrast. */
  tone?: "theme" | "white";
  className?: string;
}) {
  const box = LOGO_VIEWBOX[variant];
  const trackLogo = (svg: SVGSVGElement) => {
    let stopContrast: (() => void) | undefined;
    if (tone === "theme") {
      const check = () => markAccentContrast(svg);
      check();
      stopContrast = subscribeRenderedAppearance(check);
    } else {
      svg.removeAttribute("data-low-contrast");
    }
    const stopAnimation = working ? observeVisibleAnimation(svg) : undefined;
    return () => {
      stopContrast?.();
      stopAnimation?.();
    };
  };
  const accentClassName = "fill-current group-data-low-contrast/noli-logo:fill-(--noli-logo-body)";
  const trailClassName = cn(accentClassName, working && "motion-safe:noli-logo-trail");

  return (
    <svg
      ref={trackLogo}
      xmlns="http://www.w3.org/2000/svg"
      viewBox={`${box.x} ${box.y} ${box.w} ${box.h}`}
      height={size}
      width={(size * box.w) / box.h}
      className={cn(
        "group/noli-logo block shrink-0 overflow-visible text-(--noli-logo-accent)",
        tone === "white" && "[--noli-logo-accent:white] [--noli-logo-body:white]",
        className,
      )}
      role={title ? "img" : undefined}
      aria-label={title}
      aria-hidden={title ? undefined : true}
      aria-busy={working || undefined}
      focusable="false"
    >
      <path
        className="fill-(--noli-logo-body)"
        fillRule="evenodd"
        d={variant === "wordmark" ? LOGO_BODY_PATH + LOGO_OLI_PATH : LOGO_BODY_PATH}
      />
      <circle className={trailClassName} {...LOGO_TRAIL_DOTS.near} />
      <circle
        className={cn(trailClassName, "[--noli-logo-trail-phase:-0.75]")}
        {...LOGO_TRAIL_DOTS.far}
      />
      {variant === "wordmark" ? <circle className={accentClassName} {...LOGO_TITTLE} /> : null}
    </svg>
  );
}
