import type { ProviderOptionDescriptor } from "@noli/contracts";
import { ZapIcon } from "lucide-react";

import { effortRankForLevels } from "~/brand/effort";
import { EffortBrain } from "../motion/EffortBrain";
import type { ComposerControlSize } from "./ComposerControl";

const GLYPH_HEIGHT_SM = 16;
const GLYPH_HEIGHT_XS = 14;

type SelectDescriptor = Extract<ProviderOptionDescriptor, { type: "select" }>;

// Older servers offer Ultracode as a level. It changes the workflow, so it keeps its name.
// Max, OpenAI's Persistent (its Max) and Ultra sit above the glyph's scale. Default leaves the
// level to the agent.
const NAMED_LEVELS = new Set(["ultracode", "max", "persistent", "default", "ultra"]);
const OFF_LEVELS = new Set(["off", "none"]);
// Longer scales show the level's name instead.
const MAX_BARS = 7;

/**
 * Maps a reasoning select to a scale: one step per ordinary level, filled up to the current one,
 * with an off level as none filled. Max, Default, Ultra, prompt-injected and workflow levels keep their names.
 */
export function resolveEffortGlyph(descriptor: SelectDescriptor, current: string | null) {
  const special = new Set([...(descriptor.promptInjectedValues ?? []), ...NAMED_LEVELS]);
  const listed = descriptor.options.filter((option) => !special.has(option.id));
  if (listed.length < 2 || listed.length > MAX_BARS || current === null) return null;
  // ACP agents may list levels high to low; an off level last marks that order.
  const levels = OFF_LEVELS.has(listed.at(-1)!.id) ? listed.toReversed() : listed;
  const startsAtOff = OFF_LEVELS.has(levels[0]!.id);
  const count = startsAtOff ? levels.length - 1 : levels.length;
  if (special.has(current)) {
    const label = descriptor.options.find((option) => option.id === current)?.label ?? current;
    return { count, filled: count, special: label, label };
  }
  const index = levels.findIndex((option) => option.id === current);
  if (index < 0) return null;
  return {
    count,
    filled: startsAtOff ? index : index + 1,
    special: null,
    label: levels[index]!.label,
  };
}

/** The effort brain, its rank spread from the current level's place on the scale. */
export function EffortGlyph(props: { count: number; filled: number; size?: ComposerControlSize }) {
  return (
    <EffortBrain
      rank={effortRankForLevels(props.count, props.filled)}
      height={props.size === "xs" ? GLYPH_HEIGHT_XS : GLYPH_HEIGHT_SM}
      data-composer-effort-glyph
      // Opts out of the control's negative icon margins, so the row's gaps stay true.
      data-composer-control-icon
    />
  );
}

/** One bolt for Fast. Ultrafast adds an outlined echo behind it, cut away by the surface color. */
export function FastBolt(props: { ultra: boolean }) {
  if (!props.ultra) {
    return (
      <ZapIcon aria-hidden="true" data-composer-control-icon className="size-3 fill-current" />
    );
  }
  return (
    <span aria-hidden="true" className="relative h-3 w-3.75 shrink-0">
      <ZapIcon className="absolute top-0 left-0.75 size-3" />
      <ZapIcon
        strokeWidth={4}
        className="absolute top-0 left-0 size-3 fill-current stroke-(--chat-composer-glass-surface) [paint-order:stroke]"
      />
    </span>
  );
}
