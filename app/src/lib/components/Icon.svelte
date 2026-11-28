<script lang="ts">
  import { ICONS, ICON_VIEWBOX, svgMarkup, type IconName } from "@melonsmasher/noli-presentation/brand";

  let { name, size = 15 }: { name: IconName; size?: number } = $props();
</script>

<svg class="icon" viewBox={ICON_VIEWBOX} width={size} height={size} aria-hidden="true">
  <!-- Trusted package artwork: element trees serialized from constant data. -->
  {@html ICONS[name].map(svgMarkup).join("")}
</svg>

<style>
  .icon {
    flex-shrink: 0;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.3;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
</style>
