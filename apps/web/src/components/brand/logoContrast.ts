/** sRGB channels 0-255, alpha 0-1. */
export type Rgba = readonly [number, number, number, number];

const WHITE: Rgba = [255, 255, 255, 1];

/** Noli's rule: below this ratio the accent paints with the body color. */
export const MIN_LOGO_ACCENT_CONTRAST = 2;

export function compositeOver(top: Rgba, bottom: Rgba): Rgba {
  const alpha = top[3];
  return [
    top[0] * alpha + bottom[0] * (1 - alpha),
    top[1] * alpha + bottom[1] * (1 - alpha),
    top[2] * alpha + bottom[2] * (1 - alpha),
    1,
  ];
}

/** Background layers nearest first; stops at the first opaque one, white when none is. */
export function flattenBackground(layers: Iterable<Rgba>): Rgba {
  const stack: Rgba[] = [];
  for (const layer of layers) {
    if (layer[3] <= 0) continue;
    stack.push(layer);
    if (layer[3] >= 1) break;
  }
  return stack.reduceRight((below, layer) => compositeOver(layer, below), WHITE);
}

function relativeLuminance([red, green, blue]: Rgba): number {
  const linear = (channel: number) => {
    const value = channel / 255;
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue);
}

/** WCAG contrast ratio of two opaque colors. */
export function contrastRatio(first: Rgba, second: Rgba): number {
  const a = relativeLuminance(first);
  const b = relativeLuminance(second);
  return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
}

export function isAccentTooFaint(accent: Rgba, background: Rgba): boolean {
  const opaqueBackground = compositeOver(background, WHITE);
  return (
    contrastRatio(compositeOver(accent, opaqueBackground), opaqueBackground) <
    MIN_LOGO_ACCENT_CONTRAST
  );
}
