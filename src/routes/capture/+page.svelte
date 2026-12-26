<script lang="ts">
  import { m } from '$lib/paraglide/messages';
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { onMount } from 'svelte';

  // drag start point and current pointer position in CSS pixels
  let start = $state<{ x: number; y: number } | null>(null);
  let current = $state({ x: 0, y: 0 });

  // whether a selection is being submitted
  let submitting = $state(false);

  // normalized selection rectangle
  const rect = $derived(
    start
      ? {
          x: Math.min(start.x, current.x),
          y: Math.min(start.y, current.y),
          width: Math.abs(current.x - start.x),
          height: Math.abs(current.y - start.y)
        }
      : null
  );

  // selection size in physical pixels for the size label
  const physicalSize = $derived(
    rect
      ? `${Math.round(rect.width * window.devicePixelRatio)} × ${Math.round(rect.height * window.devicePixelRatio)}`
      : ''
  );

  /**
   * Clear the current selection.
   */
  function reset() {
    start = null;
    submitting = false;
  }

  /**
   * Close the overlay without recognizing anything.
   */
  async function cancel() {
    reset();
    try {
      await invoke('cancel_capture');
    } catch (error) {
      console.error(`Failed to cancel capture: ${error}`);
    }
  }

  /**
   * Submit the selected region for capture and recognition.
   */
  async function submit() {
    const selection = rect;
    if (!selection || selection.width < 4 || selection.height < 4) {
      // a click without dragging keeps the overlay open
      reset();
      return;
    }
    submitting = true;
    try {
      await invoke('finish_capture', { ...selection, pixelRatio: window.devicePixelRatio });
    } catch (error) {
      console.error(`Failed to capture region: ${error}`);
    } finally {
      reset();
    }
  }

  function handlePointerDown(event: PointerEvent) {
    if (submitting) {
      return;
    }
    if (event.button === 2) {
      // right click clears the selection first, then cancels
      if (start) {
        reset();
      } else {
        cancel();
      }
      return;
    }
    if (event.button !== 0) {
      return;
    }
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    start = { x: event.clientX, y: event.clientY };
    current = { x: event.clientX, y: event.clientY };
  }

  /**
   * Keep a point inside the overlay; pointer capture reports positions beyond the monitor edge.
   *
   * @param event - pointer event
   */
  function clampedPoint(event: PointerEvent) {
    return {
      x: Math.min(Math.max(event.clientX, 0), window.innerWidth),
      y: Math.min(Math.max(event.clientY, 0), window.innerHeight)
    };
  }

  function handlePointerMove(event: PointerEvent) {
    // the released selection stays as it was while it is being pinned
    if (submitting) {
      return;
    }
    current = clampedPoint(event);
  }

  function handlePointerUp(event: PointerEvent) {
    if (event.button !== 0 || !start || submitting) {
      return;
    }
    current = clampedPoint(event);
    submit();
  }

  function handleKeyDown(event: KeyboardEvent) {
    if (event.key === 'Escape') {
      event.preventDefault();
      cancel();
    }
  }

  onMount(() => {
    const unlistenShow = listen('show-capture', () => {
      reset();
      window.focus();
    });
    const unlistenHide = listen('hide-capture', () => reset());
    return () => {
      unlistenShow.then((fn) => fn());
      unlistenHide.then((fn) => fn());
    };
  });
</script>

<svelte:window onkeydown={handleKeyDown} />

<svelte:head>
  <style>
    html,
    body {
      background: transparent !important;
      overflow: hidden;
    }
  </style>
</svelte:head>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  class={['fixed inset-0 select-none', submitting ? 'cursor-default' : 'cursor-crosshair']}
  onpointerdown={handlePointerDown}
  onpointermove={handlePointerMove}
  onpointerup={handlePointerUp}
  oncontextmenu={(event) => event.preventDefault()}
>
  {#if rect}
    <!-- the selected area stays clear while everything else is dimmed; the frame looks like the pin's -->
    <div
      class="pointer-events-none absolute outline-1 outline-offset-1 outline-capture"
      style:left="{rect.x}px"
      style:top="{rect.y}px"
      style:width="{rect.width}px"
      style:height="{rect.height}px"
      style:box-shadow="0 0 0 1px rgb(255 255 255 / 70%), 0 0 0 100vmax rgb(0 0 0 / 35%)"
    ></div>
    <div
      class="pointer-events-none absolute rounded-sm bg-black/70 px-1.5 py-0.5 font-mono text-xs text-white"
      style:left="{rect.x}px"
      style:top="{rect.y >= 24 ? rect.y - 24 : rect.y + rect.height + 4}px"
    >
      {physicalSize}
    </div>
  {:else}
    <div class="pointer-events-none absolute inset-0 bg-black/35"></div>
    <div
      class="pointer-events-none absolute top-1/2 left-1/2 -translate-1/2 rounded-full bg-black/70 px-4 py-2 text-sm tracking-wide text-white"
    >
      {m.ocr_capture_hint()}
    </div>
  {/if}
</div>
