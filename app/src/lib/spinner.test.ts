import { expect, test } from "bun:test";
import { SPINNER_FRAMES, SPINNER_FRAME_MS, brailleSvg, svgMarkup } from "@melonsmasher/noli-presentation/brand";

const css = await Bun.file(new URL("../app.css", import.meta.url)).text();
const keyframes = css.match(/@keyframes omp-progress \{([\s\S]*?)\n\}/)![1]!;
const mask = (frame: string) => `url("data:image/svg+xml,${encodeURIComponent(svgMarkup(brailleSvg(frame)))}")`;

test("omp-progress steps through the package spinner frames drawn with the braille cell", () => {
  const rules = [...keyframes.matchAll(/([^{}]+)\{([^}]+)\}/g)];
  expect(rules).toHaveLength(SPINNER_FRAMES.length);
  rules.forEach((rule, frame) => {
    const at = `${(frame * 100) / SPINNER_FRAMES.length}%`;
    expect(rule[1]!.trim()).toBe(frame === 0 ? `${at}, 100%` : at);
    const masks = [...rule[2]!.matchAll(/url\("data:image\/svg\+xml,[^"]+"\)/g)].map(match => match[0]);
    expect(masks).toEqual([mask(SPINNER_FRAMES[frame]!), mask(SPINNER_FRAMES[frame]!)]);
    expect(rule[2]).toContain("-webkit-mask-image:");
    expect(rule[2]).toMatch(/(^|[;\s])mask-image:/);
  });
});

test("shared spinner first paints frame one and keeps CSS-only timing, boxes, inherited paint and static reduced motion", () => {
  const base = css.match(/\.spinner \{([^}]+)\}/)![1]!;
  const compact = css.match(/\.spinner\.sm \{([^}]+)\}/)![1]!;
  const paint = css.match(/\.spinner::before \{([^}]+)\}/)![1]!;
  expect(base).toContain("width: 12px;");
  expect(base).toContain("height: 16px;");
  expect(compact).toContain("width: 10px;");
  expect(compact).toContain("height: 14px;");
  expect(paint).toContain('content: "";');
  expect(paint).toContain("background: currentColor;");
  expect(paint).toContain(`-webkit-mask: ${mask(SPINNER_FRAMES[0])}`);
  expect(paint).toContain(`  mask: ${mask(SPINNER_FRAMES[0])}`);
  expect(paint).toContain(`animation: omp-progress ${SPINNER_FRAMES.length * SPINNER_FRAME_MS}ms step-end infinite;`);
  expect(css).toMatch(/@media \(prefers-reduced-motion: reduce\)\s*\{\s*\.spinner::before\s*\{\s*animation: none;/);
});
