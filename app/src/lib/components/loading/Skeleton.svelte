<script lang="ts">
  // A placeholder for content whose shape is known but which has not arrived (app.css "Loading kit").
  let { width = "100%", height, radius }: { width?: string; height?: string; radius?: string } = $props();
</script>

<span class="skeleton" style:width style:height style:border-radius={radius} aria-hidden="true"></span>
