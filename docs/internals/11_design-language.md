# Noli design language

This is Noli's visual design document. It supersedes the look Noli inherits from upstream:
Inter everywhere, soft radii, glass blur, pill buttons, round-capped stroke icons and fixed
Tailwind status hues. Upstream has no design document of its own, only those defaults. Where
upstream code, an upstream merge or an older note disagrees with this page, this page wins. Layout
and behavior are a separate matter: they stay upstream's (see "What stays upstream's" below).

The decisions here come from the owner (2026-12-14, issue #248). The code that carries them is in
[`index.css`](../../apps/web/src/index.css), [`brand/`](../../apps/web/src/brand) (the motion
stylesheet and its pins), [`components/ui`](../../apps/web/src/components/ui) and
[`@noli/shared/brand/*`](../../packages/shared/src/brand). The last holds the glyph geometry and the
motion constants as plain TypeScript, so the mobile app, built outside this repository, draws the
same shapes on the same clock.

## Character

Noli looks like an instrument panel for agents. Braille dots carry status, mono labels speak for
the machine, edges are hard, and only what is live is lit, on a quiet, faintly textured field. The
character comes from Noli 0.1.x (the Evergruv palette, braille drawn as dots, the mono status bar,
the phosphor radio) and goes further than 0.1.x did.

An upstream user should still find everything where they expect it. Someone who knows Noli should
recognize it at a glance.

## What stays upstream's

- **Layout:** regions, element order, component heights and when things show stay upstream's.
  Familiarity for upstream users and cheap upstream merges both depend on it.
- **Restyle and new:** a change either restyles an element upstream already shows (theme,
  glyphs, type, edges, motion) or adds something. Additions need the owner's sign-off. Approved
  ones are recorded in #248.
- **Behavior:** no flows change. Approvals, menus, dialogs and toasts work as upstream's do.

## Principles

### 1. Braille is drawn as dots, never from a font

Every braille shape is SVG dots on the shared cell in
[`brand/braille.ts`](../../packages/shared/src/brand/braille.ts): 10×18, columns at 2.5 and 7.5,
rows at 3, 7, 11 and 15. Font braille renders differently on every platform, and some fonts have
none.

- Use `ICON_DOT_RADIUS` for glyphs; `BRAILLE_CELL.radius` is for dense strips (meters, spinner).
- `BrailleGlyph` draws a pattern, `IdlePair` draws rest, and `BrailleSpinner` draws work.
- Unlit dots (`--instrument-unlit`) are decoration. Meaning always comes from the lit shape plus a
  text label or an accessible name. A glyph is `aria-hidden`, and its parent names it: visible
  text, or `role="img"` with an `aria-label`.
- The vocabulary (status glyphs, tool letters, idle pair) lives in
  [`brand/glyphs.ts`](../../packages/shared/src/brand/glyphs.ts). Every status has a distinct
  shape, and no status repeats a tool letter. Add a state there, never inline.

### 2. Mono speaks for the machine, sans for people

- `font-chrome` (JetBrains Mono, self-hosted) is for chrome: buttons, badges, keycaps, labels,
  paths, counters, clocks, crumbs, status and table headers. `text-chrome` (13px) is its default
  size, because mono runs about 15% wider than the sans. Never set it below 10px.
- `--font-sans` stays for prose, titles, messages and names (threads, projects, settings pages,
  file names in the narrow file tree, where mono would truncate them). Full paths, such as diff file
  headers, are chrome.
- `--font-mono` stays the code font that the diff viewer and terminal follow. It is a separate
  token from `--font-chrome`, so a user's code font never changes the chrome.

An icon says which it means. An agent, or a model it runs, shows the agent's own icon (Claude
Code, Codex, Antigravity); an account, or the provider it is with, shows the company's logo
(Anthropic, OpenAI, Google). `ProviderInstanceIcon` draws both: pass `standsFor="account"` where the
row names an account.

### 3. Hard edges

- **Radius:** 2px for controls, 3px for cards, 4px for floating surfaces. The `@theme` radius
  scale is fixed, not offset from `--radius`, so no utility can drift back to a soft corner.
  `rounded-full` is only for things that really are round: dots, avatars, radio buttons. Pills and
  switches are square.
- **No blur:** nothing uses `backdrop-filter`. One base-layer rule in `index.css` neutralizes it,
  including `backdrop-blur-*` utilities that arrive in upstream merges.
- **Opaque overlays:** menus, popovers, dialogs, toasts and the composer are opaque. They sit on
  `--shadow-floating`, a hard `4px 4px 0` offset, instead of a soft blur.
- **Glass opacity** (Appearance) reaches only the floating cards and controls over the
  conversation (`surface-glass`, `floating-glass`). Its floor is 85%
  (`GLASS_OPACITY_FLOOR`). The composer scopes `--glass-opacity` to 100%.
- **Controls are keys:** buttons carry a 2px lip as an inset shadow inside their height
  (`inset-shadow-keycap`) and drop it when pressed. Switches are rockers, checkboxes are `[×]`
  boxes, and inputs show focus as an underline in the focus colour.

### 4. Lit means live

Instruments read only the `--instrument-*` tokens, which follow the theme, with standard-mode
fallbacks:

| Token                                    | Meaning                                                                                                    |
| ---------------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| `--instrument-lit`                       | Lit dots, fills, rules, meters, bullets, the spinner and the wordmark trail (the theme's accent)           |
| `--instrument-lit-ink`                   | Lit text: status labels, clocks, the prompt mark (the accent kept at 4.5:1 on canvas, surface and sidebar) |
| `--instrument-lit-foreground`            | Text on a lit fill: inverse-video rows, `::selection`                                                      |
| `--instrument-focus`                     | The focus mark and the composer's focus edge, kept at 3:1 or better                                        |
| `--instrument-warn` / `--instrument-hot` | Meter zones, held and failed states                                                                        |
| `--instrument-dim`                       | Idle, snoozed, estimates, secondary numerals                                                               |
| `--instrument-unlit`                     | Unlit dots and the dot grid                                                                                |

- **Done and info:** done, diff additions and info use `--success` and `--info`, from a theme's
  optional `signal` block for that appearance, or the defaults. Never map them to `update` or
  `accent`: in several themes that would turn additions pink or orange.
- **Glow is rare and static.** Only unread done, held approval and the wordmark trail glow. The
  composer's focus edge is lit but does not glow, because the composer holds focus on most screens. Glow is a `box-shadow` or a fixed halo dot, scaled by `--glow` (0 in light,
  1 in dark, overridable by `signal.glow`). Nothing that animates carries a `filter`.
- **Highlight is inverse video.** The highlighted row of a menu, list or the command palette is
  `--instrument-lit` with `--instrument-lit-foreground` text. A checked row keeps a lit rule on its
  leading edge, and the open thread and current settings page carry the same rule.
- **Focus is one mark:** a 2px dotted rectangle inside the control, in `--instrument-focus`. Text
  fields keep their underline, and the composer keeps its lit edge.

### 5. Motion is stepped, pinned and polite

[AGENTS.md](../../AGENTS.md) sets the rules: CSS keyframes, discrete `steps()` frame swaps, no
per-frame script, a pause on hidden and offscreen surfaces (`observeVisibleAnimation`) and a still
frame under reduced motion. Every timing is a constant that
[`brand/motion.test.ts`](../../apps/web/src/brand/motion.test.ts) pins against the stylesheet. The
vocabulary:

- **Trail spinner** for work (800ms, or 1s for a running thread).
- **Attention clock** for held states: four beats in the first 2.8s of every 7.8s, then lit and
  still, so a sidebar full of waiting threads is not a wall of motion.
- **Dot scan** along a live tool row, the **⠇ cursor** at the end of streaming text, and the
  **toast countdown**, which pauses whenever the toast's timer does.
- **Tape counter** for running clocks: the text is written straight to the DOM, and each
  character sits on a tile.

### 6. A quiet field

The body carries a fine grain, and the conversation sits on a static dot grid that fades out
before the reading column. Interface texture (Off, Subtle, Full) controls both. Texture is never
behind text and never animates.

## Where the styles live

[10_web-ui.md](10_web-ui.md) still governs how styles are written: primitives own their look, and
classes go on the component. There is one deliberate exception. **Cross-cutting restyles of
upstream elements live in `index.css`**, keyed on stable hooks (`data-slot`, `data-*` attributes,
ARIA state). These are inverse video, the focus mark, the blur neutralizer, the dot grid, the held
frame, the user prompt mark, the composer edge, key hints and active-row rules. Restyling these in
each upstream component would conflict with every upstream merge, while a selector on a stable
hook keeps working through them. Prefer a `components/ui` variant when a look is one primitive's
own, and `index.css` when a look runs across many upstream components.

## Traps

- **No apostrophes in `index.css` comments.** `@shadcn/lint` reads a lone `'` in a comment as an
  open string, then stops seeing every class declared after it. `no-unknown-classes` then fails on
  unrelated files.
- **Arbitrary values** fail `shadcn/no-arbitrary-values`. Add a token (`text-chrome`,
  `inset-shadow-keycap`) or a `data-*` hook styled in brand CSS instead.
- **Light and dark** both need checking. Glow is off in light, so a design must still read with
  `--glow: 0`.
- **The boot splash** runs before the app's CSS and i18n. It draws the dot-matrix mark statically
  from `--boot-*` colors; [`brand/dotMark.ts`](../../packages/shared/src/brand/dotMark.ts) keeps its
  copy equal to the app's.

## Checking new UI

- Does it keep upstream's layout, and is any new element approved?
- Is braille drawn from the cell, with a label or an accessible name?
- Is chrome text in `font-chrome` and prose in sans?
- Are its edges on the radius scale, with no blur and nothing translucent over text?
- Does every color come from a theme or `--instrument-*` token, and does it read in light and
  dark, in every built-in theme?
- Is motion stepped, pinned, paused offscreen and still under reduced motion?
