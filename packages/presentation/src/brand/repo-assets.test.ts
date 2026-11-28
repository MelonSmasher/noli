import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { LOGO_BODY_PATH, LOGO_OLI_PATH, LOGO_TITTLE, LOGO_TRAIL_DOTS, LOGO_VIEWBOX, type LogoVariant } from ".";

// The fixed-colour documentation SVGs in the repository's assets/brand/ (used by the README).
const assets = new URL("../../../../assets/brand/", import.meta.url);
/** Path data compares by commands and numbers, not by the spacing between subpaths. */
const tokens = (d: string) => d.match(/[a-zA-Z]|-?[\d.]+/g);
const circle = (svg: string, className: string) => {
  const match = new RegExp(`<circle class="[^"]*\\b${className}\\b[^"]*" cx="([^"]+)" cy="([^"]+)" r="([^"]+)"`).exec(svg);
  return match && { cx: Number(match[1]), cy: Number(match[2]), r: Number(match[3]) };
};

for (const variant of ["mark", "wordmark"] as const satisfies readonly LogoVariant[]) {
  for (const style of ["dark", "light"]) {
    test(`assets/brand/noli-${variant}-evergruv-${style}.svg draws the package geometry`, async () => {
      const svg = await readFile(new URL(`noli-${variant}-evergruv-${style}.svg`, assets), "utf8");
      const box = LOGO_VIEWBOX[variant];
      expect(/viewBox="([^"]+)"/.exec(svg)?.[1]).toBe(`${box.x} ${box.y} ${box.w} ${box.h}`);
      const body = /<path class="noli-body"[^>]* d="([^"]+)"/.exec(svg)?.[1] ?? "";
      expect(tokens(body)).toEqual(tokens(variant === "wordmark" ? LOGO_BODY_PATH + LOGO_OLI_PATH : LOGO_BODY_PATH));
      expect(circle(svg, "noli-dot-near")).toEqual({ ...LOGO_TRAIL_DOTS.near });
      expect(circle(svg, "noli-dot-far")).toEqual({ ...LOGO_TRAIL_DOTS.far });
      expect(circle(svg, "noli-tittle")).toEqual(variant === "wordmark" ? { ...LOGO_TITTLE } : null);
    });
  }
}
