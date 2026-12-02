<script lang="ts">
  import { m } from '$lib/paraglide/messages';
  import type { AnnotationTool } from '$lib/types';
  import type { IconComponentProps } from 'phosphor-svelte';
  import ArrowCounterClockwiseIcon from 'phosphor-svelte/lib/ArrowCounterClockwiseIcon';
  import ArrowUpRightIcon from 'phosphor-svelte/lib/ArrowUpRightIcon';
  import PencilSimpleIcon from 'phosphor-svelte/lib/PencilSimpleIcon';
  import SquareIcon from 'phosphor-svelte/lib/SquareIcon';
  import type { Component } from 'svelte';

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

  const tools: { value: AnnotationTool; icon: Component<IconComponentProps>; label: () => string }[] = [
    { value: 'rectangle', icon: SquareIcon, label: m.annotate_rectangle },
    { value: 'arrow', icon: ArrowUpRightIcon, label: m.annotate_arrow },
    { value: 'brush', icon: PencilSimpleIcon, label: m.annotate_brush }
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
    <item.icon class="size-4.5" weight={tool === item.value ? 'bold' : 'regular'} />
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
  <ArrowCounterClockwiseIcon class="size-4.5" />
</button>
