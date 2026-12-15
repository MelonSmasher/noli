import { useGT } from "gt-react";
import { MoonIcon, SunIcon } from "lucide-react";
import type { CSSProperties } from "react";
import { STANDARD_THEME_PREVIEW_COLORS as SHARED_STANDARD_THEME_PREVIEW_COLORS } from "@noli/shared/themePreview";
import { cn } from "../../lib/utils";
import {
  getThemeColorsForMode,
  getThemeModes,
  type ThemeAppearance,
  type ThemeDefinition,
} from "../../themePalette";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";

const THEME_PREVIEW_ROLES = [
  "sidebar",
  "canvas",
  "surface",
  "accentSurface",
  "accent",
  "messageSurface",
  "messageAction",
  "lit",
] as const;
type ThemePreviewRole = (typeof THEME_PREVIEW_ROLES)[number];
type ThemeCardPreview = {
  mode: ThemeAppearance;
  colors: Readonly<Record<ThemePreviewRole, string>>;
};
export type ThemeCardDefinition = {
  id: string;
  label: string;
  previews: ReadonlyArray<ThemeCardPreview>;
};
export type ThemeMode = ThemeAppearance | "system";
export type ThemeCardPreviewColors = ThemeCardPreview["colors"];

const STANDARD_THEME_PREVIEW_COLORS: Record<
  ThemeAppearance,
  Readonly<Record<ThemePreviewRole, string>>
> = {
  light: {
    sidebar: "#fafafa",
    surface: "#ffffff",
    accentSurface: "#f4f4f5",
    messageSurface: "#e4e4e7",
    lit: SHARED_STANDARD_THEME_PREVIEW_COLORS.light.messageAction,
    ...SHARED_STANDARD_THEME_PREVIEW_COLORS.light,
  },
  dark: {
    sidebar: "#0f0f10",
    surface: "#121212",
    accentSurface: "#27272a",
    messageSurface: "#27272a",
    lit: SHARED_STANDARD_THEME_PREVIEW_COLORS.dark.messageAction,
    ...SHARED_STANDARD_THEME_PREVIEW_COLORS.dark,
  },
};

export const STANDARD_THEME_CARDS: ReadonlyArray<ThemeCardDefinition> = [
  {
    id: "default",
    label: "Noli",
    previews: (["light", "dark"] as const).map((mode) => ({
      mode,
      colors: STANDARD_THEME_PREVIEW_COLORS[mode],
    })),
  },
];

export function previewColorsOf(
  card: ThemeCardDefinition,
  mode: ThemeAppearance,
): ThemeCardPreviewColors | null {
  return card.previews.find((preview) => preview.mode === mode)?.colors ?? null;
}

export function getThemeCardDefinition(theme: ThemeDefinition): ThemeCardDefinition {
  return {
    id: theme.id,
    label: theme.label,
    previews: getThemeModes(theme).map((mode) => {
      const colors = getThemeColorsForMode(theme, mode) ?? theme.colors;
      return {
        mode,
        colors: {
          sidebar: colors.sidebar,
          canvas: colors.canvas,
          surface: colors.surface,
          accentSurface: colors.accentSurface,
          accent: colors.accent,
          messageSurface: colors.messageSurface,
          messageAction: colors.messageAction,
          lit: colors.accent,
        },
      };
    }),
  };
}

// The preview draws another theme's canvas, so its edge follows the preview's mode, not the app's.
function themePreviewEdge(mode: ThemeAppearance): string {
  return mode === "dark" ? "rgb(255 255 255 / 0.16)" : "rgb(0 0 0 / 0.12)";
}

/** A picked cartridge: a lit edge. Preferences are not live, so they do not glow. */
export const LIT_SELECTION_STYLE: CSSProperties = {
  borderColor: "var(--instrument-lit)",
  boxShadow: "0 0 0 1px var(--instrument-lit)",
};

// Swatches show the first three distinct colours in this order, so a theme whose action colour
// equals its accent (Evergruv, Noli Chat, standard mode) still shows three different roles.
const SWATCH_ROLES = ["lit", "messageAction", "accentSurface", "messageSurface", "accent"] as const;

function distinctSwatchRoles(colors: ThemeCardPreviewColors) {
  const seen = new Set<string>();
  return SWATCH_ROLES.filter((role) => {
    if (seen.has(colors[role])) return false;
    seen.add(colors[role]);
    return true;
  }).slice(0, 3);
}

export function ThemePreviewCircle({
  colors,
  mode,
  className,
}: {
  colors: ThemeCardPreviewColors;
  mode: ThemeAppearance;
  className?: string;
}) {
  const edge = themePreviewEdge(mode);
  const swatchRoles = distinctSwatchRoles(colors);
  return (
    <span
      aria-hidden
      className={cn(
        "@container relative block size-14 shrink-0 overflow-hidden rounded-xl",
        className,
      )}
      style={{ backgroundColor: colors.canvas, boxShadow: `inset 0 0 0 1px ${edge}` }}
    >
      <span
        className="absolute start-[13%] top-[14%] font-chrome text-xs font-bold leading-none tracking-tight @max-[2rem]:hidden"
        style={{ color: colors.lit }}
      >
        noli
      </span>
      <span className="absolute end-[13%] bottom-[14%] flex gap-0.5 @max-[2rem]:inset-[28%]">
        {swatchRoles.map((role, index) => (
          <span
            key={role}
            className={cn(
              "block size-2 shrink-0 @max-[2rem]:size-full",
              index > 0 && "@max-[2rem]:hidden",
            )}
            style={{ backgroundColor: colors[role], boxShadow: `inset 0 0 0 1px ${edge}` }}
          />
        ))}
      </span>
    </span>
  );
}

export function ThemePreviewCircles({
  label,
  activeModes,
  onSelectMode,
  previews,
}: {
  label: string;
  activeModes: ReadonlyArray<ThemeMode>;
  onSelectMode: (mode: ThemeMode) => void;
  previews: ThemeCardDefinition["previews"];
}) {
  const gt = useGT();
  return (
    <div className="flex min-h-16 items-center justify-center gap-2.5 px-3 pt-3">
      {previews.map((preview) => {
        const mode = preview.mode;
        const isPicked = activeModes.includes(mode);
        return (
          <SharedTooltipTrigger
            key={mode}
            render={
              <button
                aria-label={
                  mode === "light"
                    ? gt`Use ${{ label }} light mode`
                    : gt`Use ${{ label }} dark mode`
                }
                aria-pressed={isPicked}
                className={cn(
                  "relative flex size-[68px] shrink-0 transform-gpu cursor-pointer items-center justify-center rounded-xl p-1.5 outline-none transition-transform hover:scale-105 focus-visible:outline-2 focus-visible:outline-solid focus-visible:-outline-offset-5 focus-visible:outline-foreground/60",
                  isPicked && "hover:scale-100",
                )}
                onClick={(event) => {
                  event.stopPropagation();
                  onSelectMode(mode);
                }}
                type="button"
              >
                <ThemePreviewCircle colors={preview.colors} mode={mode} />
                {isPicked ? (
                  <>
                    <span
                      aria-hidden
                      className="pointer-events-none absolute inset-1.5 rounded-xl border"
                      style={LIT_SELECTION_STYLE}
                    />
                    <span
                      aria-hidden
                      className="pointer-events-none absolute bottom-0.5 right-0.5 flex size-5 items-center justify-center rounded-sm border border-border/70 bg-background text-foreground"
                    >
                      {mode === "light" ? (
                        <SunIcon className="size-3" />
                      ) : (
                        <MoonIcon className="size-3" />
                      )}
                    </span>
                  </>
                ) : null}
              </button>
            }
            label={mode === "light" ? gt`Use for light mode only` : gt`Use for dark mode only`}
          />
        );
      })}
    </div>
  );
}
