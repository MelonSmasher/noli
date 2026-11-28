import { expect, test } from "bun:test";

const source = (file: string) => Bun.file(new URL(file, import.meta.url)).text();

test("input outcomes, tools and thinking use the same activity header and icon column", async () => {
  const [input, tool, activity, row] = await Promise.all([
    source("./InputCard.svelte"), source("./ToolCallCard.svelte"), source("./ActivityDrawer.svelte"), source("./WorkLogRow.svelte"),
  ]);
  expect(input).toContain('<button class="summary activity-head"');
  expect(input).toContain('<span class="glyph activity-icon"><Icon name={icon} size={16} /></span>');
  // Tools and thoughts draw T3's one row primitive (noli#338), which uses the shared header and icon column.
  expect(tool).toContain("<WorkLogRow icon={glyph}");
  expect(activity).toContain("<WorkLogRow {icon}");
  expect(row).toContain('class="activity-head"');
  expect(row).toContain('<span class="activity-icon" data-tooltip={tooltip}>');
  // No component-local geometry can move the answer icon or restore its filled badge.
  expect(input).not.toMatch(/margin-left:\s*-|\.glyph\s*\{[^}]*(?:background|border-radius|width|height)/);
  // The icon names the request's kind; only the trailing glyph shows its state (#315).
  expect(input).not.toMatch(/\.state-[a-z]+ \.glyph/);
  expect(input).toContain("<StatusGlyph status={status.kind} label={status.label} />");
});

test("an answer without a question title starts immediately after the shared icon column", async () => {
  const input = await source("./InputCard.svelte");
  // Rendering an empty flex child would insert a second gap before the arrow.
  expect(input).toContain('{#if body.title}<span class="question">{body.title}</span>{/if}');
});
