<script lang="ts">
  import { m } from '$lib/paraglide/messages';

  let {
    color = $bindable(),
    width = $bindable(),
    hoverEnabled = true,
    backgroundImage
  }: {
    // stroke color as a CSS hex color
    color: string;
    // stroke width in CSS pixels
    width: number;
    hoverEnabled?: boolean;
    backgroundImage?: string;
  } = $props();

  // stroke widths offered for every tool
  const widths = [2, 4, 8];

  // high-contrast colors that stay visible on most screenshots
  const colors = ['#ef4444', '#f59e0b', '#22c55e', '#3b82f6', '#a855f7', '#000000', '#ffffff'];
</script>

<!-- same button metrics as the toolbar row above -->
<div class="flex h-8">
  <span class="w-1.75 shrink-0" style:background-image={backgroundImage}></span>
  {#each widths as value (value)}
    <button
      class="flex shrink-0 cursor-pointer items-center px-1.75 transition-colors"
      class:text-primary={width === value}
      class:hover:bg-btn-hover={hoverEnabled}
      class:hover:text-primary={hoverEnabled}
      style:background-image={backgroundImage}
      title={m.annotate_width({ width: value })}
      aria-pressed={width === value}
      onclick={() => (width = value)}
    >
      <span class="flex size-4.5 items-center justify-center">
        <span class="rounded-full bg-current" style:width="{value + 2}px" style:height="{value + 2}px"></span>
      </span>
    </button>
  {/each}
  <span class="flex shrink-0 items-center px-0.5" style:background-image={backgroundImage}>
    <span class="h-4 w-px bg-current opacity-15"></span>
  </span>
  {#each colors as value (value)}
    <button
      class="flex shrink-0 cursor-pointer items-center px-1.25 transition-colors"
      class:hover:bg-btn-hover={hoverEnabled}
      style:background-image={backgroundImage}
      aria-label={value}
      aria-pressed={color === value}
      onclick={() => (color = value)}
    >
      <span class="flex size-4.5 items-center justify-center">
        <span
          class="size-3.5 rounded-full border border-base-content/25"
          class:outline-2={color === value}
          class:outline-offset-1={color === value}
          class:outline-primary={color === value}
          style:background-color={value}
        ></span>
      </span>
    </button>
  {/each}
  <span class="w-1.75 shrink-0" style:background-image={backgroundImage}></span>
</div>
