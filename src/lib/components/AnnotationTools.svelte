<script lang="ts">
  import { CaptureIcon } from '$lib/icons';
  import { m } from '$lib/paraglide/messages';
  import type { AnnotationTool } from '$lib/types';

  let {
    tool,
    canUndo,
    hoverEnabled = true,
    backgroundImage,
    onselect,
    onundo
  }: {
    // selected tool, or null while the recognized text is shown
    tool: AnnotationTool | null;
    canUndo: boolean;
    hoverEnabled?: boolean;
    backgroundImage?: string;
    onselect: (tool: AnnotationTool) => void;
    onundo: () => void;
  } = $props();

  const tools: { value: AnnotationTool; label: () => string }[] = [
    { value: 'rectangle', label: m.annotate_rectangle },
    { value: 'arrow', label: m.annotate_arrow },
    { value: 'brush', label: m.annotate_brush }
  ];
</script>

{#each tools as item (item.value)}
  <button
    class="flex shrink-0 cursor-pointer items-center px-1.75 transition-colors"
    class:text-primary={tool === item.value}
    class:hover:bg-btn-hover={hoverEnabled}
    class:hover:text-primary={hoverEnabled}
    style:background-image={backgroundImage}
    title={item.label()}
    aria-pressed={tool === item.value}
    onclick={() => onselect(item.value)}
  >
    <CaptureIcon name={item.value} class="size-4.5" />
  </button>
{/each}
<button
  class="flex shrink-0 items-center px-1.75 transition-colors disabled:opacity-30"
  class:cursor-pointer={canUndo}
  class:hover:bg-btn-hover={hoverEnabled && canUndo}
  class:hover:text-primary={hoverEnabled && canUndo}
  style:background-image={backgroundImage}
  title={m.annotate_undo()}
  disabled={!canUndo}
  onclick={onundo}
>
  <CaptureIcon name="undo" class="size-4.5" />
</button>
