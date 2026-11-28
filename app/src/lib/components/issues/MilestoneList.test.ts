import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { evergruvTheme, paletteFor } from "@melonsmasher/noli-presentation/themes";

// WCAG 2 contrast for the Milestones list, computed from the production stylesheet against every bundled appearance.
const source = await readFile(new URL("MilestoneList.svelte", import.meta.url), "utf8");
const style = (source.match(/<style>([\s\S]*)<\/style>/)?.[1] ?? "").replace(/\/\*[\s\S]*?\*\//g, "");
const rules = [...style.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map(([, selectors = "", body = ""]) => ({
  selectors: selectors.split(",").map(value => value.trim()),
  declarations: Object.fromEntries(body.split(";").map(value => value.split(/:(.*)/s).map(part => part.trim())).filter(([name, value]) => name && value)),
}));
/** The property as declared for the most specific listed selector that declares it. */
function declared(property: string, ...selectors: string[]): string {
  for (const selector of selectors) {
    const value = rules.findLast(rule => rule.selectors.includes(selector) && rule.declarations[property])?.declarations[property];
    if (value) return value;
  }
  throw new Error(`No ${property} for ${selectors.join(" / ")}`);
}

type Rgb = [number, number, number];
const hex = (value: string): Rgb => {
  const match = value.match(/^#([0-9a-f]{6})/i);
  if (!match?.[1]) throw new Error(`Not an opaque palette color: ${value}`);
  return [0, 2, 4].map(index => parseInt(match[1]!.slice(index, index + 2), 16)) as Rgb;
};
function color(value: string, palette: Record<string, string>): Rgb {
  const token = (name: string) => { const found = palette[name]; if (!found) throw new Error(`Missing ${name}`); return hex(found); };
  const variable = value.match(/^var\((--[\w-]+)\)$/);
  if (variable?.[1]) return token(variable[1]);
  // color-mix(in srgb, A p%, B) interpolates the encoded sRGB channels.
  const mix = value.match(/^color-mix\(in srgb,\s*var\((--[\w-]+)\)\s+(\d+)%,\s*var\((--[\w-]+)\)\)$/);
  if (mix?.[1] && mix[2] && mix[3]) {
    const [a, b, share] = [token(mix[1]), token(mix[3]), Number(mix[2]) / 100];
    return a.map((channel, index) => Math.round(channel * share + b[index]! * (1 - share))) as Rgb;
  }
  throw new Error(`Unsupported color expression: ${value}`);
}
const luminance = (rgb: Rgb) => rgb.map(channel => channel / 255).map(c => c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4).reduce((sum, c, index) => sum + c * [0.2126, 0.7152, 0.0722][index]!, 0);
const contrast = (a: Rgb, b: Rgb) => { const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p); return (x! + 0.05) / (y! + 0.05); };

const variants = evergruvTheme().variants;
test("both bundled appearances are measured", () => {
  expect(variants.map(variant => variant.appearance).sort()).toEqual(["dark", "light"]);
});

for (const variant of variants) {
  const palette = paletteFor(variant);
  const panel = color("var(--panel)", palette);
  test(`${variant.label}: overdue, due, count, state and status text reach 4.5:1 on the panel`, () => {
    for (const selectors of [[".due.overdue", ".due"], [".due"], [".count"], [".muted"], [".state"], [".state.closed", ".state"], [".freshness"], [".paging"], [".notice"]]) {
      const ratio = contrast(color(declared("color", ...selectors), palette), panel);
      expect({ selectors, ratio: Number(ratio.toFixed(2)), passes: ratio >= 4.5 }).toMatchObject({ passes: true });
    }
  });
  test(`${variant.label}: row text keeps 4.5:1 on the hovered row`, () => {
    const hover = color(declared("background", ".milestone-row:hover"), palette);
    for (const selectors of [[".title"], [".due.overdue", ".due"], [".due"], [".count"], [".muted"], [".state"], [".state.closed", ".state"]]) {
      const ratio = contrast(color(declared("color", ...selectors), palette), hover);
      expect({ selectors, ratio: Number(ratio.toFixed(3)), passes: ratio >= 4.5 }).toMatchObject({ passes: true });
    }
  });
  test(`${variant.label}: the progress fill reaches 3:1 on its track`, () => {
    const ratio = contrast(color(declared("background", ".bar > span"), palette), color(declared("background", ".bar"), palette));
    expect({ ratio: Number(ratio.toFixed(2)), passes: ratio >= 3 }).toMatchObject({ passes: true });
  });
}

test("the measurement rejects the previous light-theme colors", () => {
  const light = paletteFor(variants.find(variant => variant.appearance === "light")!);
  const panel = color("var(--panel)", light);
  expect(contrast(color("var(--bad)", light), panel)).toBeLessThan(4.5);
  expect(contrast(color("var(--muted)", light), panel)).toBeLessThan(4.5);
  expect(contrast(color("var(--ok)", light), color("var(--bg)", light))).toBeLessThan(3);
  // The theme's full hover tint was 4.45:1 under --text.
  expect(contrast(color("var(--text)", light), color("var(--panel-hover)", light))).toBeLessThan(4.5);
});
